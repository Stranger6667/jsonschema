//! Candidates for an array leaf.
use std::ops::ControlFlow;

use serde_json::Value;

use super::{holds, keep_accepted, required_length, Visit, Walk};
use crate::{
    canonical::{
        algebra,
        ir::{
            ArrayLeaf, BoundCardinality, ContainsConstraint, Distinctness, Schema, SchemaKind,
            UncheckableKeyword, Verdict,
        },
    },
    JsonType,
};

/// Candidates checked per search for an element valid under a `contains` schema and the schema of
/// the index it sits at.
const CONTAINS_ATTEMPTS: usize = 8;

/// Branches of an `anyOf` under `contains` to intersect with the index schema one at a time, before
/// intersecting the whole `anyOf`.
const CONTAINS_BRANCHES: usize = 8;

/// The most elements matching one `contains` entry a candidate holds.
const MATCHING_ELEMENTS: usize = 8;

/// Instances worth trying against an array leaf: one array as long as the leaf requires, then, for
/// each `contains` entry with a count window, arrays holding as many elements matching it as each
/// end of the window allows and one past it.
pub(super) fn array<'a>(
    leaf: &'a ArrayLeaf,
    walk: &Walk<'a, '_>,
    visit: &mut Visit<'_>,
) -> ControlFlow<()> {
    let Some(parts) = Parts::build(leaf, walk) else {
        return ControlFlow::Continue(());
    };
    let Some(first) = parts.assemble(None) else {
        return ControlFlow::Continue(());
    };
    visit(first)?;
    for (index, entry) in leaf.contains.iter().enumerate() {
        for count in counts_around_window(entry) {
            let Some(matching) = matching_elements(&parts, leaf, index, count, walk) else {
                continue;
            };
            let array = parts.assemble(Some(Replaced { index, matching }));
            if let Some(array) = array.filter(|array| fits_length(leaf, array)) {
                visit(array)?;
            }
        }
    }
    ControlFlow::Continue(())
}

/// What an array candidate is put together from.
struct Parts {
    length: usize,
    /// One element per position of the prefix.
    prefix: Vec<Value>,
    /// One element per `contains` entry.
    contained: Vec<Value>,
    /// The element past the prefix, where the required length reaches past it and one is built.
    padding: Option<Value>,
}

/// The elements standing for one `contains` entry in place of its one element.
struct Replaced {
    index: usize,
    matching: Vec<Value>,
}

impl Parts {
    /// The parts of the array as long as the leaf requires, or `None` where an element cannot be
    /// built.
    fn build<'a>(leaf: &'a ArrayLeaf, walk: &Walk<'a, '_>) -> Option<Self> {
        let length = required_length(leaf.lengths.minimum.as_ref())?;
        // A `contains` needs an element valid under it, which `minItems` alone never asks for;
        // each `contains` provides one, and the caller's check turns down what does not hold.
        let contained: Vec<Value> = leaf
            .contains
            .iter()
            .map(|entry| contains_element(entry, leaf.items.as_ref(), walk))
            .collect::<Option<_>>()?;
        let element = |index: usize| {
            let schema = leaf.prefix.get(index).or(leaf.items.as_ref());
            schema.map_or(Some(Value::Null), |schema| walk.first(schema))
        };
        let mut prefix = Vec::new();
        for index in 0..leaf.prefix.len() {
            prefix.push(element(index)?);
        }
        let padding = if prefix.len() < length {
            element(prefix.len())
        } else {
            None
        };
        Some(Parts {
            length,
            prefix,
            contained,
            padding,
        })
    }

    /// The array, with `replaced` standing for its entry where given, padded to the required
    /// length, or `None` where padding is needed and none is built. A prefix schema governs the
    /// index it names, so `contains` elements sit past the whole prefix rather than at the head.
    fn assemble(&self, replaced: Option<Replaced>) -> Option<Value> {
        let mut items = self.prefix.clone();
        let mut replaced = replaced;
        for (index, element) in self.contained.iter().enumerate() {
            match replaced.take_if(|replaced| replaced.index == index) {
                Some(replaced) => items.extend(replaced.matching),
                None => items.push(element.clone()),
            }
        }
        // One candidate per index promises no distinctness; the caller's check turns that down.
        if items.len() < self.length {
            let padding = self.padding.as_ref()?;
            items.resize(self.length, padding.clone());
        }
        Some(Value::Array(items))
    }
}

