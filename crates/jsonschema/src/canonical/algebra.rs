//! Set algebra over canonical IR nodes.
use std::{
    cell::Cell,
    cmp::Ordering,
    collections::{BTreeMap, BTreeSet},
    mem,
    ops::ControlFlow,
    slice,
    sync::Arc,
};

use ahash::AHashSet;
use serde_json::Value;

use crate::{
    canonical::{
        candidates, containment,
        context::{CanonicalizationContext, CompiledMatcher},
        ir::{
            canonicalize_value_set, tighter, type_set_schema, typed_group, ArrayLeaf, ArrayLeaves,
            AscendingMembership, AtLeastTwo, BoundCardinality, BoundInteger, BoundNumber,
            BoundRational, CanonicalJson, ContainsConstraint, Discrete, Distinctness, Divisors,
            EncodedContent, ExcludedDivisors, IntegerBounds, IntegerLeaf, IntegerLeaves,
            LengthBounds, Nodes, NonEmpty, NumberForm, NumberLeaf, NumberLeaves, ObjectLeaf,
            ObjectLeaves, ObjectViolation, PropertyMap, Round, Schema, SchemaKind, Side,
            StringFormat, StringLeaf, StringLeaves, UncheckableKeyword, Verdict,
        },
        negate, parse,
        value_checks::CheckedValue,
        DefinitionMap,
    },
    JsonType, JsonTypeSet,
};

/// The schema accepting exactly the values both `left` and `right` accept, as their `allOf` does.
pub(crate) fn intersect(left: Schema, right: Schema, ctx: &CanonicalizationContext) -> Schema {
    // An `allOf` over unions intersects every pair and the count compounds, so past the budget the
    // run gives up and the document stays `Raw`.
    if !ctx.take_intersection() {
        // `true` is wider than the real intersection: an approximation like any other.
        ctx.record_inexact_intersection();
        return Schema::truthy();
    }
    // A `$ref` and the schema it references accept the same values, so intersect the targets rather
    // than the pointers. Two equal sides need no target: their intersection is the side itself, and a
    // pair holding no pointer has nothing to resolve.
    let left_names = matches!(left.kind(), SchemaKind::Reference(_));
    let right_names = matches!(right.kind(), SchemaKind::Reference(_));
    let (left, right, pointers) = if (!left_names && !right_names) || left == right {
        (left, right, Pointers::default())
    } else {
        let left_target = follow_references(left.clone(), ctx);
        let right_target = follow_references(right.clone(), ctx);
        let pointers = Pointers {
            left: left_names.then(|| (left, left_target.clone())),
            right: right_names.then(|| (right, right_target.clone())),
        };
        (left_target, right_target, pointers)
    };
    // A side that decides the result on its own returns the node it already holds. Returning here
    // costs less than reaching the cache below, whose key comparison walks the other side's whole
    // subtree. A pointer is resolved first, or the target deciding the pair would reach the
    // dispatch below.
    match (left.kind(), right.kind()) {
        (SchemaKind::False, _) | (_, SchemaKind::True) => return pointers.reshare(left),
        (SchemaKind::True, _) | (_, SchemaKind::False) => return pointers.reshare(right),
        _ => {}
    }
    // A node reached from two places is a node the product will reach again, and returning from the
    // first visit stops the whole subtree below it from being walked a second time.
    if let Some(remembered) = ctx.recall_intersection(&left, &right) {
        return pointers.reshare(remembered);
    }
    // Whether this pair approximated or rests on a keyword no checker covers travels with it: a
    // later walk reading the remembered result reads the same, and deciding on it needs to know
    // that.
    let Some(((result, inexact), unchecked)) = ctx.computing_intersection(&left, &right, || {
        ctx.probe_unchecked(|| ctx.probe(|| intersect_pair(&left, &right, ctx)))
    }) else {
        ctx.record_inexact_intersection();
        return Schema::truthy();
    };
    if inexact {
        ctx.record_inexact_intersection();
    }
    if unchecked {
        ctx.record_unchecked_reading();
    }
    ctx.remember_intersection(left, right, &result, inexact, unchecked);
    // Every exit reshares, or one value set gets two forms depending on the exit reached.
    pointers.reshare(result)
}

/// The pointers an intersection was asked about, beside the bodies they name. A side the other one
/// leaves whole is returned as the pointer, keeping the target shared.
#[derive(Default)]
struct Pointers {
    left: Option<(Schema, Schema)>,
    right: Option<(Schema, Schema)>,
}

impl Pointers {
    fn reshare(&self, result: Schema) -> Schema {
        // `true`/`false` is returned directly: behind a `$ref` it would read as undecided.
        if matches!(result.kind(), SchemaKind::True | SchemaKind::False) {
            return result;
        }
        // The smallest, not the first: operand order must not decide which pointer comes back.
        [&self.left, &self.right]
            .into_iter()
            .flatten()
            .filter(|(_, target)| result == *target)
            .map(|(pointer, _)| pointer)
            .min()
            .cloned()
            .unwrap_or(result)
    }
}

/// The schema a `$ref` points to, following a chain to the end. Returns `schema` unchanged where
/// the run resolves no references, or the target is unknown. No visited set is needed: the context
/// declines a target on a cycle, which ends the walk.
pub(crate) fn follow_references(schema: Schema, ctx: &CanonicalizationContext) -> Schema {
    let mut current = schema;
    while let SchemaKind::Reference(uri) = current.kind() {
        let Some(target) = ctx.definition(uri) else {
            return current;
        };
        current = target.clone();
    }
    current
}

/// Whether a check holds on intersections the form expresses exactly. An approximated one proves
/// nothing, nor does an exhausted intersection budget, where `intersect` returns `true`.
fn holds_exactly(ctx: &CanonicalizationContext, check: impl FnOnce() -> bool) -> bool {
    computed_exactly(ctx, check).unwrap_or(false)
}

/// The result of a computation that rests on intersections, or `None` where the run could only
/// approximate one of them, or decide a string by a keyword no checker covers, and the result
/// proves nothing.
pub(crate) fn computed_exactly<T>(
    ctx: &CanonicalizationContext,
    compute: impl FnOnce() -> T,
) -> Option<T> {
    let ((computed, inexact), unchecked) = ctx.probe_unchecked(|| ctx.probe(compute));
    (!inexact && !unchecked && !ctx.outgrew_distribution()).then_some(computed)
}

fn intersect_pair(left: &Schema, right: &Schema, ctx: &CanonicalizationContext) -> Schema {
    match (left.kind(), right.kind()) {
        // `False` accepts no value, so nothing satisfies both sides.
        (SchemaKind::False, _)
        | (_, SchemaKind::False)
        // A string leaf shares no value with a typed group (a non-string type), an integer leaf or
        // a number leaf: nothing is two JSON types at once, so the result is `False`.
        | (
            SchemaKind::TypedGroup { .. } | SchemaKind::Integer(_) | SchemaKind::Number(_),
            SchemaKind::String(_),
        )
        | (
            SchemaKind::String(_),
            SchemaKind::TypedGroup { .. } | SchemaKind::Integer(_) | SchemaKind::Number(_),
        )
        // An array or object leaf shares no value with a leaf of any other type, nor with a typed
        // group (whose type is never `array` or `object`).
        | (
            SchemaKind::Array(_) | SchemaKind::Object(_),
            SchemaKind::String(_)
            | SchemaKind::Integer(_)
            | SchemaKind::Number(_)
            | SchemaKind::TypedGroup { .. },
        )
        | (
            SchemaKind::String(_)
            | SchemaKind::Integer(_)
            | SchemaKind::Number(_)
            | SchemaKind::TypedGroup { .. },
            SchemaKind::Array(_) | SchemaKind::Object(_),
        )
        | (SchemaKind::Array(_), SchemaKind::Object(_))
        | (SchemaKind::Object(_), SchemaKind::Array(_)) => {
            Schema::falsy()
        }
        // `intersect` returns the other side before dispatching here.
        (SchemaKind::True, _) | (_, SchemaKind::True) => {
            unreachable!("a `True` side is handled before the pair is dispatched")
        }
        // References stay opaque; equal references deduplicate.
        (SchemaKind::Reference(first), SchemaKind::Reference(second)) if first == second => {
            left.clone()
        }
        // Inside a containment proof, two pointers it holds one inside the other intersect as the
        // narrower one; elsewhere they stay an exact symbolic `allOf` too.
        (SchemaKind::Reference(first), SchemaKind::Reference(second)) => {
            match containment::narrower(first, second, ctx) {
                Some(narrower) if narrower == second => right.clone(),
                Some(_) => left.clone(),
                None if target_shares_no_value(first, right, ctx) => Schema::falsy(),
                None => opaque_intersection(left.clone(), right.clone(), ctx),
            }
        }
        // Both sides are unions: every pair goes into one union, not into a union per branch of
        // whichever side came first. An inner union normalizes what it holds, and a leaf merged
        // away there never merges with the sibling that would have completed it, so nesting would
        // let the operand order pick the form.
        // e.g.  anyOf [{"type": "number"}, {"type": "integer", "minimum": -2}]
        //         and anyOf [{"type": "integer", "maximum": -3}, {"type": "number", "minimum": -2}]
        //       =>  nested, `integer >= -2` becomes part of `number >= -2` before it can merge
        //           `integer <= -3` into the whole `integer` line; flat, the two windows merge.
        (SchemaKind::AnyOf(left_branches), SchemaKind::AnyOf(right_branches)) => {
            let left_branches = left_branches.as_slice();
            let right_branches = right_branches.as_slice();
            // Checked before any branch is crossed: a product wider than what the run may still
            // spend would exhaust the allowance partway through and leave the document `Raw`.
            let width = left_branches.len() as u64 * right_branches.len() as u64;
            if !ctx.take_product(width) {
                // Out of allowance, the run reads as given up wherever it asks.
                debug_assert!(ctx.outgrew_distribution());
                ctx.record_inexact_intersection();
                return Schema::truthy();
            }
            let mut out = Vec::with_capacity(left_branches.len() * right_branches.len());
            for left in left_branches {
                for right in right_branches {
                    out.push(intersect(left.clone(), right.clone(), ctx));
                }
            }
            union(out, ctx)
        }
        // One side is an `AnyOf` (matches if any branch matches). Push the intersection inside the union:
        // (A or B) and C = (A and C) or (B and C). This happens before opaque ref handling so an `AllOf`
        // never retains a distributable union that would change shape when emitted and parsed again.
        (SchemaKind::AnyOf(branches), _) => {
            distribute(branches, right.clone(), UnionSide::Left, ctx)
        }
        (_, SchemaKind::AnyOf(branches)) => {
            distribute(branches, left.clone(), UnionSide::Right, ctx)
        }
        (
            SchemaKind::Not(_)
            | SchemaKind::AllOf(_)
            | SchemaKind::OneOf(_)
            | SchemaKind::Reference(_),
            _,
        )
        | (
            _,
            SchemaKind::Not(_)
            | SchemaKind::AllOf(_)
            | SchemaKind::OneOf(_)
            | SchemaKind::Reference(_),
        ) => {
            if let Some(union) = disjoint_one_of(left, ctx) {
                return intersect(union, right.clone(), ctx);
            }
            if let Some(union) = disjoint_one_of(right, ctx) {
                return intersect(left.clone(), union, ctx);
            }
            let disjoint = match (left.kind(), right.kind()) {
                (SchemaKind::Reference(uri), _) => target_shares_no_value(uri, right, ctx),
                (_, SchemaKind::Reference(uri)) => target_shares_no_value(uri, left, ctx),
                _ => false,
            };
            if disjoint {
                return Schema::falsy();
            }
            match without_disjoint_branches(left, right, ctx)
                .or_else(|| without_disjoint_branches(right, left, ctx))
            {
                Some(narrowed) => narrowed,
                None => opaque_intersection(left.clone(), right.clone(), ctx),
            }
        }
        // Two value sets keep the values listed in both. The shorter list is the one walked, so a
        // single `const` against a long `enum` leaves the list uncopied.
        (
            first @ (SchemaKind::Const(_) | SchemaKind::Enum(_)),
            second @ (SchemaKind::Const(_) | SchemaKind::Enum(_)),
        ) => canonicalize_value_set(shared_members(
            listed_members(first),
            listed_members(second),
        )),
        // `Const`/`Enum` is a fixed set of allowed values. Keep only those values the other side also accepts.
        (values @ (SchemaKind::Const(_) | SchemaKind::Enum(_)), _) => {
            restrict_members(members_of(values), right, ctx)
        }
        // Same as above with the fixed value set on the right.
        (_, values @ (SchemaKind::Const(_) | SchemaKind::Enum(_))) => {
            restrict_members(members_of(values), left, ctx)
        }
        // Each side is a set of allowed JSON types (e.g. string, number). Keep the types allowed by both;
        // `Number` also allows every `Integer`. If they share no type, nothing matches, so `False`.
        // e.g.  allOf [
        //         {"type": ["integer", "string"]},
        //         {"type": ["string", "null"]}
        //       ]  =>  {"type": "string"}
        (SchemaKind::MultiType(first), SchemaKind::MultiType(second)) => {
            let cover =
                SchemaKind::semantic_cover(*first).intersect(SchemaKind::semantic_cover(*second));
            if cover.is_empty() {
                Schema::falsy()
            } else {
                type_set_schema(cover)
            }
        }
        // A `TypedGroup` accepts values of one JSON type that also lie in a value set. If the type set
        // includes that type, keep the group unchanged; otherwise they share no value, so `False`.
        // e.g.  Draft 4, allOf [
        //         {"type": "integer", "enum": [1, 2]},
        //         {"type": "string"}
        //       ]  =>  {"not": {}}
        (SchemaKind::MultiType(set), SchemaKind::TypedGroup { ty, .. }) => {
            typed_group_within(*set, *ty, right)
        }
        (SchemaKind::TypedGroup { ty, .. }, SchemaKind::MultiType(set)) => {
            typed_group_within(*set, *ty, left)
        }
        // Two `TypedGroup`s can overlap only if they use the same type. Same type: keep it and intersect
        // their value sets. Different types share no value (nothing is two types at once), so `False`.
        // e.g.  Draft 4, allOf [
        //         {"type": "integer", "enum": [1, 2]},
        //         {"type": "integer", "enum": [2, 3]}
        //       ]  =>  {"type": "integer", "enum": [2]}
        (
            SchemaKind::TypedGroup { ty: first, body },
            SchemaKind::TypedGroup {
                ty: second,
                body: other,
            },
        ) => {
            if first == second {
                typed_group(
                    *first,
                    canonicalize_value_set(shared_members(
                        listed_members(body.kind()),
                        listed_members(other.kind()),
                    )),
                )
            } else {
                Schema::falsy()
            }
        }
        // A string leaf constrains string values. A type set keeps it only when the set covers `string`;
        // otherwise the two share no value, so `False`.
        (SchemaKind::MultiType(set), SchemaKind::String(leaf))
        | (SchemaKind::String(leaf), SchemaKind::MultiType(set)) => {
            if SchemaKind::semantic_cover(*set).contains(JsonType::String) {
                string_leaf(leaf.get().clone(), ctx)
            } else {
                Schema::falsy()
            }
        }
        // Two string leaves: keep the strings both accept.
        (SchemaKind::String(first), SchemaKind::String(second)) => {
            string_leaf(
                intersect_string_leaves(first.get().clone(), second.get().clone()),
                ctx,
            )
        }
        // An integer leaf constrains integer values. A type set keeps it only when the set covers
        // `integer`; otherwise the two share no value, so `False`.
        (SchemaKind::MultiType(set), SchemaKind::Integer(bounds))
        | (SchemaKind::Integer(bounds), SchemaKind::MultiType(set)) => {
            if SchemaKind::semantic_cover(*set).contains(JsonType::Integer) {
                integer_leaf(bounds.get().clone(), ctx)
            } else {
                Schema::falsy()
            }
        }
        // Two integer leaves: keep the integers both accept.
        (SchemaKind::Integer(first), SchemaKind::Integer(second)) => {
            integer_leaf(
                intersect_integer_leaves(first.get().clone(), second.get().clone()),
                ctx,
            )
        }
        // A typed group holds `integer` values (Draft 4), and every integer is a number; keep the
        // ones the interval accepts.
        (SchemaKind::TypedGroup { ty, body }, SchemaKind::Number(leaf))
        | (SchemaKind::Number(leaf), SchemaKind::TypedGroup { ty, body }) => {
            let kept = members_of(body.kind())
                .into_iter()
                .filter(|member| number_leaf_accepts(leaf.get(), member))
                .collect();
            typed_group(*ty, canonicalize_value_set(kept))
        }
        // A typed group holds `integer` values (Draft 4); keep the ones within the leaf's interval.
        (SchemaKind::TypedGroup { ty, body }, SchemaKind::Integer(leaf))
        | (SchemaKind::Integer(leaf), SchemaKind::TypedGroup { ty, body }) => {
            let kept = members_of(body.kind())
                .into_iter()
                .filter(|member| integer_leaf_accepts(leaf.get(), member))
                .collect();
            typed_group(*ty, canonicalize_value_set(kept))
        }
        // A number interval keeps only the values both sides accept.
        (SchemaKind::Number(first), SchemaKind::Number(second)) => {
            number_leaf(
                intersect_number_leaves(first.get().clone(), second.get().clone()),
                ctx,
            )
        }
        // A number interval survives a type set only when the set covers `number`.
        (SchemaKind::MultiType(set), SchemaKind::Number(leaf))
        | (SchemaKind::Number(leaf), SchemaKind::MultiType(set)) => {
            if set.contains(JsonType::Number) {
                number_leaf(leaf.get().clone(), ctx)
            } else if set.contains(JsonType::Integer) {
                // `integer` is a subset of `number`, so the interval keeps its integers.
                integer_within(leaf.get(), ctx)
            } else {
                Schema::falsy()
            }
        }
        // An array leaf constrains array values. A type set keeps it only when the set covers
        // `array`; otherwise the two share no value, so `False`.
        (SchemaKind::MultiType(set), SchemaKind::Array(leaf))
        | (SchemaKind::Array(leaf), SchemaKind::MultiType(set)) => {
            if set.contains(JsonType::Array) {
                array_leaf(leaf.get().clone(), ctx)
            } else {
                Schema::falsy()
            }
        }
        // Two array leaves: keep the arrays both accept.
        (SchemaKind::Array(first), SchemaKind::Array(second)) => {
            match intersect_array_leaves(first.get(), second.get(), ctx) {
                Some(leaf) => array_leaf(leaf, ctx),
                None => Schema::falsy(),
            }
        }
        // An object leaf constrains object values. A type set keeps it only when the set covers
        // `object`; otherwise the two share no value, so `False`.
        (SchemaKind::MultiType(set), SchemaKind::Object(leaf))
        | (SchemaKind::Object(leaf), SchemaKind::MultiType(set)) => {
            if set.contains(JsonType::Object) {
                // A node already normal in this context is what packing its leaf again gives.
                let node = if matches!(left.kind(), SchemaKind::Object(_)) {
                    left
                } else {
                    right
                };
                if node.is_normal_object_in(ctx.generation()) {
                    node.clone()
                } else {
                    object_leaf(leaf.get().clone(), ctx)
                }
            } else {
                Schema::falsy()
            }
        }
        // Two object leaves: keep the objects both accept.
        (SchemaKind::Object(first), SchemaKind::Object(second)) => {
            // Decided by one key, so the other keywords are never intersected. Only a containment
            // proof asks: it pays for every intersection out of a small allowance.
            if ctx.assumes_any() && pinned_apart(left, right) {
                return Schema::falsy();
            }
            object_leaf(
                intersect_object_leaves(first.get(), second.get(), ctx),
                ctx,
            )
        }
        // An integer leaf inside a number interval keeps the integers the interval accepts.
        (SchemaKind::Integer(_), SchemaKind::Number(numbers)) => {
            intersect(left.clone(), integer_within(numbers.get(), ctx), ctx)
        }
        (SchemaKind::Number(numbers), SchemaKind::Integer(_)) => {
            intersect(right.clone(), integer_within(numbers.get(), ctx), ctx)
        }
        // `Raw` is an unsupported schema kept verbatim. It only ever appears as the whole document (parse keeps
        // the entire document `Raw` when it cannot model it), never nested in a combinator, so intersect never sees it.
        (SchemaKind::Raw(_), _) | (_, SchemaKind::Raw(_)) => {
            unreachable!("`Raw` is whole-document; combinators never contain it")
        }
    }
}

/// The group where the type set covers its type; nothing otherwise.
fn typed_group_within(set: JsonTypeSet, ty: JsonType, group: &Schema) -> Schema {
    if SchemaKind::semantic_cover(set).contains(ty) {
        group.clone()
    } else {
        Schema::falsy()
    }
}

/// `schema` intersected with `negated`, a negated union, once the union has lost every branch
/// sharing no value with `schema`: excluding those takes nothing away, and the rest is narrow
/// enough to negate branch by branch. `None` where nothing is lost, or the narrower union has no
/// negation.
/// ```text
/// e.g.  A and not (A' or B or C), with B and C sharing no value with A
///       =>  A and not A'
/// ```
fn without_disjoint_branches(
    schema: &Schema,
    negated: &Schema,
    ctx: &CanonicalizationContext,
) -> Option<Schema> {
    let SchemaKind::Not(excluded) = negated.kind() else {
        return None;
    };
    if matches!(
        schema.kind(),
        SchemaKind::Not(_) | SchemaKind::AllOf(_) | SchemaKind::OneOf(_) | SchemaKind::Reference(_)
    ) {
        return None;
    }
    let definitions = ctx.definitions()?;
    let excluded = follow_references(excluded.clone(), ctx);
    let SchemaKind::AnyOf(branches) = excluded.kind() else {
        return None;
    };
    let shared: Vec<Schema> = branches
        .as_slice()
        .iter()
        .filter(|branch| {
            computed_exactly(ctx, || intersect(schema.clone(), (*branch).clone(), ctx))
                .is_none_or(|intersection| !matches!(intersection.kind(), SchemaKind::False))
        })
        .cloned()
        .collect();
    if shared.len() == branches.as_slice().len() {
        return None;
    }
    let negation = negate::negate_if_expressible(&union(shared, ctx), definitions, ctx)?;
    Some(intersect(schema.clone(), negation, ctx))
}

/// The union a `oneOf` accepts the same values as: no two of its branches share a value.
// e.g.  oneOf [{"properties": {"kind": {"const": "a"}}, "required": ["kind"]},
//              {"properties": {"kind": {"const": "b"}}, "required": ["kind"]}]
//       =>  anyOf of the same two branches
pub(crate) fn disjoint_one_of(schema: &Schema, ctx: &CanonicalizationContext) -> Option<Schema> {
    let SchemaKind::OneOf(branches) = schema.kind() else {
        return None;
    };
    // Only inside a containment proof, for the reason `target_shares_no_value` gives.
    if !ctx.assumes_any() {
        return None;
    }
    ctx.one_of_union(schema, || {
        let overlaps = computed_exactly(ctx, || pairwise_overlaps(branches, ctx))?;
        overlaps.is_empty().then(|| union(branches.clone(), ctx))
    })
}

/// The branches of a union, or of a `oneOf` no two branches of which share a value: it accepts
/// what their union does.
pub(crate) fn union_branches(
    schema: &Schema,
    ctx: &CanonicalizationContext,
) -> Option<Vec<Schema>> {
    match schema.kind() {
        SchemaKind::AnyOf(branches) => Some(branches.as_slice().to_vec()),
        SchemaKind::OneOf(branches) => {
            let apart = |left: &Schema, right: &Schema| {
                pinned_apart(left, right)
                    || computed_exactly(ctx, || intersect(left.clone(), right.clone(), ctx))
                        .is_some_and(|shared| matches!(shared.kind(), SchemaKind::False))
            };
            let disjoint = branches
                .iter()
                .enumerate()
                .all(|(index, left)| branches[index + 1..].iter().all(|right| apart(left, right)));
            disjoint.then(|| branches.clone())
        }
        SchemaKind::MultiType(_)
        | SchemaKind::TypedGroup { .. }
        | SchemaKind::String(_)
        | SchemaKind::Integer(_)
        | SchemaKind::Number(_)
        | SchemaKind::Array(_)
        | SchemaKind::Object(_)
        | SchemaKind::Const(_)
        | SchemaKind::Enum(_)
        | SchemaKind::Not(_)
        | SchemaKind::AllOf(_)
        | SchemaKind::Reference(_)
        | SchemaKind::True
        | SchemaKind::False
        | SchemaKind::Raw(_) => None,
    }
}

/// Whether two object schemas pin a key one of them requires to strings they do not share: no
/// object fits both, whatever their other keywords say.
// e.g.  {"properties": {"kind": {"const": "leaf"}}, "required": ["kind"]}
//         and {"properties": {"kind": {"const": "branch"}}, "required": ["kind"]}
pub(crate) fn pinned_apart(left: &Schema, right: &Schema) -> bool {
    let (SchemaKind::Object(left), SchemaKind::Object(right)) = (left.kind(), right.kind()) else {
        return false;
    };
    let (left, right) = (left.get(), right.get());
    left.required
        .iter()
        .chain(right.required.iter())
        .any(|key| {
            let (Some(first), Some(second)) = (left.properties.get(key), right.properties.get(key))
            else {
                return false;
            };
            match (listed_strings(first), listed_strings(second)) {
                (Some(first), Some(second)) => !first.iter().any(|value| second.contains(value)),
                _ => false,
            }
        })
}

/// The members of a schema listing its values, where every one is a string: a number is one value
/// written in several ways.
fn listed_strings(schema: &Schema) -> Option<&[CanonicalJson]> {
    schema.kind().finite_values().filter(|values| {
        values
            .iter()
            .all(|value| matches!(value.as_value(), Value::String(_)))
    })
}

/// Whether the body a pointer names accepts no value `other` accepts, so neither does the pointer.
// e.g.  {"$ref": "#/$defs/leaf"} and {"$ref": "#/$defs/branch"}, whose `kind` constants differ
//       =>  false
fn target_shares_no_value(uri: &Arc<str>, other: &Schema, ctx: &CanonicalizationContext) -> bool {
    // Only inside a containment proof: elsewhere an operand holds the same pair unreduced, and a
    // reduced intersection would no longer compare as equal to it.
    if !ctx.assumes_any() {
        return false;
    }
    ctx.reading_target(uri, |body| {
        computed_exactly(ctx, || intersect(body.clone(), other.clone(), ctx))
            .is_some_and(|intersection| matches!(intersection.kind(), SchemaKind::False))
    })
    .unwrap_or(false)
}

fn opaque_intersection(left: Schema, right: Schema, ctx: &CanonicalizationContext) -> Schema {
    let mut symbolic = Vec::new();
    let mut structural = Schema::truthy();
    let mut stack = vec![left, right];
    while let Some(schema) = stack.pop() {
        match schema.kind() {
            SchemaKind::AllOf(inner) => stack.extend(inner.as_slice().iter().cloned()),
            SchemaKind::Not(_) | SchemaKind::OneOf(_) | SchemaKind::Reference(_) => {
                symbolic.push(schema);
            }
            SchemaKind::MultiType(_)
            | SchemaKind::TypedGroup { .. }
            | SchemaKind::String(_)
            | SchemaKind::Integer(_)
            | SchemaKind::Number(_)
            | SchemaKind::Array(_)
            | SchemaKind::Object(_)
            | SchemaKind::Const(_)
            | SchemaKind::Enum(_)
            | SchemaKind::AnyOf(_) => {
                structural = intersect(structural, schema, ctx);
                if matches!(structural.kind(), SchemaKind::False) {
                    return structural;
                }
            }
            // Intersect dispatch consumes both constants before reaching an opaque operand, and an
            // opaque `allOf` holds neither, so flattening one never yields them. A definition
            // target that cannot be modeled stays `Raw` in `definitions`, and a reference to it
            // never resolves here, so no combinator ever holds one.
            SchemaKind::True | SchemaKind::False | SchemaKind::Raw(_) => {
                unreachable!("an opaque `allOf` branch is neither a constant nor a whole document")
            }
        }
    }
    if !shares_a_type(&structural, &symbolic, ctx) {
        return Schema::falsy();
    }
    // `symbolic` may be empty: a containment proof reading pointers through their targets keeps
    // an `allOf` of plain branches it could not combine exactly, and those merge into `structural`.
    // A `oneOf` whose every branch shares no value with the structural side accepts nothing beside
    // it.
    // e.g.  allOf [{"type": "string"}, {"oneOf": [{"$ref": "#/$defs/a"}, {"$ref": "#/$defs/b"}]}]
    //       with `a` and `b` both objects  =>  {"not": {}}
    if !matches!(structural.kind(), SchemaKind::True)
        && symbolic
            .iter()
            .any(|branch| choice_conflicts(branch, &structural, ctx))
    {
        return Schema::falsy();
    }
    match structural.kind() {
        SchemaKind::AnyOf(branches) => union(
            branches
                .as_slice()
                .iter()
                .cloned()
                .map(|branch| {
                    let mut all_of = symbolic.clone();
                    all_of.push(branch);
                    opaque_all_of(all_of)
                })
                .collect(),
            ctx,
        ),
        SchemaKind::True => opaque_all_of(symbolic),
        SchemaKind::MultiType(_)
        | SchemaKind::TypedGroup { .. }
        | SchemaKind::String(_)
        | SchemaKind::Integer(_)
        | SchemaKind::Number(_)
        | SchemaKind::Array(_)
        | SchemaKind::Object(_)
        | SchemaKind::Const(_)
        | SchemaKind::Enum(_)
        | SchemaKind::Not(_)
        | SchemaKind::AllOf(_)
        | SchemaKind::OneOf(_)
        | SchemaKind::Reference(_)
        | SchemaKind::False
        | SchemaKind::Raw(_) => {
            symbolic.push(structural);
            opaque_all_of(symbolic)
        }
    }
}

/// Whether some JSON type is accepted by `structural` and by the target of every pointer among
/// `symbolic`. A target on a reference cycle is read too: the types it accepts at the top do not
/// depend on the recursion.
// e.g.  allOf [{"type": "string"}, {"$ref": "#/$defs/n"}]
//       with `n` = {"type": "object", "properties": {"next": {"$ref": "#/$defs/n"}}}
//       =>  {"not": {}}
fn shares_a_type(structural: &Schema, symbolic: &[Schema], ctx: &CanonicalizationContext) -> bool {
    let Some(definitions) = ctx.definitions() else {
        return true;
    };
    let finished = DefinitionMap::new();
    let mut shared = accepted_types(structural);
    for schema in symbolic
        .iter()
        .filter(|schema| matches!(schema.kind(), SchemaKind::Reference(_)))
    {
        if let Some(target) = pointer_target(schema, definitions, &finished, &mut false) {
            shared = shared.intersect(accepted_types(target));
        }
    }
    !shared.is_empty()
}

/// Whether `schema` is a `oneOf` none of whose branches shares a value with `other`.
fn choice_conflicts(schema: &Schema, other: &Schema, ctx: &CanonicalizationContext) -> bool {
    let SchemaKind::OneOf(branches) = schema.kind() else {
        return false;
    };
    holds_exactly(ctx, || {
        branches.iter().all(|branch| {
            matches!(
                intersect(branch.clone(), other.clone(), ctx).kind(),
                SchemaKind::False
            )
        })
    })
}

/// The `allOf` of branches without a merged form. A branch accepting every value says nothing, and
/// one accepting none decides the whole.
pub(crate) fn opaque_all_of(mut branches: Vec<Schema>) -> Schema {
    branches.retain(|branch| !matches!(branch.kind(), SchemaKind::True));
    for branch in &branches {
        let rejects_every_value = matches!(branch.kind(), SchemaKind::False)
            || matches!(branch.kind(), SchemaKind::Not(inner) if branches.contains(inner));
        if rejects_every_value {
            return Schema::falsy();
        }
    }
    match AtLeastTwo::new(branches) {
        Ok(branches) => Schema::new(SchemaKind::AllOf(branches)),
        Err(mut lone) => lone.pop().unwrap_or_else(Schema::truthy),
    }
}

/// One representative per branch appearing at least twice, and the branches appearing exactly once.
/// Requires sorted `branches`, so equal ones are adjacent.
fn partition_by_multiplicity(branches: &[Schema]) -> (Vec<Schema>, Vec<Schema>) {
    let mut duplicates = Vec::new();
    let mut singles = Vec::new();
    let mut start = 0;
    while start < branches.len() {
        let mut end = start + 1;
        while end < branches.len() && branches[end] == branches[start] {
            end += 1;
        }
        if end - start >= 2 {
            duplicates.push(branches[start].clone());
        } else {
            singles.push(branches[start].clone());
        }
        start = end;
    }
    (duplicates, singles)
}

/// The schema accepting every value exactly one of the `branches` accepts (`oneOf`), in normal
/// form.
///
/// A reference is opaque to intersection and negation, so a branch holding one keeps the
/// exclusivity symbolic instead of expanding it; the rest take [`concrete_one_of`]. `pending`
/// collects the `oneOf`s a target still being parsed left undecided.
pub(crate) fn one_of(
    mut branches: Vec<Schema>,
    definitions: &DefinitionMap,
    finished: &DefinitionMap,
    pending: &mut Vec<Vec<Schema>>,
    ctx: &CanonicalizationContext,
) -> Schema {
    if !branches.iter().any(Schema::contains_reference) {
        return concrete_one_of(branches, definitions, ctx);
    }
    // A branch accepting nothing can never be the single match.
    branches.retain(|branch| !matches!(branch.kind(), SchemaKind::False));
    branches.sort();

    // A repeated branch contributes 0 or at least 2 matches, never exactly 1, so `oneOf [A, A, B]`
    // is `B and not A`. Dropping the copies without the negation would accept a value in both.
    let (duplicates, singles) = partition_by_multiplicity(&branches);
    if !duplicates.is_empty() {
        if singles.is_empty() {
            return Schema::falsy();
        }
        // The remaining branches go through `one_of` again instead of into a `OneOf` here: the
        // duplicates may have held the only references, and a reference-free remainder must take
        // the concrete route or it emits a form that canonicalizes to something else.
        let remaining = one_of(singles, definitions, finished, pending, ctx);
        return duplicates.iter().fold(remaining, |result, duplicate| {
            let negation = negate::negate_in_place(duplicate, definitions, ctx);
            intersect(result, negation, ctx)
        });
    }
    debug_assert!(
        branches.windows(2).all(|pair| pair[0] <= pair[1]),
        "oneOf branches are sorted without deduplication"
    );
    // Sharing no value, no two branches match together, and "exactly one" is then "at least one".
    // Their types, their scalar bodies, or a required property telling them apart decide that; the
    // branches keep the references they were written with. Intersecting object and array bodies in
    // full would cost as much again as canonicalizing the document they came from.
    // ```text
    // e.g.  oneOf [{"$ref": "#/$defs/count"}, {"type": "array"}]  with  count = {"type": "integer"}
    //       =>  anyOf [{"type": "array"}, {"$ref": "#/$defs/count"}]
    //       oneOf [{"$ref": "#/$defs/plain"}, {"$ref": "#/$defs/tight"}]  => unchanged, both strings
    // ```
    let mut awaits_body = false;
    // One resolution pass feeds every test, so no branch is resolved twice.
    match pointer_targets(&branches, definitions, finished, &mut awaits_body) {
        Some(targets) => {
            let awaits_nested = Cell::new(false);
            let resolve = |pointer| {
                let mut awaits = false;
                let target = pointer_target(pointer, definitions, finished, &mut awaits);
                awaits_nested.set(awaits_nested.get() || awaits);
                target
            };
            if targets_are_disjoint(&branches, &targets, &resolve, ctx) {
                return union(branches, ctx);
            }
            if awaits_nested.get() {
                pending.push(branches.clone());
            }
        }
        // A body this round has not produced yet leaves the `oneOf` to the caller.
        None if awaits_body => pending.push(branches.clone()),
        None => {}
    }
    as_one_of(branches)
}

