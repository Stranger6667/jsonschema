//! Candidates for an object leaf.
use std::{iter, ops::ControlFlow, sync::Arc};

use jsonschema_regex::StringSearch;
use serde_json::{Map, Value};

use super::{holds, keep_accepted, required_length, shortest_instance, Keys, Visit, Walk};
use crate::{
    canonical::{
        algebra,
        context::CanonicalizationContext,
        ir::{
            BoundCardinality, ObjectLeaf, ObjectViolation, Schema, StringLeaf, UncheckableKeyword,
            Verdict,
        },
        negate, DefinitionMap,
    },
    JsonTypeSet,
};

/// The seed filler keys are built from, where an object needs more keys than it requires.
const FILLER_KEY: &str = "a";

/// Names tried per seed before the next one. A leaf wanting more is served by later seeds, or
/// left undecided.
const CANDIDATE_KEYS_PER_SEED: usize = 8;

/// Names built per source for the entry a violation asks for. A leaf wanting more is left
/// undecided.
const VIOLATION_KEYS: usize = 8;

/// Candidates of a key's schema tried for a value its rule turns down: every one the walk builds,
/// which the walk's node count already bounds.
const FAILING_VALUE_ATTEMPTS: usize = usize::MAX;

/// Instances worth trying against an object leaf: one object holding the keys it requires, then,
/// where the leaf requires some rules to be broken, one that also holds an entry breaking each.
pub(super) fn object<'a>(
    leaf: &'a ObjectLeaf,
    walk: &Walk<'a, '_>,
    visit: &mut Visit<'_>,
) -> ControlFlow<()> {
    let Some(size) = required_length(leaf.sizes.minimum.as_ref()) else {
        return ControlFlow::Continue(());
    };
    let ctx = walk.ctx();
    let keys = candidate_keys(leaf, size, walk);
    // Each violating entry is a key of its own, so it counts toward `minProperties`: the violating
    // object holds fewer required keys, which head the same sequence.
    let head: Vec<String> = if leaf.violations.is_empty() {
        Vec::new()
    } else {
        let count = size
            .saturating_sub(leaf.violations.len())
            .max(leaf.required.len())
            .min(keys.len());
        keys[..count].to_vec()
    };
    let mut required = Map::new();
    for key in &keys {
        // Where several entries apply to one key, the caller's check turns down a value that
        // satisfies only the one taken here.
        let Some(value) = first_schema_for_key(leaf, key, ctx)
            .map_or(Some(Value::Null), |schema| walk.first(schema))
        else {
            return ControlFlow::Continue(());
        };
        required.insert(key.clone(), value);
    }
    if leaf.violations.is_empty() {
        visit(Value::Object(required.clone()))?;
        // The first value of a key is one of several its schema offers, and the one the caller
        // wants may sit under another: each key takes its other values in turn.
        for key in &keys {
            let Some(schema) = first_schema_for_key(leaf, key, ctx) else {
                continue;
            };
            walk.each(schema, &mut |value| {
                if required.get(key) == Some(&value) {
                    return ControlFlow::Continue(());
                }
                let mut varied = required.clone();
                varied.insert(key.clone(), value);
                visit(Value::Object(varied))
            })?;
        }
        // A key the leaf declares without requiring it is what tells two objects apart where
        // only one of them allows it: each joins the required keys in turn.
        let room =
            leaf.sizes.maximum.as_ref().is_none_or(|maximum| {
                *maximum >= BoundCardinality::from(required.len() as u64 + 1)
            });
        if room && walk.keys() == Keys::WithOptional {
            for (key, schema) in leaf.properties.as_slice() {
                if required.contains_key(key.as_ref()) || !accepts_name(leaf, key, ctx) {
                    continue;
                }
                let Some(value) = walk.first(schema) else {
                    continue;
                };
                let mut extended = required.clone();
                extended.insert(key.to_string(), value);
                visit(Value::Object(extended))?;
            }
        }
        return ControlFlow::Continue(());
    }
    let mut object: Map<String, Value> = head
        .into_iter()
        .map(|key| {
            let value = required[key.as_str()].clone();
            (key, value)
        })
        .collect();
    visit(Value::Object(required))?;
    // The object of required keys may break every rule through a value it already holds; the
    // violating object adds a key per rule, so it is built only where `maxProperties` leaves room
    // for them.
    let count = BoundCardinality::from((object.len() + leaf.violations.len()) as u64);
    if leaf
        .sizes
        .maximum
        .as_ref()
        .is_some_and(|maximum| *maximum < count)
    {
        return ControlFlow::Continue(());
    }
    for violation in &leaf.violations {
        let Some((key, value)) = violating_entry(leaf, violation, &object, walk) else {
            return ControlFlow::Continue(());
        };
        debug_assert!(
            !object.contains_key(&key),
            "a violating entry takes a key of its own"
        );
        object.insert(key, value);
    }
    visit(Value::Object(object))
}