/// The counts of elements matching `entry` at each end of its window and one past it, other than
/// the one element the first candidate holds, up to [`MATCHING_ELEMENTS`].
fn counts_around_window(entry: &ContainsConstraint) -> Vec<usize> {
    let mut counts = Vec::new();
    if let Some(minimum) = entry.minimum.as_ref().and_then(BoundCardinality::to_usize) {
        counts.extend(minimum.checked_sub(1));
        counts.push(minimum);
    }
    if let Some(maximum) = entry.maximum.as_ref().and_then(BoundCardinality::to_usize) {
        counts.push(maximum);
        counts.extend(maximum.checked_add(1));
    }
    counts.retain(|count| *count != 1 && *count <= MATCHING_ELEMENTS);
    counts.sort_unstable();
    counts.dedup();
    counts
}

/// `count` elements matching the `contains` entry at `index`: copies of its one element, or
/// distinct values where the leaf asks for distinct elements. `None` where fewer distinct values
/// are found.
fn matching_elements<'a>(
    parts: &Parts,
    leaf: &'a ArrayLeaf,
    index: usize,
    count: usize,
    walk: &Walk<'a, '_>,
) -> Option<Vec<Value>> {
    if !matches!(leaf.distinctness, Distinctness::AllDistinct) {
        return Some(vec![parts.contained[index].clone(); count]);
    }
    let entry = &leaf.contains[index];
    let position = leaf.items.as_ref();
    let ctx = walk.ctx();
    let accepted = |schema: &Schema, value: &Value| {
        holds(ctx, || {
            algebra::accepts_written_value(schema, value, UncheckableKeyword::Undecided, ctx)
                == Verdict::Accepts
        })
    };
    let matches_entry = |value: &Value| {
        position.is_none_or(|position| accepted(position, value)) && accepted(&entry.schema, value)
    };
    let mut matching: Vec<Value> = Vec::with_capacity(count);
    let mut attempts = CONTAINS_ATTEMPTS + count;
    let _ = walk.each(&entry.schema, &mut |value| {
        if matching.len() == count {
            return ControlFlow::Break(());
        }
        if !matching.contains(&value) && matches_entry(&value) {
            matching.push(value);
        }
        attempts -= 1;
        if attempts == 0 || matching.len() == count {
            return ControlFlow::Break(());
        }
        ControlFlow::Continue(())
    });
    // A schema bounded only by its type offers one value, so values next to it fill the rest.
    if let Some(seed) = matching.first().cloned() {
        for step in 1..=CONTAINS_ATTEMPTS + count {
            if matching.len() == count {
                break;
            }
            let Some(value) = next_to(&seed, step) else {
                break;
            };
            if !matching.contains(&value) && matches_entry(&value) {
                matching.push(value);
            }
        }
    }
    (matching.len() == count).then_some(matching)
}

/// A value of `seed`'s type `step` places away from it, or `None` where the type has no such
/// value.
fn next_to(seed: &Value, step: usize) -> Option<Value> {
    match seed {
        Value::String(text) => Some(Value::String(format!("{text}{}", "a".repeat(step)))),
        Value::Number(number) => {
            let step = i64::try_from(step).ok()?;
            number
                .as_i64()
                .and_then(|number| number.checked_add(step))
                .map(Value::from)
        }
        Value::Bool(flag) => (step == 1).then_some(Value::Bool(!flag)),
        Value::Null | Value::Array(_) | Value::Object(_) => None,
    }
}

/// Whether `array` is no longer than the leaf allows.
fn fits_length(leaf: &ArrayLeaf, array: &Value) -> bool {
    let Value::Array(items) = array else {
        unreachable!("an array candidate is an array")
    };
    leaf.lengths
        .maximum
        .as_ref()
        .and_then(BoundCardinality::to_usize)
        .is_none_or(|maximum| items.len() <= maximum)
}