/// The `oneOf` of these branches as written. A lone branch is itself, or the result would emit as
/// `{"oneOf": [X]}` instead of `X`.
fn as_one_of(mut branches: Vec<Schema>) -> Schema {
    if branches.len() == 1 {
        return branches.remove(0);
    }
    Schema::new(SchemaKind::OneOf(branches))
}

/// Whether a `oneOf` over these branches simplifies to `anyOf` once every body they name is known.
pub(crate) fn one_of_becomes_any_of(
    branches: &[Schema],
    definitions: &DefinitionMap,
    ctx: &CanonicalizationContext,
) -> bool {
    let mut awaits_body = false;
    let known = DefinitionMap::new();
    let resolve = |pointer| pointer_target(pointer, definitions, &known, &mut false);
    pointer_targets(branches, definitions, &known, &mut awaits_body)
        .is_some_and(|targets| targets_are_disjoint(branches, &targets, &resolve, ctx))
}

/// The body a branch stands for, following a pointer that names another.
fn pointer_target<'a>(
    branch: &'a Schema,
    definitions: &'a DefinitionMap,
    finished: &'a DefinitionMap,
    awaits_body: &mut bool,
) -> Option<&'a Schema> {
    let mut current = branch;
    let mut walked: Vec<&Arc<str>> = Vec::new();
    while let SchemaKind::Reference(uri) = current.kind() {
        // A pointer reached twice on one path is a cycle: it never resolves to a schema.
        if walked.contains(&uri) {
            return None;
        }
        // A target still being parsed has no body in this round's map; the previous round's stands
        // in for it, and where neither holds one the caller re-parses to get it.
        let target = definitions
            .get(uri.as_ref())
            .or_else(|| finished.get(uri.as_ref()));
        let Some(target) = target else {
            *awaits_body = true;
            return None;
        };
        walked.push(uri);
        // Every walked pointer named a definition, and no two of them are the same.
        debug_assert!(
            walked.len() <= definitions.len() + finished.len(),
            "more pointers walked than the document defines"
        );
        current = target;
    }
    Some(current)
}

/// Whether no two targets hold a value in common, so "exactly one matches" is "at least one does".
///
/// A tag is checked only where every branch is a pointer. `union` keeps those symbolic, so
/// rewriting the `oneOf` as `anyOf` costs one pass; inline bodies would need the leaf merge, which
/// keeping the `oneOf` avoids.
fn targets_are_disjoint<'a>(
    branches: &[Schema],
    targets: &[&'a Schema],
    resolve: &dyn Fn(&'a Schema) -> Option<&'a Schema>,
    ctx: &CanonicalizationContext,
) -> bool {
    types_are_disjoint(targets)
        || scalar_bodies_are_disjoint(targets, ctx)
        || (branches
            .iter()
            .all(|branch| matches!(branch.kind(), SchemaKind::Reference(_)))
            && tagged_bodies_are_disjoint(targets, resolve))
}

/// Object leaves one `oneOf` may read through its targets before the tag is left unchecked.
const TAGGED_LEAVES: usize = 64;

/// Whether one required property tells the targets apart, the way a tagged union is written. A
/// target is an object, or an `anyOf` or `oneOf` of them: a tagged union of tagged unions.
fn tagged_bodies_are_disjoint<'a>(
    targets: &[&'a Schema],
    resolve: &dyn Fn(&'a Schema) -> Option<&'a Schema>,
) -> bool {
    if targets.len() < 2 {
        return false;
    }
    let mut left = TAGGED_LEAVES;
    let mut groups = Vec::with_capacity(targets.len());
    for target in targets {
        let mut leaves = Vec::new();
        if !tagged_leaves(target, resolve, &mut left, &mut leaves) {
            return false;
        }
        groups.push(leaves);
    }
    // A tag every leaf requires is among the keys the first one requires.
    groups[0][0]
        .required
        .iter()
        .any(|key| tag_tells_apart(key, &groups))
}

/// Collect the object leaves `target` accepts nothing outside of, or report that it is not made of
/// objects alone.
fn tagged_leaves<'a>(
    target: &'a Schema,
    resolve: &dyn Fn(&'a Schema) -> Option<&'a Schema>,
    left: &mut usize,
    leaves: &mut Vec<&'a ObjectLeaf>,
) -> bool {
    let Some(remaining) = left.checked_sub(1) else {
        return false;
    };
    *left = remaining;
    let mut nested = |branch: &'a Schema| {
        resolve(branch).is_some_and(|body| tagged_leaves(body, resolve, left, leaves))
    };
    match target.kind() {
        SchemaKind::Object(leaf) => {
            leaves.push(leaf.get());
            true
        }
        // A `oneOf` accepts no more than an `anyOf` of its branches.
        SchemaKind::AnyOf(branches) => branches.as_slice().iter().all(&mut nested),
        SchemaKind::OneOf(branches) => branches.iter().all(&mut nested),
        SchemaKind::True
        | SchemaKind::False
        | SchemaKind::MultiType(_)
        | SchemaKind::TypedGroup { .. }
        | SchemaKind::String(_)
        | SchemaKind::Integer(_)
        | SchemaKind::Number(_)
        | SchemaKind::Array(_)
        | SchemaKind::Const(_)
        | SchemaKind::Enum(_)
        | SchemaKind::AllOf(_)
        | SchemaKind::Not(_)
        | SchemaKind::Reference(_)
        | SchemaKind::Raw(_) => false,
    }
}

/// Whether every leaf requires `key` and pins it to a value no leaf of another target shares. Left
/// optional by two of them, an object without such a key satisfies both.
fn tag_tells_apart(key: &str, groups: &[Vec<&ObjectLeaf>]) -> bool {
    let mut taken: ahash::AHashSet<&CanonicalJson> = ahash::AHashSet::new();
    for leaves in groups {
        let mut own: ahash::AHashSet<&CanonicalJson> = ahash::AHashSet::new();
        for leaf in leaves {
            if !leaf.required.iter().any(|required| &**required == key) {
                return false;
            }
            // A required key the leaf does not name is checked by `additionalProperties`, which
            // pins nothing.
            let Some(values) = leaf
                .properties
                .get(key)
                .and_then(|schema| schema.kind().finite_values())
            else {
                return false;
            };
            own.extend(values);
        }
        if own.iter().any(|value| taken.contains(value)) {
            return false;
        }
        taken.extend(own);
    }
    true
}

/// Whether the nodes share no value, compared pairwise. Only scalar bodies are compared:
/// an array or object body costs as much to intersect as the document it came from.
fn scalar_bodies_are_disjoint(targets: &[&Schema], ctx: &CanonicalizationContext) -> bool {
    let scalar = |schema: &Schema| {
        matches!(
            schema.kind(),
            SchemaKind::Const(_)
                | SchemaKind::Enum(_)
                | SchemaKind::MultiType(_)
                | SchemaKind::String(_)
                | SchemaKind::Integer(_)
                | SchemaKind::Number(_)
        )
    };
    if !targets.iter().all(|target| scalar(target)) {
        return false;
    }
    let scalars: Vec<Schema> = targets.iter().map(|target| (*target).clone()).collect();
    pairwise_overlaps(&scalars, ctx).is_empty()
}

/// What each branch stands for, with a pointer replaced by the schema it references, or `None`
/// where one leads outside the document or back into itself.
fn pointer_targets<'a>(
    branches: &'a [Schema],
    definitions: &'a DefinitionMap,
    finished: &'a DefinitionMap,
    awaits_body: &mut bool,
) -> Option<Vec<&'a Schema>> {
    let mut targets = Vec::with_capacity(branches.len());
    for branch in branches {
        targets.push(pointer_target(branch, definitions, finished, awaits_body)?);
    }
    Some(targets)
}

/// Whether no two of the nodes accept a value of the same JSON type.
fn types_are_disjoint(targets: &[&Schema]) -> bool {
    let mut covered = JsonTypeSet::empty();
    for target in targets {
        let types = accepted_types(target);
        if !covered.intersect(types).is_empty() {
            return false;
        }
        covered = covered.union(types);
    }
    true
}

/// The JSON types a node can accept, over-approximated: a node holding a reference or a negation
/// stands for every type, which keeps a disjointness result conservative.
fn accepted_types(schema: &Schema) -> JsonTypeSet {
    match schema.kind() {
        SchemaKind::False => JsonTypeSet::empty(),
        SchemaKind::MultiType(set) => SchemaKind::semantic_cover(*set),
        SchemaKind::TypedGroup { ty, .. } => JsonTypeSet::from(*ty),
        SchemaKind::String(_) => JsonTypeSet::from(JsonType::String),
        SchemaKind::Integer(_) => JsonTypeSet::from(JsonType::Integer),
        SchemaKind::Number(_) => SchemaKind::semantic_cover(JsonTypeSet::from(JsonType::Number)),
        SchemaKind::Array(_) => JsonTypeSet::from(JsonType::Array),
        SchemaKind::Object(_) => JsonTypeSet::from(JsonType::Object),
        SchemaKind::Const(value) => value_types(std::slice::from_ref(value)),
        SchemaKind::Enum(values) => value_types(values.as_slice()),
        SchemaKind::AnyOf(branches) => branches
            .as_slice()
            .iter()
            .fold(JsonTypeSet::empty(), |types, branch| {
                types.union(accepted_types(branch))
            }),
        SchemaKind::OneOf(branches) => {
            branches.iter().fold(JsonTypeSet::empty(), |types, branch| {
                types.union(accepted_types(branch))
            })
        }
        SchemaKind::True
        | SchemaKind::Not(_)
        | SchemaKind::AllOf(_)
        | SchemaKind::Reference(_)
        | SchemaKind::Raw(_) => JsonTypeSet::all(),
    }
}

/// The types the values stand for. Draft 4 matches a whole number by equality, so `1` accepts the
/// float form `1.0` its `integer` type rejects, and a numeric value stands for both.
fn value_types(values: &[CanonicalJson]) -> JsonTypeSet {
    values.iter().fold(JsonTypeSet::empty(), |types, value| {
        let ty = value.json_type();
        types.union(match ty {
            JsonType::Integer | JsonType::Number => {
                SchemaKind::semantic_cover(JsonTypeSet::from(JsonType::Number))
            }
            JsonType::Null
            | JsonType::Boolean
            | JsonType::String
            | JsonType::Array
            | JsonType::Object => JsonTypeSet::from(ty),
        })
    })
}

/// [`one_of`] over branches none of which holds a reference: some branch matches and no two-branch
/// overlap does, so only the overlaps need negations; a branch overlapping nothing is never
/// negated. What cannot be written out exactly, or within the allowance, stays a `oneOf`.
pub(crate) fn concrete_one_of(
    mut branches: Vec<Schema>,
    definitions: &DefinitionMap,
    ctx: &CanonicalizationContext,
) -> Schema {
    // A branch accepting nothing can never be the single match.
    branches.retain(|branch| !matches!(branch.kind(), SchemaKind::False));
    // Sorted, so every branch order of a `oneOf` expands, or stays as written, the same way.
    branches.sort();
    let as_written = branches.clone();
    // Bounded: branches sharing a wide region take an expansion whose cost has nothing to do with
    // the rest of the document, and spending the document's whole allowance on it leaves every
    // later node approximate. Out of allowance the `oneOf` keeps the form it was written in, which
    // accepts the same values, and what the expansion approximated on the way decides nothing.
    let ((expanded, inexact), outgrew) = ctx.capped(EXCLUSIVITY_BUDGET, || {
        ctx.probe(|| {
            // Fewer branches fit the plain expansion, which takes no intersection per type.
            if branches.len() > negate::UNION_WIDTH_BUDGET && share_a_whole_type(&branches) {
                expand_exclusivity_by_type(&branches, definitions, ctx)
            } else {
                expand_exclusivity(branches, definitions, ctx)
            }
        })
    });
    if outgrew || inexact {
        as_one_of(as_written)
    } else {
        expanded
    }
}

/// Intersections one `oneOf` expansion may take before the `oneOf` stays as written.
const EXCLUSIVITY_BUDGET: u64 = 10_000;

/// The exclusivity written out: the union of the branches, less every region two of them share.
fn expand_exclusivity(
    branches: Vec<Schema>,
    definitions: &DefinitionMap,
    ctx: &CanonicalizationContext,
) -> Schema {
    let as_written = branches.clone();
    let mut result = union(branches, ctx);
    // Branches sharing one region share it pair by pair, and removing it once is enough.
    let mut overlaps = pairwise_overlaps(&as_written, ctx);
    overlaps.sort();
    overlaps.dedup();
    let mut removals = Vec::with_capacity(overlaps.len());
    for overlap in &overlaps {
        // Out of allowance the `oneOf` stays as written, whatever the remaining negations give.
        if ctx.outgrew_distribution() {
            return as_one_of(as_written);
        }
        // Kept under `not` beside every branch, a region with no negation outgrows the `oneOf`.
        let Some(removal) = negate::negate_if_expressible(overlap, definitions, ctx) else {
            return as_one_of(as_written);
        };
        removals.push(removal);
    }
    // Each round removes the shared region leaving the narrowest union, so how far the expansion
    // gets before the budget does not depend on the order the branches were written in.
    while !removals.is_empty() {
        let mut narrowest: Option<(usize, Schema)> = None;
        for (index, removed) in removals.iter().enumerate() {
            // Every shared region removed widens the union again, and the widths multiply, so
            // their product bounds the intersection before it runs.
            if negate::union_width(&result) * negate::union_width(removed)
                > negate::UNION_WIDTH_BUDGET
            {
                continue;
            }
            let narrowed = intersect(result.clone(), removed.clone(), ctx);
            if narrowest
                .as_ref()
                .is_none_or(|(_, best)| negate::union_width(&narrowed) < negate::union_width(best))
            {
                narrowest = Some((index, narrowed));
            }
        }
        // Past the budget the `oneOf` stays as written.
        let Some((index, narrowed)) = narrowest
            .filter(|(_, narrowed)| negate::union_width(narrowed) <= negate::UNION_WIDTH_BUDGET)
        else {
            return as_one_of(as_written);
        };
        removals.remove(index);
        result = narrowed;
    }
    result
}

/// The JSON types no two of which share a value.
const DISJOINT_TYPES: [JsonType; 6] = [
    JsonType::Null,
    JsonType::Boolean,
    JsonType::Number,
    JsonType::String,
    JsonType::Array,
    JsonType::Object,
];

/// Whether two of the branches take every value of one JSON type, as far as their forms say. Each
/// such branch widens the union of the others by that type, though no value of it is left.
fn share_a_whole_type(branches: &[Schema]) -> bool {
    let mut taken = JsonTypeSet::empty();
    branches.iter().any(|branch| {
        let whole = types_taken_whole(branch);
        let shared = !taken.intersect(whole).is_empty();
        taken = taken.union(whole);
        shared
    })
}

/// The types a node accepts every value of, as far as its own form says.
fn types_taken_whole(schema: &Schema) -> JsonTypeSet {
    match schema.kind() {
        SchemaKind::True => JsonTypeSet::all(),
        SchemaKind::MultiType(set) => SchemaKind::semantic_cover(*set),
        SchemaKind::AnyOf(branches) => branches
            .as_slice()
            .iter()
            .fold(JsonTypeSet::empty(), |types, branch| {
                types.union(types_taken_whole(branch))
            }),
        SchemaKind::False
        | SchemaKind::Const(_)
        | SchemaKind::Enum(_)
        | SchemaKind::TypedGroup { .. }
        | SchemaKind::String(_)
        | SchemaKind::Integer(_)
        | SchemaKind::Number(_)
        | SchemaKind::Array(_)
        | SchemaKind::Object(_)
        | SchemaKind::Not(_)
        | SchemaKind::AllOf(_)
        | SchemaKind::OneOf(_)
        | SchemaKind::Reference(_)
        | SchemaKind::Raw(_) => JsonTypeSet::empty(),
    }
}

/// The exclusivity written out one JSON type at a time: a value has one type, so the branches
/// matching it are those whose part of that type does. Branches that all take every value of some
/// type then cancel there instead of widening the union of what tells them apart.
/// ```text
/// e.g.  oneOf [{"required": ["a"]}, {"required": ["b"]}]
///       =>  the objects holding exactly one of `a` and `b`; a value of another type matches both
/// ```
fn expand_exclusivity_by_type(
    branches: &[Schema],
    definitions: &DefinitionMap,
    ctx: &CanonicalizationContext,
) -> Schema {
    let mut parts = Vec::new();
    for ty in DISJOINT_TYPES {
        let of_type = type_set_schema(JsonTypeSet::from(ty));
        let mut narrowed: Vec<Schema> = branches
            .iter()
            .map(|branch| intersect(branch.clone(), of_type.clone(), ctx))
            .filter(|branch| !matches!(branch.kind(), SchemaKind::False))
            .collect();
        if narrowed.len() < 2 {
            parts.extend(narrowed.pop());
            continue;
        }
        let expanded = expand_exclusivity(narrowed, definitions, ctx);
        if matches!(expanded.kind(), SchemaKind::OneOf(_)) {
            return as_one_of(branches.to_vec());
        }
        parts.push(expanded);
    }
    union(parts, ctx)
}

/// Every region two branches share: the values repeating across finite-value branches packed as
/// one value set, and the non-`False` pairwise intersections involving structural branches. Empty
/// exactly when the branches are pairwise disjoint, so `oneOf` degrades to `anyOf`.
///
/// Finite-value branches share a value exactly when a member repeats across them, so one hash set
/// replaces their share of the quadratic sweep; only the remaining branches pay a pairwise
/// `intersect`, plus one `intersect` against each finite-value branch.
fn pairwise_overlaps(branches: &[Schema], ctx: &CanonicalizationContext) -> Vec<Schema> {
    let mut seen: ahash::AHashSet<&CanonicalJson> = ahash::AHashSet::new();
    let mut shared: Vec<CanonicalJson> = Vec::new();
    let mut finite: Vec<&Schema> = Vec::new();
    let mut structural: Vec<&Schema> = Vec::new();
    for branch in branches {
        match branch.kind() {
            SchemaKind::Const(value) => {
                if !seen.insert(value) {
                    shared.push(value.clone());
                }
                finite.push(branch);
            }
            SchemaKind::Enum(values) => {
                for value in values.as_slice() {
                    if !seen.insert(value) {
                        shared.push(value.clone());
                    }
                }
                finite.push(branch);
            }
            SchemaKind::MultiType(_)
            | SchemaKind::TypedGroup { .. }
            | SchemaKind::String(_)
            | SchemaKind::Integer(_)
            | SchemaKind::Number(_)
            | SchemaKind::Array(_)
            | SchemaKind::Object(_)
            | SchemaKind::Not(_)
            | SchemaKind::AllOf(_)
            | SchemaKind::AnyOf(_)
            | SchemaKind::OneOf(_)
            | SchemaKind::Reference(_)
            | SchemaKind::True
            | SchemaKind::False
            | SchemaKind::Raw(_) => structural.push(branch),
        }
    }
    let mut overlaps = Vec::new();
    if !shared.is_empty() {
        overlaps.push(canonicalize_value_set(shared));
    }
    for (index, left) in structural.iter().enumerate() {
        for right in structural[index + 1..].iter().chain(&finite) {
            let intersection = intersect((*left).clone(), (*right).clone(), ctx);
            if !matches!(intersection.kind(), SchemaKind::False) {
                overlaps.push(intersection);
            }
        }
    }
    overlaps
}

/// Object branches a union minimizes. Each pass reads every branch against the others, so more of
/// them cost more than the smaller form they would reach is worth.
const OBJECT_BRANCH_LIMIT: usize = 256;

/// Intersections one union may spend minimizing its object branches. The limit is the union's own,
/// so the form it reaches does not depend on what the run has spent elsewhere.
const OBJECT_BRANCH_BUDGET: u64 = 150_000;

/// The schema accepting every value any of the `branches` accepts (`anyOf`), in normal form.
///
/// A branch that is a pointer stays one: resolving it would give the union one form here and
/// another inside a document.
pub(crate) fn union(branches: Vec<Schema>, ctx: &CanonicalizationContext) -> Schema {
    // Each branch lands in one bucket: the type set, loose values, per-type `TypedGroup` values,
    // one leaf list per type, or the symbolic branches.
    let mut members: Vec<CanonicalJson> = Vec::new();
    let mut types = JsonTypeSet::empty();
    let mut groups: Vec<(JsonType, Vec<CanonicalJson>)> = Vec::new();
    let mut strings = StringLeaves::default();
    let mut integers = IntegerLeaves::default();
    let mut numbers = NumberLeaves::default();
    let mut arrays = ArrayLeaves::default();
    let mut objects = ObjectLeaves::default();
    let mut symbolic_branches: Vec<Schema> = Vec::new();

    let mut stack = branches;
    while let Some(branch) = stack.pop() {
        if branch.is_normal_object_in(ctx.generation()) {
            if let SchemaKind::Object(leaf) = branch.kind() {
                objects.insert_built(leaf.get().clone(), branch);
                continue;
            }
        }
        match branch.into_kind() {
            // A branch that accepts everything makes the whole union accept everything.
            SchemaKind::True => return Schema::truthy(),
            // A branch that accepts nothing contributes nothing to the union.
            SchemaKind::False => {}
            // A nested union flattens into this one: `anyOf` of `anyOf` is a single `anyOf`.
            SchemaKind::AnyOf(inner) => stack.extend(inner),
            SchemaKind::MultiType(set) => {
                types = union_type_sets(types, set);
            }
            SchemaKind::Const(value) => members.push(value),
            SchemaKind::Enum(values) => members.extend(values),
            SchemaKind::TypedGroup { ty, body } => {
                let values = members_of(body.kind());
                match groups.iter_mut().find(|(existing, _)| *existing == ty) {
                    Some((_, collected)) => collected.extend(values),
                    None => groups.push((ty, values)),
                }
            }
            SchemaKind::String(leaf) => strings.insert(leaf.into_inner()),
            SchemaKind::Integer(leaf) => integers.insert(leaf.into_inner()),
            SchemaKind::Number(leaf) => numbers.insert(leaf.into_inner()),
            SchemaKind::Array(leaf) => arrays.insert(leaf.into_inner()),
            SchemaKind::Object(leaf) => objects.insert(leaf.into_inner()),
            SchemaKind::Not(schema) => {
                let negation = Schema::new(SchemaKind::Not(schema));
                if !symbolic_branches
                    .iter()
                    .any(|existing| existing == &negation)
                {
                    symbolic_branches.push(negation);
                }
            }
            SchemaKind::AllOf(branches) => {
                let all_of = Schema::new(SchemaKind::AllOf(branches));
                if !symbolic_branches.iter().any(|existing| existing == &all_of) {
                    symbolic_branches.push(all_of);
                }
            }
            SchemaKind::OneOf(branches) => {
                let exclusive = Schema::new(SchemaKind::OneOf(branches));
                if !symbolic_branches
                    .iter()
                    .any(|existing| existing == &exclusive)
                {
                    symbolic_branches.push(exclusive);
                }
            }
            SchemaKind::Reference(uri) => {
                let reference = Schema::new(SchemaKind::Reference(uri));
                if !symbolic_branches
                    .iter()
                    .any(|existing| existing == &reference)
                {
                    symbolic_branches.push(reference);
                }
            }
            // `Raw` is whole-document and never nested in a combinator, so union never sees it.
            SchemaKind::Raw(_) => {
                unreachable!("`Raw` is whole-document; combinators never contain it")
            }
        }
    }

    let cover = SchemaKind::semantic_cover(types);
    // Once the collected types span every JSON type there is nothing left to exclude: accept everything.
    if cover == JsonTypeSet::all() {
        return Schema::truthy();
    }

    // A loose value or a group is redundant when the type set already accepts its whole type; drop those.
    // e.g.  anyOf [
    //         {"type": "string"},
    //         {"const": "x"}
    //       ]  =>  {"type": "string"}
    // Draft 4 keeps such a value beside its type, since `1` also matches `1.0` (which `integer` rejects), so
    // anyOf [{"type": "integer"}, {"enum": [1]}] stays whole.
    members.retain(|member| !type_set_covers_member(cover, member, ctx));
    groups.retain(|(ty, _)| !cover.contains(*ty));
    // A leaf is redundant once the type set covers its type.
    if cover.contains(JsonType::String) {
        strings.clear();
    }
    if cover.contains(JsonType::Integer) {
        integers.clear();
    }
    if cover.contains(JsonType::Number) {
        numbers.clear();
    }
    if cover.contains(JsonType::Array) {
        arrays.clear();
    }
    if cover.contains(JsonType::Object) {
        objects.clear();
    }

    // A value beside a window excluding it fills the gap, so the window stops excluding it and
    // covers the value from then on.
    // e.g.  anyOf [
    //         {"type": "string", "not": {"enum": ["a", "b"]}},
    //         {"const": "a"}
    //       ]  =>  {"type": "string", "not": {"enum": ["b"]}}
    if !strings.is_empty() {
        restore_excluded_members(&mut strings, &members, ctx);
    }

    // A single value is a one-value window written differently, so move it in beside the windows and
    // let it merge with a neighbour it touches.
    // e.g.  anyOf [
    //         {"type": "integer", "minimum": 6},
    //         {"const": 5}
    //       ]  =>  {"type": "integer", "minimum": 5}
    if !strings.is_empty()
        || !integers.is_empty()
        || !numbers.is_empty()
        || !arrays.is_empty()
        || !objects.is_empty()
    {
        members.retain(|member| {
            !lift_degenerate_member(
                &mut strings,
                &mut integers,
                &mut numbers,
                &mut arrays,
                &mut objects,
                member,
                ctx,
            )
        });
    }

    // A Draft 4 `integer` group and an `integer` interval both reject `7.0`, so an interval holding
    // every value of the group makes it redundant.
    // e.g.  Draft 4, anyOf [
    //         {"type": "integer", "minimum": 2},
    //         {"type": "integer", "enum": [7]}
    //       ]  =>  {"type": "integer", "minimum": 2}
    // A loose `{"enum": [7]}` is not redundant the same way: it also matches `7.0`, which the interval
    // rejects, so anyOf [{"type": "integer", "minimum": 2}, {"enum": [7]}] stays whole.
    if !integers.is_empty() {
        let windows = integers.as_slice();
        groups.retain(|(ty, values)| {
            *ty != JsonType::Integer
                || !values.iter().all(|member| {
                    windows
                        .iter()
                        .any(|leaf| integer_leaf_accepts(leaf, member))
                })
        });
    }

    // A window left unbounded on both sides - and, for a string, with no pattern - accepts every
    // value of its type, so it *is* that type. Merge it into the type set and re-run, which lets
    // the wider set cover further branches.
    // e.g.  anyOf [
    //         {"type": "integer", "maximum": 0},
    //         {"type": "integer", "minimum": 1}
    //       ]  =>  {"type": "integer"}
    // Windows of a type the set already covers were cleared above, so widening here always adds a
    // bit. Were one to survive, it would be dropped without widening - a branch lost silently.
    debug_assert!(integers.is_empty() || !cover.contains(JsonType::Integer));
    debug_assert!(strings.is_empty() || !cover.contains(JsonType::String));
    debug_assert!(numbers.is_empty() || !cover.contains(JsonType::Number));
    debug_assert!(arrays.is_empty() || !cover.contains(JsonType::Array));
    debug_assert!(objects.is_empty() || !cover.contains(JsonType::Object));
    // Merging object leaves can produce a leaf spanning the whole domain when none of its inputs
    // did, so the merges run before the widening below, which picks such leaves up. Merging and
    // narrowing feed each other; each pass shrinks the leaf count or the requirement count, which
    // bounds the loop. Past `OBJECT_BRANCH_LIMIT` branches none of it runs, here or on a later pass
    // that adds more: the branches stand as they are, accepting the same values. They also stand
    // as they entered where the merges would spend more than `OBJECT_BRANCH_BUDGET`: a smaller form
    // is not worth the document.
    let (mut objects, mut built): (Vec<ObjectLeaf>, Vec<Option<Schema>>) = objects
        .into_iter()
        .map(|branch| (branch.leaf, branch.built))
        .unzip();
    if objects.len() > 1 && objects.len() <= OBJECT_BRANCH_LIMIT {
        let entered = objects.clone();
        let mut packed = objects
            .iter()
            .zip(&built)
            .map(|(leaf, node)| PackedLeaf {
                leaf: leaf.clone(),
                node: node.clone(),
            })
            .collect();
        let (((), inexact), outgrew) = ctx.capped(OBJECT_BRANCH_BUDGET, || {
            ctx.probe(|| {
                while objects.len() <= OBJECT_BRANCH_LIMIT {
                    if each_leaf_narrows_its_own_key(&objects, ctx)
                        || (merge_sole_differing_keys(&mut objects, ctx)
                            && each_leaf_narrows_its_own_key(&objects, ctx))
                    {
                        break;
                    }
                    if drop_object_branch_covered_by_siblings(&mut objects, &mut packed, ctx) {
                        continue;
                    }
                    if drop_required_covered_by_sibling(&mut objects, ctx) {
                        continue;
                    }
                    if drop_size_bound_covered_by_sibling(&mut objects, ctx) {
                        continue;
                    }
                    if collapse_object_leaves_covering_domain(&mut objects, &mut packed, ctx) {
                        continue;
                    }
                    if widen_size_window_covered_by_siblings(&mut objects, &mut packed, ctx) {
                        continue;
                    }
                    if !widen_entry_covered_by_sibling(&mut objects, ctx) {
                        break;
                    }
                }
            })
        });
        if outgrew && !ctx.outgrew_distribution() {
            objects = entered;
        } else if inexact {
            ctx.record_inexact_intersection();
        }
        // The passes rewrite, drop and add leaves, so none keeps its node.
        built = vec![None; objects.len()];
    }
    let mut widened = types;
    integers.retain(|leaf| {
        let spans_domain = leaf.bounds.is_unbounded()
            && leaf.multiple_of.is_empty()
            && leaf.not_multiple_of.is_empty();
        if spans_domain {
            widened = union_type_sets(widened, JsonTypeSet::from(JsonType::Integer));
        }
        !spans_domain
    });
    numbers.retain(|leaf| {
        let spans_domain = leaf.minimum.is_none()
            && leaf.maximum.is_none()
            && leaf.multiple_of.is_empty()
            && leaf.not_multiple_of.is_empty()
            && !leaf.excludes_integers;
        if spans_domain {
            widened = union_type_sets(widened, JsonTypeSet::from(JsonType::Number));
        }
        !spans_domain
    });
    strings.retain(|leaf| {
        let spans_domain = leaf.lengths.is_unbounded()
            && leaf.patterns.is_empty()
            && leaf.excluded_patterns.is_empty()
            && leaf.formats.is_empty()
            && leaf.excluded_formats.is_empty()
            && leaf.content_media_types.is_empty()
            && leaf.content_encodings.is_empty()
            && leaf.encoded_contents.is_empty()
            && leaf.excluded.is_empty();
        if spans_domain {
            widened = union_type_sets(widened, JsonTypeSet::from(JsonType::String));
        }
        !spans_domain
    });
    arrays.retain(|leaf| {
        let spans_domain = leaf.spans_domain();
        if spans_domain {
            widened = union_type_sets(widened, JsonTypeSet::from(JsonType::Array));
        }
        !spans_domain
    });
    retain_objects(&mut objects, &mut built, |leaf| {
        let spans_domain = leaf.spans_domain();
        if spans_domain {
            widened = union_type_sets(widened, JsonTypeSet::from(JsonType::Object));
        }
        !spans_domain
    });
    if widened != types {
        // Widening canonicalizes as it grows: adding `number` beside an existing `integer` drops the
        // narrower bit, so containment holds on the semantic covers, not the raw bitsets.
        debug_assert!(
            SchemaKind::semantic_cover(widened).union(SchemaKind::semantic_cover(types))
                == SchemaKind::semantic_cover(widened),
            "type set lost a member"
        );
        return rerun(
            widened,
            members,
            groups,
            strings,
            integers,
            numbers,
            arrays,
            objects,
            symbolic_branches,
            ctx,
        );
    }

    // A string branch whose patterns match only strings another branch's patterns match adds
    // nothing beside it, and so does one whose excluded patterns match every string the other
    // branch's excluded patterns match.
    // e.g.  anyOf [
    //         {"type": "string", "pattern": "^a"},
    //         {"type": "string", "pattern": "^ab"}
    //       ]  =>  {"type": "string", "pattern": "^a"}
    // e.g.  anyOf [
    //         {"type": "string", "not": {"pattern": "^a"}},
    //         {"type": "string", "not": {"pattern": "a|b"}}
    //       ]  =>  {"type": "string", "not": {"pattern": "^a"}}
    strings.drop_covered_by_patterns(|narrow, wide| {
        narrow == wide || ctx.pattern_within(narrow, wide)
    });

    // An integer branch whose values a real interval also accepts adds nothing beside it. A divisor
    // of one over a whole number leaves every integer a multiple, so an interval spanning the window
    // under such a divisor takes it entire.
    // e.g.  anyOf [
    //         {"type": "integer", "minimum": -5},
    //         {"type": "number", "multipleOf": 0.1}
    //       ]  =>  {"type": "number", "multipleOf": 0.1}
    // A divisor the window's integers step past keeps the two apart.
    // e.g.  anyOf [
    //         {"type": "integer", "minimum": -5},
    //         {"type": "number", "multipleOf": 1.5}
    //       ]  =>  unchanged
    if !numbers.is_empty() {
        let intervals = numbers.as_slice();
        integers.retain(|window| {
            !intervals
                .iter()
                .any(|interval| number_leaf_covers_integer_leaf(interval, window))
        });
        // Draft 4 keeps a whole value under an `integer` guard, where `7` does not match `7.0`. The
        // interval matches both, so it still holds everything the guard leaves.
        // e.g.  Draft 4, anyOf [
        //         {"type": "integer", "enum": [1, 2]},
        //         {"type": "number", "multipleOf": 0.5}
        //       ]  =>  {"type": "number", "multipleOf": 0.5}
        groups.retain(|(ty, values)| {
            *ty != JsonType::Integer
                || !values.iter().all(|member| {
                    intervals
                        .iter()
                        .any(|leaf| number_leaf_accepts(leaf, member))
                })
        });
    }

    // A window the pool leaves standing on one value is that value written longhand: it goes back
    // among the loose values, or it would stand as its own branch beside the set they pack into.
    // e.g.  Draft 4, anyOf [
    //         {"enum": [null, 5]},
    //         {"type": "number", "minimum": 5, "maximum": 5, "not": {"type": "integer"}}
    //       ]  =>  {"enum": [null, 5]}
    numbers.retain(|leaf| {
        let pinned = matches!((&leaf.minimum, &leaf.maximum), (Some(low), Some(high))
            if low.is_inclusive() && high.is_inclusive() && low.to_number() == high.to_number());
        !(pinned && lowers_to_value(number_leaf(leaf.clone(), ctx), &mut members))
    });
    integers.retain(|leaf| {
        let pinned = leaf.bounds.minimum.is_some() && leaf.bounds.minimum == leaf.bounds.maximum;
        !(pinned && lowers_to_value(integer_leaf(leaf.clone(), ctx), &mut members))
    });
    strings.retain(|leaf| {
        let pinned = leaf
            .lengths
            .maximum
            .as_ref()
            .is_some_and(BoundCardinality::is_zero);
        !(pinned && lowers_to_value(string_leaf(leaf.clone(), ctx), &mut members))
    });
    arrays.retain(|leaf| {
        let pinned = leaf
            .lengths
            .maximum
            .as_ref()
            .is_some_and(BoundCardinality::is_zero);
        !(pinned && lowers_to_value(array_leaf(leaf.clone(), ctx), &mut members))
    });
    retain_objects(&mut objects, &mut built, |leaf| {
        let pinned = leaf
            .effective_maximum()
            .as_ref()
            .is_some_and(BoundCardinality::is_zero);
        !(pinned && lowers_to_value(object_leaf(leaf.clone(), ctx), &mut members))
    });

    // A value one of the surviving windows already accepts adds nothing beside it.
    // e.g.  anyOf [
    //         {"type": "string", "minLength": 1},
    //         {"const": "abc"}
    //       ]  =>  {"type": "string", "minLength": 1}
    if !members.is_empty()
        && (!strings.is_empty()
            || !integers.is_empty()
            || !numbers.is_empty()
            || !arrays.is_empty()
            || !objects.is_empty())
    {
        let compiled: Vec<(&StringLeaf, StringMatchers)> = strings
            .as_slice()
            .iter()
            .map(|leaf| (leaf, StringMatchers::compile(leaf, ctx)))
            .collect();
        let windows = integers.as_slice();
        let intervals = numbers.as_slice();
        let array_leaves = arrays.as_slice();
        let object_leaves = objects.as_slice();
        members.retain(|member| {
            !leaf_covers_member(
                &compiled,
                windows,
                intervals,
                array_leaves,
                object_leaves,
                member,
                ctx,
            )
        });
    }

    let value_set = canonicalize_value_set(members);
    // Packing the loose values may fill a whole type's domain (all of `null`/`boolean`), turning
    // them into a type. As a type it can now cover more values/groups, so merge it back in and
    // re-run the whole pass.
    // e.g.  anyOf [
    //         {"const": null},
    //         {"const": false},
    //         {"const": true}
    //       ]  =>  {"type": ["null", "boolean"]}
    if let SchemaKind::MultiType(saturated) = value_set.kind() {
        let widened = union_type_sets(types, *saturated);
        debug_assert!(
            SchemaKind::semantic_cover(widened).union(SchemaKind::semantic_cover(types))
                == SchemaKind::semantic_cover(widened),
            "type set lost a member"
        );
        debug_assert!(widened != types, "re-run without a wider type set");
        return rerun(
            widened,
            Vec::new(),
            groups,
            strings,
            integers,
            numbers,
            arrays,
            objects,
            symbolic_branches,
            ctx,
        );
    }

    // Members saturating a whole finite domain merge into another type branch: `null` beside `string`
    // is the two-type list, not a loose value, and both booleans together are the `boolean` type.
    // Unsaturated members stay loose, and a lone value set keeps its `const`/`enum` form.
    // e.g.  anyOf [
    //         {"type": "number"},
    //         {"enum": [null, false]}
    //       ]  =>  anyOf: [{"type": ["null", "number"]}, {"enum": [false]}]
    if !types.is_empty() {
        if let Some(members) = value_set.kind().finite_values() {
            let mut saturated = JsonTypeSet::empty();
            if members.iter().any(|member| member.as_value().is_null()) {
                saturated = saturated.insert(JsonType::Null);
            }
            let holds = |wanted: bool| {
                members
                    .iter()
                    .any(|member| matches!(member.as_value(), Value::Bool(held) if *held == wanted))
            };
            if holds(false) && holds(true) {
                saturated = saturated.insert(JsonType::Boolean);
            }
            let widened = union_type_sets(types, saturated);
            if widened != types {
                let remaining: Vec<CanonicalJson> = members
                    .iter()
                    .filter(|member| match member.as_value() {
                        Value::Null => !saturated.contains(JsonType::Null),
                        Value::Bool(_) => !saturated.contains(JsonType::Boolean),
                        Value::Number(_)
                        | Value::String(_)
                        | Value::Array(_)
                        | Value::Object(_) => true,
                    })
                    .cloned()
                    .collect();
                return rerun(
                    widened,
                    remaining,
                    groups,
                    strings,
                    integers,
                    numbers,
                    arrays,
                    objects,
                    symbolic_branches,
                    ctx,
                );
            }
        }
    }

    // Types with finite domains beside loose values dissolve into them: the values then describe
    // the whole branch one way. Only `null` and `boolean` have finite domains, and a surviving member
    // lies outside both, so the expanded set can never saturate back into a type list.
    // e.g.  anyOf [
    //         {"type": ["null", "boolean"]},
    //         {"const": 0}
    //       ]  =>  {"enum": [null, false, true, 0]}
    let finite_domains = JsonType::Null | JsonType::Boolean;
    let (types, value_set) = match value_set.kind().finite_values() {
        Some(members) if !types.is_empty() && finite_domains.union(types) == finite_domains => {
            let mut expanded = members.to_vec();
            if types.contains(JsonType::Null) {
                expanded.push(CanonicalJson::from_value(&Value::Null));
            }
            if types.contains(JsonType::Boolean) {
                expanded.push(CanonicalJson::from_value(&Value::Bool(false)));
                expanded.push(CanonicalJson::from_value(&Value::Bool(true)));
            }
            let dissolved = canonicalize_value_set(expanded);
            debug_assert!(
                dissolved.kind().finite_values().is_some(),
                "a dissolved type list saturated back into types"
            );
            (JsonTypeSet::empty(), dissolved)
        }
        _ => (types, value_set),
    };

    // Assemble the surviving branches. The collected types become one branch.
    let mut out: Vec<Schema> = Vec::new();
    if !types.is_empty() {
        out.push(type_set_schema(types));
    }
    // Each per-type group becomes a branch, unless the loose value set already accepts all its values.
    // e.g.  Draft 4, anyOf [
    //         {"type": "integer", "enum": [1]},
    //         {"enum": [1, "a"]}
    //       ]  =>  {"enum": [1, "a"]}
    for (ty, values) in groups {
        let body = canonicalize_value_set(values);
        if body.kind().finite_values().is_some() && !value_set_accepts_group(&value_set, &body) {
            out.push(typed_group(ty, body));
        }
    }
    for leaf in numbers {
        out.push(number_leaf(leaf, ctx));
    }
    for leaf in strings {
        out.push(string_leaf(leaf, ctx));
    }
    for bounds in integers {
        out.push(integer_leaf(bounds, ctx));
    }
    for leaf in arrays {
        out.push(array_leaf(leaf, ctx));
    }
    debug_assert_eq!(objects.len(), built.len(), "one node slot per object leaf");
    for (leaf, node) in objects.into_iter().zip(built) {
        debug_assert!(
            !leaf.spans_domain(),
            "a leaf spanning the object domain merges into the type set before assembly"
        );
        out.push(node.unwrap_or_else(|| object_leaf(leaf, ctx)));
    }
    // Two of these can cover each other and the pass below drops whichever comes first, so sort:
    // the caller's operand order must not decide which survives.
    symbolic_branches.sort_unstable();
    symbolic_branches.dedup();
    out.extend(symbolic_branches);
    // The loose value set becomes a branch, unless it collapsed to empty.
    if !matches!(value_set.kind(), SchemaKind::False) {
        out.push(value_set);
    }

    // Dropping a branch out of an `allOf` leaves a plain leaf where the `allOf` stood, and leaves
    // are compared against each other in the per-type groups this pass has already run, so the pass
    // runs again over the shortened branches. Every drop lowers the number of `allOf` branches held
    // between them and a pass adds no `allOf` of its own, which bounds the recursion.
    // e.g.  anyOf [
    //         {"type": "object", "properties": {"a": false}},
    //         allOf [{"type": "object"}, {"$ref": "#/$defs/integer"}],
    //         {"not": {"$ref": "#/$defs/integer"}}
    //       ]  =>  anyOf [{"type": "object"}, {"not": {"$ref": "#/$defs/integer"}}]
    let held = all_of_branches_held(&out);
    if drop_all_of_branches_a_not_covers(&mut out) {
        debug_assert!(
            all_of_branches_held(&out) < held,
            "dropping left the branches as they were"
        );
        return union(out, ctx);
    }
    // Only a negation or an `allOf` branch reads the set of branches, so a union without one
    // skips building it.
    if out
        .iter()
        .any(|branch| matches!(branch.kind(), SchemaKind::Not(_) | SchemaKind::AllOf(_)))
    {
        let top_level: ahash::AHashSet<Schema> = out.iter().cloned().collect();
        // A branch beside its own negation leaves no value out: `A or (not A) = true`.
        if out.iter().any(
            |branch| matches!(branch.kind(), SchemaKind::Not(operand) if top_level.contains(operand)),
        ) {
            return Schema::truthy();
        }
        // A direct branch covers every stricter `allOf` containing it: `A or (A and B) = A`.
        out.retain(|branch| {
            let SchemaKind::AllOf(inner) = branch.kind() else {
                return true;
            };
            !inner
                .as_slice()
                .iter()
                .any(|branch| top_level.contains(branch))
        });
    }
    drop_covered_all_ofs(&mut out, ctx);
    drop_property_alternatives_covered_by_sibling(&mut out, ctx);
    // A narrowed branch is rebuilt through `intersect`, which distributes over a union the target
    // of a resolved `$ref` holds, and returns `true` once the run has no intersection budget left,
    // so the branch can come back as a union of its own or as `true`. Running the branches
    // again flattens a union into this one and compares what it held against the siblings, and a
    // `true` branch makes this union `true`. Every narrowing spends exact intersections, which the
    // run's budget bounds.
    if out
        .iter()
        .any(|branch| matches!(branch.kind(), SchemaKind::AnyOf(_) | SchemaKind::True))
    {
        return union(out, ctx);
    }

    // A leaf can simplify to `false` as it is built and then adds nothing to the union. No branch
    // simplifies to `true`: only the type set could, and a set grown to every type returned above,
    // because the widening that grows it reruns the union, which returns there.
    debug_assert!(
        !out.iter()
            .any(|branch| matches!(branch.kind(), SchemaKind::True)),
        "a branch accepting everything is handled before the branches are assembled"
    );
    out.retain(|branch| !matches!(branch.kind(), SchemaKind::False));

    // Zero branches accept nothing, so the union is `False`; one branch needs no `anyOf` wrapper.
    match AtLeastTwo::new(out) {
        Ok(branches) => {
            // `intersect` dispatches on the assumption that a branch is none of these.
            debug_assert!(
                branches.as_slice().iter().all(|branch| !matches!(
                    branch.kind(),
                    SchemaKind::True | SchemaKind::False | SchemaKind::AnyOf(_)
                )),
                "union branch is not in normal form"
            );
            Schema::new(SchemaKind::AnyOf(branches))
        }
        Err(mut lone) => match lone.pop() {
            Some(only) => only,
            None => Schema::falsy(),
        },
    }
}

