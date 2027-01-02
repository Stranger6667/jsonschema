//! Candidates for a negated schema.
use std::{collections::BTreeSet, ops::ControlFlow, slice, sync::Arc};

use serde_json::Value;

use super::{holds, keep_accepted, shortest_instances, Visit, Walk};
use crate::canonical::{
    algebra,
    context::CanonicalizationContext,
    ir::{
        ArrayLeaf, BoundCardinality, CanonicalJson, Distinctness, LengthBounds, ObjectLeaf, Schema,
        SchemaKind, StringLeaf, UncheckableKeyword, Verdict,
    },
    negate, DefinitionMap,
};

/// Intersections the search for a value that satisfies one negation may spend.
const NEGATION_BUDGET: u64 = 2_000;

/// Intersections one alternative may spend on the schema its values are built from.
const ALTERNATIVE_BUDGET: u64 = 256;

/// Values one alternative rejects that are checked against everything that applies to the value.
const ALTERNATIVE_ATTEMPTS: usize = 32;

/// Offer a value that satisfies `node`, which applies the schemas in `together` and negates something
/// in one of them, to `visit`.
pub(super) fn negation(
    node: &Schema,
    together: &[Schema],
    walk: &Walk<'_, '_>,
    visit: &mut Visit<'_>,
) -> ControlFlow<()> {
    let search = walk.satisfying_negations();
    let first = search.satisfying_value(node, || satisfying_value(together, &search));
    first.map_or(ControlFlow::Continue(()), visit)
}

/// A value every schema in `together` takes.
fn satisfying_value(together: &[Schema], walk: &Walk<'_, '_>) -> Option<Value> {
    let accepted = |value: &Value| {
        holds(walk.ctx, || {
            together.iter().all(|schema| {
                algebra::accepts_value(schema, value, UncheckableKeyword::Undecided, walk.ctx)
                    == Verdict::Accepts
            })
        })
    };
    // Not taken from the allowance of the caller, which has a use for what this search leaves.
    let (found, _) = walk.ctx.speculate(|| {
        walk.ctx.capped(NEGATION_BUDGET, || {
            shortest_instances().find(accepted).or_else(|| {
                together.iter().find_map(|schema| {
                    let SchemaKind::Not(negated) = schema.kind() else {
                        return None;
                    };
                    longer_instance(negated, together, accepted, walk)
                })
            })
        })
    });
    found
}

/// A value `accepted` takes, built from what the alternatives of `negated` reject.
// e.g.  {"allOf": [{"type": "object"}, {"not": {"$ref": "#/$defs/named"}}]}
//       where "named" is {"type": "object", "properties": {"name": {"type": "string"}}}
//       =>  {"name": null}
fn longer_instance(
    negated: &Schema,
    together: &[Schema],
    accepted: impl Fn(&Value) -> bool + Copy,
    walk: &Walk<'_, '_>,
) -> Option<Value> {
    let ctx = walk.ctx;
    let definitions = ctx.definitions()?;
    let named = target_of(negated, definitions);
    // What a union rejects, every alternative rejects.
    let alternatives = if let SchemaKind::AnyOf(alternatives) = named.kind() {
        alternatives.as_slice()
    } else {
        slice::from_ref(named)
    };
    let instance_of = |rejected: &dyn Fn() -> Option<Schema>| {
        let (wanted, outgrew) = ctx.capped(ALTERNATIVE_BUDGET, || {
            let beside = together
                .iter()
                .filter(|schema| !matches!(schema.kind(), SchemaKind::Not(_)));
            // Read through its pointer: the intersection with a recursive target can stay written
            // as an `allOf`, whose values are built one schema at a time.
            Some(beside.fold(rejected()?, |wanted, schema| {
                algebra::intersect(wanted, target_of(schema, definitions).clone(), ctx)
            }))
        });
        let wanted = wanted.filter(|_| !outgrew)?;
        let mut found = None;
        let _ = walk.same_value_owned(
            &wanted,
            &mut keep_accepted(&mut found, ALTERNATIVE_ATTEMPTS, accepted),
        );
        found
    };
    alternatives.iter().find_map(|alternative| {
        let listed = if let SchemaKind::Const(value) = alternative.kind() {
            slice::from_ref(value)
        } else if let SchemaKind::Enum(values) = alternative.kind() {
            values.as_slice()
        } else {
            return instance_of(&|| {
                negate::negate_for_values(alternative, definitions, ctx)
                    // Left as written, the negation is the schema this search is for.
                    .filter(|negation| !matches!(negation.kind(), SchemaKind::Not(_)))
            });
        };
        unlike(listed, ctx)
            .into_iter()
            .find_map(|schema| instance_of(&|| Some(schema.clone())))
    })
}