/// An element valid under `entry` that `position`, the schema of the index it sits at, accepts
/// too. Where none is found, the first value of `entry`, which the caller's check turns down.
fn contains_element<'a>(
    entry: &'a ContainsConstraint,
    position: Option<&'a Schema>,
    walk: &Walk<'a, '_>,
) -> Option<Value> {
    let Some(position) = position else {
        return walk.first(&entry.schema);
    };
    let ctx = walk.ctx();
    let accepted = |schema: &Schema, value: &Value| {
        holds(ctx, || {
            algebra::accepts_written_value(schema, value, UncheckableKeyword::Undecided, ctx)
                == Verdict::Accepts
        })
    };
    // A candidate of `entry` need not be valid under it, so both schemas check it; one of a type
    // the position never holds is rejected without a check. The first is kept for the fallback
    // below.
    let mut first = None;
    let mut found = None;
    let mut attempts = CONTAINS_ATTEMPTS;
    let _ = walk.each(&entry.schema, &mut |value| {
        if !rejects_type(position, &value, walk)
            && accepted(position, &value)
            && accepted(&entry.schema, &value)
        {
            found = Some(value);
            return ControlFlow::Break(());
        }
        first.get_or_insert(value);
        attempts -= 1;
        if attempts == 0 {
            return ControlFlow::Break(());
        }
        ControlFlow::Continue(())
    });
    if found.is_some() {
        return found;
    }
    // One branch of an `anyOf` under `contains` intersected with the position is enough to offer a
    // value, and costs far less than the whole union, whose branches are normalized against each
    // other once intersected.
    if let SchemaKind::AnyOf(branches) = entry.schema.kind() {
        for branch in branches.as_slice().iter().take(CONTAINS_BRANCHES) {
            let (both, inexact) =
                ctx.probe(|| algebra::intersect(branch.clone(), position.clone(), ctx));
            if inexact {
                continue;
            }
            let _ = walk.each_owned(
                &both,
                &mut keep_accepted(&mut found, CONTAINS_ATTEMPTS, |value| {
                    accepted(&both, value)
                }),
            );
            if found.is_some() {
                return found;
            }
        }
    }
    // A value of both at once, where the form expresses their intersection exactly.
    let (both, inexact) =
        ctx.probe(|| algebra::intersect(entry.schema.clone(), position.clone(), ctx));
    if !inexact {
        let _ = walk.each_owned(
            &both,
            &mut keep_accepted(&mut found, CONTAINS_ATTEMPTS, |value| {
                accepted(&both, value)
            }),
        );
        if found.is_some() {
            return found;
        }
    }
    first
}

/// Pointers followed before `rejects_type` gives up on a chain.
const TYPE_HOPS: usize = 8;

/// Whether `schema` holds no value of `value`'s type, as its kind alone tells: `accepts_value`
/// would turn the value down. `false` wherever the kind does not tell.
fn rejects_type<'a>(schema: &'a Schema, value: &Value, walk: &Walk<'a, '_>) -> bool {
    // Integers and other numbers are one type here: which numbers a schema holds is the check's call.
    let ty = match value {
        Value::Null => JsonType::Null,
        Value::Bool(_) => JsonType::Boolean,
        Value::Number(_) => JsonType::Number,
        Value::String(_) => JsonType::String,
        Value::Array(_) => JsonType::Array,
        Value::Object(_) => JsonType::Object,
    };
    let mut schema = schema;
    for _ in 0..TYPE_HOPS {
        let SchemaKind::Reference(uri) = schema.kind() else {
            return kind_rejects_type(schema.kind(), ty);
        };
        let Some(named) = (walk.target)(uri) else {
            return false;
        };
        schema = named;
    }
    false
}