/// Whether the node built from a window is one value, moved into `members` when it is.
fn lowers_to_value(built: Schema, members: &mut Vec<CanonicalJson>) -> bool {
    if let SchemaKind::Const(value) = built.into_kind() {
        members.push(value);
        return true;
    }
    false
}

/// Stop each string leaf excluding the values that `members` hold: the leaf and the value together
/// accept what the leaf without the exclusion and the value do. The empty string is excluded as
/// `minLength: 1`, which goes where the rest of the leaf accepts the empty string.
fn restore_excluded_members(
    strings: &mut StringLeaves,
    members: &[CanonicalJson],
    ctx: &CanonicalizationContext,
) {
    let texts: Vec<&str> = members
        .iter()
        .filter_map(|member| member.as_value().as_str())
        .collect();
    if texts.is_empty() {
        return;
    }
    let holds_empty = texts.iter().any(|text| text.is_empty());
    strings.rewrite(|leaf| {
        let before = leaf.excluded.len();
        leaf.excluded
            .retain(|value| !texts.contains(&value.as_ref()));
        let mut changed = leaf.excluded.len() != before;
        if holds_empty
            && leaf
                .lengths
                .minimum
                .as_ref()
                .is_some_and(|minimum| *minimum == BoundCardinality::from(1))
        {
            let mut widened = leaf.clone();
            widened.lengths.minimum = None;
            let matchers = StringMatchers::compile(&widened, ctx);
            if matches!(
                string_leaf_accepts_text(&widened, &matchers, "", UncheckableKeyword::Undecided),
                Verdict::Accepts
            ) {
                *leaf = widened;
                changed = true;
            }
        }
        changed
    });
}

/// Move a value in beside the windows of its own type when a one-value window says the same thing.
/// Returns `true` when it moved, so the caller drops it from the loose values.
// The arms are guarded on what has been collected and on the draft, so they cannot be enumerated.
#[allow(clippy::wildcard_enum_match_arm)]
fn lift_degenerate_member(
    strings: &mut StringLeaves,
    integers: &mut IntegerLeaves,
    numbers: &mut NumberLeaves,
    arrays: &mut ArrayLeaves,
    objects: &mut ObjectLeaves,
    member: &CanonicalJson,
    ctx: &CanonicalizationContext,
) -> bool {
    match member.as_value() {
        // `maxItems: 0` accepts the empty array and nothing else, so `{"const": []}` is that window
        // written another way.
        Value::Array(items) if items.is_empty() && !arrays.is_empty() => {
            arrays.insert(ArrayLeaf {
                lengths: LengthBounds {
                    minimum: None,
                    maximum: Some(BoundCardinality::from(0)),
                },
                distinctness: Distinctness::Unconstrained,
                prefix: Vec::new(),
                items: None,
                contains: Vec::new(),
            });
            true
        }
        // `maxProperties: 0` accepts the empty object and nothing else, so `{"const": {}}` is that
        // window written another way.
        Value::Object(map) if map.is_empty() && !objects.is_empty() => {
            objects.insert(ObjectLeaf {
                sizes: LengthBounds {
                    minimum: None,
                    maximum: Some(BoundCardinality::from(0)),
                },
                additional: None,
                required: Arc::default(),
                property_names: None,
                properties: PropertyMap::default(),
                pattern_properties: PropertyMap::default(),
                violations: Vec::new(),
            });
            true
        }
        // `maxLength: 0` accepts the empty string and nothing else, so `{"const": ""}` is that
        // window written another way.
        Value::String(text) if text.is_empty() && !strings.is_empty() => {
            strings.insert(StringLeaf {
                lengths: LengthBounds {
                    minimum: None,
                    maximum: Some(BoundCardinality::from(0)),
                },
                patterns: Vec::new(),
                excluded_patterns: Vec::new(),
                formats: Vec::new(),
                excluded_formats: Vec::new(),
                content_media_types: Vec::new(),
                content_encodings: Vec::new(),
                encoded_contents: Vec::new(),
                excluded: Vec::new(),
            });
            true
        }
        // Outside Draft 4 the value and the window accept the same instances. Draft 4 keeps the value
        // where it is: `7` there also matches `7.0`, which an `integer` window rejects.
        Value::Number(number)
            if !integers.is_empty()
                && ctx.integer_valued_numbers_are_integers()
                && BoundInteger::from_number(number).is_some() =>
        {
            let bound = BoundInteger::from_number(number).expect("checked in the guard");
            integers.insert(IntegerLeaf {
                bounds: IntegerBounds {
                    minimum: Some(bound.clone()),
                    maximum: Some(bound),
                },
                multiple_of: Divisors::default(),
                not_multiple_of: ExcludedDivisors::default(),
            });
            true
        }
        // A number window accepts every written form of its values, so the one-value window says
        // the same thing in every draft; the merge fuses it with a window it touches. A window
        // bound can hold less precision than the value, so only a window collapsing back to the
        // same constant represents it.
        // e.g.  anyOf [
        //         {"type": "number", "exclusiveMinimum": 0},
        //         {"const": 0}
        //       ]  =>  {"type": "number", "minimum": 0}
        Value::Number(number) if !numbers.is_empty() => {
            let bound = BoundNumber::new(number, true);
            let window = NumberLeaf {
                minimum: Some(bound.clone()),
                maximum: Some(bound),
                multiple_of: Divisors::default(),
                not_multiple_of: ExcludedDivisors::default(),
                excludes_integers: false,
            };
            let collapses_back = matches!(
                number_leaf(window.clone(), ctx).kind(),
                SchemaKind::Const(point) if point.as_value() == &Value::Number(number.clone())
            );
            if collapses_back {
                numbers.insert(window);
            }
            collapses_back
        }
        _ => false,
    }
}

/// Re-run `union` with a wider type set: everything collected so far goes back in, so nothing is
/// dropped. `types` grows strictly on every re-run and holds at most one bit per JSON type, which
/// bounds the recursion; the callers assert that growth.
fn rerun(
    types: JsonTypeSet,
    members: Vec<CanonicalJson>,
    groups: Vec<(JsonType, Vec<CanonicalJson>)>,
    strings: StringLeaves,
    integers: IntegerLeaves,
    numbers: NumberLeaves,
    arrays: ArrayLeaves,
    objects: Vec<ObjectLeaf>,
    symbolic_branches: Vec<Schema>,
    ctx: &CanonicalizationContext,
) -> Schema {
    let mut rest: Vec<Schema> = vec![Schema::new(SchemaKind::MultiType(types))];
    rest.push(canonicalize_value_set(members));
    rest.extend(
        groups
            .into_iter()
            .map(|(ty, values)| typed_group(ty, canonicalize_value_set(values))),
    );
    rest.extend(strings.into_iter().map(|leaf| string_leaf(leaf, ctx)));
    rest.extend(integers.into_iter().map(|leaf| integer_leaf(leaf, ctx)));
    rest.extend(numbers.into_iter().map(|leaf| number_leaf(leaf, ctx)));
    rest.extend(arrays.into_iter().map(|leaf| array_leaf(leaf, ctx)));
    rest.extend(objects.into_iter().map(|leaf| object_leaf(leaf, ctx)));
    rest.extend(symbolic_branches);
    union(rest, ctx)
}

/// Merge leaves equal in every keyword except what they require of one key, by taking the union
/// of those requirements: the key stays required only when both sides require it, and a value
/// satisfying either side's entry satisfies the union of the entries, a missing entry accepting
/// anything. Pairs are tried in order, the earliest mergeable pair first, and a merge changes only
/// the merged leaf, so after one only the pairs holding it need another try: the earlier leaves
/// against it, then the scan resumes from it. Returns whether any pair merged.
/// ```text
/// e.g.  anyOf [
///         {"type": "object", "properties": {"a": {"type": "null"}}},
///         {"type": "object", "properties": {"a": {"type": "string"}}}
///       ]  =>  {"type": "object", "properties": {"a": {"type": ["null", "string"]}}}
/// e.g.  anyOf [
///         {"type": "object", "properties": {"a": {"type": "string"}}},
///         {"type": "object", "required": ["a"]}
///       ]  =>  {"type": "object"}
/// ```
fn merge_sole_differing_keys(leaves: &mut Vec<ObjectLeaf>, ctx: &CanonicalizationContext) -> bool {
    let entered = leaves.len();
    let try_merge = |leaves: &mut Vec<ObjectLeaf>, first: usize, second: usize| -> bool {
        if leaves[first].additional.is_some() || leaves[second].additional.is_some() {
            return false;
        }
        match united_sole_key(&leaves[first], &leaves[second], ctx) {
            Some(merged) => {
                leaves[first] = merged;
                leaves.remove(second);
                true
            }
            None => false,
        }
    };
    let mut first = 0;
    while first < leaves.len() {
        let mut second = first + 1;
        while second < leaves.len() {
            if !try_merge(leaves, first, second) {
                second += 1;
                continue;
            }
            // The pairs before `first` that do not hold it failed already and still fail.
            let mut earlier = 0;
            while earlier < first {
                if try_merge(leaves, earlier, first) {
                    first = earlier;
                    earlier = 0;
                } else {
                    earlier += 1;
                }
            }
            second = first + 1;
        }
        first += 1;
    }
    leaves.len() < entered
}

/// The one leaf `left` and `right` describe together, when they differ only in what they require
/// of one key.
fn united_sole_key(
    left: &ObjectLeaf,
    right: &ObjectLeaf,
    ctx: &CanonicalizationContext,
) -> Option<ObjectLeaf> {
    if left.sizes != right.sizes
        || left.property_names != right.property_names
        || left.pattern_properties != right.pattern_properties
        // Merging with unequal violation lists would silently drop one side's constraint: with
        // equal lists the merge distributes, `(A and v) or (B and v) = (A or B) and v`.
        || left.violations != right.violations
    {
        return None;
    }
    let key = Arc::clone(sole_differing_key(left, right)?);
    let required = if left.required.contains(&key) {
        if right.required.contains(&key) {
            left.required.clone()
        } else {
            right.required.clone()
        }
    } else {
        left.required.clone()
    };
    let united_entry = match (left.properties.get(&key), right.properties.get(&key)) {
        (Some(first), Some(second)) => {
            let schema = if first == second {
                first.clone()
            } else {
                union(vec![first.clone(), second.clone()], ctx)
            };
            if matches!(schema.kind(), SchemaKind::True) {
                None
            } else {
                Some(schema)
            }
        }
        // A side without an entry accepts anything at the key, so the union does too.
        _ => None,
    };
    let mut properties = left.properties.clone();
    properties.remove(&key);
    if let Some(schema) = united_entry {
        properties.insert(Arc::clone(&key), schema);
    }
    Some(ObjectLeaf {
        sizes: left.sizes.clone(),
        required,
        property_names: left.property_names.clone(),
        properties,
        pattern_properties: left.pattern_properties.clone(),
        additional: None,
        violations: left.violations.clone(),
    })
}

/// The single key whose required status or property entry separates the two leaves.
fn sole_differing_key<'leaf>(
    left: &'leaf ObjectLeaf,
    right: &'leaf ObjectLeaf,
) -> Option<&'leaf Arc<str>> {
    let mut differing = differing_keys(left, right);
    let key = differing.next()?;
    differing.all(|other| other == key).then_some(key)
}

/// The keys whose required status or property entry separates the two leaves. A key separated by
/// both comes twice.
fn differing_keys<'leaf>(
    left: &'leaf ObjectLeaf,
    right: &'leaf ObjectLeaf,
) -> impl Iterator<Item = &'leaf Arc<str>> {
    let required = |leaf: &'leaf ObjectLeaf| leaf.required.iter().map(|key| (key, ()));
    keys_apart(required(left), required(right))
        .chain(keys_apart(left.properties.iter(), right.properties.iter()))
}

/// The keys that one of two sorted key lists lacks or holds with another value.
fn keys_apart<'leaf, T: PartialEq>(
    left: impl Iterator<Item = (&'leaf Arc<str>, T)>,
    right: impl Iterator<Item = (&'leaf Arc<str>, T)>,
) -> impl Iterator<Item = &'leaf Arc<str>> {
    let (mut left, mut right) = (left.peekable(), right.peekable());
    std::iter::from_fn(move || loop {
        let order = match (left.peek(), right.peek()) {
            (Some((left, _)), Some((right, _))) => left.cmp(right),
            (Some(_), None) => Ordering::Less,
            (None, Some(_)) => Ordering::Greater,
            (None, None) => return None,
        };
        match order {
            Ordering::Less => return left.next().map(|(key, _)| key),
            Ordering::Greater => return right.next().map(|(key, _)| key),
            Ordering::Equal => {
                let ((key, left), (_, right)) = (left.next()?, right.next()?);
                if left != right {
                    return Some(key);
                }
            }
        }
    })
}

/// Whether each leaf is one shared leaf narrowed at a key of its own. No pass shrinks such leaves:
/// an object that breaks the narrowing of every other leaf and keeps this one's matches this leaf
/// alone.
/// ```text
/// e.g.  anyOf [
///         {"type": "object", "required": ["b", "c"], "properties": {"a": false}},
///         {"type": "object", "required": ["b", "c"], "properties": {"b": {"type": "null"}}},
///         {"type": "object", "required": ["b", "c"], "properties": {"c": {"type": "null"}}}
///       ]  =>  unchanged: {"a": 0, "b": null, "c": 0} matches the second branch alone
/// ```
fn each_leaf_narrows_its_own_key(leaves: &[ObjectLeaf], ctx: &CanonicalizationContext) -> bool {
    let [first, second, ..] = leaves else {
        return false;
    };
    if !leaves.iter().all(|leaf| {
        leaf.violations.is_empty()
            && leaf.sizes == first.sizes
            && leaf.property_names == first.property_names
            && leaf.pattern_properties == first.pattern_properties
            && leaf.additional == first.additional
    }) {
        return false;
    }
    // Two such leaves differ at the two keys they narrow. A key comes twice at most, so a fifth
    // one means a third key.
    let mut apart: Vec<_> = differing_keys(first, second).take(5).collect();
    apart.sort_unstable();
    apart.dedup();
    apart.len() == 2
        && apart
            .into_iter()
            .any(|key| each_leaf_narrows(leaves, &with_key_of(first, second, key), ctx))
}

/// Whether each leaf is `shared` narrowed at a key of its own.
fn each_leaf_narrows(
    leaves: &[ObjectLeaf],
    shared: &ObjectLeaf,
    ctx: &CanonicalizationContext,
) -> bool {
    let mut named: AHashSet<&str> = AHashSet::with_capacity(shared.properties.len());
    if !leaves.iter().all(|leaf| {
        sole_differing_key(leaf, shared)
            .is_some_and(|key| named.insert(key) && narrows_at(leaf, shared, key, ctx))
    }) {
        return false;
    }
    named.extend(
        shared
            .properties
            .keys()
            .chain(shared.required.iter())
            .map(AsRef::as_ref),
    );
    // The object names every key at most, and takes more of them to reach a minimum.
    shared
        .effective_maximum()
        .is_none_or(|maximum| BoundCardinality::from(named.len() as u64) <= maximum)
        && (shared.sizes.minimum.is_none()
            || (shared.additional.is_none() && shared.property_names.is_none()))
}

/// `leaf` with what `other` says about `key`.
fn with_key_of(leaf: &ObjectLeaf, other: &ObjectLeaf, key: &Arc<str>) -> ObjectLeaf {
    let mut leaf = leaf.clone();
    match other.properties.get(key) {
        Some(entry) => {
            leaf.properties.insert(Arc::clone(key), entry.clone());
        }
        None => {
            leaf.properties.remove(key);
        }
    }
    match (
        leaf.required.binary_search(key),
        other.required.binary_search(key),
    ) {
        (Ok(position), Err(_)) => leaf.required = without_key(&leaf.required, position),
        (Err(position), Ok(_)) => leaf.required = with_key(&leaf.required, position, key),
        _ => {}
    }
    leaf
}

/// Whether `leaf`, differing from `shared` at `key` alone, accepts only what `shared` does there,
/// with a value of its own left on both sides of the narrowing.
fn narrows_at(
    leaf: &ObjectLeaf,
    shared: &ObjectLeaf,
    key: &Arc<str>,
    ctx: &CanonicalizationContext,
) -> bool {
    let requires = |leaf: &ObjectLeaf| leaf.required.binary_search(key).is_ok();
    if requires(shared) && !requires(leaf) {
        return false;
    }
    let own = key_schema(leaf, key, ctx);
    let wider = key_schema(shared, key, ctx);
    if matches!(own.kind(), SchemaKind::False) {
        return holds_a_value(&wider, ctx);
    }
    if own == wider {
        return requires(leaf) && !requires(shared);
    }
    // The widening pass compares entries as written, without reading `$ref` targets. An entry that
    // is narrower only through a target is not one it leaves alone. The other passes do read targets,
    // and through them an entry written narrower may accept every value of the shared one.
    let written = ctx.reading_no_targets();
    holds_exactly(written, || {
        intersect(own.clone(), wider.clone(), written) == own
    }) && holds_exactly(ctx, || intersect(wider.clone(), own, ctx) != wider)
}

/// Whether the schema accepts some value, as far as its own form or that of its target says. Any
/// other symbolic kind may name nothing.
fn holds_a_value(schema: &Schema, ctx: &CanonicalizationContext) -> bool {
    if let SchemaKind::Reference(uri) = schema.kind() {
        return ctx.definition(uri).is_some_and(holds_a_written_value);
    }
    holds_a_written_value(schema)
}

/// Whether the schema accepts some value, as far as its own form says. A symbolic kind may name
/// nothing.
fn holds_a_written_value(schema: &Schema) -> bool {
    match schema.kind() {
        SchemaKind::AnyOf(branches) => branches.as_slice().iter().any(holds_a_written_value),
        SchemaKind::False
        | SchemaKind::Not(_)
        | SchemaKind::AllOf(_)
        | SchemaKind::OneOf(_)
        | SchemaKind::Reference(_)
        | SchemaKind::Raw(_) => false,
        SchemaKind::True
        | SchemaKind::MultiType(_)
        | SchemaKind::TypedGroup { .. }
        | SchemaKind::String(_)
        | SchemaKind::Integer(_)
        | SchemaKind::Number(_)
        | SchemaKind::Array(_)
        | SchemaKind::Object(_)
        | SchemaKind::Const(_)
        | SchemaKind::Enum(_) => true,
    }
}

/// Collapse the leaves to the bare object type when together they accept every object: no leaf is
/// redundant on its own, but splitting the unconstrained object by each key any leaf mentions
/// lands every piece inside some leaf.
/// ```text
/// e.g.  anyOf [
///         {"type": "object", "properties": {"a": false}},
///         {"type": "object", "properties": {"b": {"type": "null"}}},
///         {"type": "object", "minProperties": 2}
///       ]  =>  {"type": "object"}    (with `a`: a non-null `b` makes two properties,
///                                     a null or missing `b` fits the second branch)
/// ```
fn collapse_object_leaves_covering_domain(
    leaves: &mut Vec<ObjectLeaf>,
    cache: &mut Vec<PackedLeaf>,
    ctx: &CanonicalizationContext,
) -> bool {
    if leaves.len() < 2 {
        return false;
    }
    // The split ends on the piece that rejects every key, which is the empty object: a leaf takes
    // it when it requires none, its size window reaches zero, and no violation asks for one. Leaves
    // that all reject it cover no domain.
    if !leaves.iter().any(|leaf| {
        leaf.required.is_empty()
            && leaf.violations.is_empty()
            && leaf.sizes.contains(&BoundCardinality::from(0))
    }) {
        return false;
    }
    let mut keys: Vec<Arc<str>> = leaves
        .iter()
        .flat_map(|leaf| leaf.required.iter().chain(leaf.properties.keys()).cloned())
        .collect();
    keys.sort();
    keys.dedup();
    let piece = ObjectLeaf {
        sizes: LengthBounds::default(),
        required: Arc::default(),
        property_names: None,
        properties: PropertyMap::default(),
        pattern_properties: PropertyMap::default(),
        additional: None,
        // Coverage goes through `containment::covers` (intersect plus structural equality), so a
        // leaf with violations never falsely covers a piece without them.
        violations: Vec::new(),
    };
    let packed = packed_leaves(leaves, cache, ctx);
    if !holds_exactly(ctx, || {
        split_piece_is_covered(piece.clone(), &packed, &keys, ctx)
    }) {
        return false;
    }
    leaves.clear();
    leaves.push(piece);
    true
}

/// Branches a union needs before a value scan pays for itself.
const VALUE_SCAN_MIN_BRANCHES: usize = 8;

/// Whether the branch takes a value none of its siblings do. A leaf holding a `$ref` this run
/// cannot read builds no candidate, which returns `false` and leaves the walks to decide.
fn holds_a_value_the_siblings_miss(
    packed: &Schema,
    leaves: &[ObjectLeaf],
    index: usize,
    ctx: &CanonicalizationContext,
) -> bool {
    candidates::search(
        packed,
        &|uri| ctx.definition(uri),
        candidates::DEPTH,
        candidates::Keys::Required,
        &Cell::new(candidates::NODES),
        ctx,
        &mut |candidate| {
            let Value::Object(map) = candidate else {
                return ControlFlow::Continue(());
            };
            if object_leaf_accepts(&leaves[index], &map, NumberForm::Both, ctx) == Verdict::Accepts
                && leaves.iter().enumerate().all(|(sibling, leaf)| {
                    sibling == index
                        || object_leaf_accepts(leaf, &map, NumberForm::Both, ctx)
                            == Verdict::Rejects
                })
            {
                return ControlFlow::Break(());
            }
            ControlFlow::Continue(())
        },
    )
    .is_break()
}

/// An object leaf beside the node packing it gave, when it has one.
#[derive(Default)]
struct PackedLeaf {
    leaf: ObjectLeaf,
    node: Option<Schema>,
}

/// Pack every leaf into a node once. The coverage walk below tests one node against the same set of
/// leaves at every step of a split, and packing makes a full copy of the property map.
///
/// A leaf equal to one `cache` holds takes its node: the passes run under one context, where packing
/// a leaf always gives the same node. They keep the leaves in order and drop at most one, so an
/// unchanged leaf sits at its old index or one past its new one.
fn packed_leaves(
    leaves: &[ObjectLeaf],
    cache: &mut Vec<PackedLeaf>,
    ctx: &CanonicalizationContext,
) -> Vec<Schema> {
    let fresh: Vec<PackedLeaf> = leaves
        .iter()
        .enumerate()
        .map(|(index, leaf)| {
            cache
                .iter_mut()
                .skip(index)
                .take(2)
                .find(|entry| entry.node.is_some() && entry.leaf == *leaf)
                .map_or_else(
                    || PackedLeaf {
                        leaf: leaf.clone(),
                        node: Some(object_leaf(leaf.clone(), ctx)),
                    },
                    mem::take,
                )
        })
        .collect();
    let packed = fresh
        .iter()
        .filter_map(|entry| entry.node.clone())
        .collect();
    *cache = fresh;
    packed
}