/// The schema a key's value must satisfy: the entry declaring it, then a pattern entry it matches,
/// then `additionalProperties`.
fn first_schema_for_key<'a>(
    leaf: &'a ObjectLeaf,
    key: &str,
    ctx: &CanonicalizationContext,
) -> Option<&'a Schema> {
    leaf.properties
        .get(key)
        .or_else(|| {
            leaf.pattern_properties
                .iter()
                .find(|(pattern, _)| holds(ctx, || algebra::matches_key(pattern, key, ctx)))
                .map(|(_, schema)| schema)
        })
        .or(leaf.additional.as_ref())
}

/// Whether the leaf's `propertyNames` accepts `key`.
fn accepts_name(leaf: &ObjectLeaf, key: &str, ctx: &CanonicalizationContext) -> bool {
    leaf.property_names.as_ref().is_none_or(|names| {
        holds(ctx, || {
            algebra::accepts_value(
                names,
                &Value::String(key.to_string()),
                UncheckableKeyword::Undecided,
                ctx,
            ) == Verdict::Accepts
        })
    })
}

/// Whether `schema` rejects `value`.
fn rejects(schema: &Schema, value: &Value, ctx: &CanonicalizationContext) -> bool {
    algebra::accepts_value(schema, value, UncheckableKeyword::Undecided, ctx) == Verdict::Rejects
}

/// Keys to build a candidate object out of: the ones the leaf requires, then names its constraints
/// accept, up to `minProperties`.
///
/// `propertyNames` can turn down every name of the plain filler sequence, so the names it offers
/// come first and each pattern seeds names of its own. A name already required is never offered
/// twice.
fn candidate_keys<'a>(leaf: &'a ObjectLeaf, size: usize, walk: &Walk<'a, '_>) -> Vec<String> {
    let ctx = walk.ctx();
    let mut keys: Vec<String> = leaf.required.iter().map(ToString::to_string).collect();
    let wanted = size.max(keys.len());
    if keys.len() >= wanted {
        return keys;
    }
    if let Some(names) = leaf.property_names.as_ref() {
        let _ = walk.each(names, &mut |name| {
            if let Value::String(name) = name {
                if !keys.contains(&name) && accepts_name(leaf, &name, ctx) {
                    keys.push(name);
                }
            }
            if keys.len() >= wanted {
                ControlFlow::Break(())
            } else {
                ControlFlow::Continue(())
            }
        });
        if keys.len() >= wanted {
            return keys;
        }
    }
    let seeds = leaf
        .properties
        .keys()
        .map(ToString::to_string)
        .chain(
            leaf.pattern_properties
                .keys()
                .map(|pattern| literal_prefix(pattern)),
        )
        .chain(iter::once(FILLER_KEY.to_string()));
    for seed in seeds {
        for index in 0..CANDIDATE_KEYS_PER_SEED {
            if keys.len() >= wanted {
                return keys;
            }
            let key = format!("{seed}{index}");
            if !keys.contains(&key) && accepts_name(leaf, &key, ctx) {
                keys.push(key);
            }
        }
    }
    keys
}