/// Schemas that together take values of every type outside `listed`.
fn unlike(listed: &[CanonicalJson], ctx: &CanonicalizationContext) -> Vec<Schema> {
    let mut plain = Vec::new();
    let mut strings = Vec::new();
    let mut arrays = Vec::new();
    let mut objects = Vec::new();
    for listed in listed {
        match listed.as_value() {
            Value::Array(items) => arrays.push(items),
            Value::Object(entries) => objects.push(entries),
            value @ (Value::Null | Value::Bool(_) | Value::Number(_) | Value::String(_)) => {
                plain.push(value);
                strings.extend(value.as_str());
            }
        }
    }
    let others = |values: Vec<&Value>| {
        let listed = algebra::union(
            values
                .into_iter()
                .map(|value| Schema::new(SchemaKind::Const(CanonicalJson::from_value(value))))
                .collect(),
            ctx,
        );
        negate::negate_for_values(&listed, &DefinitionMap::new(), ctx)
    };
    let longer = |longest: usize| LengthBounds {
        minimum: Some(BoundCardinality::from(longest as u64 + 1)),
        maximum: None,
    };
    let array = |lengths, prefix| {
        algebra::array_leaf(
            ArrayLeaf {
                lengths,
                distinctness: Distinctness::Unconstrained,
                prefix,
                items: None,
                contains: Vec::new(),
            },
            ctx,
        )
    };
    let mut schemas: Vec<Schema> = others(plain).into_iter().collect();
    if let Some(longest) = strings.iter().map(|text| text.chars().count()).max() {
        schemas.push(algebra::string_leaf(
            StringLeaf {
                lengths: longer(longest),
                ..StringLeaf::default()
            },
            ctx,
        ));
    }
    if let Some(longest) = arrays.iter().map(|items| items.len()).max() {
        schemas.push(array(longer(longest), Vec::new()));
        let heads = arrays.iter().filter_map(|items| items.first()).collect();
        schemas.extend(others(heads).map(|head| array(longer(0), vec![head])));
    }
    if let Some(longest) = objects.iter().map(|entries| entries.len()).max() {
        schemas.push(algebra::object_leaf(
            ObjectLeaf {
                sizes: longer(longest),
                ..ObjectLeaf::default()
            },
            ctx,
        ));
        let keys: BTreeSet<&String> = objects.iter().flat_map(|entries| entries.keys()).collect();
        schemas.extend(keys.into_iter().filter_map(|key| {
            let held = objects
                .iter()
                .filter_map(|entries| entries.get(key))
                .collect();
            let key: Arc<str> = Arc::from(key.as_str());
            let value = others(held)?;
            Some(algebra::object_leaf(
                ObjectLeaf {
                    required: Arc::from([Arc::clone(&key)]),
                    properties: [(key, value)].into_iter().collect(),
                    ..ObjectLeaf::default()
                },
                ctx,
            ))
        }));
    }
    schemas
}

/// The schema `schema` points to, or itself where it is no pointer to a known definition.
fn target_of<'s>(schema: &'s Schema, definitions: &'s DefinitionMap) -> &'s Schema {
    if let SchemaKind::Reference(uri) = schema.kind() {
        definitions.get(uri).unwrap_or(schema)
    } else {
        schema
    }
}