/// The packed leaves other than `index`.
fn siblings_of(packed: &[Schema], index: usize) -> Vec<Schema> {
    packed
        .iter()
        .enumerate()
        .filter(|(sibling, _)| *sibling != index)
        .map(|(_, schema)| schema.clone())
        .collect()
}

/// The keys the leaves name, sorted, each beside the one leaf naming it when no other does. Keys on
/// which the leaves agree are left out.
fn named_keys(leaves: &[ObjectLeaf]) -> Vec<(Arc<str>, Option<usize>)> {
    let mut named: Vec<(&Arc<str>, Option<usize>)> = leaves
        .iter()
        .enumerate()
        .flat_map(|(index, leaf)| {
            leaf.required
                .iter()
                .chain(leaf.properties.keys())
                .map(move |key| (key, Some(index)))
        })
        .collect();
    named.sort_unstable();
    named.dedup_by(|next, kept| {
        let repeated = next.0 == kept.0;
        if repeated && next.1 != kept.1 {
            kept.1 = None;
        }
        repeated
    });
    let may_agree = leaves.iter().all(containment::is_plain);
    named
        .into_iter()
        .filter(|(key, _)| !(may_agree && agree_on_key(leaves, key)))
        .map(|(key, sole)| (Arc::clone(key), sole))
        .collect()
}

/// Whether every leaf has the same entry for the key. Among plain objects such a key decides
/// nothing: an object that holds it fits the same leaves as one holding an unnamed key instead,
/// apart from leaves that require it.
/// ```text
/// e.g.  anyOf [
///         {"type": "object", "required": ["a"], "properties": {"c": {"type": "null"}}},
///         {"type": "object", "required": ["b"], "properties": {"c": {"type": "null"}}}
///       ]  =>  the leaves agree on "c"
/// ```
fn agree_on_key(leaves: &[ObjectLeaf], key: &str) -> bool {
    let mut entries = leaves.iter().map(|leaf| leaf.properties.get(key));
    let first = entries.next().flatten();
    first.is_some() && entries.all(|entry| entry == first)
}

/// Every key the leaves other than `index` name, sorted and deduplicated.
fn keys_beside(named: &[(Arc<str>, Option<usize>)], index: usize) -> Vec<Arc<str>> {
    named
        .iter()
        .filter(|(_, sole)| *sole != Some(index))
        .map(|(key, _)| Arc::clone(key))
        .collect()
}

/// Whether some leaf accepts the whole piece, or both halves of a key-presence split do
/// recursively.
fn split_piece_is_covered(
    piece: ObjectLeaf,
    leaves: &[Schema],
    keys: &[Arc<str>],
    ctx: &CanonicalizationContext,
) -> bool {
    // The split ends on the piece holding every key, and when no leaf can accept that one, every
    // piece on the way to it is uncovered too: the walk would read each leaf at each key to get there.
    if every_leaf_misses_the_piece_holding_every_key(&piece, leaves, keys, ctx) {
        return false;
    }
    split_piece_is_covered_by_halves(piece, leaves, keys, ctx)
}

/// Whether the piece, made to hold every key it does not exclude, accepts some object while no leaf
/// accepts every object it does: each leaf constrains the value at a key the piece holds and leaves
/// free.
/// ```text
/// e.g.  the piece {"type": "object", "properties": {"p0": {"type": "integer"}}} split by `p1`, `p2`
///       against the leaves
///         {"type": "object", "properties": {"p1": {"type": "integer"}}},
///         {"type": "object", "properties": {"p2": {"type": "integer"}}}
///       =>  every leaf misses {"p0": 0, "p1": "x", "p2": "x"}
/// ```
fn every_leaf_misses_the_piece_holding_every_key(
    piece: &ObjectLeaf,
    leaves: &[Schema],
    keys: &[Arc<str>],
    ctx: &CanonicalizationContext,
) -> bool {
    debug_assert!(
        keys.windows(2).all(|pair| pair[0] < pair[1]),
        "the split keys are sorted and deduplicated"
    );
    let mut holding = piece.clone();
    let added: Vec<&Arc<str>> = keys
        .iter()
        .filter(|key| {
            !matches!(
                holding.properties.get(key).map(Schema::kind),
                Some(SchemaKind::False)
            ) && holding.required.binary_search(key).is_err()
        })
        .collect();
    if !added.is_empty() {
        let mut required = holding.required.to_vec();
        required.extend(added.into_iter().cloned());
        required.sort();
        holding.required = required.into();
    }
    let every_leaf_misses = leaves.iter().all(|leaf| match leaf.kind() {
        SchemaKind::Object(leaf) => keys_narrowed_by(leaf.get(), &holding, ctx).next().is_some(),
        SchemaKind::False => true,
        // Read off the property maps alone; a leaf packed into anything else may accept it.
        SchemaKind::MultiType(_)
        | SchemaKind::TypedGroup { .. }
        | SchemaKind::String(_)
        | SchemaKind::Integer(_)
        | SchemaKind::Number(_)
        | SchemaKind::Array(_)
        | SchemaKind::Const(_)
        | SchemaKind::Enum(_)
        | SchemaKind::Not(_)
        | SchemaKind::AllOf(_)
        | SchemaKind::AnyOf(_)
        | SchemaKind::OneOf(_)
        | SchemaKind::Reference(_)
        | SchemaKind::True
        | SchemaKind::Raw(_) => false,
    });
    // A piece accepting nothing is covered by any leaf.
    every_leaf_misses && !matches!(object_leaf(holding, ctx).kind(), SchemaKind::False)
}

/// Whether the schema rejects at least one value, read off its kind alone. Symbolic kinds return
/// `false`: what they reject depends on what they name.
fn rejects_some_value(schema: &Schema) -> bool {
    match schema.kind() {
        SchemaKind::False
        | SchemaKind::MultiType(_)
        | SchemaKind::TypedGroup { .. }
        | SchemaKind::String(_)
        | SchemaKind::Integer(_)
        | SchemaKind::Number(_)
        | SchemaKind::Array(_)
        | SchemaKind::Object(_)
        | SchemaKind::Const(_)
        | SchemaKind::Enum(_) => true,
        SchemaKind::Not(_)
        | SchemaKind::AllOf(_)
        | SchemaKind::AnyOf(_)
        | SchemaKind::OneOf(_)
        | SchemaKind::Reference(_)
        | SchemaKind::True
        | SchemaKind::Raw(_) => false,
    }
}

/// [`split_piece_is_covered`] past its shortcut. The key list shrinks with each split, which bounds
/// the recursion.
fn split_piece_is_covered_by_halves(
    piece: ObjectLeaf,
    leaves: &[Schema],
    keys: &[Arc<str>],
    ctx: &CanonicalizationContext,
) -> bool {
    debug_assert!(
        keys.windows(2).all(|pair| pair[0] < pair[1]),
        "the split keys are sorted and deduplicated"
    );
    // Out of allowance no leaf reads as covering a piece, and the callers take no answer at all.
    if ctx.outgrew_distribution() {
        return false;
    }
    let schema = object_leaf(piece.clone(), ctx);
    if matches!(schema.kind(), SchemaKind::False) {
        return true;
    }
    let mut any_within_reach = false;
    for leaf in leaves {
        if !piece_requires_every_key_of(&schema, leaf) {
            continue;
        }
        any_within_reach = true;
        if containment::covers_piece(leaf, &schema, ctx) {
            return true;
        }
    }
    // Excluding a key leaves the required list unchanged, so a leaf out of reach here stays out of
    // reach for every piece down the chain of missing halves. That chain runs out of keys while
    // uncovered and, when excluding cannot empty a piece, still accepts something, so it returns
    // `false`, and one `false` decides the `&&` below.
    if !any_within_reach && excluding_keys_keeps_the_piece(&piece, keys) {
        return false;
    }
    let Some((key, rest)) = keys.split_first() else {
        return false;
    };
    let mut holding = piece.clone();
    if let Err(position) = holding.required.binary_search(key) {
        holding.required = with_key(&holding.required, position, key);
    }
    let mut missing = piece;
    missing.properties.insert(Arc::clone(key), Schema::falsy());
    split_piece_is_covered_by_halves(holding, leaves, rest, ctx)
        && split_piece_is_covered_by_halves(missing, leaves, rest, ctx)
}

/// Whether the piece requires every key the leaf does, both already packed by [`object_leaf`].
///
/// A leaf failing this cannot accept the piece: the intersection unions the two required lists and
/// packing never touches that list, so a key only the leaf requires survives into the result and
/// tells the two apart. Deciding it reads the required lists alone, where the intersection would
/// merge the property maps - the expensive part, as a piece holds one entry per split key.
fn piece_requires_every_key_of(piece: &Schema, leaf: &Schema) -> bool {
    let (SchemaKind::Object(piece_leaf), SchemaKind::Object(other)) = (piece.kind(), leaf.kind())
    else {
        return true;
    };
    let piece_required = &piece_leaf.get().required;
    other
        .get()
        .required
        .iter()
        .all(|key| piece_required.binary_search(key).is_ok())
}

/// [`piece_requires_every_key_of`] for the routines holding leaves rather than packed nodes.
fn requires_every_key_of(piece: &ObjectLeaf, leaf: &ObjectLeaf) -> bool {
    leaf.required
        .iter()
        .all(|key| piece.required.binary_search(key).is_ok())
}

/// The keys at which `outer` rejects a value that `inner` accepts there. An object cut from `inner`
/// that still accepts such a value has objects `outer` rejects, so `outer` does not cover it. Reads
/// the entries alone, where deciding it by intersection would merge both property maps.
/// ```text
/// e.g.  outer {"properties": {"a": false, "b": {"type": "string"}}}
///       inner {"properties": {"b": {"const": "x"}, "c": {"type": "null"}}}
///       =>  "a": `inner` accepts any value there, and `outer` accepts each value `inner` does at "b"
/// ```
fn keys_narrowed_by<'leaf>(
    outer: &'leaf ObjectLeaf,
    inner: &'leaf ObjectLeaf,
    ctx: &'leaf CanonicalizationContext,
) -> impl Iterator<Item = &'leaf Arc<str>> {
    // Required keys filling `maxProperties` leave no room for a value at another key. One more slot
    // is for a key the caller makes required.
    let has_room = inner
        .effective_maximum()
        .is_none_or(|maximum| BoundCardinality::from(inner.required.len() as u64 + 2) <= maximum);
    // Any of these may narrow a key that `inner` does not name.
    let entries_say_it_all = inner.additional.is_none()
        && inner.property_names.is_none()
        && inner.pattern_properties.is_empty()
        && inner.violations.is_empty();
    outer
        .properties
        .iter()
        .filter(move |(key, entry)| {
            (has_room || inner.required.binary_search(key).is_ok())
                && match inner.properties.get(key) {
                    Some(own) => {
                        own != *entry
                            && holds_exactly(ctx, || {
                                // A pass may have widened the entry past a pattern matching the key.
                                let mut named =
                                    PropertyMap::from_iter([((*key).clone(), own.clone())]);
                                merge_matching_patterns(
                                    &mut named,
                                    &inner.pattern_properties,
                                    key,
                                    ctx,
                                );
                                named.get(key).is_some_and(|own| {
                                    intersect(own.clone(), (*entry).clone(), ctx) != *own
                                })
                            })
                    }
                    None => entries_say_it_all && rejects_some_value(entry),
                }
        })
        .map(|(key, _)| key)
}

/// Whether excluding any of these keys leaves the piece saying the same thing about its required
/// list and still accepting something. `propertyNames`, `additionalProperties`, `patternProperties`
/// or `maxProperties` read the key set as a whole, so under any of them an excluded key reaches
/// further than the entry it adds; and excluding a key the piece requires empties it outright.
fn excluding_keys_keeps_the_piece(piece: &ObjectLeaf, keys: &[Arc<str>]) -> bool {
    piece.property_names.is_none()
        && piece.additional.is_none()
        && piece.pattern_properties.is_empty()
        && piece.sizes.maximum.is_none()
        && piece
            .required
            .iter()
            .all(|key| keys.binary_search(key).is_err())
}

/// Drop a size bound when the region it excludes - the leaf's other keywords beyond the bound - is
/// jointly covered by the siblings, so the wider window accepts nothing new.
/// ```text
/// e.g.  anyOf [
///         {"type": "object", "properties": {"a": false}},
///         {"type": "object", "properties": {"b": {"type": "null"}}},
///         {"type": "object", "minProperties": 2, "maxProperties": 2}
///       ]  =>  anyOf [..., {"type": "object", "maxProperties": 2}]
///              (a lone property either is not `a` or leaves `b` missing)
/// ```
fn widen_size_window_covered_by_siblings(
    leaves: &mut [ObjectLeaf],
    cache: &mut Vec<PackedLeaf>,
    ctx: &CanonicalizationContext,
) -> bool {
    let packed = packed_leaves(leaves, cache, ctx);
    let named = named_keys(leaves);
    for (index, leaf) in leaves.iter_mut().enumerate() {
        let Some(rays) = negate::length_windows(&leaf.sizes) else {
            continue;
        };
        if rays.is_empty() {
            continue;
        }
        let siblings = siblings_of(&packed, index);
        let keys = keys_beside(&named, index);
        for ray in rays {
            let drops_minimum = ray.minimum.is_none();
            let mut piece = leaf.clone();
            piece.sizes = ray;
            if holds_exactly(ctx, || split_piece_is_covered(piece, &siblings, &keys, ctx)) {
                if drops_minimum {
                    leaf.sizes.minimum = None;
                } else {
                    leaf.sizes.maximum = None;
                }
                return true;
            }
        }
    }
    false
}

/// Drop a branch its siblings jointly accept: some sibling covers it whole, or splitting it - by
/// the keys the siblings mention, and by a sibling's size window - lands every piece inside one.
/// ```text
/// e.g.  anyOf [
///         {"type": "object", "properties": {"a": {"type": "null"}}},
///         {"type": "object", "minProperties": 2, "properties": {"a": {"type": "null"}}}
///       ]  =>  {"type": "object", "properties": {"a": {"type": "null"}}}
/// e.g.  anyOf [
///         {"type": "object", "required": ["a", "b"]},
///         {"type": "object", "minProperties": 3, "properties": {"a": false}},
///         {"type": "object", "minProperties": 3, "required": ["b"]}
///       ]  =>  the third branch dissolves: with `a` it fits the first, without `a` the second
/// ```
fn drop_object_branch_covered_by_siblings(
    leaves: &mut Vec<ObjectLeaf>,
    cache: &mut Vec<PackedLeaf>,
    ctx: &CanonicalizationContext,
) -> bool {
    let packed = packed_leaves(leaves, cache, ctx);
    let named = named_keys(leaves);
    for index in 0..leaves.len() {
        let siblings = siblings_of(&packed, index);
        // Siblings sharing no value with the branch cover no part of it, and every piece the walks
        // below cut out is part of it.
        if holds_exactly(ctx, || {
            siblings.iter().all(|sibling| {
                matches!(
                    intersect(packed[index].clone(), sibling.clone(), ctx).kind(),
                    SchemaKind::False
                )
            })
        }) {
            continue;
        }
        // A value this branch takes and no sibling takes decides every question below: the piece
        // holding it is part of the branch, and no split cuts it out. Worth looking for only
        // where the splits cost more than the search, which is more than a few branches.
        if leaves.len() >= VALUE_SCAN_MIN_BRANCHES
            && holds_a_value_the_siblings_miss(&packed[index], leaves, index, ctx)
        {
            continue;
        }
        let keys = keys_beside(&named, index);
        if holds_exactly(ctx, || {
            split_piece_is_covered(leaves[index].clone(), &siblings, &keys, ctx)
        }) {
            leaves.remove(index);
            return true;
        }
        // A sibling's size window also splits the branch: the parts inside the window and on the
        // rays outside it partition it, and each part must be covered on its own.
        // e.g.  anyOf [
        //         {"type": "object", "required": ["a"], "properties": {"a": {"type": "string"}}},
        //         {"type": "object", "maxProperties": 1, "required": ["a"]},
        //         {"type": "object", "minProperties": 2, "properties": {"a": {"type": "string"}}}
        //       ]  =>  the first branch dissolves: at one key the entry says nothing beside the
        //              filled slots, above that the third branch holds it
        for divider in 0..leaves.len() {
            if divider == index {
                continue;
            }
            let Some(mut windows) = negate::length_windows(&leaves[divider].sizes) else {
                continue;
            };
            if windows.is_empty() {
                continue;
            }
            windows.push(leaves[divider].sizes.clone());
            let all_covered = holds_exactly(ctx, || {
                windows.iter().all(|window| {
                    let mut piece = leaves[index].clone();
                    piece.sizes = LengthBounds {
                        minimum: tighter(
                            piece.sizes.minimum.take(),
                            window.minimum.clone(),
                            Ord::max,
                        ),
                        maximum: tighter(
                            piece.sizes.maximum.take(),
                            window.maximum.clone(),
                            Ord::min,
                        ),
                    };
                    split_piece_is_covered(piece, &siblings, &keys, ctx)
                })
            });
            if all_covered {
                leaves.remove(index);
                return true;
            }
        }
    }
    false
}

/// Drop a required key when the objects its absence would let in - those the rest of the leaf
/// accepts while missing the key - are covered by a sibling branch. That gained set is the leaf
/// with the key un-required and its entry pinned to `False`; a sibling covers it when intersecting
/// changes nothing. The bare drop goes first; when it accepts too much, the `minProperties` the
/// required count implied is kept explicit and only the key leaves `required`. One weakening per
/// call, so the caller re-merges before the next.
/// ```text
/// e.g.  anyOf [
///         {"type": "object", "properties": {"a": {"type": "string"}}},
///         {"type": "object", "required": ["a", "b"]}
///       ]  =>  anyOf [
///         {"type": "object", "properties": {"a": {"type": "string"}}},
///         {"type": "object", "required": ["b"]}
///       ]
/// e.g.  anyOf [
///         {"type": "object", "required": ["a", "b"]},
///         {"type": "object", "minProperties": 2, "properties": {"a": false}}
///       ]  =>  anyOf [
///         {"type": "object", "minProperties": 2, "properties": {"a": false}},
///         {"type": "object", "minProperties": 2, "required": ["b"]}
///       ]
/// e.g.  anyOf [
///         {"type": "object", "required": ["a", "b"]},
///         {"type": "object", "properties": {"a": {"type": "string"}}, "required": ["c"]}
///       ]  =>  unchanged: an object missing `a` and `c` while holding `b` fits neither branch
/// ```
fn drop_required_covered_by_sibling(
    leaves: &mut [ObjectLeaf],
    ctx: &CanonicalizationContext,
) -> bool {
    for index in 0..leaves.len() {
        if leaves[index].additional.is_some() {
            continue;
        }
        // Which siblings may cover a weakened leaf reads the key lists alone, and dropping a
        // required key changes them only at that key, so each pair is read once rather than per
        // key: a sibling comes with the one key whose drop it waits for, if any.
        let reachable: Vec<(usize, Option<Arc<str>>)> = (0..leaves.len())
            .filter(|&sibling| sibling != index)
            .filter(|&sibling| requires_every_key_of(&leaves[index], &leaves[sibling]))
            .filter_map(|sibling| {
                let mut blocking = keys_narrowed_by(&leaves[sibling], &leaves[index], ctx);
                let first = blocking.next().cloned();
                // Two keys rule the sibling out whichever one is dropped.
                blocking.next().is_none().then_some((sibling, first))
            })
            .collect();
        for key_index in 0..leaves[index].required.len() {
            let implied_minimum = BoundCardinality::from(leaves[index].required.len() as u64);
            let key = Arc::clone(&leaves[index].required[key_index]);
            // Siblings ruled out by their key lists alone, before the weakened leaf is built: most
            // pairs end here, and building it costs a copy of the leaf per key.
            let candidates: Vec<usize> = reachable
                .iter()
                .filter(|(sibling, blocking)| {
                    leaves[*sibling].required.binary_search(&key).is_err()
                        && blocking.as_ref().is_none_or(|blocking| *blocking == key)
                })
                .map(|(sibling, _)| *sibling)
                .collect();
            if candidates.is_empty() {
                continue;
            }
            for keep_minimum in [false, true] {
                // An explicit minimum survives the bare drop, so the fallback adds nothing.
                if keep_minimum && leaves[index].sizes.minimum.is_some() {
                    break;
                }
                let mut weakened = leaves[index].clone();
                weakened.required = without_key(&weakened.required, key_index);
                if keep_minimum {
                    weakened.sizes.minimum = Some(implied_minimum.clone());
                }
                let mut gained = weakened.clone();
                gained.properties.insert(Arc::clone(&key), Schema::falsy());
                let gained = object_leaf(gained, ctx);
                // An empty gained set means the two forms tie, and the constructor's
                // required form stays; rewriting here would depend on the route taken.
                if matches!(gained.kind(), SchemaKind::False) {
                    continue;
                }
                // Probed one sibling at a time: a sibling whose intersection this run could only
                // approximate says nothing, and wrapping the whole search in one probe would let
                // it bury a later sibling that covers exactly.
                let covered = candidates.iter().any(|&sibling| {
                    holds_exactly(ctx, || {
                        intersect(
                            gained.clone(),
                            object_leaf(leaves[sibling].clone(), ctx),
                            ctx,
                        ) == gained
                    })
                });
                if covered {
                    leaves[index] = weakened;
                    return true;
                }
            }
        }
    }
    false
}

/// Drop a size bound when the slice of counts it excludes - the leaf clipped to the other side of
/// the bound - is covered by a sibling branch. An empty slice is a tie between forms left to the
/// constructor, as with the required drops. One weakening per call.
/// ```text
/// e.g.  anyOf [
///         {"type": "object", "properties": {"a": false}},
///         {"type": "object", "minProperties": 2, "required": ["b"]}
///       ]  =>  anyOf [
///         {"type": "object", "properties": {"a": false}},
///         {"type": "object", "required": ["b"]}
///       ]
/// ```
fn drop_size_bound_covered_by_sibling(
    leaves: &mut [ObjectLeaf],
    ctx: &CanonicalizationContext,
) -> bool {
    for index in 0..leaves.len() {
        let slice_covered = |slice: ObjectLeaf, leaves: &[ObjectLeaf]| {
            let candidates: Vec<usize> = (0..leaves.len())
                .filter(|&sibling| sibling != index)
                .filter(|&sibling| {
                    keys_narrowed_by(&leaves[sibling], &slice, ctx)
                        .next()
                        .is_none()
                })
                .collect();
            if candidates.is_empty() {
                return false;
            }
            let Some(slice) = computed_exactly(ctx, || object_leaf(slice, ctx))
                .filter(|slice| !matches!(slice.kind(), SchemaKind::False))
            else {
                return false;
            };
            // Probed one sibling at a time: a sibling whose intersection this run could only
            // approximate says nothing, and wrapping the whole search in one probe would let it
            // bury a later sibling that covers exactly.
            candidates.into_iter().any(|sibling| {
                holds_exactly(ctx, || {
                    intersect(
                        slice.clone(),
                        object_leaf(leaves[sibling].clone(), ctx),
                        ctx,
                    ) == slice
                })
            })
        };
        if let Some(below_minimum) = leaves[index]
            .sizes
            .minimum
            .as_ref()
            .and_then(|minimum| minimum.clone().checked_decrement())
        {
            let mut slice = leaves[index].clone();
            slice.sizes.minimum = None;
            slice.sizes.maximum = Some(below_minimum);
            if slice_covered(slice, leaves) {
                leaves[index].sizes.minimum = None;
                return true;
            }
        }
        if let Some(above_maximum) = leaves[index]
            .sizes
            .maximum
            .as_ref()
            .and_then(|maximum| maximum.clone().checked_increment())
        {
            let mut slice = leaves[index].clone();
            slice.sizes.minimum = Some(above_maximum.clone());
            slice.sizes.maximum = None;
            if slice_covered(slice, leaves) {
                leaves[index].sizes.maximum = None;
                return true;
            }
            // A `maxProperties` the required keys fill makes every other entry a no-op on this
            // leaf, so the leaf may adopt a sibling's entries for free and drop the bound when that
            // sibling holds the slice above it.
            let slots_filled =
                leaves[index].sizes.maximum.as_ref() == Some(&leaves[index].required_count());
            if !slots_filled {
                continue;
            }
            for sibling in (0..leaves.len()).filter(|&sibling| sibling != index) {
                let mut enriched = leaves[index].clone();
                enriched.sizes.maximum = None;
                for (key, entry) in &leaves[sibling].properties {
                    if enriched.required.binary_search(key).is_err() {
                        enriched
                            .properties
                            .or_insert_with(Arc::clone(key), || entry.clone());
                    }
                }
                let mut slice = enriched.clone();
                slice.sizes.minimum = Some(above_maximum.clone());
                let slice = object_leaf(slice, ctx);
                let held = matches!(slice.kind(), SchemaKind::False)
                    || holds_exactly(ctx, || {
                        intersect(
                            slice.clone(),
                            object_leaf(leaves[sibling].clone(), ctx),
                            ctx,
                        ) == slice
                    });
                if held {
                    leaves[index] = enriched;
                    return true;
                }
            }
        }
    }
    false
}

/// A sibling that may cover what a leaf gains by taking the sibling's entry at one key.
struct WideningSibling {
    index: usize,
    /// The one key it requires and the leaf does not.
    required_beyond: Option<Arc<str>>,
    /// Up to two of the keys at which it rejects a value the leaf accepts.
    narrowed: Vec<Arc<str>>,
}

/// Widen a property entry by the union with a sibling's entry at the same key when the sibling
/// covers the difference, so a union produced by intersection and the same union written directly
/// agree. The objects the widening adds all hold the key with a value the sibling's entry accepts,
/// so the check needs no negation: the widened leaf with the key required under the sibling's entry
/// must sit inside the sibling. A union with the sibling entry lifted to `True` drops the entry.
/// Widening only ever widens an entry, and there are finitely many, so the loop is bounded. One
/// call widens every entry it can: each widening costs a walk over all pairs to find.
/// ```text
/// e.g.  anyOf [
///         {"type": "object", "properties": {"a": {"type": "string"}}},
///         {"type": "object", "minProperties": 2, "properties": {"a": {"type": "null"}}}
///       ]  =>  anyOf [
///         {"type": "object", "properties": {"a": {"type": "string"}}},
///         {"type": "object", "minProperties": 2, "properties": {"a": {"type": ["null", "string"]}}}
///       ]
/// ```
fn widen_entry_covered_by_sibling(
    leaves: &mut [ObjectLeaf],
    ctx: &CanonicalizationContext,
) -> bool {
    // Decided on the written form alone: a verdict read through `$ref` targets would differ from
    // the one the parse of the written form reaches, and the form would change when read again.
    let written = ctx.reading_no_targets();
    let mut any_widened = false;
    for index in 0..leaves.len() {
        if leaves[index].additional.is_some() {
            continue;
        }
        // The gained leaf requires this leaf's keys and the one being widened, where it has the
        // sibling's entry. A sibling requiring any other key accepts nothing it accepts, and one
        // narrower at any other key does not cover it. Only keys the leaf has an entry for are
        // widened, so a sibling requiring a key without one is out as well. Read once per pair rather
        // than per key: each sibling comes with the keys of either kind, two being enough to rule it
        // out.
        let reachable: Vec<WideningSibling> = (0..leaves.len())
            .filter(|&sibling| sibling != index && leaves[sibling].additional.is_none())
            .filter_map(|sibling| {
                let mut beyond = leaves[sibling]
                    .required
                    .iter()
                    .filter(|required| leaves[index].required.binary_search(required).is_err());
                let required_beyond = beyond.next();
                let can_cover = beyond.next().is_none()
                    && required_beyond.is_none_or(|key| leaves[index].properties.contains_key(key));
                can_cover.then(|| WideningSibling {
                    index: sibling,
                    required_beyond: required_beyond.cloned(),
                    narrowed: keys_narrowed_by(&leaves[sibling], &leaves[index], written)
                        .take(2)
                        .cloned()
                        .collect(),
                })
            })
            .collect();
        let keys: Vec<Arc<str>> = leaves[index].properties.keys().cloned().collect();
        for key in keys {
            // The leaf's own keywords may leave no value to gain at the key, and any sibling covers
            // nothing.
            let may_gain_nothing = leaves[index]
                .pattern_properties
                .keys()
                .any(|pattern| matches_key(pattern, &key, written))
                || (!leaves[index].violations.is_empty()
                    && leaves[index].effective_maximum().is_some());
            let candidates: Vec<usize> = reachable
                .iter()
                .filter(|sibling| {
                    sibling
                        .required_beyond
                        .as_ref()
                        .is_none_or(|beyond| *beyond == key)
                        && (may_gain_nothing
                            || sibling.narrowed.iter().all(|narrowed| *narrowed == key))
                })
                .map(|sibling| sibling.index)
                .collect();
            for sibling in candidates {
                let entry = leaves[index]
                    .properties
                    .get(&key)
                    .expect("a widening that drops the entry ends the walk over its siblings");
                let sibling_entry = leaves[sibling].properties.get(&key);
                if sibling_entry == Some(entry) {
                    continue;
                }
                // An entry accepting every value the sibling's does gains nothing from the union.
                let entry_covers_sibling = sibling_entry.is_some_and(|other| {
                    holds_exactly(written, || {
                        containment::covers(entry, other, written) == Verdict::Accepts
                    })
                });
                if entry_covers_sibling {
                    continue;
                }
                // What the widening adds holds the key under the sibling's entry whatever the
                // union comes to, so whether the sibling covers it is asked first: most pairs end
                // here, before a union is built for them.
                let mut gained = leaves[index].clone();
                match sibling_entry {
                    Some(other) => {
                        gained.properties.insert(Arc::clone(&key), other.clone());
                    }
                    None => {
                        gained.properties.remove(&key);
                    }
                }
                if let Err(position) = gained.required.binary_search(&key) {
                    gained.required = with_key(&gained.required, position, &key);
                }
                let gained = object_leaf(gained, written);
                let covered = holds_exactly(written, || {
                    matches!(gained.kind(), SchemaKind::False)
                        || intersect(
                            gained.clone(),
                            object_leaf(leaves[sibling].clone(), written),
                            written,
                        ) == gained
                });
                if !covered {
                    continue;
                }
                let mut widened = leaves[index].clone();
                match sibling_entry {
                    Some(other) => {
                        // Every pattern matching the key checks it too, and the constructor keeps
                        // a named entry intersected with those. The union is narrowed the same
                        // way before it is compared or written: otherwise values the leaf's own
                        // pattern rejects would count as a widening, and the leaf would keep the
                        // wider entry until assembly while its siblings were compared against it.
                        // e.g.  anyOf [
                        //         {"type": "object", "properties": {"a": {"type": "string"}},
                        //          "patternProperties": {"^a": {"type": "string"}}},
                        //         {"type": "object", "properties": {"a": {"type": "null"}}}
                        //       ]  =>  unchanged: the pattern rejects `null`, so the first entry
                        //                         gains nothing
                        let narrowed = computed_exactly(ctx, || {
                            let united = union(vec![entry.clone(), other.clone()], ctx);
                            widened.properties.insert(Arc::clone(&key), united);
                            merge_matching_patterns(
                                &mut widened.properties,
                                &leaves[index].pattern_properties,
                                &key,
                                ctx,
                            );
                        });
                        if narrowed.is_none() {
                            continue;
                        }
                        let united = widened
                            .properties
                            .get(&key)
                            .expect("the entry was just written");
                        if united == entry {
                            continue;
                        }
                        // A union lifted to `True` says nothing about the key: the entry goes.
                        if matches!(united.kind(), SchemaKind::True) {
                            widened.properties.remove(&key);
                        }
                    }
                    // `None` means the sibling accepts anything at the key, lifting the union to
                    // `True`: the entry goes.
                    None => {
                        widened.properties.remove(&key);
                    }
                }
                let entry_stays = widened.properties.contains_key(&key);
                leaves[index] = widened;
                any_widened = true;
                if !entry_stays {
                    break;
                }
            }
        }
    }
    any_widened
}

/// Which operand of an intersection a union was.
#[derive(Clone, Copy)]
enum UnionSide {
    Left,
    Right,
}

/// Intersect `other` with each union branch; the last branch moves `other` instead of cloning it.
/// Each pair keeps the operand order: a containment proof reads its inner side off the right.
fn distribute(
    branches: &AtLeastTwo<Schema>,
    other: Schema,
    side: UnionSide,
    ctx: &CanonicalizationContext,
) -> Schema {
    let pair = |branch: &Schema, other: Schema| match side {
        UnionSide::Left => intersect(branch.clone(), other, ctx),
        UnionSide::Right => intersect(other, branch.clone(), ctx),
    };
    let (rest, last) = branches.split_last();
    let mut out: Vec<Schema> = rest
        .iter()
        .map(|branch| pair(branch, other.clone()))
        .collect();
    out.push(pair(last, other));
    union(out, ctx)
}

fn members_of(kind: &SchemaKind) -> Vec<CanonicalJson> {
    listed_members(kind).to_vec()
}

fn listed_members(kind: &SchemaKind) -> &[CanonicalJson] {
    match kind {
        SchemaKind::Const(value) => slice::from_ref(value),
        SchemaKind::Enum(values) => values.as_slice(),
        other @ (SchemaKind::MultiType(_)
        | SchemaKind::TypedGroup { .. }
        | SchemaKind::String(_)
        | SchemaKind::Integer(_)
        | SchemaKind::Number(_)
        | SchemaKind::Array(_)
        | SchemaKind::Object(_)
        | SchemaKind::Not(_)
        | SchemaKind::AllOf(_)
        | SchemaKind::AnyOf(_)
        | SchemaKind::OneOf(_)
        | SchemaKind::Reference(_)
        | SchemaKind::True
        | SchemaKind::False
        | SchemaKind::Raw(_)) => unreachable!("value-set kind expected: {other:?}"),
    }
}

/// The values of the sorted list `left` that the sorted list `right` also holds, in order and as
/// `left` writes them.
fn shared_members(left: &[CanonicalJson], right: &[CanonicalJson]) -> Vec<CanonicalJson> {
    if left.len() <= right.len() {
        return left
            .iter()
            .filter(|member| right.binary_search(member).is_ok())
            .cloned()
            .collect();
    }
    let mut shared = Vec::new();
    let mut rest = left;
    for value in right {
        let start = rest.partition_point(|member| member < value);
        let end = start + rest[start..].partition_point(|member| member <= value);
        shared.extend_from_slice(&rest[start..end]);
        rest = &rest[end..];
    }
    shared
}