/// An entry outside `taken` that breaks the rule `violation` names, and that the rest of the leaf
/// accepts.
fn violating_entry<'a>(
    leaf: &'a ObjectLeaf,
    violation: &'a ObjectViolation,
    taken: &Map<String, Value>,
    walk: &Walk<'a, '_>,
) -> Option<(String, Value)> {
    let ctx = walk.ctx();
    // Whether an entry under `key` is one the rule applies to.
    let reaches = |key: &str| {
        holds(ctx, || match violation {
            ObjectViolation::NameFails(names) => {
                rejects(names, &Value::String(key.to_string()), ctx)
            }
            ObjectViolation::UndeclaredValueFails {
                names, patterns, ..
            } => {
                !names.iter().any(|name| name.as_ref() == key)
                    && !patterns
                        .iter()
                        .any(|pattern| algebra::matches_key(pattern, key, ctx))
            }
            ObjectViolation::PatternValueFails { pattern, .. } => {
                algebra::matches_key(pattern, key, ctx)
            }
        })
    };
    // A string the violated pattern matches, a shortest name the rule reaches that no other
    // pattern of the leaf matches, names built on the violated pattern's literal head, then the
    // filler sequence, then names `propertyNames` accepts. A finite `propertyNames` accepts its
    // members alone, so no name is built for it.
    let builds_names = leaf
        .property_names
        .as_ref()
        .is_none_or(|names| names.kind().finite_values().is_none());
    let pattern = match violation {
        ObjectViolation::PatternValueFails { pattern, .. } => Some(pattern),
        ObjectViolation::NameFails(_) | ObjectViolation::UndeclaredValueFails { .. } => None,
    }
    .filter(|_| builds_names);
    let example = pattern.and_then(|pattern| jsonschema_regex::pattern_example(pattern));
    // A key under a pattern of the leaf takes that pattern's schema, which may take no value the
    // rule turns down.
    let outside_other_patterns = iter::once_with(|| {
        let (matching, mut failing): (Vec<&Arc<str>>, Vec<&Arc<str>>) = match violation {
            ObjectViolation::PatternValueFails { pattern, .. } => (vec![pattern], Vec::new()),
            ObjectViolation::UndeclaredValueFails { patterns, .. } => {
                (Vec::new(), patterns.iter().collect())
            }
            ObjectViolation::NameFails(_) => return None,
        };
        failing.extend(
            leaf.pattern_properties
                .keys()
                .filter(|other| !matching.contains(other)),
        );
        failing.sort();
        failing.dedup();
        if !builds_names || failing.is_empty() {
            return None;
        }
        match ctx.pattern_string(&matching, &failing) {
            StringSearch::Found(name) => Some(name),
            StringSearch::NoString | StringSearch::Undecided => None,
        }
    })
    .flatten();
    let seeded = pattern.into_iter().flat_map(|pattern| {
        let prefix = literal_prefix(pattern);
        (0..VIOLATION_KEYS).map(move |index| format!("{prefix}{index}"))
    });
    let fillers =
        (1..=if builds_names { VIOLATION_KEYS } else { 0 }).map(|length| FILLER_KEY.repeat(length));
    let usable =
        |key: &String| !taken.contains_key(key) && reaches(key) && accepts_name(leaf, key, ctx);
    // Every name `propertyNames` offers is looked at: the one the rule reaches may be the last.
    let named = leaf.property_names.iter().filter_map(|names| {
        let mut found = None;
        let _ = walk.each(names, &mut |name| {
            if let Value::String(name) = name {
                if usable(&name) {
                    found = Some(name);
                    return ControlFlow::Break(());
                }
            }
            ControlFlow::Continue(())
        });
        found
    });
    // Names a name rule turns down, built from its negation: every name above may satisfy it.
    let rejected = || match violation {
        ObjectViolation::NameFails(names) => {
            let mut found = None;
            let within = iter::once(algebra::string_leaf(StringLeaf::default(), ctx))
                .chain(leaf.property_names.clone());
            let _ = each_outside(
                names,
                within,
                walk,
                &mut keep_accepted(
                    &mut found,
                    VIOLATION_KEYS,
                    |name| matches!(name, Value::String(name) if usable(name)),
                ),
            );
            if let Some(Value::String(name)) = found {
                Some(name)
            } else {
                None
            }
        }
        ObjectViolation::UndeclaredValueFails { .. }
        | ObjectViolation::PatternValueFails { .. } => None,
    };
    let value_for = |key: &String| {
        let key_schema = first_schema_for_key(leaf, key, ctx);
        match violation {
            // The name breaks the rule, so the value only has to be one the leaf takes.
            ObjectViolation::NameFails(_) => {
                key_schema.map_or(Some(Value::Null), |schema| walk.first(schema))
            }
            ObjectViolation::UndeclaredValueFails { additional, .. } => {
                walk.failing_value(key_schema, additional, || {
                    failing_value(key_schema, additional, walk)
                })
            }
            ObjectViolation::PatternValueFails { schema, .. } => {
                walk.failing_value(key_schema, schema, || {
                    failing_value(key_schema, schema, walk)
                })
            }
        }
    };
    // The schema under a name decides whether some value breaks the rule, so a name without one
    // gives way to the next.
    example
        .into_iter()
        .chain(outside_other_patterns)
        .chain(seeded)
        .chain(fillers)
        .filter(usable)
        .find_map(|key| value_for(&key).map(|value| (key, value)))
        .or_else(|| {
            let key = named.into_iter().next().or_else(rejected)?;
            let value = value_for(&key)?;
            Some((key, value))
        })
}