/// `rejects_type` for a kind other than a pointer.
fn kind_rejects_type(kind: &SchemaKind, ty: JsonType) -> bool {
    match kind {
        SchemaKind::Integer(_) | SchemaKind::Number(_) => ty != JsonType::Number,
        SchemaKind::String(_) => ty != JsonType::String,
        SchemaKind::Array(_) => ty != JsonType::Array,
        SchemaKind::Object(_) => ty != JsonType::Object,
        SchemaKind::MultiType(set) => {
            let holds =
                set.contains(ty) || (ty == JsonType::Number && set.contains(JsonType::Integer));
            !holds
        }
        SchemaKind::False => true,
        SchemaKind::True
        | SchemaKind::Const(_)
        | SchemaKind::Enum(_)
        | SchemaKind::TypedGroup { .. }
        | SchemaKind::AllOf(_)
        | SchemaKind::AnyOf(_)
        | SchemaKind::OneOf(_)
        | SchemaKind::Not(_)
        | SchemaKind::Reference(_)
        | SchemaKind::Raw(_) => false,
    }
}

#[cfg(test)]
mod tests {
    use std::{cell::Cell, collections::BTreeSet, sync::Arc};

    use referencing::Draft;
    use serde_json::{json, Value};
    use test_case::test_case;

    use super::*;
    use crate::{
        canonical::{context::CanonicalizationContext, DefinitionMap},
        options::PatternEngineOptions,
    };

    #[test_case(&json!({"type": "integer", "minimum": 0}), &json!("a"), true ; "integer leaf rejects a string")]
    #[test_case(&json!({"type": "integer", "minimum": 0}), &json!(1.5), false ; "integer leaf leaves numbers to the check")]
    #[test_case(&json!({"type": "number", "minimum": 0}), &json!(null), true ; "number leaf rejects null")]
    #[test_case(&json!({"type": "string", "minLength": 1}), &json!(1), true ; "string leaf rejects a number")]
    #[test_case(&json!({"type": "string", "minLength": 1}), &json!("a"), false ; "string leaf holds strings")]
    #[test_case(&json!({"type": "array", "minItems": 1}), &json!({}), true ; "array leaf rejects an object")]
    #[test_case(&json!({"type": "object", "minProperties": 1}), &json!([]), true ; "object leaf rejects an array")]
    #[test_case(&json!({"type": "integer"}), &json!(1.5), false ; "integer type set leaves numbers to the check")]
    #[test_case(&json!({"type": ["null", "string"]}), &json!(null), false ; "type set holding the type")]
    #[test_case(&json!({"type": ["null", "string"]}), &json!(false), true ; "type set without the type")]
    #[test_case(&json!(false), &json!(null), true ; "false rejects everything")]
    #[test_case(&json!({"anyOf": [{"type": "integer", "minimum": 0}, {"type": "string", "minLength": 1}]}), &json!(null), false ; "composite form does not tell")]
    #[test_case(&json!({"$ref": "#/$defs/n", "$defs": {"n": {"type": "integer", "minimum": 0}}}), &json!("a"), true ; "pointer read through")]
    fn type_rejects_only_values_the_check_rejects(schema: &Value, value: &Value, expected: bool) {
        let canonical = crate::canonical::options()
            .with_draft(Draft::Draft202012)
            .canonicalize(schema)
            .expect("valid schema");
        let node = Schema::new(canonical.schema_kind().clone());
        let definitions: DefinitionMap = canonical
            .definitions()
            .map(|(uri, named)| (Arc::from(uri), Schema::new(named.schema_kind().clone())))
            .collect();
        let ctx = CanonicalizationContext::new(
            Draft::Draft202012,
            PatternEngineOptions::default(),
            false,
        )
        .resolving(Arc::new(definitions), BTreeSet::new());
        let budget = Cell::new(super::super::NODES);
        let first = super::super::FirstInstances::default();
        let walk = Walk {
            target: &|uri| ctx.definition(uri),
            depth: super::super::DEPTH,
            in_place: super::super::IN_PLACE_STEPS,
            keys: super::super::Keys::Required,
            budget: &budget,
            first: &first,
            ctx: &ctx,
        };
        assert_eq!(rejects_type(&node, value, &walk), expected);
        if expected {
            assert_eq!(
                algebra::accepts_value(&node, value, UncheckableKeyword::Undecided, &ctx),
                Verdict::Rejects
            );
        }
    }
}