/// Keep only the `members` that `other` also accepts, packed back into a canonical value set.
fn restrict_members(
    members: Vec<CanonicalJson>,
    other: &Schema,
    ctx: &CanonicalizationContext,
) -> Schema {
    match other.kind() {
        SchemaKind::Const(_) | SchemaKind::Enum(_) => {
            unreachable!("two value sets are intersected before either is restricted")
        }
        // `other` allows a set of JSON types: keep the members whose type is allowed.
        SchemaKind::MultiType(set) => parse::restrict_values_to_types(members, *set, ctx),
        // `other` is a string leaf: keep the members that fit its window and match every pattern.
        SchemaKind::String(leaf) => {
            let matchers = StringMatchers::compile(leaf.get(), ctx);
            let kept = members
                .into_iter()
                // A value set has no keywords, so a keyword no checker covers cannot stay beside a
                // member; it is read here the way a validator without a checker reads it. A custom
                // check decides the member, so dropping its format is inexact.
                .filter(|member| {
                    match string_leaf_accepts(
                        leaf.get(),
                        &matchers,
                        member,
                        UncheckableKeyword::Skipped,
                    ) {
                        Verdict::Accepts => true,
                        Verdict::Rejects => false,
                        Verdict::Unknown => {
                            ctx.record_inexact_intersection();
                            true
                        }
                    }
                })
                .collect();
            canonicalize_value_set(kept)
        }
        // `other` is an integer leaf: keep the integer members within its interval. Draft 4 keeps the
        // integer type guard so `1.0` cannot match `1` through value equality.
        SchemaKind::Integer(leaf) => {
            let kept = members
                .into_iter()
                .filter(|member| integer_leaf_accepts(leaf.get(), member))
                .collect();
            let value_set = canonicalize_value_set(kept);
            if ctx.integer_valued_numbers_are_integers() {
                value_set
            } else {
                typed_group(JsonType::Integer, value_set)
            }
        }
        // `other` is a typed group: keep the members that match its type AND sit in its value set.
        SchemaKind::TypedGroup { ty, body } => {
            let accepted = listed_members(body.kind());
            let kept: Vec<_> = members
                .into_iter()
                .filter(|member| {
                    member.json_type() == *ty && accepted.binary_search(member).is_ok()
                })
                .collect();
            typed_group(*ty, canonicalize_value_set(kept))
        }
        // `other` is a number interval: keep the numeric members it fully accepts, and pin a member
        // the leaf accepts only outside its integer tokens to the leaf shape that expresses that.
        SchemaKind::Number(leaf) => {
            let mut kept = Vec::new();
            let mut partial = Vec::new();
            for member in members {
                match restrict_number_member(leaf.get(), &member, ctx) {
                    MemberRestriction::Full => kept.push(member),
                    MemberRestriction::Empty => {}
                    MemberRestriction::Partial(schema) => partial.push(schema),
                }
            }
            let mut branches = vec![canonicalize_value_set(kept)];
            branches.extend(partial);
            union(branches, ctx)
        }
        // `other` is an array leaf: keep the array members it fully accepts, and pin a member an
        // element schema accepts as `1` but not as `1.0` to the way of writing it that is
        // accepted.
        SchemaKind::Array(leaf) => {
            let mut kept = Vec::new();
            let mut partial = Vec::new();
            for member in members {
                match restrict_array_member(leaf.get(), &member, ctx) {
                    MemberRestriction::Full => kept.push(member),
                    MemberRestriction::Empty => {}
                    MemberRestriction::Partial(schema) => partial.push(schema),
                }
            }
            let mut branches = vec![canonicalize_value_set(kept)];
            branches.extend(partial);
            union(branches, ctx)
        }
        // `other` is an object leaf: keep the object members it fully accepts, and pin a member a
        // property schema accepts as `1` but not as `1.0` to the way of writing it that is
        // accepted.
        SchemaKind::Object(leaf) => {
            let mut kept = Vec::new();
            let mut partial = Vec::new();
            for member in members {
                match restrict_object_member(leaf.get(), &member, ctx) {
                    MemberRestriction::Full => kept.push(member),
                    MemberRestriction::Empty => {}
                    MemberRestriction::Partial(schema) => partial.push(schema),
                }
            }
            let mut branches = vec![canonicalize_value_set(kept)];
            branches.extend(partial);
            union(branches, ctx)
        }
        other @ (SchemaKind::True
        | SchemaKind::False
        | SchemaKind::Not(_)
        | SchemaKind::AllOf(_)
        | SchemaKind::AnyOf(_)
        | SchemaKind::OneOf(_)
        | SchemaKind::Reference(_)
        | SchemaKind::Raw(_)) => unreachable!("dispatch handles the remaining kinds: {other:?}"),
    }
}

/// Whether the type set already accepts everything `member` does, making `member` redundant beside it.
///
/// True when `member`'s JSON type is in the set, except for an integer under Draft 4 without
/// `number`: a value is matched by equality, so it also accepts its float form `1.0`, which the
/// Draft 4 `integer` type rejects. The type set then does not fully cover the value, so `member` is
/// kept.
fn type_set_covers_member(
    cover: JsonTypeSet,
    member: &CanonicalJson,
    ctx: &CanonicalizationContext,
) -> bool {
    let ty = member.json_type();
    if !cover.contains(ty) {
        return false;
    }
    !(!ctx.integer_valued_numbers_are_integers()
        && ty == JsonType::Integer
        && !cover.contains(JsonType::Number))
}

/// Whether the plain value set already accepts every value the typed group does, making the group
/// redundant beside it.
///
/// Only this direction holds, never the reverse: a value is matched by equality, so it also accepts the
/// float form `1.0`, while the group's type constraint can reject `1.0`. That makes the plain value
/// set the more permissive of the two.
fn value_set_accepts_group(value_set: &Schema, body: &Schema) -> bool {
    let (Some(accepted), Some(values)) = (
        value_set.kind().finite_values(),
        body.kind().finite_values(),
    ) else {
        return false;
    };
    values
        .iter()
        .all(|value| accepted.binary_search(value).is_ok())
}

/// Whether a surviving window already accepts `member`; only a window of its own JSON type can.
// The arms are guarded on the draft, so they cannot be enumerated.
#[allow(clippy::wildcard_enum_match_arm)]
fn leaf_covers_member(
    strings: &[(&StringLeaf, StringMatchers)],
    integers: &[IntegerLeaf],
    numbers: &[NumberLeaf],
    arrays: &[ArrayLeaf],
    objects: &[ObjectLeaf],
    member: &CanonicalJson,
    ctx: &CanonicalizationContext,
) -> bool {
    match member.as_value() {
        // Dropping a member narrows the schema, so only a definite admission drops one.
        Value::Array(items) => arrays.iter().any(|leaf| {
            matches!(
                array_leaf_accepts(leaf, items, NumberForm::Both, ctx),
                Verdict::Accepts
            )
        }),
        Value::Object(map) => objects.iter().any(|leaf| {
            matches!(
                object_leaf_accepts(leaf, map, NumberForm::Both, ctx),
                Verdict::Accepts
            )
        }),
        Value::String(_) => strings.iter().any(|(leaf, matchers)| {
            matches!(
                string_leaf_accepts(leaf, matchers, member, UncheckableKeyword::Undecided),
                Verdict::Accepts
            )
        }),
        // A number interval accepts `7` and `7.0` alike, so no draft aliases them apart. Draft 4
        // keeps the value beside an `integer` interval, which rejects `7.0`.
        Value::Number(_) => {
            numbers.iter().any(|leaf| number_leaf_accepts(leaf, member))
                || (ctx.integer_valued_numbers_are_integers()
                    && integers
                        .iter()
                        .any(|leaf| integer_leaf_accepts(leaf, member)))
        }
        _ => false,
    }
}

/// Union of two type sets, dropping `Integer` when `Number` is present.
fn union_type_sets(left: JsonTypeSet, right: JsonTypeSet) -> JsonTypeSet {
    SchemaKind::canonical_type_set(left.union(right))
}

/// A `String` node, collapsed to `False` when no string fits and to the empty string when
/// `maxLength: 0` leaves only that one.
pub(crate) fn string_leaf(mut leaf: StringLeaf, ctx: &CanonicalizationContext) -> Schema {
    if formats_conflict(&leaf) || patterns_conflict(&leaf, ctx) || lengths_conflict(&leaf, ctx) {
        return Schema::falsy();
    }
    // A format that asserts nothing accepts every string, so excluding it leaves none.
    if leaf
        .excluded_formats
        .iter()
        .any(|format| ctx.ignores_format(format))
    {
        return Schema::falsy();
    }
    empty_exclusion_as_minimum_length(&mut leaf);
    prune_implied_formats(&mut leaf);
    prune_implied_encodings(&mut leaf);
    prune_implied_patterns(&mut leaf, ctx);
    // No excluded-pattern counterpart: nothing prunes an excluded pattern that has no effect.
    prune_excluded_formats(&mut leaf);
    prune_excluded(&mut leaf, ctx);
    let Some(leaf) = NonEmpty::new(leaf) else {
        return Schema::falsy();
    };
    // `maxLength: 0` leaves the empty string as the only string left, so the rest of the leaf is
    // checked against it: the leaf is that one value or nothing at all. A `format`, media type, or
    // encoding the validator does not check rejects nothing.
    // e.g.  {"type": "string", "maxLength": 0}  =>  {"const": ""}
    // e.g.  {"type": "string", "maxLength": 0, "pattern": "^a"}  =>  false
    if leaf
        .get()
        .lengths
        .maximum
        .as_ref()
        .is_some_and(BoundCardinality::is_zero)
    {
        let matchers = StringMatchers::compile(leaf.get(), ctx);
        match string_leaf_accepts_text(leaf.get(), &matchers, "", UncheckableKeyword::Skipped) {
            Verdict::Accepts => {
                return Schema::new(SchemaKind::Const(CanonicalJson::from_value(
                    &Value::String(String::new()),
                )))
            }
            Verdict::Rejects => return Schema::falsy(),
            Verdict::Unknown => {}
        }
    }
    Schema::new(SchemaKind::String(leaf))
}

/// A `not` branch takes every value its own operand rejects, so a sibling `allOf` holding
/// that operand says nothing by holding it: `(not A) or (A and B) = (not A) or B`. An `allOf`
/// made entirely of covered operands keeps its form, since the union around it is then every value.
/// Reports whether a branch lost anything.
fn drop_all_of_branches_a_not_covers(branches: &mut [Schema]) -> bool {
    let negated: ahash::AHashSet<Schema> = branches
        .iter()
        .filter_map(|branch| {
            if let SchemaKind::Not(operand) = branch.kind() {
                Some(operand.clone())
            } else {
                None
            }
        })
        .collect();
    if negated.is_empty() {
        return false;
    }
    let mut dropped = false;
    for branch in branches.iter_mut() {
        let SchemaKind::AllOf(inner) = branch.kind() else {
            continue;
        };
        let kept: Vec<Schema> = inner
            .as_slice()
            .iter()
            .filter(|branch| !negated.contains(*branch))
            .cloned()
            .collect();
        if kept.is_empty() || kept.len() == inner.as_slice().len() {
            continue;
        }
        *branch = match AtLeastTwo::new(kept) {
            Ok(remaining) => Schema::new(SchemaKind::AllOf(remaining)),
            Err(mut lone) => lone.pop().expect("a non-empty branch list"),
        };
        dropped = true;
    }
    dropped
}

/// How many `allOf` members these branches hold in total, counting a branch that is not an `allOf`
/// as one.
fn all_of_branches_held(branches: &[Schema]) -> usize {
    branches
        .iter()
        .map(|branch| all_of_members(branch).len())
        .sum()
}

/// Narrow a property entry holding several alternatives down to the ones its own branch needs: the
/// values an alternative adds are the branch restricted to it, and a sibling holding all of them
/// makes the alternative say nothing here.
/// ```text
/// e.g.  anyOf [
///         {"type": "object", "properties": {"a": {"$ref": "#/$defs/null"}}},
///         allOf [{"type": "object",
///                 "properties": {"a": {"anyOf": [{"$ref": "#/$defs/integer"},
///                                                {"$ref": "#/$defs/null"}]}}},
///                {"$ref": "#/$defs/integer"}]
///       ]  =>  the second entry keeps only the `integer` alternative
/// ```
fn drop_property_alternatives_covered_by_sibling(
    branches: &mut [Schema],
    ctx: &CanonicalizationContext,
) {
    for index in 0..branches.len() {
        let Some(narrowed) = narrow_branch_entries(branches, index, ctx) else {
            continue;
        };
        branches[index] = narrowed;
    }
}

/// The branch at `index` with every covered alternative dropped, or `None` when it keeps them all.
fn narrow_branch_entries(
    branches: &[Schema],
    index: usize,
    ctx: &CanonicalizationContext,
) -> Option<Schema> {
    let SchemaKind::AllOf(inner) = branches[index].kind() else {
        return None;
    };
    let mut rebuilt = inner.as_slice().to_vec();
    let mut narrowed = false;
    let mut slot = 0;
    while slot < rebuilt.len() {
        let SchemaKind::Object(leaf) = rebuilt[slot].kind() else {
            slot += 1;
            continue;
        };
        let mut replacement = None;
        for (key, entry) in &leaf.get().properties {
            let SchemaKind::AnyOf(alternatives) = entry.kind() else {
                continue;
            };
            let kept: Vec<Schema> = alternatives
                .as_slice()
                .iter()
                .filter(|alternative| {
                    !alternative_is_covered(
                        branches,
                        index,
                        slot,
                        leaf.get(),
                        key,
                        alternative,
                        ctx,
                    )
                })
                .cloned()
                .collect();
            if kept.len() == alternatives.as_slice().len() {
                continue;
            }
            let mut narrower = leaf.get().clone();
            let merged = union(kept, ctx);
            narrower.properties.insert(Arc::clone(key), merged);
            replacement = Some(narrower);
            break;
        }
        if let Some(narrower) = replacement {
            rebuilt[slot] = object_leaf(narrower, ctx);
            narrowed = true;
        }
        slot += 1;
    }
    if !narrowed {
        return None;
    }
    Some(intersect_all(rebuilt, ctx))
}

/// Whether the values one alternative adds - this branch with the entry of `leaf`, its member at
/// `slot`, pinned to it - are all held by a sibling.
fn alternative_is_covered(
    branches: &[Schema],
    index: usize,
    slot: usize,
    leaf: &ObjectLeaf,
    key: &Arc<str>,
    alternative: &Schema,
    ctx: &CanonicalizationContext,
) -> bool {
    let mut restricted = all_of_members(&branches[index]).to_vec();
    let mut pinned = leaf.clone();
    pinned
        .properties
        .insert(Arc::clone(key), alternative.clone());
    restricted[slot] = object_leaf(pinned, ctx);
    let piece = intersect_all(restricted, ctx);
    holds_exactly(ctx, || {
        branches
            .iter()
            .enumerate()
            .filter(|(sibling, _)| *sibling != index)
            .any(|(_, sibling)| intersect(piece.clone(), sibling.clone(), ctx) == piece)
    })
}

/// Drop every `allOf` a sibling branch already covers: each member of the sibling is implied by
/// a member of the `allOf`, so the `allOf` accepts nothing the sibling misses.
/// ```text
/// e.g.  anyOf [
///         allOf [{"type": "object", "required": ["b"], "properties": {"a": false}},
///                {"$ref": "#/$defs/integer"}],
///         {"type": "object", "properties": {"a": false}}
///       ]  =>  {"type": "object", "properties": {"a": false}}
/// e.g.  anyOf [
///         allOf [{"type": "object"}, {"$ref": "#/$defs/integer"}],
///         allOf [{"type": ["object", "string"]}, {"$ref": "#/$defs/integer"}]
///       ]  =>  allOf [{"type": ["object", "string"]}, {"$ref": "#/$defs/integer"}]
/// ```
fn drop_covered_all_ofs(branches: &mut Vec<Schema>, ctx: &CanonicalizationContext) {
    // A branch that is not an `allOf` is compared against its own kind among the leaves.
    if !branches
        .iter()
        .any(|branch| matches!(branch.kind(), SchemaKind::AllOf(_)))
    {
        return;
    }
    let mut index = 0;
    while index < branches.len() {
        if all_of_is_covered(branches, index, ctx) {
            branches.remove(index);
        } else {
            index += 1;
        }
    }
}

/// The values every member accepts, built through the algebra so the result stays in normal form.
fn intersect_all(members: Vec<Schema>, ctx: &CanonicalizationContext) -> Schema {
    members.into_iter().fold(Schema::truthy(), |held, member| {
        intersect(held, member, ctx)
    })
}

/// The `allOf` members of a branch, which is the branch itself unless it is an `allOf`.
fn all_of_members(branch: &Schema) -> &[Schema] {
    if let SchemaKind::AllOf(inner) = branch.kind() {
        inner.as_slice()
    } else {
        std::slice::from_ref(branch)
    }
}

/// Whether the `allOf` at `index` has, for every member of some sibling, a member of its own
/// that intersecting with it leaves unchanged, so each of the sibling's members is already implied.
fn all_of_is_covered(branches: &[Schema], index: usize, ctx: &CanonicalizationContext) -> bool {
    if !matches!(branches[index].kind(), SchemaKind::AllOf(_)) {
        return false;
    }
    let covered = all_of_members(&branches[index]);
    branches
        .iter()
        .enumerate()
        .filter(|(sibling, _)| *sibling != index)
        .any(|(_, sibling)| {
            all_of_members(sibling).iter().all(|wanted| {
                covered.iter().any(|held| {
                    // Each candidate on its own: one that does not cover `wanted` may have
                    // approximated on the way, which says nothing about the one that does.
                    *held == *wanted
                        || holds_exactly(ctx, || {
                            intersect(held.clone(), wanted.clone(), ctx) == *held
                        })
                })
            })
        })
}

/// The empty string is the only string of length zero, so excluding it is `minLength: 1` and both
/// forms land on one.
/// ```text
/// e.g.  {"type": "string", "not": {"enum": [""]}}  =>  {"type": "string", "minLength": 1}
/// e.g.  {"type": "string", "not": {"enum": ["a"]}}  =>  unchanged: other lengths hold more strings
/// ```
fn empty_exclusion_as_minimum_length(leaf: &mut StringLeaf) {
    if leaf.lengths.minimum.is_some() {
        return;
    }
    let Some(index) = leaf.excluded.iter().position(|value| value.is_empty()) else {
        return;
    };
    leaf.excluded.remove(index);
    leaf.lengths.minimum = Some(BoundCardinality::from(1));
}

/// Drop a format every string of another required format matches, so one value set keeps one form.
/// e.g.  allOf [
///         {"type": "string", "format": "uri"},
///         {"type": "string", "format": "uri-reference"}
///       ]  =>  {"type": "string", "format": "uri"}
fn prune_implied_formats(leaf: &mut StringLeaf) {
    if leaf.formats.len() < 2 {
        return;
    }
    let formats = leaf.formats.clone();
    leaf.formats
        .retain(|format| !formats.iter().any(|narrower| narrower.is_within(format)));
}

/// Drop an encoding that encoded content names too: only an encoded string decodes.
/// e.g.  allOf [
///         {"type": "string", "contentEncoding": "base64"},
///         {"contentEncoding": "base64", "contentMediaType": "application/json"}
///       ]  =>  {"type": "string", "contentEncoding": "base64", "contentMediaType": "application/json"}
fn prune_implied_encodings(leaf: &mut StringLeaf) {
    let contents = &leaf.encoded_contents;
    leaf.content_encodings
        .retain(|encoding| !contents.iter().any(|content| content.encoding == *encoding));
}

/// Drop a pattern another pattern of the leaf implies, so one value set keeps one form: a required
/// pattern every string of another required pattern matches, and an excluded pattern every string
/// of which another excluded pattern matches.
/// e.g.  allOf [
///         {"type": "string", "pattern": "^[a-z]+$"},
///         {"pattern": "^[a-c]+$"}
///       ]  =>  {"type": "string", "pattern": "^[a-c]+$"}
fn prune_implied_patterns(leaf: &mut StringLeaf, ctx: &CanonicalizationContext) {
    drop_implied_patterns(&mut leaf.patterns, |pattern, other| {
        ctx.pattern_within(other, pattern)
    });
    drop_implied_patterns(&mut leaf.excluded_patterns, |pattern, other| {
        ctx.pattern_within(pattern, other)
    });
}

/// Drop each pattern of `patterns` one of the others makes redundant, one at a time, so of two
/// patterns matching the same strings one stays.
fn drop_implied_patterns(
    patterns: &mut Vec<Arc<str>>,
    redundant: impl Fn(&Arc<str>, &Arc<str>) -> bool,
) {
    let mut index = 0;
    while index < patterns.len() && patterns.len() > 1 {
        let implied = patterns
            .iter()
            .enumerate()
            .any(|(other, by)| other != index && redundant(&patterns[index], by));
        if implied {
            patterns.remove(index);
        } else {
            index += 1;
        }
    }
}

/// Drop an excluded format no string the leaf accepts could match anyway, so one value set keeps
/// one form. A format whose grammar pins a length has no effect on a window that misses it.
/// e.g.  allOf [
///         {"type": "string", "maxLength": 3},
///         {"not": {"format": "date"}}
///       ]  =>  {"type": "string", "maxLength": 3}
fn prune_excluded_formats(leaf: &mut StringLeaf) {
    if leaf.excluded_formats.is_empty() {
        return;
    }
    let lengths = leaf.lengths.clone();
    leaf.excluded_formats.retain(|format| {
        let Some((minimum, maximum)) = format.length_window() else {
            return true;
        };
        !lengths
            .clone()
            .intersect(LengthBounds {
                minimum: Some(BoundCardinality::from(minimum)),
                maximum: Some(BoundCardinality::from(maximum)),
            })
            .is_empty()
    });
}

/// Drop excluded values the rest of the leaf already rejects, so one value set keeps one form. An
/// undecided verdict keeps the value: dropping one widens the leaf.
fn prune_excluded(leaf: &mut StringLeaf, ctx: &CanonicalizationContext) {
    if leaf.excluded.is_empty() {
        return;
    }
    let matchers = StringMatchers::compile(leaf, ctx);
    let excluded = std::mem::take(&mut leaf.excluded);
    leaf.excluded = excluded
        .into_iter()
        .filter(|value| {
            !matches!(
                string_leaf_accepts_text(leaf, &matchers, value, UncheckableKeyword::Undecided),
                Verdict::Rejects
            )
        })
        .collect();
}

/// Tighten two integer leaves to the values both accept: the narrower interval and the divisors of
/// both.
fn intersect_integer_leaves(first: IntegerLeaf, second: IntegerLeaf) -> IntegerLeaf {
    IntegerLeaf {
        bounds: first.bounds.intersect(second.bounds),
        multiple_of: first.multiple_of.intersect(second.multiple_of),
        // Intersecting both sets of exclusions is intersecting their union.
        not_multiple_of: first.not_multiple_of.intersect(second.not_multiple_of),
    }
}

/// A `Number` node, collapsed to `False` when its interval holds no real value and to the value
/// itself when both ends include the same one. Unlike `integer`, no draft tells `5` and `5.0`
/// apart on the number domain, so the value needs no type guard.
/// e.g.  {"type": "number", "minimum": 5, "maximum": 5}  =>  {"const": 5}
pub(crate) fn number_leaf(leaf: NumberLeaf, ctx: &CanonicalizationContext) -> Schema {
    // Outside Draft 4 the draft's integers are exactly the multiples of one, so the exclusion
    // is rewritten as an excluded divisor and both forms end up as one.
    let leaf = if leaf.excludes_integers && ctx.integer_valued_numbers_are_integers() {
        NumberLeaf {
            not_multiple_of: leaf
                .not_multiple_of
                .intersect(ExcludedDivisors::one(whole_divisor())),
            excludes_integers: false,
            ..leaf
        }
    } else {
        leaf
    };
    let leaf = snap_to_progression(leaf);
    // Every draft after 4 counts `2.0` as an integer, so a whole divisor already restricts the leaf
    // to the integers it accepts and both forms accept the same values.
    if ctx.integer_valued_numbers_are_integers()
        && leaf
            .multiple_of
            .sole()
            .is_some_and(BoundRational::accepts_only_whole)
    {
        // Snapping can move an end past the representable integers, leaving the number leaf as the
        // only form able to express it.
        if let Some(bounds) = integer_bounds_within(&leaf) {
            return integer_leaf(
                IntegerLeaf {
                    bounds,
                    multiple_of: leaf.multiple_of,
                    not_multiple_of: leaf.not_multiple_of,
                },
                ctx,
            );
        }
    }
    let Some(leaf) = NonEmpty::new(leaf) else {
        return Schema::falsy();
    };
    if let (Some(min), Some(max)) = (&leaf.get().minimum, &leaf.get().maximum) {
        if min.is_inclusive() && max.is_inclusive() && min.to_number() == max.to_number() {
            let point = min.to_number();
            // A whole point under the exclusion still accepts its non-integer tokens, which only
            // the leaf shape can say.
            if leaf.get().excludes_integers && jsonschema_value::types::number_is_integer(&point) {
                return Schema::new(SchemaKind::Number(leaf));
            }
            return if leaf.get().multiple_of.divide(&point)
                && !leaf.get().not_multiple_of.excludes(&point)
            {
                Schema::new(SchemaKind::Const(CanonicalJson::from_value(
                    &Value::Number(point),
                )))
            } else {
                Schema::falsy()
            };
        }
    }
    // Paired with the `expect` in `integer_within`, whose leaf always comes from a node built here.
    debug_assert!(
        leaf.get().excludes_integers || integer_bounds_within(leaf.get()).is_some(),
        "a number leaf accepting integers holds ends the integer bounds can represent"
    );
    Schema::new(SchemaKind::Number(leaf))
}

/// Pack an array keyword set into a node, collapsing the leaves that say something simpler.
pub(crate) fn array_leaf(mut leaf: ArrayLeaf, ctx: &CanonicalizationContext) -> Schema {
    if !normalize_contains(&mut leaf) {
        return Schema::falsy();
    }
    drop_implied_contains(&mut leaf, ctx);
    normalize_items(&mut leaf);
    if !reconcile_contains_window(&mut leaf, ctx) {
        return Schema::falsy();
    }
    if !reconcile_contains_positions(&leaf, ctx) {
        return Schema::falsy();
    }
    match leaf.distinctness {
        Distinctness::Unconstrained => {}
        // Distinct elements cannot outnumber the values they are drawn from, so a finite item
        // domain implies `maxItems`.
        // e.g.  {"type": "array", "items": {"type": "boolean"}, "uniqueItems": true}
        //       =>  {"type": "array", "items": {"type": "boolean"}, "uniqueItems": true, "maxItems": 2}
        Distinctness::AllDistinct => {
            // The elements matching a `contains` are distinct and all drawn from its own domain, so
            // a `minContains` above the size of that domain cannot be satisfied.
            // e.g.  {"type": "array", "contains": {"type": "boolean"}, "minContains": 3, "uniqueItems": true}
            //       =>  false
            if leaf.contains.iter().any(|requirement| {
                follow_references(requirement.schema.clone(), ctx)
                    .kind()
                    .finite_domain_size()
                    .is_some_and(|domain| {
                        requirement.effective_minimum() > BoundCardinality::from(domain)
                    })
            }) {
                return Schema::falsy();
            }
            if let Some(distinct_max) = distinct_max_length(&leaf, ctx) {
                leaf.lengths.maximum = Some(match leaf.lengths.maximum.take() {
                    Some(maximum) => maximum.min(distinct_max),
                    None => distinct_max,
                });
            }
        }
        // Two equal elements are still two, so requiring a repeat implies `minItems: 2`; writing it
        // out gives a required repeat alone and one beside `minItems: 2` the same form.
        // e.g.  {"type": "array", "allOf": [{"not": {"type": "array", "uniqueItems": true}}]}
        //       =>  {"type": "array", "minItems": 2,
        //            "allOf": [{"not": {"type": "array", "uniqueItems": true}}]}
        Distinctness::SomeRepeated => {
            let repeat_minimum = BoundCardinality::from(2);
            leaf.lengths.minimum = Some(match leaf.lengths.minimum.take() {
                Some(minimum) => minimum.max(repeat_minimum),
                None => repeat_minimum,
            });
        }
    }
    // An array of at most one item holds nothing that can repeat, so requiring distinct elements
    // adds nothing and requiring a repeat cannot be satisfied: the `minItems: 2` above already
    // leaves such a window empty.
    // e.g.  {"type": "array", "maxItems": 1, "uniqueItems": true}
    //       =>  {"type": "array", "maxItems": 1}
    if leaf
        .lengths
        .maximum
        .as_ref()
        .is_some_and(|max| *max <= BoundCardinality::from(1))
    {
        match leaf.distinctness {
            Distinctness::AllDistinct => leaf.distinctness = Distinctness::Unconstrained,
            Distinctness::SomeRepeated => debug_assert!(
                leaf.lengths.is_empty(),
                "a required repeat inside a single-item window remained after its minimum length"
            ),
            Distinctness::Unconstrained => {}
        }
    }
    let Some(leaf) = NonEmpty::new(leaf) else {
        return Schema::falsy();
    };
    // `maxItems: 0` accepts the empty array and nothing else.
    // e.g.  {"type": "array", "maxItems": 0}  =>  {"const": []}
    if leaf
        .get()
        .lengths
        .maximum
        .as_ref()
        .is_some_and(BoundCardinality::is_zero)
    {
        return Schema::new(SchemaKind::Const(CanonicalJson::from_value(&Value::Array(
            Vec::new(),
        ))));
    }
    Schema::new(SchemaKind::Array(leaf))
}

/// Bring the `contains` keywords into canonical form: merge the windows of one schema, turn a
/// `contains` every element satisfies into a length bound, and drop the ones that say nothing.
/// `false` when no count fits in a `contains` window.
/// ```text
/// e.g.  {"type": "array", "contains": true, "minContains": 3}
///       =>  {"type": "array", "minItems": 3}
/// ```
fn normalize_contains(leaf: &mut ArrayLeaf) -> bool {
    if leaf.contains.is_empty() {
        return true;
    }
    let mut requirements = std::mem::take(&mut leaf.contains);
    requirements.sort_by(|left, right| left.schema.cmp(&right.schema));
    let mut merged: Vec<ContainsConstraint> = Vec::with_capacity(requirements.len());
    for requirement in requirements {
        match merged.last_mut() {
            // Two `contains` with the same schema: keep the tighter bound on each side.
            Some(last) if last.schema == requirement.schema => {
                let minimum = last
                    .effective_minimum()
                    .max(requirement.effective_minimum());
                last.minimum = Some(minimum);
                last.maximum = match (last.maximum.take(), requirement.maximum) {
                    (Some(left), Some(right)) => Some(left.min(right)),
                    (one, None) | (None, one) => one,
                };
            }
            _ => merged.push(requirement),
        }
    }
    for mut requirement in merged {
        let minimum = requirement.effective_minimum();
        if requirement
            .maximum
            .as_ref()
            .is_some_and(|max| minimum > *max)
        {
            return false;
        }
        // Every element matches, so the matching count is the length itself.
        if matches!(requirement.schema.kind(), SchemaKind::True) {
            if !minimum.is_zero()
                && leaf
                    .lengths
                    .minimum
                    .as_ref()
                    .is_none_or(|current| *current < minimum)
            {
                leaf.lengths.minimum = Some(minimum);
            }
            if let Some(maximum) = requirement.maximum {
                leaf.lengths.maximum = Some(match leaf.lengths.maximum.take() {
                    Some(current) => current.min(maximum),
                    None => maximum,
                });
            }
            continue;
        }
        // No element matches, so the count is zero: below any positive minimum.
        if matches!(requirement.schema.kind(), SchemaKind::False) {
            if minimum.is_zero() {
                continue;
            }
            return false;
        }
        if minimum.is_zero() && requirement.maximum.is_none() {
            continue;
        }
        requirement.minimum = (minimum != BoundCardinality::from(1)).then_some(minimum);
        leaf.contains.push(requirement);
    }
    true
}

/// Drop each `contains` keyword another one implies: one over a narrower schema counts at most as
/// many elements, and one over a wider schema at least as many.
/// ```text
/// e.g.  {"type": "array", "allOf": [
///         {"contains": {"const": 1}, "minContains": 0, "maxContains": 1},
///         {"contains": {"type": "integer"}, "minContains": 0, "maxContains": 1}
///       ]}  =>  {"type": "array", "contains": {"type": "integer"}, "minContains": 0, "maxContains": 1}
///
///       {"type": "array", "allOf": [
///         {"contains": {"type": "integer"}, "minContains": 2},
///         {"contains": {"const": 1}, "minContains": 2}
///       ]}  =>  {"type": "array", "contains": {"const": 1}, "minContains": 2}
/// ```
fn drop_implied_contains(leaf: &mut ArrayLeaf, ctx: &CanonicalizationContext) {
    let mut index = 0;
    while index < leaf.contains.len() {
        let implied =
            leaf.contains.iter().enumerate().any(|(other, by)| {
                other != index && contains_implies(by, &leaf.contains[index], ctx)
            });
        if implied {
            leaf.contains.remove(index);
        } else {
            index += 1;
        }
    }
}

/// Whether every array `by` accepts holds a count of elements matching `implied` inside its window.
fn contains_implies(
    by: &ContainsConstraint,
    implied: &ContainsConstraint,
    ctx: &CanonicalizationContext,
) -> bool {
    // Every element matching `implied` matches `by`, so its count stays under `by`'s maximum.
    let below_maximum = implied.effective_minimum().is_zero()
        && by
            .maximum
            .as_ref()
            .zip(implied.maximum.as_ref())
            .is_some_and(|(by_maximum, maximum)| by_maximum <= maximum)
        && schema_within(&implied.schema, &by.schema, ctx);
    // Every element matching `by` matches `implied`, so its count stays over `by`'s minimum.
    let above_minimum = implied.maximum.is_none()
        && implied.effective_minimum() <= by.effective_minimum()
        && schema_within(&by.schema, &implied.schema, ctx);
    below_maximum || above_minimum
}

/// Whether `wide` accepts every value `narrow` accepts, proven by their exact intersection being
/// `narrow`.
fn schema_within(narrow: &Schema, wide: &Schema, ctx: &CanonicalizationContext) -> bool {
    let ((intersection, inexact), unchecked) =
        ctx.probe_unchecked(|| ctx.probe(|| intersect(narrow.clone(), wide.clone(), ctx)));
    !inexact && !unchecked && intersection == *narrow
}

/// Check the `contains` keywords against the final length window: matching elements are
/// elements, so the count they imply must fit under `maxItems`, and a `minItems` it implies is
/// dropped as redundant.
fn reconcile_contains_window(leaf: &mut ArrayLeaf, ctx: &CanonicalizationContext) -> bool {
    let Some(implied) = contains_min_length(&leaf.contains, ctx) else {
        return true;
    };
    if leaf
        .lengths
        .maximum
        .as_ref()
        .is_some_and(|max| implied > *max)
    {
        return false;
    }
    if leaf
        .lengths
        .minimum
        .as_ref()
        .is_some_and(|min| *min <= implied)
    {
        leaf.lengths.minimum = None;
    }
    debug_assert!(
        leaf.lengths
            .minimum
            .as_ref()
            .is_none_or(|min| *min > implied),
        "a length minimum the `contains` keywords already imply is dropped"
    );
    true
}