/// A value `key_schema` takes and `rule` turns down: a candidate of the one that the other rejects,
/// else a candidate of their difference where that difference is exact. An absent `key_schema`
/// takes every value.
fn failing_value<'a>(
    key_schema: Option<&'a Schema>,
    rule: &Schema,
    walk: &Walk<'a, '_>,
) -> Option<Value> {
    let ctx = walk.ctx();
    let fails = |value: &Value| holds(ctx, || rejects(rule, value, ctx));
    let found = match key_schema {
        Some(schema) => {
            let mut found = None;
            let _ = walk.each(
                schema,
                &mut keep_accepted(&mut found, FAILING_VALUE_ATTEMPTS, fails),
            );
            found
        }
        None => JsonTypeSet::all()
            .iter()
            .map(shortest_instance)
            .find(|value| fails(value)),
    };
    if found.is_some() {
        return found;
    }
    // The first candidate of the difference may be one the rule takes: an object is offered
    // without the entry that breaks a rule before it is offered with it.
    let mut found = None;
    let _ = each_outside(
        rule,
        key_schema.cloned(),
        walk,
        &mut keep_accepted(&mut found, FAILING_VALUE_ATTEMPTS, fails),
    );
    found
}

/// Offer candidates of the values every one of `within` takes and `rule` turns down to `visit`,
/// where that difference is exact.
fn each_outside(
    rule: &Schema,
    within: impl IntoIterator<Item = Schema>,
    walk: &Walk<'_, '_>,
    visit: &mut Visit<'_>,
) -> ControlFlow<()> {
    if walk.is_out_of_nodes() {
        return ControlFlow::Continue(());
    }
    let ctx = walk.ctx();
    // Negated against the targets the run reads: a pointer kept under `not` builds no candidate of
    // its own.
    let detached = DefinitionMap::new();
    let definitions = ctx.definitions().unwrap_or(&detached);
    let (difference, inexact) = ctx.probe(|| {
        let negation = negate::negate_if_expressible(rule, definitions, ctx)?;
        Some(within.into_iter().fold(negation, |difference, schema| {
            algebra::intersect(schema, difference, ctx)
        }))
    });
    match difference {
        Some(difference) if !inexact => walk.each_owned(&difference, visit),
        _ => ControlFlow::Continue(()),
    }
}

/// The literal head of a key pattern, which every key an anchored one matches starts with. Empty
/// where the pattern holds nothing a name can be built from.
fn literal_prefix(pattern: &str) -> String {
    pattern
        .strip_prefix('^')
        .unwrap_or(pattern)
        .chars()
        .take_while(|character| character.is_alphanumeric() || *character == '_')
        .collect()
}

#[cfg(test)]
mod tests {
    use std::{cell::Cell, sync::Arc};

    use referencing::Draft;
    use serde_json::{json, Value};
    use test_case::test_case;

    use super::*;
    use crate::{
        canonical::ir::{CanonicalJson, LengthBounds, SchemaKind},
        options::PatternEngineOptions,
    };

    #[test_case(1, &[json!({"a": null})] ; "no room at maxProperties")]
    #[test_case(2, &[json!({"a": null}), json!({"a": null, "aa": null})] ; "room below it")]
    fn violating_entry_under_max_properties(maximum: u64, expected: &[Value]) {
        let ctx = CanonicalizationContext::new(
            Draft::Draft202012,
            PatternEngineOptions::default(),
            false,
        );
        let leaf = ObjectLeaf {
            sizes: LengthBounds {
                minimum: None,
                maximum: Some(BoundCardinality::from(maximum)),
            },
            required: Arc::from([Arc::from("a")]),
            violations: vec![ObjectViolation::NameFails(Schema::new(SchemaKind::Const(
                CanonicalJson::from_value(&json!("a")),
            )))],
            ..ObjectLeaf::default()
        };
        let budget = Cell::new(super::super::NODES);
        let found = super::super::FoundInstances::default();
        let walk = Walk {
            target: &|_| None,
            depth: super::super::DEPTH,
            in_place: super::super::IN_PLACE_STEPS,
            keys: super::super::Keys::Required,
            budget: &budget,
            found: &found,
            ctx: &ctx,
        };
        let mut offered = Vec::new();
        let _ = object(&leaf, &walk, &mut |value| {
            offered.push(value);
            ControlFlow::Continue(())
        });
        assert_eq!(offered, expected);
    }
}