/// The shortest array the `contains` keywords accept: one element cannot satisfy two `contains`
/// sharing no value, so the counts of `contains` that are pairwise disjoint add up.
/// ```text
/// e.g.  {"type": "array", "contains": {"const": 1}, "allOf": [{"contains": {"const": 2}}]}
///       =>  minimum length 2
///
///       {"type": "array", "contains": {"type": "integer"}, "allOf": [{"contains": {"const": 1}}]}
///       =>  minimum length 1
/// ```
fn contains_min_length(
    requirements: &[ContainsConstraint],
    ctx: &CanonicalizationContext,
) -> Option<BoundCardinality> {
    // Taking the counts in descending order keeps the largest one, so the total is never below the
    // largest single count.
    let mut order: Vec<&ContainsConstraint> = requirements.iter().collect();
    order.sort_by_key(|requirement| std::cmp::Reverse(requirement.effective_minimum()));
    let mut summed: Vec<&Schema> = Vec::new();
    let mut total: Option<BoundCardinality> = None;
    for requirement in order {
        let minimum = requirement.effective_minimum();
        if minimum.is_zero() {
            continue;
        }
        let disjoint = summed.iter().all(|counted| {
            matches!(
                intersect((*counted).clone(), requirement.schema.clone(), ctx).kind(),
                SchemaKind::False
            )
        });
        if !disjoint {
            continue;
        }
        total = match total {
            // Past the representable range the total stays where it is, which only understates it.
            Some(current) => current.clone().checked_add(&minimum).or(Some(current)),
            None => Some(minimum),
        };
        summed.push(&requirement.schema);
    }
    debug_assert!(
        requirements
            .iter()
            .map(ContainsConstraint::effective_minimum)
            .max()
            .unwrap_or_default()
            <= total.clone().unwrap_or_default(),
        "the total is at least the largest single `minContains`"
    );
    total
}

/// The longest array `uniqueItems` accepts when the tail draws from a finite domain: every element
/// past the prefix comes out of that domain, and a prefix position whose own schema stays inside it
/// competes for the same values instead of contributing one of its own. A tail written as a pointer
/// draws from the body it names, read where the run resolves pointers.
/// ```text
/// e.g.  {"prefixItems": [{"const": true}], "items": {"type": "boolean"}, "uniqueItems": true}
///       =>  maximum length 2, not 3
///       {"items": {"$ref": "#/$defs/bit"}, "uniqueItems": true, "$defs": {"bit": {"type": "boolean"}}}
///       =>  maximum length 2, once the pointer is read
/// ```
fn distinct_max_length(
    leaf: &ArrayLeaf,
    ctx: &CanonicalizationContext,
) -> Option<BoundCardinality> {
    let tail = follow_references(leaf.items.clone()?, ctx);
    let domain = tail.kind().finite_domain_size()?;
    let independent = leaf
        .prefix
        .iter()
        .filter(|schema| intersect((*schema).clone(), tail.clone(), ctx) != **schema)
        .count() as u64;
    Some(BoundCardinality::from(domain.saturating_add(independent)))
}

/// Check the `contains` keywords against the element schemas: a `contains` matches only at a
/// position whose own schema shares a value with it, so a `minContains` above the number of such
/// positions leaves the leaf empty.
/// ```text
/// e.g.  {"type": "array", "contains": {"type": "integer"}, "items": {"type": "string"}}
///       =>  false
/// ```
fn reconcile_contains_positions(leaf: &ArrayLeaf, ctx: &CanonicalizationContext) -> bool {
    for requirement in &leaf.contains {
        let minimum = requirement.effective_minimum();
        if minimum.is_zero() {
            continue;
        }
        // Every element past the prefix is checked by the tail alone, so once one of those
        // positions can match the `contains`, so can any number of them.
        let tail_reachable = leaf
            .lengths
            .maximum
            .as_ref()
            .is_none_or(|max| BoundCardinality::from(leaf.prefix.len() as u64) < *max);
        if tail_reachable {
            let tail = leaf.items.clone().unwrap_or_else(Schema::truthy);
            if !matches!(
                intersect(tail, requirement.schema.clone(), ctx).kind(),
                SchemaKind::False
            ) {
                continue;
            }
        }
        let matching = leaf
            .prefix
            .iter()
            .filter(|schema| {
                !matches!(
                    intersect((*schema).clone(), requirement.schema.clone(), ctx).kind(),
                    SchemaKind::False
                )
            })
            .count();
        if BoundCardinality::from(matching as u64) < minimum {
            return false;
        }
    }
    true
}

/// Bring an array leaf's per-index and tail element constraints into canonical form.
fn normalize_items(leaf: &mut ArrayLeaf) {
    // A tail accepting every value constrains no element beyond the prefix.
    if leaf
        .items
        .as_ref()
        .is_some_and(|tail| matches!(tail.kind(), SchemaKind::True))
    {
        leaf.items = None;
    }
    // A rejecting tail forbids every element beyond the prefix, capping the length at the prefix.
    // e.g.  {"type": "array", "prefixItems": [A, B], "items": false}
    //       =>  {"type": "array", "prefixItems": [A, B], "maxItems": 2}
    if leaf
        .items
        .as_ref()
        .is_some_and(|tail| matches!(tail.kind(), SchemaKind::False))
    {
        let prefix_len = leaf.prefix.len();
        cap_length(leaf, prefix_len);
    }
    // A rejecting prefix schema forbids any array reaching its index, capping the length there.
    // e.g.  {"type": "array", "prefixItems": [A, false]}
    //       =>  {"type": "array", "prefixItems": [A], "maxItems": 1}
    if let Some(rejecting) = leaf
        .prefix
        .iter()
        .position(|schema| matches!(schema.kind(), SchemaKind::False))
    {
        cap_length(leaf, rejecting);
    }
    // No array reaches a prefix index at or beyond the maximum length, so those schemas never
    // apply.
    if leaf.lengths.maximum.is_some() {
        let keep = reachable_prefix_len(leaf);
        leaf.prefix.truncate(keep);
    }
    // The tail governs the elements past the prefix, which an array capped at the prefix length
    // has none of.
    // e.g.  {"type": "array", "maxItems": 2, "prefixItems": [A, B], "items": C}
    //       =>  {"type": "array", "maxItems": 2, "prefixItems": [A, B]}
    if unreachable_tail(leaf) {
        leaf.items = None;
    }
    // A trailing prefix schema that repeats the tail is already covered by it, tail-of-`true` included.
    // e.g.  {"type": "array", "prefixItems": [A, B], "items": B}
    //       =>  {"type": "array", "prefixItems": [A], "items": B}
    while leaf.prefix.last().is_some_and(|last| match &leaf.items {
        Some(tail) => last == tail,
        None => matches!(last.kind(), SchemaKind::True),
    }) {
        leaf.prefix.pop();
    }
    debug_assert!(
        !leaf
            .prefix
            .iter()
            .any(|schema| matches!(schema.kind(), SchemaKind::False)),
        "a rejecting prefix schema survived normalization"
    );
    debug_assert!(
        reachable_prefix_len(leaf) == leaf.prefix.len(),
        "a prefix schema beyond the maximum length remained after normalization"
    );
    debug_assert!(
        !unreachable_tail(leaf),
        "a tail beyond the maximum length remained after normalization"
    );
}

/// Whether the maximum length leaves no element for the tail to check.
fn unreachable_tail(leaf: &ArrayLeaf) -> bool {
    leaf.items.is_some()
        && leaf
            .lengths
            .maximum
            .as_ref()
            .is_some_and(|max| *max <= BoundCardinality::from(leaf.prefix.len() as u64))
}

/// The number of leading prefix schemas an array within the window can actually reach.
fn reachable_prefix_len(leaf: &ArrayLeaf) -> usize {
    leaf.prefix
        .iter()
        .enumerate()
        .take_while(|(index, _)| {
            leaf.lengths
                .maximum
                .as_ref()
                .is_none_or(|max| BoundCardinality::from(*index as u64) < *max)
        })
        .count()
}

/// Cap the length window so no array reaches index `max_length`, then drop the unreachable prefix
/// tail and the now-unreachable element tail.
fn cap_length(leaf: &mut ArrayLeaf, max_length: usize) {
    let max_length = BoundCardinality::from(max_length as u64);
    leaf.lengths.maximum = Some(match leaf.lengths.maximum.take() {
        Some(max) => max.min(max_length),
        None => max_length,
    });
    let keep = reachable_prefix_len(leaf);
    leaf.prefix.truncate(keep);
    leaf.items = None;
}

/// Keep the arrays both leaves accept: the narrower window, the distinctness both require, and
/// elements both leaves accept at every index. `None` when one side requires distinct elements and
/// the other a repeat, which no array does at once.
fn intersect_array_leaves(
    first: &ArrayLeaf,
    second: &ArrayLeaf,
    ctx: &CanonicalizationContext,
) -> Option<ArrayLeaf> {
    let distinctness = match (first.distinctness, second.distinctness) {
        (Distinctness::Unconstrained, other) | (other, Distinctness::Unconstrained) => other,
        (Distinctness::AllDistinct, Distinctness::AllDistinct) => Distinctness::AllDistinct,
        (Distinctness::SomeRepeated, Distinctness::SomeRepeated) => Distinctness::SomeRepeated,
        (Distinctness::AllDistinct, Distinctness::SomeRepeated)
        | (Distinctness::SomeRepeated, Distinctness::AllDistinct) => return None,
    };
    let length = first.prefix.len().max(second.prefix.len());
    let mut prefix = Vec::with_capacity(length);
    for index in 0..length {
        // The longer prefix always provides a schema at every index below `length`, so an index the
        // shorter one leaves open falls back to its tail, and the pair always has something to keep.
        let left = element_constraint(first, index);
        let right = element_constraint(second, index);
        prefix.push(intersect(left, right, ctx));
    }
    let items = match (&first.items, &second.items) {
        (Some(left), Some(right)) => Some(intersect(left.clone(), right.clone(), ctx)),
        (items, None) | (None, items) => items.clone(),
    };
    let mut contains = first.contains.clone();
    contains.extend(second.contains.iter().cloned());
    Some(ArrayLeaf {
        lengths: first.lengths.clone().intersect(second.lengths.clone()),
        distinctness,
        prefix,
        items,
        contains,
    })
}

/// The schema a leaf places on the element at `index`: its prefix schema there, or the tail once
/// the prefix runs out.
fn element_schema(leaf: &ArrayLeaf, index: usize) -> Option<&Schema> {
    leaf.prefix.get(index).or(leaf.items.as_ref())
}

/// [`element_schema`] with an unconstrained element written out.
fn element_constraint(leaf: &ArrayLeaf, index: usize) -> Schema {
    element_schema(leaf, index)
        .cloned()
        .unwrap_or_else(Schema::truthy)
}

/// Whether any two elements are the same value. Members are normalized, so `1` and `1.0` compare
/// equal here just as they do at validation.
fn has_duplicate_elements(elements: &[Value]) -> bool {
    elements
        .iter()
        .enumerate()
        .any(|(index, element)| elements[..index].contains(element))
}

/// Whether the elements repeat, or do not, as the leaf requires.
fn satisfies_distinctness(leaf: &ArrayLeaf, elements: &[Value]) -> bool {
    match leaf.distinctness {
        Distinctness::Unconstrained => true,
        Distinctness::AllDistinct => !has_duplicate_elements(elements),
        Distinctness::SomeRepeated => has_duplicate_elements(elements),
    }
}

/// Whether the leaf accepts `items`: length, distinctness, `contains` counts, and each element's
/// schema.
fn array_leaf_accepts(
    leaf: &ArrayLeaf,
    items: &[Value],
    form: NumberForm,
    ctx: &CanonicalizationContext,
) -> Verdict {
    if !leaf
        .lengths
        .contains(&BoundCardinality::from(items.len() as u64))
    {
        return Verdict::Rejects;
    }
    if !satisfies_distinctness(leaf, items) {
        return Verdict::Rejects;
    }
    contains_verdict(
        &leaf.contains,
        items,
        UncheckableKeyword::Undecided,
        form,
        ctx,
    )
    .and(Verdict::all(items.iter().enumerate().map(
        |(index, element)| match element_schema(leaf, index) {
            Some(schema) => {
                accepts_in_form(schema, element, UncheckableKeyword::Undecided, form, ctx)
            }
            None => Verdict::Accepts,
        },
    )))
}

/// How the `contains` keywords read `elements`. An undecided element leaves the matching count an
/// interval: `definite` counts sure matches, `possible` also the undecided ones. A window missed
/// at both readings rejects; one missed at only one stays undecided.
fn contains_verdict(
    requirements: &[ContainsConstraint],
    elements: &[Value],
    uncheckable: UncheckableKeyword,
    form: NumberForm,
    ctx: &CanonicalizationContext,
) -> Verdict {
    let mut verdict = Verdict::Accepts;
    for requirement in requirements {
        let mut definite: u64 = 0;
        let mut possible: u64 = 0;
        for element in elements {
            match accepts_in_form(&requirement.schema, element, uncheckable, form, ctx) {
                Verdict::Accepts => {
                    definite += 1;
                    possible += 1;
                }
                Verdict::Unknown => possible += 1,
                Verdict::Rejects => {}
            }
        }
        let definite = BoundCardinality::from(definite);
        let possible = BoundCardinality::from(possible);
        if possible < requirement.effective_minimum()
            || requirement
                .maximum
                .as_ref()
                .is_some_and(|max| definite > *max)
        {
            return Verdict::Rejects;
        }
        if definite < requirement.effective_minimum()
            || requirement
                .maximum
                .as_ref()
                .is_some_and(|max| possible > *max)
        {
            verdict = Verdict::Unknown;
        }
    }
    verdict
}

/// How a leaf restricts a candidate member: kept whole, emptied, or pinned to the ways of writing
/// it (`1` or `1.0`) the nested schemas accept.
enum MemberRestriction {
    Full,
    Empty,
    Partial(Schema),
}

/// Restrict `member` to the arrays the leaf accepts. `Partial` arises when a nested constraint
/// accepts the member as `1` but not as `1.0`, or when a symbolic `contains` is undecidable.
// e.g.  Draft 4, allOf [
//         {"enum": [[1]]},
//         {"items": {"type": "integer"}}
//       ]  =>  {"type": "array", "items": [{"type": "integer", "enum": [1]}],
//              "minItems": 1, "maxItems": 1}
fn restrict_array_member(
    leaf: &ArrayLeaf,
    member: &CanonicalJson,
    ctx: &CanonicalizationContext,
) -> MemberRestriction {
    let Value::Array(elements) = member.as_value() else {
        return MemberRestriction::Empty;
    };
    if !leaf
        .lengths
        .contains(&BoundCardinality::from(elements.len() as u64))
    {
        return MemberRestriction::Empty;
    }
    if !satisfies_distinctness(leaf, elements) {
        return MemberRestriction::Empty;
    }
    // Counting the elements of a finite member leaves the `contains` undecided across a symbolic
    // reference, a Draft 4 integer type or a custom format, and that `contains` must remain on the
    // member. A keyword no checker covers is already counted toward both `minContains` and
    // `maxContains`.
    let (mut full, contains) = match contains_verdict(
        &leaf.contains,
        elements,
        UncheckableKeyword::Skipped,
        NumberForm::Both,
        ctx,
    ) {
        Verdict::Rejects => return MemberRestriction::Empty,
        Verdict::Unknown => (false, leaf.contains.clone()),
        Verdict::Accepts => (true, Vec::new()),
    };
    debug_assert!(
        contains.is_empty()
            || !ctx.integer_valued_numbers_are_integers()
            || ctx.has_custom_formats()
            || ctx.saw_inexact_intersection()
            || leaf
                .contains
                .iter()
                .any(|requirement| requirement.schema.contains_reference()),
        "outside Draft 4 only `contains` holding a reference or a custom format remain on a finite member checked exactly"
    );
    let mut restricted = Vec::with_capacity(elements.len());
    for (index, element) in elements.iter().enumerate() {
        let pin = Schema::new(SchemaKind::Const(CanonicalJson::from_value(element)));
        let entry = match element_schema(leaf, index) {
            None => pin,
            Some(schema) => {
                let entry = intersect(schema.clone(), pin.clone(), ctx);
                if matches!(entry.kind(), SchemaKind::False) {
                    return MemberRestriction::Empty;
                }
                // Compared through what a pointer names, or the pin handed back as the pointer
                // that names it would read as a narrowing that never happened.
                if follow_references(entry.clone(), ctx) != pin {
                    full = false;
                }
                entry
            }
        };
        restricted.push(entry);
    }
    if full {
        debug_assert!(
            contains.is_empty(),
            "a fully accepted array has no unresolved `contains`"
        );
        return MemberRestriction::Full;
    }
    let length = BoundCardinality::from(elements.len() as u64);
    MemberRestriction::Partial(array_leaf(
        ArrayLeaf {
            lengths: LengthBounds {
                minimum: Some(length.clone()),
                maximum: Some(length),
            },
            // Element pinning preserves elementwise equality, so the member's own repeats
            // stay and the pinned tuple needs no distinctness constraint of its own.
            distinctness: Distinctness::Unconstrained,
            prefix: restricted,
            items: None,
            contains,
        },
        ctx,
    ))
}

/// Whether the schema `violation` needs some key to break accepts every key, or every value.
pub(crate) fn no_key_breaks(violation: &ObjectViolation) -> bool {
    match violation {
        ObjectViolation::NameFails(violated) => {
            matches!(violated.kind(), SchemaKind::True)
                || matches!(violated.kind(), SchemaKind::MultiType(set) if set.contains(JsonType::String))
        }
        ObjectViolation::UndeclaredValueFails { additional, .. } => {
            matches!(additional.kind(), SchemaKind::True)
        }
        ObjectViolation::PatternValueFails { schema, .. } => {
            matches!(schema.kind(), SchemaKind::True)
        }
    }
}

/// Pack an object keyword set into a node, collapsing the leaves that say something simpler.
pub(crate) fn object_leaf(mut leaf: ObjectLeaf, ctx: &CanonicalizationContext) -> Schema {
    normalize_additional(&mut leaf, ctx);
    normalize_property_names(&mut leaf, ctx);
    // A violation no key can cause accepts nothing.
    // e.g.  {"type": "object", "not": {"additionalProperties": {"$ref": "#/$defs/any"}}}
    //       with `any` accepting every value  =>  {"not": {}}
    if leaf.violations.iter().any(no_key_breaks) {
        return Schema::falsy();
    }
    // Every key must satisfy the constraint, yet a violation needs one that breaks it.
    if let Some(names) = &leaf.property_names {
        for violation in &leaf.violations {
            let ObjectViolation::NameFails(violated) = violation else {
                continue;
            };
            if violated == names {
                return Schema::falsy();
            }
            if let Some(values) = names.kind().finite_values() {
                if values.iter().all(|value| {
                    matches!(value.as_value(), Value::String(key)
                    if matches!(accepts_key(violated, key, ctx), Verdict::Accepts))
                }) {
                    return Schema::falsy();
                }
            }
        }
    }
    // Every undeclared key's value must satisfy `additionalProperties`, yet a violation needs one
    // that breaks it.
    if let Some(leaf_additional) = &leaf.additional {
        for violation in &leaf.violations {
            if let ObjectViolation::UndeclaredValueFails {
                names,
                patterns,
                additional,
            } = violation
            {
                if additional == leaf_additional
                    && leaf.properties.keys().eq(names.iter())
                    && leaf.pattern_properties.keys().eq(patterns.iter())
                {
                    return Schema::falsy();
                }
            }
        }
    }
    // A required key already breaks the schema a `NameFails` violation names, so the key alone is
    // the breaking key the violation needs; keeping the violation would give one value set two
    // forms.
    // e.g.  allOf [{"not": {"type": "object", "propertyNames": {"maxLength": 2}}},
    //              {"type": "object", "required": ["abc"]}]
    //       =>  {"type": "object", "required": ["abc"]}
    let required = &leaf.required;
    leaf.violations.retain(|violation| {
        let ObjectViolation::NameFails(violated) = violation else {
            return true;
        };
        !required
            .iter()
            .any(|key| matches!(accepts_key(violated, key, ctx), Verdict::Rejects))
    });
    // A remaining violation needs a key none of the required ones can be, so it needs a key beyond
    // them; `maxProperties` then has to leave room for one, or no object can have the violation.
    // e.g.  {"type": "object", "maxProperties": 1, "minProperties": 1, "required": ["a"],
    //        "properties": {"a": {"type": "string"}},
    //        "not": {"type": "object", "propertyNames": {"enum": ["a", "b"]}}}
    //       =>  {"not": {}}
    if leaf
        .effective_maximum()
        .as_ref()
        .is_some_and(|max| *max <= leaf.required_count())
        && leaf.violations.iter().any(|violation| match violation {
            ObjectViolation::NameFails(violated) => required
                .iter()
                .all(|key| matches!(accepts_key(violated, key, ctx), Verdict::Accepts)),
            ObjectViolation::UndeclaredValueFails {
                names, patterns, ..
            } => required.iter().all(|key| {
                names.contains(key)
                    || patterns
                        .iter()
                        .any(|pattern| matches_key(pattern, key, ctx))
            }),
            ObjectViolation::PatternValueFails { pattern, .. } => {
                required.iter().all(|key| !matches_key(pattern, key, ctx))
            }
        })
    {
        return Schema::falsy();
    }
    drop_additional_no_key_reaches(&mut leaf, ctx);
    expand_additional_over_accepted_keys(&mut leaf, ctx);
    // A leaf with no keyword left accepts every object, which the bare type set already describes;
    // keeping the leaf shape would give one value set two IR forms.
    if leaf.spans_domain() {
        return type_set_schema(JsonTypeSet::from(JsonType::Object));
    }
    // A stored `propertyNames` says something about the keys, in the domain keys live in: one
    // accepting every string or none at all was merged into the keywords above, and one narrowing
    // never reached was dropped there rather than left for a reader that cannot read it.
    debug_assert!(
        !leaf.property_names.as_ref().is_some_and(|names| {
            !is_string_domain(names.kind())
                || matches!(names.kind(), SchemaKind::False)
                || matches!(names.kind(), SchemaKind::MultiType(set) if *set == JsonTypeSet::from(JsonType::String))
        }),
        "a key constraint survived normalization without constraining keys"
    );
    // A key no applicable schema leaves a value for can never be present, so requiring it accepts
    // nothing. Several schemas can apply to one key, and each alone may still accept something.
    // e.g.  {"type": "object", "properties": {"a": false}, "required": ["a"]}  =>  {"not": {}}
    // e.g.  {"type": "object", "required": ["ab"],
    //        "patternProperties": {"^a": {"type": "string"}, "b$": {"type": "integer"}}}
    //       =>  {"not": {}}
    if required_key_accepts_nothing(&leaf, ctx) {
        return Schema::falsy();
    }
    // A key the property names reject can never be present, so requiring it accepts nothing.
    // Collapsing to `False` narrows the schema, so only a definite rejection collapses.
    // e.g.  {"type": "object", "propertyNames": {"const": "foo"}, "required": ["bar"]}
    //       =>  {"not": {}}
    if let Some(names) = &leaf.property_names {
        // Both lists are sorted, so one walk over a finite set of names decides every required key.
        let rejects_one = if let Some(values) = names.kind().finite_values() {
            let mut accepted = AscendingMembership::new(values);
            leaf.required.iter().any(|key| !accepted.holds(key))
        } else {
            leaf.required
                .iter()
                .any(|key| matches!(accepts_key(names, key, ctx), Verdict::Rejects))
        };
        if rejects_one {
            return Schema::falsy();
        }
    }
    // Property entries saying nothing go first; otherwise the matching patterns merge into such a
    // key, which then keeps an entry the pattern-only form lacks.
    normalize_properties(&mut leaf, ctx);
    normalize_pattern_properties(&mut leaf, ctx);
    // Required keys filling `maxProperties` leave no slot for any other key, so an entry
    // outside them can never see its key present.
    // e.g.  {"type": "object", "maxProperties": 1, "required": ["b"],
    //        "properties": {"a": {"type": "string"}}}
    //       =>  {"type": "object", "maxProperties": 1, "required": ["b"]}
    if leaf
        .sizes
        .maximum
        .as_ref()
        .is_some_and(|max| *max == leaf.required_count())
    {
        let required = &leaf.required;
        leaf.properties
            .retain(|key, _| required.binary_search(key).is_ok());
    }
    // A required key already needs one property present, and so does a violation, which needs a
    // key that breaks a rule, so a minimum they cover adds nothing.
    // e.g.  {"type": "object", "required": ["a", "b"], "minProperties": 2}
    //       =>  {"type": "object", "required": ["a", "b"]}
    // e.g.  {"type": "object", "minProperties": 1, "not": {"propertyNames": {"pattern": "^a"}}}
    //       =>  {"type": "object", "not": {"propertyNames": {"pattern": "^a"}}}
    let mut implied_size = leaf.required_count();
    if !leaf.violations.is_empty() && implied_size.is_zero() {
        implied_size = BoundCardinality::from(1);
    }
    if leaf
        .sizes
        .minimum
        .as_ref()
        .is_some_and(|min| *min <= implied_size)
    {
        leaf.sizes.minimum = None;
    }
    // A finite set of accepted keys caps the property count, so a maximum it covers says nothing
    // more. e.g.  {"type": "object", "propertyNames": {"const": "foo"}, "maxProperties": 1}
    //       =>  {"type": "object", "propertyNames": {"const": "foo"}}
    if let Some(accepted) = leaf.accepted_key_count() {
        if leaf
            .sizes
            .maximum
            .as_ref()
            .is_some_and(|max| *max >= accepted)
        {
            leaf.sizes.maximum = None;
        }
    }
    let Some(leaf) = NonEmpty::new(leaf) else {
        return Schema::falsy();
    };
    // A maximum of zero present keys accepts the empty object and nothing else, whether written as
    // `maxProperties: 0` or as a finite key set whose every key is forbidden; a required key or a
    // violation would have emptied the leaf above, as both need a key the maximum leaves no room
    // for.
    // e.g.  {"type": "object", "maxProperties": 0}  =>  {"const": {}}
    // e.g.  {"type": "object", "propertyNames": {"const": "a"}, "properties": {"a": false}}
    //       =>  {"const": {}}
    if leaf
        .get()
        .effective_maximum()
        .as_ref()
        .is_some_and(BoundCardinality::is_zero)
    {
        return Schema::new(SchemaKind::Const(CanonicalJson::from_value(
            &Value::Object(serde_json::Map::new()),
        )));
    }
    if leaf.get().spans_domain() {
        return type_set_schema(JsonTypeSet::from(JsonType::Object));
    }
    Schema::normal_object(leaf, ctx.generation())
}

/// Bring `propertyNames` into normal form: dropped when it accepts every string, and read as
/// `maxProperties: 0` when it accepts none.
fn normalize_property_names(leaf: &mut ObjectLeaf, ctx: &CanonicalizationContext) {
    let Some(names) = leaf.property_names.take() else {
        return;
    };
    // Narrowing first is what lets one pass reach normal form: a constraint accepting no string,
    // such as `{"type": "integer"}`, only becomes `False` once the other types are cut away.
    // A constraint already in the string domain skips the intersection it would be an identity of;
    // every stored constraint passes through here again on each union or intersection.
    let names = if is_string_domain(names.kind()) {
        names
    } else {
        narrow_to_strings(names, ctx)
    };
    // Every key is a string, so a constraint accepting all of them constrains nothing.
    if matches!(names.kind(), SchemaKind::MultiType(set) if *set == JsonTypeSet::from(JsonType::String))
    {
        return;
    }
    // No key can be present, which is what an empty object says.
    // e.g.  {"type": "object", "propertyNames": false}  =>  {"const": {}}
    if matches!(names.kind(), SchemaKind::False) {
        leaf.sizes = leaf.sizes.clone().intersect(LengthBounds {
            minimum: None,
            maximum: Some(BoundCardinality::from(0)),
        });
        return;
    }
    // Narrowing gives up once the run is out of intersections, leaving a constraint that says
    // nothing about keys. Keeping it would leave a leaf whose readers cannot read it; the run is
    // discarded whole, so dropping it here only has to leave the leaf readable.
    if !is_string_domain(names.kind()) {
        debug_assert!(
            ctx.outgrew_distribution(),
            "a key constraint outside the string domain survived a narrowing that could run"
        );
        // Dropping it widens the leaf, which `holds_exactly` would otherwise read as exact.
        ctx.record_inexact_intersection();
        return;
    }
    leaf.property_names = Some(names);
}

/// Drop an `additionalProperties` that adds nothing: one accepting every value says nothing,
/// and one accepting none closes the map, which `propertyNames` states.
fn normalize_additional(leaf: &mut ObjectLeaf, ctx: &CanonicalizationContext) {
    let Some(additional) = leaf.additional.take() else {
        return;
    };
    if matches!(additional.kind(), SchemaKind::True) {
        return;
    }
    // `additionalProperties: false` closes the map to the declared keys - including every key a
    // pattern entry matches, or those would be excluded too.
    if matches!(additional.kind(), SchemaKind::False) {
        let named = leaf.properties.keys().map(|key| {
            Schema::new(SchemaKind::Const(CanonicalJson::from_value(
                &Value::String(key.to_string()),
            )))
        });
        let matched = leaf.pattern_properties.keys().map(|pattern| {
            string_leaf(
                StringLeaf {
                    patterns: vec![Arc::clone(pattern)],
                    ..StringLeaf::default()
                },
                ctx,
            )
        });
        let allowed = union(named.chain(matched).collect(), ctx);
        leaf.property_names = Some(match leaf.property_names.take() {
            Some(names) => intersect(names, allowed, ctx),
            None => allowed,
        });
        return;
    }
    leaf.additional = Some(additional);
}

/// Drop an `additionalProperties` that checks no key: where `patternProperties` already matches
/// every key `propertyNames` accepts, it applies to nothing.
/// e.g.  {"type": "object", "propertyNames": {"pattern": "^a"},
///        "patternProperties": {"^a": {"type": "integer"}}, "additionalProperties": {"type": "string"}}
///       =>  the same leaf without `additionalProperties`
fn drop_additional_no_key_reaches(leaf: &mut ObjectLeaf, ctx: &CanonicalizationContext) {
    if leaf.additional.is_none() || leaf.pattern_properties.is_empty() {
        return;
    }
    let Some(names) = leaf.property_names.as_ref() else {
        return;
    };
    // A finite key set is checked key by key; otherwise a constraint requiring a pattern the map
    // also lists matches every key it accepts.
    let unreachable = match names.kind().finite_values() {
        Some(values) => values.iter().all(|value| {
            matches!(value.as_value(), Value::String(key)
                if leaf
                    .pattern_properties
                    .keys()
                    .any(|pattern| matches_key(pattern, key, ctx)))
        }),
        // An infinite key set is decided on the pattern alone. Two patterns matching the same
        // strings but written differently are left alone: deciding that needs regex equivalence,
        // and being wrong here would drop an `additionalProperties` that does apply to a key.
        None => matches!(names.kind(), SchemaKind::String(names)
            if names
                .get()
                .patterns
                .iter()
                .any(|pattern| leaf.pattern_properties.contains_key(pattern))),
    };
    if unreachable {
        leaf.additional = None;
    }
}

/// A finite `propertyNames` leaves no room for unnamed keys beyond its members, so
/// `additionalProperties` becomes their entries and goes; the two forms would otherwise name one
/// value set twice.
/// e.g.  {"type": "object", "propertyNames": {"const": "a"}, "additionalProperties": {"type": "integer"}}
///       =>  {"type": "object", "propertyNames": {"const": "a"}, "properties": {"a": {"type": "integer"}}}
fn expand_additional_over_accepted_keys(leaf: &mut ObjectLeaf, ctx: &CanonicalizationContext) {
    if leaf.additional.is_none() {
        return;
    }
    let Some(keys) = accepted_keys(leaf) else {
        return;
    };
    let additional = leaf
        .additional
        .take()
        .expect("the early return proved an `additionalProperties` present");
    for key in keys {
        // `additionalProperties` never applies to a key the pattern map matches, which keeps that
        // entry instead.
        if leaf
            .pattern_properties
            .keys()
            .any(|pattern| matches_key(pattern, &key, ctx))
        {
            continue;
        }
        leaf.properties.or_insert_with(key, || additional.clone());
    }
}

/// Drop the property schemas that say nothing: one accepting every value, and one whose key
/// `propertyNames` rejects, since that key can never be present to be checked.
fn normalize_properties(leaf: &mut ObjectLeaf, ctx: &CanonicalizationContext) {
    let names = leaf.property_names.clone();
    let has_additional = leaf.additional.is_some();
    // A finite `propertyNames` decides every key by membership, and the property map hands the
    // keys over in the order the set is sorted in, so one walk over it decides the whole map.
    let mut accepted = names
        .as_ref()
        .and_then(|names| names.kind().finite_values())
        .map(AscendingMembership::new);
    leaf.properties.retain(|key, schema| {
        // Dropping the entry loses what it says about the key, so only a key the constraint
        // definitely rejects lets the entry go. Beside `additionalProperties` an unconstrained
        // entry still exempts its key, so it stays.
        let named = match (&mut accepted, &names) {
            (Some(accepted), _) => accepted.holds(key),
            (None, Some(names)) => !matches!(accepts_key(names, key, ctx), Verdict::Rejects),
            (None, None) => true,
        };
        named && (has_additional || !matches!(schema.kind(), SchemaKind::True))
    });
}

/// Merge the pattern map into the keywords able to hold what it says: an entry saying nothing goes
/// unless it exempts matching keys from `additionalProperties`; a pattern matching a named key
/// moves onto that key's schema.
fn normalize_pattern_properties(leaf: &mut ObjectLeaf, ctx: &CanonicalizationContext) {
    let has_additional = leaf.additional.is_some();
    leaf.pattern_properties
        .retain(|_, schema| has_additional || !matches!(schema.kind(), SchemaKind::True));
    if leaf.pattern_properties.is_empty() {
        return;
    }
    // A `propertyNames` accepting a finite set leaves no key outside it for a pattern to reach, so
    // the pattern schemas move onto the keys they match and the patterns themselves go.
    // e.g.  {"type": "object", "propertyNames": {"const": "b"},
    //        "patternProperties": {"^a": {"type": "integer"}}}
    //       =>  {"type": "object", "propertyNames": {"const": "b"}}
    if let Some(keys) = accepted_keys(leaf) {
        let patterns = std::mem::take(&mut leaf.pattern_properties);
        for key in keys {
            merge_matching_patterns(&mut leaf.properties, &patterns, &key, ctx);
        }
        drop_entries_accepting_everything(leaf, has_additional);
        return;
    }
    // A named key is checked by its own schema and by every pattern matching it, so the two merge
    // together. The pattern stays: it still reaches the keys the property map does not name.
    // e.g.  {"type": "object", "properties": {"ab": {"type": "string"}},
    //        "patternProperties": {"^a": {"minLength": 2}}}
    //       =>  properties `ab` holds both, and `^a` still checks `ac`
    let patterns = leaf.pattern_properties.clone();
    let keys: Vec<Arc<str>> = leaf.properties.keys().cloned().collect();
    for key in keys {
        merge_matching_patterns(&mut leaf.properties, &patterns, &key, ctx);
    }
    drop_entries_accepting_everything(leaf, has_additional);
}

/// Drop the entries a merge left accepting every value, as `normalize_properties` does before it:
/// a pattern pointing at a definition that accepts everything makes its keys' entries say nothing.
fn drop_entries_accepting_everything(leaf: &mut ObjectLeaf, has_additional: bool) {
    if !has_additional {
        leaf.properties
            .retain(|_, schema| !matches!(schema.kind(), SchemaKind::True));
    }
}

/// Intersect into `properties` what every pattern matching `key` requires of it.
fn merge_matching_patterns(
    properties: &mut PropertyMap,
    patterns: &PropertyMap,
    key: &Arc<str>,
    ctx: &CanonicalizationContext,
) {
    for (pattern, schema) in patterns {
        if !matches_key(pattern, key, ctx) {
            continue;
        }
        let merged = match properties.remove(key) {
            Some(existing) => intersect(existing, schema.clone(), ctx),
            None => schema.clone(),
        };
        properties.insert(Arc::clone(key), merged);
    }
}

/// The keys a finite `propertyNames` accepts, when the leaf has one.
fn accepted_keys(leaf: &ObjectLeaf) -> Option<Vec<Arc<str>>> {
    let values = leaf.property_names.as_ref()?.kind().finite_values()?;
    Some(
        values
            .iter()
            .map(|value| {
                let Value::String(key) = value.as_value() else {
                    unreachable!(
                        "a key constraint survives normalization only in the string domain"
                    )
                };
                Arc::from(key.as_str())
            })
            .collect(),
    )
}

/// What the leaf requires of `key`: its entry, or `additionalProperties` where that applies,
/// intersected with every matching pattern schema.
fn key_schema(leaf: &ObjectLeaf, key: &str, ctx: &CanonicalizationContext) -> Schema {
    let mut schema = leaf
        .properties
        .get(key)
        .or_else(|| additional_for_unnamed_key(leaf, key, ctx))
        .cloned()
        .unwrap_or_else(Schema::truthy);
    for (pattern, pattern_schema) in &leaf.pattern_properties {
        if matches_key(pattern, key, ctx) {
            schema = intersect(schema, pattern_schema.clone(), ctx);
        }
    }
    schema
}

/// Whether no value of some required key satisfies every schema that applies to it.
fn required_key_accepts_nothing(leaf: &ObjectLeaf, ctx: &CanonicalizationContext) -> bool {
    let rejects = |schema: &Schema| matches!(schema.kind(), SchemaKind::False);
    if !leaf.pattern_properties.is_empty() {
        return leaf
            .required
            .iter()
            .any(|key| rejects(&key_schema(leaf, key, ctx)));
    }
    // `additionalProperties: false` became `propertyNames` before this check, so without patterns
    // only a `false` entry rejects a key: walk the entries rather than every key.
    leaf.properties
        .iter()
        .any(|(key, schema)| rejects(schema) && leaf.required.binary_search(key).is_ok())
}

/// Whether the pattern reaches `key`; a pattern matches anywhere in it, as `pattern` does.
pub(crate) fn matches_key(pattern: &Arc<str>, key: &str, ctx: &CanonicalizationContext) -> bool {
    let matcher = ctx
        .compile_regex(pattern)
        .expect("pattern validated during parsing");
    ctx.matches(&matcher, key)
}

/// Restrict `propertyNames` to the string domain: keys are always strings, so the branches a bare
/// keyword keeps for other types say nothing about them.
fn narrow_to_strings(names: Schema, ctx: &CanonicalizationContext) -> Schema {
    let strings = Schema::new(SchemaKind::MultiType(JsonTypeSet::from(JsonType::String)));
    intersect(names, strings, ctx)
}

/// Whether every value the schema accepts is a string, making a narrowing intersection an identity.
fn is_string_domain(kind: &SchemaKind) -> bool {
    match kind {
        SchemaKind::Const(value) => value.as_value().is_string(),
        SchemaKind::Enum(values) => values
            .as_slice()
            .iter()
            .all(|value| value.as_value().is_string()),
        SchemaKind::String(_) | SchemaKind::False => true,
        SchemaKind::MultiType(set) => *set == JsonTypeSet::from(JsonType::String),
        SchemaKind::AnyOf(branches) => branches
            .as_slice()
            .iter()
            .all(|branch| is_string_domain(branch.kind())),
        SchemaKind::AllOf(branches) => branches
            .as_slice()
            .iter()
            .any(|branch| is_string_domain(branch.kind())),
        // A typed group exists only under Draft 4, which has no `propertyNames`; grouping it here
        // keeps the result conservative, and narrowing is the identity on any string-domain schema.
        SchemaKind::True
        | SchemaKind::TypedGroup { .. }
        | SchemaKind::Integer(_)
        | SchemaKind::Number(_)
        | SchemaKind::Array(_)
        | SchemaKind::Object(_)
        | SchemaKind::Not(_)
        | SchemaKind::OneOf(_)
        | SchemaKind::Reference(_)
        | SchemaKind::Raw(_) => false,
    }
}

/// Whether `propertyNames` accepts `key`.
fn accepts_key(names: &Schema, key: &str, ctx: &CanonicalizationContext) -> Verdict {
    match names.kind() {
        SchemaKind::Const(value) => {
            Verdict::from_bool(matches!(value.as_value(), Value::String(text) if text == key))
        }
        SchemaKind::Enum(values) => Verdict::from_bool(
            values
                .as_slice()
                .iter()
                .any(|value| matches!(value.as_value(), Value::String(text) if text == key)),
        ),
        // `propertyNames` remains on an object leaf, so an undecided keyword needs no reading of
        // its own here: the leaf that keeps it passes it to the validator.
        SchemaKind::String(leaf) => {
            let matchers = StringMatchers::compile(leaf.get(), ctx);
            string_leaf_accepts_text(leaf.get(), &matchers, key, UncheckableKeyword::Undecided)
        }
        SchemaKind::AnyOf(branches) => Verdict::any(
            branches
                .as_slice()
                .iter()
                .map(|branch| accepts_key(branch, key, ctx)),
        ),
        SchemaKind::AllOf(branches) => Verdict::all(
            branches
                .as_slice()
                .iter()
                .map(|branch| accepts_key(branch, key, ctx)),
        ),
        SchemaKind::Not(_) | SchemaKind::OneOf(_) | SchemaKind::Reference(_) => Verdict::Unknown,
        // `propertyNames` stays an `allOf` with the `string` type where a branch has no merged form
        // or the run is out of intersections, so its branches may accept any type.
        SchemaKind::MultiType(set) => Verdict::from_bool(set.contains(JsonType::String)),
        // A typed group holds integers.
        SchemaKind::TypedGroup { .. }
        | SchemaKind::False
        | SchemaKind::Integer(_)
        | SchemaKind::Number(_)
        | SchemaKind::Array(_)
        | SchemaKind::Object(_) => Verdict::Rejects,
        SchemaKind::True | SchemaKind::Raw(_) => {
            unreachable!("`propertyNames` holds neither `true` nor a whole document")
        }
    }
}

/// Whether `schema` accepts the values equal to `value` (`1` and `1.0` alike): all of them, none of
/// them, or `Unknown` where it accepts one and not the other.
// e.g.  Draft 4, {"type": "integer"} accepts `1` and rejects `1.0`  =>  `Unknown`
pub(crate) fn accepts_value(
    schema: &Schema,
    value: &Value,
    uncheckable: UncheckableKeyword,
    ctx: &CanonicalizationContext,
) -> Verdict {
    accepts_in_form(schema, value, uncheckable, NumberForm::Both, ctx)
}

/// Whether `schema` accepts `value` the way it is written, which is what exhibiting an instance
/// takes.
// e.g.  Draft 4, {"type": "integer", "minimum": 1} accepts `1` as written and rejects `1.0`
pub(crate) fn accepts_written_value(
    schema: &Schema,
    value: &Value,
    uncheckable: UncheckableKeyword,
    ctx: &CanonicalizationContext,
) -> Verdict {
    accepts_in_form(schema, value, uncheckable, NumberForm::AsWritten, ctx)
}

fn accepts_in_form(
    schema: &Schema,
    value: &Value,
    uncheckable: UncheckableKeyword,
    form: NumberForm,
    ctx: &CanonicalizationContext,
) -> Verdict {
    accepts_one_value(
        schema,
        &CheckedValue::new(value),
        uncheckable,
        form,
        ctx,
        &mut TargetVerdicts::new(),
    )
}

/// What each target read so far says about one value. A schema can combine several pointers to
/// one target, and targets that combine the same pointers can nest, so without this map one walk
/// would check the value against the same target many times.
type TargetVerdicts = BTreeMap<Arc<str>, Verdict>;

/// [`accepts_in_form`] with the targets already read against `value`.
fn accepts_one_value(
    schema: &Schema,
    value: &CheckedValue<'_>,
    uncheckable: UncheckableKeyword,
    form: NumberForm,
    ctx: &CanonicalizationContext,
    targets: &mut TargetVerdicts,
) -> Verdict {
    // A leaf of another type needs no copy of the value to intersect with.
    if kind_rejects_type(schema.kind(), value.value()) {
        return Verdict::Rejects;
    }
    let mut check = || check_one_value(schema, value, uncheckable, form, ctx, targets);
    if applies_schemas(schema) {
        ctx.checking_value(schema, value, uncheckable, form, check)
    } else {
        check()
    }
}

/// Whether a schema of this kind holds no value of `value`'s type, as the kind alone tells. `false`
/// wherever it does not tell.
pub(crate) fn kind_rejects_type(kind: &SchemaKind, value: &Value) -> bool {
    // Integers and other numbers are one type here: which numbers a schema holds is the check's call.
    let ty = match value {
        Value::Null => JsonType::Null,
        Value::Bool(_) => JsonType::Boolean,
        Value::Number(_) => JsonType::Number,
        Value::String(_) => JsonType::String,
        Value::Array(_) => JsonType::Array,
        Value::Object(_) => JsonType::Object,
    };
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

/// Whether checking a value against `schema` checks it, or a part of it, against other schemas.
fn applies_schemas(schema: &Schema) -> bool {
    match schema.kind() {
        SchemaKind::Not(_)
        | SchemaKind::AllOf(_)
        | SchemaKind::AnyOf(_)
        | SchemaKind::OneOf(_)
        | SchemaKind::Object(_)
        | SchemaKind::Array(_)
        | SchemaKind::Reference(_) => true,
        SchemaKind::True
        | SchemaKind::False
        | SchemaKind::Const(_)
        | SchemaKind::Enum(_)
        | SchemaKind::MultiType(_)
        | SchemaKind::TypedGroup { .. }
        | SchemaKind::String(_)
        | SchemaKind::Integer(_)
        | SchemaKind::Number(_)
        | SchemaKind::Raw(_) => false,
    }
}

fn check_one_value(
    schema: &Schema,
    checked: &CheckedValue<'_>,
    uncheckable: UncheckableKeyword,
    form: NumberForm,
    ctx: &CanonicalizationContext,
    targets: &mut TargetVerdicts,
) -> Verdict {
    let value = checked.value();
    // A keyword no checker covers is read the way a validator without one does, so a "yes" is
    // definite only when the value reaches none.
    let definite = |verdict: Verdict| match verdict {
        Verdict::Accepts
            if matches!(uncheckable, UncheckableKeyword::Undecided)
                && value_reaches_uncheckable_keyword(schema, value, ctx) =>
        {
            Verdict::Unknown
        }
        Verdict::Accepts | Verdict::Rejects | Verdict::Unknown => verdict,
    };
    let keyword_by_keyword = |targets: &mut TargetVerdicts| {
        definite(accepts_keyword_by_keyword(
            schema,
            checked,
            uncheckable,
            form,
            ctx,
            targets,
        ))
    };
    // The intersection below reads no target on a cycle, so a schema naming one is read against
    // the value keyword by keyword.
    if holds_unreadable_reference(schema, ctx) {
        return keyword_by_keyword(targets);
    }
    // Intersecting keeps whatever a pointer inside leaves undecided beside the value: a schema per
    // branch, each simplified against the others.
    let by_keyword = applies_schemas(schema).then(|| keyword_by_keyword(targets));
    if let Some(verdict @ (Verdict::Accepts | Verdict::Rejects)) = by_keyword {
        return verdict;
    }
    let node = checked.node();
    // Out of intersections the result is `true`, which is wider than the member rather than
    // narrower - no refutation at all. Recorded again so the caller reads the approximation too.
    let ((intersection, inexact), unchecked) =
        ctx.probe_unchecked(|| ctx.probe(|| intersect(schema.clone(), node.clone(), ctx)));
    if inexact {
        ctx.record_inexact_intersection();
        return Verdict::Unknown;
    }
    // A caller leaving such a keyword undecided is told so by the verdict below.
    if unchecked && matches!(uncheckable, UncheckableKeyword::Skipped) {
        ctx.record_unchecked_reading();
    }
    // Both sides are compared through what their pointers name, or a pointer handed back in place
    // of the schema it references would read as a strictly narrower set than the member.
    let accepted = follow_references(intersection, ctx);
    if matches!(accepted.kind(), SchemaKind::False) {
        // A validator without a checker takes every string for one that satisfies the keyword, so
        // excluding the keyword rejects them all. A checker may not.
        // e.g.  {"not": {"format": "x-custom"}}
        return if matches!(uncheckable, UncheckableKeyword::Undecided)
            && value_reaches_uncheckable_keyword(schema, value, ctx)
        {
            by_keyword.unwrap_or_else(|| keyword_by_keyword(targets))
        } else {
            Verdict::Rejects
        };
    }
    // Any other result that differs from the member rejects nothing by itself. Either it keeps
    // beside the member a keyword the intersection did not decide (a pointer, a `oneOf`, a
    // negation), or, under Draft 4, it pins a whole number to one of the ways of writing it: the
    // member `1` also matches `1.0`, which an integer-typed property schema rejects.
    if accepted != *node {
        let written = if matches!(form, NumberForm::AsWritten)
            && !ctx.integer_valued_numbers_are_integers()
        {
            accepts_as_written(&accepted, value, ctx)
        } else {
            Verdict::Unknown
        };
        match written {
            Verdict::Accepts => {}
            Verdict::Rejects => return Verdict::Rejects,
            Verdict::Unknown => return by_keyword.unwrap_or_else(|| keyword_by_keyword(targets)),
        }
    }
    definite(Verdict::Accepts)
}

/// Whether `schema` accepts `value`, where intersecting the two leaves a part of the schema
/// undecided. A target opens where the value reaches it; every cycle through a guarded one passes a
/// property or an element, which the value has finitely many of.
fn accepts_keyword_by_keyword(
    schema: &Schema,
    checked: &CheckedValue<'_>,
    uncheckable: UncheckableKeyword,
    form: NumberForm,
    ctx: &CanonicalizationContext,
    targets: &mut TargetVerdicts,
) -> Verdict {
    let value = checked.value();
    let accepts = |schema: &Schema, targets: &mut TargetVerdicts| {
        accepts_one_value(schema, checked, uncheckable, form, ctx, targets)
    };
    match schema.kind() {
        SchemaKind::Reference(uri) => {
            if let Some(known) = targets.get(uri) {
                return *known;
            }
            let verdict = ctx
                .definition(uri)
                .or_else(|| ctx.guarded_target(uri))
                .map_or(Verdict::Unknown, |target| accepts(target, targets));
            targets.insert(Arc::clone(uri), verdict);
            verdict
        }
        SchemaKind::Not(inner) => match accepts(inner, targets) {
            Verdict::Accepts => Verdict::Rejects,
            Verdict::Rejects => Verdict::Accepts,
            Verdict::Unknown => Verdict::Unknown,
        },
        SchemaKind::AllOf(branches) => Verdict::all(
            branches
                .as_slice()
                .iter()
                .map(|branch| accepts(branch, targets)),
        ),
        SchemaKind::AnyOf(branches) => Verdict::any(
            branches
                .as_slice()
                .iter()
                .map(|branch| accepts(branch, targets)),
        ),
        SchemaKind::OneOf(branches) => {
            let mut accepted = 0_usize;
            let mut undecided = false;
            for branch in branches {
                match accepts(branch, targets) {
                    Verdict::Accepts => accepted += 1,
                    Verdict::Unknown => undecided = true,
                    Verdict::Rejects => {}
                }
            }
            match (accepted, undecided) {
                (2.., _) | (0, false) => Verdict::Rejects,
                (1, false) => Verdict::Accepts,
                (_, true) => Verdict::Unknown,
            }
        }
        SchemaKind::Object(leaf) => match value {
            Value::Object(map) => object_leaf_accepts(leaf.get(), map, form, ctx),
            Value::Null
            | Value::Bool(_)
            | Value::Number(_)
            | Value::String(_)
            | Value::Array(_) => Verdict::Rejects,
        },
        SchemaKind::Array(leaf) => match value {
            Value::Array(items) => array_leaf_accepts(leaf.get(), items, form, ctx),
            Value::Null
            | Value::Bool(_)
            | Value::Number(_)
            | Value::String(_)
            | Value::Object(_) => Verdict::Rejects,
        },
        SchemaKind::String(leaf) => match value {
            Value::String(text) => string_leaf_accepts_text(
                leaf.get(),
                &StringMatchers::compile(leaf.get(), ctx),
                text,
                uncheckable,
            ),
            Value::Null
            | Value::Bool(_)
            | Value::Number(_)
            | Value::Array(_)
            | Value::Object(_) => Verdict::Rejects,
        },
        SchemaKind::TypedGroup { .. }
        | SchemaKind::MultiType(_)
        | SchemaKind::Integer(_)
        | SchemaKind::Number(_)
        | SchemaKind::Const(_)
        | SchemaKind::Enum(_)
        | SchemaKind::True
        | SchemaKind::False
        | SchemaKind::Raw(_) => Verdict::Unknown,
    }
}

/// Whether `value` as written is among `accepted`, the values equal to it that a Draft 4 schema
/// accepts.
fn accepts_as_written(accepted: &Schema, value: &Value, ctx: &CanonicalizationContext) -> Verdict {
    // The arms are guarded on the value, so they cannot be enumerated.
    #[allow(clippy::wildcard_enum_match_arm)]
    match (accepted.kind(), value) {
        // The integer form of a whole number: the value itself when written without a fraction.
        (
            SchemaKind::TypedGroup {
                ty: JsonType::Integer,
                ..
            },
            Value::Number(number),
        ) if number.is_i64() || number.is_u64() => Verdict::Accepts,
        // What is left of a whole number once its integer form is excluded: the value itself when
        // written with a fraction.
        (SchemaKind::Number(leaf), Value::Number(number))
            if leaf.get().excludes_integers && !(number.is_i64() || number.is_u64()) =>
        {
            Verdict::Accepts
        }
        // What an element or a property value is pinned to is read off the leaf.
        (SchemaKind::Array(leaf), Value::Array(items)) => {
            array_leaf_accepts(leaf.get(), items, NumberForm::AsWritten, ctx)
        }
        (SchemaKind::Object(leaf), Value::Object(map)) => {
            object_leaf_accepts(leaf.get(), map, NumberForm::AsWritten, ctx)
        }
        _ => Verdict::Unknown,
    }
}

/// Whether `schema` contains a `$ref` this run cannot resolve: one whose target is not in the map.
///
/// A name on a cycle is one of those: the context declines it, so the walk sees no target for it.
fn holds_unreadable_reference(schema: &Schema, ctx: &CanonicalizationContext) -> bool {
    unreadable_reference(
        schema,
        ctx,
        &mut ReferenceWalk {
            opened: BTreeSet::new(),
            skipped: false,
        },
    )
}

/// The targets one walk for an unreadable pointer has opened.
struct ReferenceWalk {
    opened: BTreeSet<Arc<str>>,
    /// Whether the walk passed a target it had opened without a result the context records, so a
    /// "readable" result below it may still change once that target is read.
    skipped: bool,
}

/// An unreadable target ends the whole walk at the first name that reaches it.
fn unreadable_reference(
    schema: &Schema,
    ctx: &CanonicalizationContext,
    walk: &mut ReferenceWalk,
) -> bool {
    if !schema.contains_reference() {
        return false;
    }
    if let Some(known) = ctx.holds_unreadable(schema) {
        return known;
    }
    let skipped_before = std::mem::replace(&mut walk.skipped, false);
    let unreadable = names_unreadable_target(schema, ctx, walk);
    // A path to an unreadable target holds wherever the walk started; "readable" holds only
    // where the walk below skipped nothing.
    if unreadable || !walk.skipped {
        ctx.remember_unreadable(schema, unreadable);
    }
    walk.skipped |= skipped_before;
    unreadable
}

fn names_unreadable_target(
    schema: &Schema,
    ctx: &CanonicalizationContext,
    walk: &mut ReferenceWalk,
) -> bool {
    match schema.kind() {
        SchemaKind::Reference(uri) => {
            if walk.opened.contains(uri) {
                walk.skipped = true;
                return false;
            }
            let Some(target) = ctx.definition(uri) else {
                return true;
            };
            walk.opened.insert(Arc::clone(uri));
            unreadable_reference(target, ctx, walk)
        }
        SchemaKind::Not(inner) | SchemaKind::TypedGroup { body: inner, .. } => {
            unreadable_reference(inner, ctx, walk)
        }
        SchemaKind::AllOf(branches) | SchemaKind::AnyOf(branches) => branches
            .as_slice()
            .iter()
            .any(|branch| unreadable_reference(branch, ctx, walk)),
        SchemaKind::OneOf(branches) => branches
            .iter()
            .any(|branch| unreadable_reference(branch, ctx, walk)),
        SchemaKind::Array(leaf) => {
            let leaf = leaf.get();
            leaf.prefix
                .iter()
                .chain(&leaf.items)
                .chain(leaf.contains.iter().map(|requirement| &requirement.schema))
                .any(|schema| unreadable_reference(schema, ctx, walk))
        }
        SchemaKind::Object(leaf) => {
            let leaf = leaf.get();
            leaf.property_names
                .iter()
                .chain(leaf.properties.values())
                .chain(leaf.pattern_properties.values())
                .chain(&leaf.additional)
                .chain(leaf.violations.iter().map(|violation| match violation {
                    ObjectViolation::NameFails(schema)
                    | ObjectViolation::PatternValueFails { schema, .. } => schema,
                    ObjectViolation::UndeclaredValueFails { additional, .. } => additional,
                }))
                .any(|schema| unreadable_reference(schema, ctx, walk))
        }
        SchemaKind::MultiType(_)
        | SchemaKind::String(_)
        | SchemaKind::Integer(_)
        | SchemaKind::Number(_)
        | SchemaKind::Const(_)
        | SchemaKind::Enum(_)
        | SchemaKind::True
        | SchemaKind::False
        | SchemaKind::Raw(_) => false,
    }
}

/// Every format, media type, or encoding `schema` requires or excludes that this draft cannot
/// check.
///
/// Pointers are read through: a keyword behind a `$ref` counts the same as one written inline.
pub(crate) fn uncheckable_string_keywords(
    schema: &Schema,
    ctx: &CanonicalizationContext,
) -> Arc<BTreeSet<Arc<str>>> {
    ctx.uncheckable_keywords(schema, || {
        let mut found = BTreeSet::new();
        let mut nodes = Nodes::of(schema);
        while let Some(node) = nodes.next() {
            // The arms left out hold no string keyword of their own.
            if let SchemaKind::Reference(uri) = node.kind() {
                if let Some(target) = ctx.definition(uri) {
                    nodes.follow(target);
                }
            } else if let SchemaKind::String(leaf) = node.kind() {
                collect_uncheckable_keywords(leaf.get(), ctx, &mut found);
            }
        }
        found
    })
}

fn collect_uncheckable_keywords(
    leaf: &StringLeaf,
    ctx: &CanonicalizationContext,
    found: &mut BTreeSet<Arc<str>>,
) {
    found.extend(
        leaf.formats
            .iter()
            .chain(leaf.excluded_formats.iter())
            .filter(|format| format.is_valid("").is_none() && !ctx.ignores_format(format))
            .map(|format| Arc::from(format.as_str())),
    );
    found.extend(
        leaf.content_media_types
            .iter()
            .filter(|media_type| !is_known_content_media_type(media_type))
            .cloned(),
    );
    found.extend(
        leaf.content_encodings
            .iter()
            .filter(|encoding| !is_known_content_encoding(encoding))
            .cloned(),
    );
    // Under a name of its own: a checker for either keyword alone reads another string.
    found.extend(
        leaf.encoded_contents
            .iter()
            .filter(|content| {
                !is_known_content_media_type(&content.media_type)
                    || !is_known_content_encoding(&content.encoding)
            })
            .map(|content| Arc::from(format!("{}\0{}", content.media_type, content.encoding))),
    );
}

/// Whether `schema` requires or excludes any keyword this draft cannot check.
pub(crate) fn has_uncheckable_string_keyword(
    schema: &Schema,
    ctx: &CanonicalizationContext,
) -> bool {
    !uncheckable_string_keywords(schema, ctx).is_empty()
}

/// Whether checking `value` against `schema` reads a format, media type, or encoding this draft
/// cannot check, on a string of the value or on one of its keys. A checker for such a keyword
/// changes no verdict about a value that reaches none.
pub(crate) fn value_reaches_uncheckable_keyword(
    schema: &Schema,
    value: &Value,
    ctx: &CanonicalizationContext,
) -> bool {
    has_uncheckable_string_keyword(schema, ctx)
        && reaches_uncheckable_keyword(schema, value, ctx, &mut Vec::new())
}

/// `opened` holds the targets being read against this same value, so a cycle closing in place is
/// read once.
fn reaches_uncheckable_keyword<'a>(
    schema: &'a Schema,
    value: &Value,
    ctx: &'a CanonicalizationContext,
    opened: &mut Vec<&'a Arc<str>>,
) -> bool {
    // A part of the value starts a walk of its own: the targets opened on the whole say nothing
    // about it.
    let part = |schema: &'a Schema, part: &Value| {
        reaches_uncheckable_keyword(schema, part, ctx, &mut Vec::new())
    };
    match schema.kind() {
        SchemaKind::Reference(uri) => {
            if opened.contains(&uri) {
                return false;
            }
            // A target this run cannot read may hold any keyword.
            let Some(target) = ctx.definitions().and_then(|targets| targets.get(uri)) else {
                return true;
            };
            opened.push(uri);
            let reached = reaches_uncheckable_keyword(target, value, ctx, opened);
            opened.pop();
            reached
        }
        SchemaKind::String(_) => value.is_string() && has_uncheckable_string_keyword(schema, ctx),
        SchemaKind::Not(inner) => reaches_uncheckable_keyword(inner, value, ctx, opened),
        SchemaKind::AllOf(branches) | SchemaKind::AnyOf(branches) => branches
            .as_slice()
            .iter()
            .any(|branch| reaches_uncheckable_keyword(branch, value, ctx, opened)),
        SchemaKind::OneOf(branches) => branches
            .iter()
            .any(|branch| reaches_uncheckable_keyword(branch, value, ctx, opened)),
        SchemaKind::Object(leaf) => {
            let Value::Object(map) = value else {
                return false;
            };
            let leaf = leaf.get();
            // More schemas than the validator applies to an entry: reading one too many only
            // leaves a verdict undecided.
            let key_schemas = || {
                leaf.property_names
                    .iter()
                    .chain(
                        leaf.violations
                            .iter()
                            .filter_map(|violation| match violation {
                                ObjectViolation::NameFails(names) => Some(names),
                                ObjectViolation::UndeclaredValueFails { .. }
                                | ObjectViolation::PatternValueFails { .. } => None,
                            }),
                    )
            };
            let value_schemas = |key: &str| {
                leaf.properties
                    .get(key)
                    .into_iter()
                    .chain(leaf.pattern_properties.values())
                    .chain(&leaf.additional)
                    .chain(
                        leaf.violations
                            .iter()
                            .filter_map(|violation| match violation {
                                ObjectViolation::NameFails(_) => None,
                                ObjectViolation::UndeclaredValueFails { additional, .. } => {
                                    Some(additional)
                                }
                                ObjectViolation::PatternValueFails { schema, .. } => Some(schema),
                            }),
                    )
            };
            map.iter().any(|(key, entry)| {
                key_schemas().any(|names| part(names, &Value::String(key.clone())))
                    || value_schemas(key).any(|schema| part(schema, entry))
            })
        }
        SchemaKind::Array(leaf) => {
            let Value::Array(elements) = value else {
                return false;
            };
            let leaf = leaf.get();
            elements.iter().enumerate().any(|(index, element)| {
                element_schema(leaf, index)
                    .into_iter()
                    .chain(leaf.contains.iter().map(|requirement| &requirement.schema))
                    .any(|schema| part(schema, element))
            })
        }
        // A typed group's body is a value set, which has no format or content check.
        SchemaKind::TypedGroup { .. }
        | SchemaKind::MultiType(_)
        | SchemaKind::Integer(_)
        | SchemaKind::Number(_)
        | SchemaKind::Const(_)
        | SchemaKind::Enum(_)
        | SchemaKind::True
        | SchemaKind::False
        | SchemaKind::Raw(_) => false,
    }
}

fn is_known_content_media_type(media_type: &str) -> bool {
    crate::content_media_type::DEFAULT_CONTENT_MEDIA_TYPE_CHECKS.contains_key(media_type)
}

fn is_known_content_encoding(encoding: &str) -> bool {
    crate::content_encoding::DEFAULT_CONTENT_ENCODING_CHECKS_AND_CONVERTERS.contains_key(encoding)
}

/// Keep the objects both leaves accept.
fn intersect_object_leaves(
    first: &ObjectLeaf,
    second: &ObjectLeaf,
    ctx: &CanonicalizationContext,
) -> ObjectLeaf {
    let properties = intersect_property_entries(first, second, ctx);
    let pattern_properties = intersect_pattern_entries(first, second, ctx);
    if !entries_capture_both_leaves(first, second, &properties, ctx) {
        ctx.record_inexact_intersection();
    }
    let required = merged_keys(&first.required, &second.required);
    let property_names = match (&first.property_names, &second.property_names) {
        (Some(left), Some(right)) => Some(intersect(left.clone(), right.clone(), ctx)),
        (names, None) | (None, names) => names.clone(),
    };
    let additional = match (&first.additional, &second.additional) {
        (Some(left), Some(right)) => Some(intersect(left.clone(), right.clone(), ctx)),
        (only, None) | (None, only) => only.clone(),
    };
    // Most leaves repeat each other's violations, and equal ones compare by address.
    let violations = merged(&first.violations, &second.violations, |left, right| {
        if left == right {
            Ordering::Equal
        } else {
            left.cmp(right)
        }
    });
    ObjectLeaf {
        sizes: first.sizes.clone().intersect(second.sizes.clone()),
        required,
        property_names,
        properties,
        pattern_properties,
        additional,
        violations,
    }
}

/// What one leaf's `additionalProperties` requires of `key`, which is nothing unless that leaf
/// leaves the key to `additionalProperties` - naming it or matching it with a pattern takes it away.
fn additional_for_key<'leaf>(
    leaf: &'leaf ObjectLeaf,
    key: &str,
    ctx: &CanonicalizationContext,
) -> Option<&'leaf Schema> {
    if leaf.properties.contains_key(key) {
        return None;
    }
    additional_for_unnamed_key(leaf, key, ctx)
}

/// [`additional_for_key`] for a key the leaf is already known not to name.
fn additional_for_unnamed_key<'leaf>(
    leaf: &'leaf ObjectLeaf,
    key: &str,
    ctx: &CanonicalizationContext,
) -> Option<&'leaf Schema> {
    debug_assert!(
        !leaf.properties.contains_key(key),
        "a named key is checked by its entry, never by `additionalProperties`"
    );
    let additional = leaf.additional.as_ref()?;
    (!leaf
        .pattern_properties
        .keys()
        .any(|pattern| matches_key(pattern, key, ctx)))
    .then_some(additional)
}

/// The entry for every key either leaf names, intersecting what both sides require of it: the
/// stored entry where the side names the key, and the side's `additionalProperties` where it leaves
/// the key to it. Both maps are sorted, so one walk over the two visits each key once in order.
fn intersect_property_entries(
    first: &ObjectLeaf,
    second: &ObjectLeaf,
    ctx: &CanonicalizationContext,
) -> PropertyMap {
    let left = first.properties.as_slice();
    let right = second.properties.as_slice();
    let mut entries = Vec::with_capacity(left.len() + right.len());
    let (mut next_left, mut next_right) = (0, 0);
    loop {
        let (key, sides) = match (left.get(next_left), right.get(next_right)) {
            (None, None) => break,
            (Some((key, entry)), None) => {
                next_left += 1;
                (
                    key,
                    [Some(entry), additional_for_unnamed_key(second, key, ctx)],
                )
            }
            (None, Some((key, entry))) => {
                next_right += 1;
                (
                    key,
                    [additional_for_unnamed_key(first, key, ctx), Some(entry)],
                )
            }
            (Some((key, entry)), Some((other_key, other))) => match key.cmp(other_key) {
                std::cmp::Ordering::Less => {
                    next_left += 1;
                    (
                        key,
                        [Some(entry), additional_for_unnamed_key(second, key, ctx)],
                    )
                }
                std::cmp::Ordering::Greater => {
                    next_right += 1;
                    (
                        other_key,
                        [
                            additional_for_unnamed_key(first, other_key, ctx),
                            Some(other),
                        ],
                    )
                }
                std::cmp::Ordering::Equal => {
                    next_left += 1;
                    next_right += 1;
                    (key, [Some(entry), Some(other)])
                }
            },
        };
        let entry = sides
            .into_iter()
            .flatten()
            .cloned()
            .reduce(|held, applicable| intersect(held, applicable, ctx))
            .expect("a key of the union is named by one of the two property maps");
        entries.push((Arc::clone(key), entry));
    }
    PropertyMap::from_sorted(entries)
}

/// The pattern entries of both leaves, intersected where they share a pattern. A side with no
/// pattern of its own sends every key the other side's patterns match to its
/// `additionalProperties`, which is intersected into each of those entries.
fn intersect_pattern_entries(
    first: &ObjectLeaf,
    second: &ObjectLeaf,
    ctx: &CanonicalizationContext,
) -> PropertyMap {
    let mut entries = first.pattern_properties.clone();
    for (pattern, schema) in &second.pattern_properties {
        let entry = match entries.remove(pattern) {
            Some(existing) => intersect(existing, schema.clone(), ctx),
            None => schema.clone(),
        };
        entries.insert(Arc::clone(pattern), entry);
    }
    let additional = match (
        first.pattern_properties.is_empty(),
        second.pattern_properties.is_empty(),
    ) {
        (true, false) => first.additional.as_ref(),
        (false, true) => second.additional.as_ref(),
        (true, true) | (false, false) => None,
    };
    if let Some(additional) = additional {
        for entry in entries.values_mut() {
            *entry = intersect(entry.clone(), additional.clone(), ctx);
        }
    }
    entries
}

/// Whether the merged entries say exactly what both leaves require of every key.
///
/// Two pattern maps beside an `additionalProperties` would need to know which keys the patterns
/// share, since a key only one map matches is checked by the other map's `additionalProperties` and
/// a key both maps match is checked by neither. A key the side with `additionalProperties` names is
/// outside it, so the merge stays exact only where that `additionalProperties` accepts the key's
/// merged entry.
fn entries_capture_both_leaves(
    first: &ObjectLeaf,
    second: &ObjectLeaf,
    properties: &PropertyMap,
    ctx: &CanonicalizationContext,
) -> bool {
    if !first.pattern_properties.is_empty() && !second.pattern_properties.is_empty() {
        // Maps naming the same patterns match the same keys, so no key is checked by one map's
        // `additionalProperties` without being checked by the other's, and the entries hold both
        // sides for every key either matches. With `additionalProperties` on neither side there is
        // nothing to place in the first place.
        let same_keys = first
            .pattern_properties
            .keys()
            .eq(second.pattern_properties.keys());
        return same_keys || (first.additional.is_none() && second.additional.is_none());
    }
    additional_leaves_named_entries_alone(first, second, properties, ctx)
        && additional_leaves_named_entries_alone(second, first, properties, ctx)
}

/// Whether `with_additional`'s `additionalProperties`, intersected into every pattern entry
/// `patterned` has, leaves the keys `with_additional` names as they were.
fn additional_leaves_named_entries_alone(
    with_additional: &ObjectLeaf,
    patterned: &ObjectLeaf,
    properties: &PropertyMap,
    ctx: &CanonicalizationContext,
) -> bool {
    let Some(additional) = &with_additional.additional else {
        return true;
    };
    if patterned.pattern_properties.is_empty() {
        return true;
    }
    with_additional.properties.keys().all(|key| {
        !patterned
            .pattern_properties
            .keys()
            .any(|pattern| matches_key(pattern, key, ctx))
            || properties.get(key).is_some_and(|entry| {
                containment::covers(additional, entry, ctx) == Verdict::Accepts
            })
    })
}

/// Restrict `member` to the objects the leaf accepts. `Partial` arises only under Draft 4, where a
/// property schema pins a nested whole number to its integer form - less than the member
/// accepts, and something only an object leaf requiring exactly the member's keys can express.
// e.g.  Draft 4, allOf [
//         {"enum": [{"a": 1}]},
//         {"type": "object", "properties": {"a": {"type": "integer"}}}
//       ]  =>  {"type": "object", "required": ["a"], "maxProperties": 1,
//              "properties": {"a": {"type": "integer", "enum": [1]}}}
fn restrict_object_member(
    leaf: &ObjectLeaf,
    member: &CanonicalJson,
    ctx: &CanonicalizationContext,
) -> MemberRestriction {
    let Value::Object(map) = member.as_value() else {
        return MemberRestriction::Empty;
    };
    if !leaf
        .sizes
        .contains(&BoundCardinality::from(map.len() as u64))
        || !leaf.required.iter().all(|key| map.contains_key(&**key))
    {
        return MemberRestriction::Empty;
    }
    let mut restricted_property_names = None;
    if let Some(names) = &leaf.property_names {
        for key in map.keys() {
            match accepts_key(names, key, ctx) {
                Verdict::Accepts => {}
                Verdict::Rejects => return MemberRestriction::Empty,
                Verdict::Unknown => restricted_property_names = Some(names.clone()),
            }
        }
    }
    let mut restricted_violations = Vec::new();
    for violation in &leaf.violations {
        match violation {
            ObjectViolation::NameFails(violated) => {
                let mut satisfied = Verdict::Rejects;
                for key in map.keys() {
                    match accepts_key(violated, key, ctx) {
                        Verdict::Rejects => {
                            satisfied = Verdict::Accepts;
                            break;
                        }
                        Verdict::Unknown => satisfied = Verdict::Unknown,
                        Verdict::Accepts => {}
                    }
                }
                match satisfied {
                    Verdict::Accepts => {}
                    Verdict::Rejects => return MemberRestriction::Empty,
                    Verdict::Unknown => {
                        restricted_violations.push(ObjectViolation::NameFails(violated.clone()));
                    }
                }
            }
            ObjectViolation::UndeclaredValueFails {
                names,
                patterns,
                additional,
            } => {
                let mut satisfied = Verdict::Rejects;
                for (key, value) in map {
                    if names.iter().any(|name| name.as_ref() == key.as_str())
                        || patterns
                            .iter()
                            .any(|pattern| matches_key(pattern, key, ctx))
                    {
                        continue;
                    }
                    match accepts_value(additional, value, UncheckableKeyword::Undecided, ctx) {
                        Verdict::Rejects => {
                            satisfied = Verdict::Accepts;
                            break;
                        }
                        Verdict::Unknown => satisfied = Verdict::Unknown,
                        Verdict::Accepts => {}
                    }
                }
                match satisfied {
                    Verdict::Accepts => {}
                    Verdict::Rejects => return MemberRestriction::Empty,
                    Verdict::Unknown => {
                        restricted_violations.push(ObjectViolation::UndeclaredValueFails {
                            names: names.clone(),
                            patterns: patterns.clone(),
                            additional: additional.clone(),
                        });
                    }
                }
            }
            ObjectViolation::PatternValueFails { pattern, schema } => {
                let mut satisfied = Verdict::Rejects;
                for (key, value) in map {
                    if !matches_key(pattern, key, ctx) {
                        continue;
                    }
                    match accepts_value(schema, value, UncheckableKeyword::Undecided, ctx) {
                        Verdict::Rejects => {
                            satisfied = Verdict::Accepts;
                            break;
                        }
                        Verdict::Unknown => satisfied = Verdict::Unknown,
                        Verdict::Accepts => {}
                    }
                }
                match satisfied {
                    Verdict::Accepts => {}
                    Verdict::Rejects => return MemberRestriction::Empty,
                    Verdict::Unknown => {
                        restricted_violations.push(ObjectViolation::PatternValueFails {
                            pattern: pattern.clone(),
                            schema: schema.clone(),
                        });
                    }
                }
            }
        }
    }
    let mut full = restricted_property_names.is_none() && restricted_violations.is_empty();
    let mut restricted = PropertyMap::default();
    for (key, value) in map {
        let pin = Schema::new(SchemaKind::Const(CanonicalJson::from_value(value)));
        let applicable = key_schema(leaf, key, ctx);
        let entry = if matches!(applicable.kind(), SchemaKind::True) {
            pin
        } else {
            let entry = intersect(applicable, pin.clone(), ctx);
            if matches!(entry.kind(), SchemaKind::False) {
                return MemberRestriction::Empty;
            }
            // Compared through what a pointer names, or the pin handed back as the pointer that
            // names it would read as a narrowing that never happened.
            if follow_references(entry.clone(), ctx) != pin {
                full = false;
            }
            entry
        };
        restricted.insert(Arc::from(key.as_str()), entry);
    }
    if full {
        return MemberRestriction::Full;
    }
    MemberRestriction::Partial(object_leaf(
        ObjectLeaf {
            sizes: LengthBounds {
                minimum: None,
                maximum: Some(BoundCardinality::from(map.len() as u64)),
            },
            required: restricted.keys().cloned().collect(),
            property_names: restricted_property_names,
            properties: restricted,
            pattern_properties: PropertyMap::default(),
            additional: None,
            violations: restricted_violations,
        },
        ctx,
    ))
}

/// Whether the leaf accepts `map`: size, required keys, `propertyNames`, violations, and each
/// value's schemas.
fn object_leaf_accepts(
    leaf: &ObjectLeaf,
    map: &serde_json::Map<String, Value>,
    form: NumberForm,
    ctx: &CanonicalizationContext,
) -> Verdict {
    if !leaf
        .sizes
        .contains(&BoundCardinality::from(map.len() as u64))
        || !leaf.required.iter().all(|key| map.contains_key(&**key))
    {
        return Verdict::Rejects;
    }
    // A name schema [`accepts_key`] leaves on the object is read against the key like any value.
    let accepts_name = |names: &Schema, key: &String| match accepts_key(names, key, ctx) {
        Verdict::Unknown => accepts_in_form(
            names,
            &Value::String(key.clone()),
            UncheckableKeyword::Undecided,
            form,
            ctx,
        ),
        verdict @ (Verdict::Accepts | Verdict::Rejects) => verdict,
    };
    let keys = match &leaf.property_names {
        Some(names) => Verdict::all(map.keys().map(|key| accepts_name(names, key))),
        None => Verdict::Accepts,
    };
    if keys == Verdict::Rejects {
        return Verdict::Rejects;
    }
    let violations = Verdict::all(leaf.violations.iter().map(|violation| match violation {
        ObjectViolation::NameFails(violated) => {
            let mut satisfied = Verdict::Rejects;
            for key in map.keys() {
                match accepts_name(violated, key) {
                    Verdict::Rejects => return Verdict::Accepts,
                    Verdict::Unknown => satisfied = Verdict::Unknown,
                    Verdict::Accepts => {}
                }
            }
            satisfied
        }
        ObjectViolation::UndeclaredValueFails {
            names,
            patterns,
            additional,
        } => {
            let mut satisfied = Verdict::Rejects;
            for (key, value) in map {
                if names.iter().any(|name| name.as_ref() == key.as_str())
                    || patterns
                        .iter()
                        .any(|pattern| matches_key(pattern, key, ctx))
                {
                    continue;
                }
                match accepts_in_form(additional, value, UncheckableKeyword::Undecided, form, ctx) {
                    Verdict::Rejects => return Verdict::Accepts,
                    Verdict::Unknown => satisfied = Verdict::Unknown,
                    Verdict::Accepts => {}
                }
            }
            satisfied
        }
        ObjectViolation::PatternValueFails { pattern, schema } => {
            let mut satisfied = Verdict::Rejects;
            for (key, value) in map {
                if !matches_key(pattern, key, ctx) {
                    continue;
                }
                match accepts_in_form(schema, value, UncheckableKeyword::Undecided, form, ctx) {
                    Verdict::Rejects => return Verdict::Accepts,
                    Verdict::Unknown => satisfied = Verdict::Unknown,
                    Verdict::Accepts => {}
                }
            }
            satisfied
        }
    }));
    if violations == Verdict::Rejects {
        return Verdict::Rejects;
    }
    let values = Verdict::all(map.iter().map(|(key, value)| {
        let named = match (
            leaf.properties.get(key.as_str()),
            additional_for_key(leaf, key, ctx),
        ) {
            (Some(schema), _) => {
                accepts_in_form(schema, value, UncheckableKeyword::Undecided, form, ctx)
            }
            (None, Some(additional)) => {
                accepts_in_form(additional, value, UncheckableKeyword::Undecided, form, ctx)
            }
            (None, None) => Verdict::Accepts,
        };
        if named == Verdict::Rejects {
            return Verdict::Rejects;
        }
        named.and(Verdict::all(leaf.pattern_properties.iter().map(
            |(pattern, schema)| {
                if matches_key(pattern, key, ctx) {
                    accepts_in_form(schema, value, UncheckableKeyword::Undecided, form, ctx)
                } else {
                    Verdict::Accepts
                }
            },
        )))
    }));
    keys.and(values).and(violations)
}

/// The number leaf accepting exactly the values both accept.
fn intersect_number_leaves(first: NumberLeaf, second: NumberLeaf) -> NumberLeaf {
    NumberLeaf {
        minimum: tightest(first.minimum, second.minimum, Side::Lower),
        maximum: tightest(first.maximum, second.maximum, Side::Upper),
        // Intersecting both sets of divisors is intersecting their union, and likewise the exclusions.
        multiple_of: first.multiple_of.intersect(second.multiple_of),
        not_multiple_of: first.not_multiple_of.intersect(second.not_multiple_of),
        excludes_integers: first.excludes_integers || second.excludes_integers,
    }
}

/// The divisor every whole-valued number is a multiple of.
fn whole_divisor() -> BoundRational {
    BoundRational::new(&serde_json::Number::from(1)).expect("one is a representable divisor")
}

/// Pull each end onto the progression, so an interval and its divisor have one form. Only a
/// lone divisor gives a progression to snap to; an end no decimal writes exactly is left as it is.
/// e.g.  {"type": "number", "minimum": 1, "maximum": 4, "multipleOf": 1.5}
///         =>  {"type": "number", "minimum": 1.5, "maximum": 3, "multipleOf": 1.5}
fn snap_to_progression(leaf: NumberLeaf) -> NumberLeaf {
    let Some(step) = leaf.multiple_of.sole() else {
        return leaf;
    };
    let snap = |bound: Option<BoundNumber>, direction: Round| match bound {
        Some(bound) => step.multiple_beyond(&bound, direction).or(Some(bound)),
        None => None,
    };
    NumberLeaf {
        minimum: snap(leaf.minimum, Round::Up),
        maximum: snap(leaf.maximum, Round::Down),
        multiple_of: leaf.multiple_of,
        not_multiple_of: leaf.not_multiple_of,
        excludes_integers: leaf.excludes_integers,
    }
}

/// The tighter of the two bounds on `side`.
fn tightest(
    first: Option<BoundNumber>,
    second: Option<BoundNumber>,
    side: Side,
) -> Option<BoundNumber> {
    tighter(first, second, |left, right| {
        if left.is_tighter_than(&right, side) {
            left
        } else {
            right
        }
    })
}

/// The integers a number interval accepts, under its divisors.
fn integer_within(leaf: &NumberLeaf, ctx: &CanonicalizationContext) -> Schema {
    if leaf.excludes_integers {
        return Schema::falsy();
    }
    let bounds = integer_bounds_within(leaf)
        .expect("a number leaf accepting integers holds ends the integer bounds can represent");
    integer_leaf(
        IntegerLeaf {
            bounds,
            multiple_of: leaf.multiple_of.clone(),
            not_multiple_of: leaf.not_multiple_of.clone(),
        },
        ctx,
    )
}

/// The integers a number interval accepts, or `None` when its ends leave the representable range.
pub(crate) fn integer_bounds_within(leaf: &NumberLeaf) -> Option<IntegerBounds> {
    // A fractional end rounds inward to the first integer the interval holds; a whole end is that
    // integer already, unless excluded, in which case it steps one further in.
    let step = |bound: &BoundNumber,
                direction: Round,
                inward: &dyn Fn(BoundInteger) -> Option<BoundInteger>| {
        let limit = bound.to_number();
        let rounded = BoundInteger::round_from_number(&limit, direction)?;
        if bound.is_inclusive() || BoundInteger::from_number(&limit).is_none() {
            Some(rounded)
        } else {
            inward(rounded)
        }
    };
    // Past the representable range there is no integer left to include.
    let minimum = match &leaf.minimum {
        Some(bound) => Some(step(bound, Round::Up, &|value: BoundInteger| {
            value.checked_increment()
        })?),
        None => None,
    };
    let maximum = match &leaf.maximum {
        Some(bound) => Some(step(bound, Round::Down, &BoundInteger::checked_decrement)?),
        None => None,
    };
    Some(IntegerBounds { minimum, maximum })
}

/// Whether the interval accepts every integer the window does. Dropping the window narrows the
/// union, so a divisor the exact arithmetic cannot compare leaves the two apart.
fn number_leaf_covers_integer_leaf(interval: &NumberLeaf, window: &IntegerLeaf) -> bool {
    // An interval excluding the draft's integers holds none of them, whatever the window spans.
    if interval.excludes_integers {
        return false;
    }
    // Ends past the representable range leave no integer bounds to compare against.
    let Some(reach) = integer_bounds_within(interval) else {
        return false;
    };
    reach.covers(&window.bounds)
        // The divisors every integer already satisfies leave no work; the window's own must imply
        // the rest.
        && interval
            .multiple_of
            .clone()
            .over_integers()
            .divide_all(&window.multiple_of)
        && interval
            .not_multiple_of
            .excludes_no_more_than(&window.not_multiple_of)
}

/// Whether `member` is a number the interval accepts.
fn number_leaf_accepts(leaf: &NumberLeaf, member: &CanonicalJson) -> bool {
    let Value::Number(number) = member.as_value() else {
        return false;
    };
    leaf.minimum
        .as_ref()
        .is_none_or(|min| min.accepts(number, Side::Lower))
        && leaf
            .maximum
            .as_ref()
            .is_none_or(|max| max.accepts(number, Side::Upper))
        && leaf.multiple_of.divide(number)
        && !leaf.not_multiple_of.excludes(number)
        && !(leaf.excludes_integers && jsonschema_value::types::number_is_integer(number))
}

/// Restrict `member` to the numbers the leaf accepts. `Partial` arises under Draft 4, where a whole
/// member excluded as an integer keeps its float tokens and only the leaf shape expresses them.
fn restrict_number_member(
    leaf: &NumberLeaf,
    member: &CanonicalJson,
    ctx: &CanonicalizationContext,
) -> MemberRestriction {
    if number_leaf_accepts(leaf, member) {
        return MemberRestriction::Full;
    }
    let Value::Number(number) = member.as_value() else {
        return MemberRestriction::Empty;
    };
    if !(leaf.excludes_integers && jsonschema_value::types::number_is_integer(number)) {
        return MemberRestriction::Empty;
    }
    // The member's whole point, narrowed by every keyword of the leaf; a bound the point misses
    // empties the window rather than being replaced by it.
    let point = BoundNumber::new(number, true);
    let window = intersect_number_leaves(
        NumberLeaf {
            minimum: Some(point.clone()),
            maximum: Some(point),
            multiple_of: Divisors::default(),
            not_multiple_of: ExcludedDivisors::default(),
            excludes_integers: false,
        },
        leaf.clone(),
    );
    debug_assert!(
        !ctx.integer_valued_numbers_are_integers(),
        "the integer exclusion survives normalization only under Draft 4"
    );
    let restricted = number_leaf(window, ctx);
    if matches!(restricted.kind(), SchemaKind::False) {
        MemberRestriction::Empty
    } else {
        MemberRestriction::Partial(restricted)
    }
}

/// An `Integer` node, collapsed to `False` when its interval is empty and to the value itself when the
/// interval holds exactly one. Draft 4 keeps the integer guard on that value, where `5.0` is not `5`.
pub(crate) fn integer_leaf(leaf: IntegerLeaf, ctx: &CanonicalizationContext) -> Schema {
    let leaf = IntegerLeaf {
        multiple_of: leaf.multiple_of.over_integers(),
        ..leaf
    };
    // A leaf with no keyword left accepts every integer, which the bare type set already describes;
    // keeping the leaf shape would give one value set two IR forms.
    if leaf.bounds.minimum.is_none()
        && leaf.bounds.maximum.is_none()
        && leaf.multiple_of.is_empty()
        && leaf.not_multiple_of.is_empty()
    {
        return type_set_schema(JsonTypeSet::from(JsonType::Integer));
    }
    let Some(leaf) = snap_to_multiples(leaf).and_then(NonEmpty::new) else {
        return Schema::falsy();
    };
    if let (Some(min), Some(max)) = (&leaf.get().bounds.minimum, &leaf.get().bounds.maximum) {
        if min == max {
            let point = min.to_number();
            // Only a divisor snapping could not pull onto the progression is left to check here.
            if !leaf.get().multiple_of.divide(&point) || leaf.get().not_multiple_of.excludes(&point)
            {
                return Schema::falsy();
            }
            let value = Schema::new(SchemaKind::Const(CanonicalJson::from_value(
                &Value::Number(point),
            )));
            return if ctx.integer_valued_numbers_are_integers() {
                value
            } else {
                typed_group(JsonType::Integer, value)
            };
        }
    }
    Schema::new(SchemaKind::Integer(leaf))
}

/// Pull each present bound onto the progression, so an interval and its divisor have one form.
/// e.g.  {"type": "integer", "minimum": 4, "maximum": 6, "multipleOf": 5}
///         =>  {"const": 5}      (the interval holds exactly one multiple)
/// `None` when the interval holds no multiple at all, which the caller collapses to `false`.
fn snap_to_multiples(leaf: IntegerLeaf) -> Option<IntegerLeaf> {
    // Snapping is exact integer arithmetic, which only a lone whole divisor the validator reads the
    // same way justifies.
    let Some(step) = leaf
        .multiple_of
        .sole()
        .and_then(BoundRational::exact_integer)
    else {
        return Some(leaf);
    };
    // A bound whose next multiple is past the representable range still lets the multiples beyond
    // it through, so the end stays where it is.
    let minimum = leaf
        .bounds
        .minimum
        .as_ref()
        .map(|min| step.multiple_beyond(min, Round::Up).unwrap_or(min.clone()));
    let maximum = leaf.bounds.maximum.as_ref().map(|max| {
        step.multiple_beyond(max, Round::Down)
            .unwrap_or(max.clone())
    });
    Some(IntegerLeaf {
        bounds: IntegerBounds { minimum, maximum },
        multiple_of: leaf.multiple_of,
        not_multiple_of: leaf.not_multiple_of,
    })
}

/// Whether `member` is an integer the leaf accepts.
fn integer_leaf_accepts(leaf: &IntegerLeaf, member: &CanonicalJson) -> bool {
    let Value::Number(number) = member.as_value() else {
        return false;
    };
    if leaf.not_multiple_of.excludes(number) {
        return false;
    }
    match BoundInteger::from_number(number) {
        Some(value) => leaf.bounds.contains(&value) && leaf.multiple_of.divide(number),
        // A value past the representable range still gets a divisor verdict from the validator's
        // own arithmetic.
        None => accepts_out_of_range(&leaf.bounds, number) && leaf.multiple_of.divide(number),
    }
}

/// Acceptance for an integer `number` that [`BoundInteger::from_number`] cannot hold. In the
/// default build it lies beyond one end of the `i64` range: above every representable maximum,
/// below every representable minimum. A non-integer is never accepted.
#[cfg(not(feature = "arbitrary-precision"))]
fn accepts_out_of_range(bounds: &IntegerBounds, number: &serde_json::Number) -> bool {
    if !jsonschema_value::types::number_is_integer(number) {
        return false;
    }
    if jsonschema_value::numeric::gt(number, 0_u64) {
        bounds.maximum.is_none()
    } else {
        bounds.minimum.is_none()
    }
}

// Arbitrary precision holds every integer, so `from_number` only returns `None` for a non-integer.
#[cfg(feature = "arbitrary-precision")]
fn accepts_out_of_range(_bounds: &IntegerBounds, _number: &serde_json::Number) -> bool {
    false
}

/// Tighten two string leaves to the strings both accept: the narrower length window and every
/// pattern and format from both.
fn intersect_string_leaves(first: StringLeaf, second: StringLeaf) -> StringLeaf {
    let mut patterns = first.patterns;
    patterns.extend(second.patterns);
    patterns.sort();
    patterns.dedup();
    let mut excluded_patterns = first.excluded_patterns;
    excluded_patterns.extend(second.excluded_patterns);
    excluded_patterns.sort();
    excluded_patterns.dedup();
    let mut formats = first.formats;
    formats.extend(second.formats);
    formats.sort();
    formats.dedup();
    let mut excluded_formats = first.excluded_formats;
    excluded_formats.extend(second.excluded_formats);
    excluded_formats.sort();
    excluded_formats.dedup();
    let mut content_media_types = first.content_media_types;
    content_media_types.extend(second.content_media_types);
    content_media_types.sort();
    content_media_types.dedup();
    let mut content_encodings = first.content_encodings;
    content_encodings.extend(second.content_encodings);
    content_encodings.sort();
    content_encodings.dedup();
    let mut encoded_contents = first.encoded_contents;
    encoded_contents.extend(second.encoded_contents);
    encoded_contents.sort();
    encoded_contents.dedup();
    let mut excluded = first.excluded;
    excluded.extend(second.excluded);
    excluded.sort();
    excluded.dedup();
    StringLeaf {
        lengths: first.lengths.intersect(second.lengths),
        patterns,
        excluded_patterns,
        formats,
        excluded_formats,
        content_media_types,
        content_encodings,
        encoded_contents,
        excluded,
    }
}

/// Whether the leaf both requires and excludes one format, which no string can satisfy.
fn formats_conflict(leaf: &StringLeaf) -> bool {
    leaf.excluded_formats
        .iter()
        .any(|format| leaf.formats.contains(format))
}

/// Whether no length fits `minLength`, `maxLength`, the formats and the patterns at once. A format
/// whose grammar pins a length narrows the lengths left, and so does a pattern: no string is
/// shorter than its shortest match, and none is longer than its longest one where `^` and `$`
/// make every match span the whole string. A pattern no lengths are derived for narrows nothing.
/// e.g.  allOf [
///         {"type": "string", "format": "date"},
///         {"type": "string", "format": "uuid"}
///       ]  =>  false
/// e.g.  {"type": "string", "maxLength": 3, "pattern": "^[0-9]{4}$"}  =>  false
/// e.g.  {"type": "string", "maxLength": 3, "pattern": "[0-9]{4}"}  =>  false
/// e.g.  {"type": "string", "minLength": 5, "pattern": "[0-9]{4}"}  =>  unchanged: a longer string
///       holds a match
fn lengths_conflict(leaf: &StringLeaf, ctx: &CanonicalizationContext) -> bool {
    let mut window = leaf.lengths.clone();
    for format in &leaf.formats {
        let Some((minimum, maximum)) = format.length_window() else {
            continue;
        };
        window = window.intersect(LengthBounds {
            minimum: Some(BoundCardinality::from(minimum)),
            maximum: Some(BoundCardinality::from(maximum)),
        });
    }
    for pattern in &leaf.patterns {
        let Some(lengths) = ctx.pattern_lengths(pattern) else {
            continue;
        };
        window = window.intersect(LengthBounds {
            minimum: Some(BoundCardinality::from(lengths.minimum)),
            maximum: lengths.maximum.map(BoundCardinality::from),
        });
    }
    window.is_empty()
}

/// Whether every string one required pattern matches, an excluded pattern matches too, which no
/// string can satisfy.
/// e.g.  allOf [
///         {"type": "string", "pattern": "^ab"},
///         {"not": {"pattern": "^a"}}
///       ]  =>  false
fn patterns_conflict(leaf: &StringLeaf, ctx: &CanonicalizationContext) -> bool {
    leaf.excluded_patterns.iter().any(|excluded| {
        leaf.patterns
            .iter()
            .any(|pattern| pattern == excluded || ctx.pattern_within(pattern, excluded))
    })
}

/// A leaf's compiled patterns, built once so a scan over many members compiles nothing per member.
struct StringMatchers<'c> {
    required: Vec<Arc<CompiledMatcher>>,
    excluded_patterns: Vec<Arc<CompiledMatcher>>,
    ctx: &'c CanonicalizationContext,
}

impl<'c> StringMatchers<'c> {
    fn compile(leaf: &StringLeaf, ctx: &'c CanonicalizationContext) -> Self {
        let compile_all = |patterns: &[Arc<str>]| {
            patterns
                .iter()
                .map(|pattern| {
                    ctx.compile_regex(pattern)
                        .expect("pattern validated during parsing")
                })
                .collect()
        };
        Self {
            required: compile_all(&leaf.patterns),
            excluded_patterns: compile_all(&leaf.excluded_patterns),
            ctx,
        }
    }
}

/// [`string_leaf_accepts_text`] for a value-set member; a non-string is rejected.
fn string_leaf_accepts(
    leaf: &StringLeaf,
    matchers: &StringMatchers,
    member: &CanonicalJson,
    uncheckable: UncheckableKeyword,
) -> Verdict {
    let Value::String(text) = member.as_value() else {
        return Verdict::Rejects;
    };
    string_leaf_accepts_text(leaf, matchers, text, uncheckable)
}

/// Whether `text` falls within the leaf's length window, matches every required pattern and no
/// excluded one, and satisfies every format, media type, and encoding.
fn string_leaf_accepts_text(
    leaf: &StringLeaf,
    matchers: &StringMatchers,
    text: &str,
    uncheckable: UncheckableKeyword,
) -> Verdict {
    debug_assert!(
        leaf.excluded.windows(2).all(|pair| pair[0] < pair[1]),
        "excluded strings must be sorted and distinct for the binary search"
    );
    let length = BoundCardinality::from(bytecount::num_chars(text.as_bytes()) as u64);
    if !leaf.lengths.contains(&length)
        || !matchers
            .required
            .iter()
            .all(|regex| matchers.ctx.matches(regex, text))
        || matchers
            .excluded_patterns
            .iter()
            .any(|regex| matchers.ctx.matches(regex, text))
        || leaf
            .excluded
            .binary_search_by(|value| value.as_ref().cmp(text))
            .is_ok()
    {
        return Verdict::Rejects;
    }
    // A checker that is not there accepts every string it was asked about and so satisfies a
    // requirement and breaks an exclusion, so the two get opposite verdicts.
    let required = |checked: Option<bool>, reading: UncheckableKeyword| match (checked, reading) {
        (Some(accepted), _) => Verdict::from_bool(accepted),
        (None, UncheckableKeyword::Skipped) => {
            matchers.ctx.record_unchecked_reading();
            Verdict::Accepts
        }
        (None, UncheckableKeyword::Undecided) => Verdict::Unknown,
    };
    let excluded = |checked: Option<bool>, reading: UncheckableKeyword| match (checked, reading) {
        (Some(accepted), _) => Verdict::from_bool(!accepted),
        (None, UncheckableKeyword::Skipped) => {
            matchers.ctx.record_unchecked_reading();
            Verdict::Rejects
        }
        (None, UncheckableKeyword::Undecided) => Verdict::Unknown,
    };
    // A format that asserts nothing accepts every string.
    let accepts = |format: &StringFormat| {
        if matchers.ctx.ignores_format(format) {
            Some(true)
        } else {
            matchers.ctx.format_accepts(format, text)
        }
    };
    // One with a custom check is never skipped.
    let reading = |format: &StringFormat| {
        if matches!(format, StringFormat::Custom(_)) {
            UncheckableKeyword::Undecided
        } else {
            uncheckable
        }
    };
    Verdict::all(
        leaf.formats
            .iter()
            .map(|format| required(accepts(format), reading(format)))
            .chain(
                leaf.excluded_formats
                    .iter()
                    .map(|format| excluded(accepts(format), reading(format))),
            )
            .chain(leaf.content_media_types.iter().map(|media_type| {
                required(
                    crate::content_media_type::DEFAULT_CONTENT_MEDIA_TYPE_CHECKS
                        .get(media_type.as_ref())
                        .map(|check| check(text)),
                    uncheckable,
                )
            }))
            .chain(leaf.content_encodings.iter().map(|encoding| {
                required(
                    crate::content_encoding::DEFAULT_CONTENT_ENCODING_CHECKS_AND_CONVERTERS
                        .get(encoding.as_ref())
                        .map(|(check, _)| check(text)),
                    uncheckable,
                )
            }))
            .chain(
                leaf.encoded_contents
                    .iter()
                    .map(|content| required(encoded_content_accepts(content, text), uncheckable)),
            ),
    )
}

/// Whether `text` decodes to a string of the media type; `None` where no checker decides it. A
/// media type without one still leaves the encoding checked, and an encoding without one checks
/// nothing.
fn encoded_content_accepts(content: &EncodedContent, text: &str) -> Option<bool> {
    let (is_encoded, decode) =
        crate::content_encoding::DEFAULT_CONTENT_ENCODING_CHECKS_AND_CONVERTERS
            .get(content.encoding.as_ref())?;
    match crate::content_media_type::DEFAULT_CONTENT_MEDIA_TYPE_CHECKS
        .get(content.media_type.as_ref())
    {
        Some(check) => Some(decode(text).ok().flatten().is_some_and(|text| check(&text))),
        None if is_encoded(text) => None,
        None => Some(false),
    }
}

/// `keys` with `key` inserted at `position`.
fn with_key(keys: &[Arc<str>], position: usize, key: &Arc<str>) -> Arc<[Arc<str>]> {
    keys[..position]
        .iter()
        .chain(std::iter::once(key))
        .chain(&keys[position..])
        .cloned()
        .collect()
}

/// `keys` without the key at `position`.
fn without_key(keys: &[Arc<str>], position: usize) -> Arc<[Arc<str>]> {
    keys[..position]
        .iter()
        .chain(&keys[position + 1..])
        .cloned()
        .collect()
}

/// Every key of two sorted, deduplicated key lists, sorted and deduplicated.
fn merged_keys(first: &Arc<[Arc<str>]>, second: &Arc<[Arc<str>]>) -> Arc<[Arc<str>]> {
    if second.is_empty() || Arc::ptr_eq(first, second) {
        return Arc::clone(first);
    }
    if first.is_empty() {
        return Arc::clone(second);
    }
    merged(first, second, |left, right| {
        if Arc::ptr_eq(left, right) {
            Ordering::Equal
        } else {
            left.cmp(right)
        }
    })
    .into()
}

/// Everything two sorted, deduplicated lists hold, sorted and deduplicated.
fn merged<T: Clone>(first: &[T], second: &[T], compare: impl Fn(&T, &T) -> Ordering) -> Vec<T> {
    debug_assert!(
        [first, second].iter().all(|list| list
            .windows(2)
            .all(|pair| compare(&pair[0], &pair[1]).is_lt())),
        "a list to merge is unsorted or holds an entry twice"
    );
    let mut merged = Vec::with_capacity(first.len() + second.len());
    let (mut left, mut right) = (first.iter().peekable(), second.iter().peekable());
    while let (Some(next_left), Some(next_right)) = (left.peek(), right.peek()) {
        match compare(next_left, next_right) {
            Ordering::Less => merged.extend(left.next().cloned()),
            Ordering::Greater => merged.extend(right.next().cloned()),
            Ordering::Equal => {
                merged.extend(left.next().cloned());
                right.next();
            }
        }
    }
    merged.extend(left.cloned());
    merged.extend(right.cloned());
    merged
}

/// Keep the object leaves `keep` accepts, with the nodes built for them.
fn retain_objects(
    objects: &mut Vec<ObjectLeaf>,
    built: &mut Vec<Option<Schema>>,
    mut keep: impl FnMut(&ObjectLeaf) -> bool,
) {
    let kept: Vec<bool> = objects.iter().map(&mut keep).collect();
    let mut flags = kept.iter().copied();
    objects.retain(|_| flags.next().expect("one flag per leaf"));
    let mut flags = kept.iter().copied();
    built.retain(|_| flags.next().expect("one flag per node slot"));
}
