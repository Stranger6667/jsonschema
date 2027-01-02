//! Structural negation of a canonical node.
use std::sync::Arc;

use ahash::AHashSet;

use serde_json::{Number, Value};

use crate::{
    canonical::{
        algebra,
        context::CanonicalizationContext,
        emptiness,
        ir::{
            type_set_schema, ArrayLeaf, AtLeastTwo, BoundCardinality, BoundInteger, BoundNumber,
            CanonicalJson, ContainsConstraint, Discrete, Distinctness, Divisors, ExcludedDivisors,
            IntegerBounds, IntegerLeaf, LengthBounds, NumberLeaf, ObjectLeaf, ObjectViolation,
            PropertyMap, Schema, SchemaKind, StringLeaf,
        },
        schema, DefinitionMap,
    },
    JsonType, JsonTypeSet,
};

/// Resolutions one walk may spend before declining: a negation growing past this many inlined
/// targets costs more to express than the caller can put to use, and its recursion risks
/// overflowing the stack.
const RESOLUTION_BUDGET: usize = 1024;

/// Pairwise branch overlaps one `oneOf` negation may hold: their number grows with the square of
/// the branch count, and a negation past this many costs more to assemble than the caller can put
/// to use.
const OVERLAP_BUDGET: usize = 64;

/// Branches the intersection of a union's branch negations may produce. Intersecting negations
/// multiplies their branch counts, so a union of branches that each rule out a value in several
/// independent ways has a union form exponential in the branch count. Past this many the symbolic
/// negation is both exact and smaller.
pub(crate) const UNION_WIDTH_BUDGET: usize = 16;

/// State of one resolving negation walk.
struct NegationWalk<'a> {
    definitions: &'a DefinitionMap,
    /// Targets on a cycle whose every edge is in place.
    in_place_cycles: AHashSet<Arc<str>>,
    /// References being negated on the current path.
    active: Vec<Arc<str>>,
    /// Resolutions left before the walk declines.
    budget: usize,
    inexpressible: Inexpressible,
    resolution: Resolution<'a>,
}

/// How the walk opens a reference.
#[derive(Clone, Copy)]
enum Resolution<'a> {
    /// Through the walk's own definitions, one part at a time.
    Partial,
    /// Whole or not at all, as a negation written against the target alone would be.
    Whole(&'a DefinitionMap),
}

/// What the walk does where the negation has no structural form: either the exact `Not` re-wrap,
/// or nothing at all.
#[derive(Clone, Copy)]
enum Inexpressible {
    /// Every node without a structural negation keeps it symbolic under `Not`, wherever it sits.
    KeepEveryNode,
    /// The node keeps its negation symbolic under `Not`, and so does a branch of a union or a
    /// `oneOf` that has no structural negation, whatever its keywords.
    KeepEveryBranch,
    /// The node keeps its negation symbolic under `Not`.
    KeepUnderNot,
    /// The walk declines, so nothing it returns depends on which targets are already known.
    Decline,
}

/// The negation of a node, taking that node's place inside the document being canonicalized. What
/// the IR cannot express exactly stays under `Not`, as the document writes it.
/// ```text
/// e.g.  {"not": {"anyOf": [{"const": [1]}, {"type": "string"}]}}
///       =>  allOf: [<non-string types>, {"not": {"const": [1]}}]
/// ```
pub(crate) fn negate_in_place(
    schema: &Schema,
    definitions: &DefinitionMap,
    ctx: &CanonicalizationContext,
) -> Schema {
    let (negation, inexact) =
        ctx.probe(|| negate_with(schema, definitions, Inexpressible::KeepEveryBranch, ctx));
    negation
        .filter(|_| !inexact)
        .unwrap_or_else(|| Schema::new(SchemaKind::Not(schema.clone())))
}

/// [`negate_in_place`], or `None` where the IR cannot express the negation: an operation that needs
/// to read the result gains nothing from the node under `Not`.
pub(crate) fn negate_if_expressible(
    schema: &Schema,
    definitions: &DefinitionMap,
    ctx: &CanonicalizationContext,
) -> Option<Schema> {
    negate_with(schema, definitions, Inexpressible::KeepUnderNot, ctx)
}

/// [`negate_in_place`] for a caller that builds values from the result: only the parts the IR cannot
/// express stay under `Not`.
/// ```text
/// e.g.  {"not": {"type": "object", "properties": {"x": {"const": [1]}}}}
///       =>  anyOf: [<non-object types>,
///                   {"type": "object", "required": ["x"], "properties": {"x": {"not": {"const": [1]}}}}]
/// ```
pub(super) fn negate_for_values(
    schema: &Schema,
    definitions: &DefinitionMap,
    ctx: &CanonicalizationContext,
) -> Option<Schema> {
    negate_with(schema, definitions, Inexpressible::KeepEveryNode, ctx)
}

/// The negation of a node, where negation has no safe default direction, so every arm is exact or
/// does what `inexpressible` says.
///
/// A walk reaching every target it needs through `definitions` inlines their negations; one that
/// cannot keeps the node symbolic, resolving each target only whole, so the form follows the
/// document's reference graph and not the order its targets were canonicalized in.
fn negate_with(
    schema: &Schema,
    definitions: &DefinitionMap,
    inexpressible: Inexpressible,
    ctx: &CanonicalizationContext,
) -> Option<Schema> {
    if let Some(negation) = negate_resolving(schema, definitions, ctx) {
        return Some(negation);
    }
    let detached = DefinitionMap::new();
    let mut walk = NegationWalk {
        definitions: &detached,
        in_place_cycles: AHashSet::new(),
        active: Vec::new(),
        budget: RESOLUTION_BUDGET,
        inexpressible,
        resolution: Resolution::Whole(definitions),
    };
    negate_within(schema, &mut walk, ctx)
}

/// The negation of a node with every target it reaches resolved, or `None`.
fn negate_resolving(
    schema: &Schema,
    definitions: &DefinitionMap,
    ctx: &CanonicalizationContext,
) -> Option<Schema> {
    let mut walk = NegationWalk {
        definitions,
        in_place_cycles: emptiness::in_place_cycle_keys(schema, definitions),
        active: Vec::new(),
        budget: RESOLUTION_BUDGET,
        inexpressible: Inexpressible::Decline,
        resolution: Resolution::Partial,
    };
    // `probe` leaves the flag as it found it, so what an abandoned walk approximated does not
    // travel into the symbolic re-walk.
    let (negation, inexact) = ctx.probe(|| negate_within(schema, &mut walk, ctx));
    // The result is used, so record what the walk approximated.
    if negation.is_some() && inexact {
        ctx.record_inexact_intersection();
    }
    negation
}

/// [`negate_in_place`], for a negation that replaces the document root instead. A negation
/// still naming the root would name the wrong document once it takes the root's place, so it
/// declines.
pub(crate) fn negate_with_definitions(
    schema: &Schema,
    definitions: &DefinitionMap,
    ctx: &CanonicalizationContext,
) -> Option<Schema> {
    let mut walk = NegationWalk {
        definitions,
        in_place_cycles: emptiness::in_place_cycle_keys(schema, definitions),
        active: Vec::new(),
        budget: RESOLUTION_BUDGET,
        inexpressible: Inexpressible::KeepUnderNot,
        resolution: Resolution::Partial,
    };
    let negation = negate_within(schema, &mut walk, ctx)?;
    // Reached through a target as well as written directly: a negation referring to `#/$defs/x`
    // whose body is `{"$ref": "#"}` refers to the root just the same.
    if schema::reads_document_root(&negation, definitions) {
        return None;
    }
    Some(negation)
}

/// The node's own negation, left symbolic where its union form outgrows [`UNION_WIDTH_BUDGET`].
/// Width is no gap in what the IR can express, so this holds whether or not the walk resolves
/// references.
fn keep_symbolic(schema: &Schema) -> Option<Schema> {
    Some(Schema::new(SchemaKind::Not(schema.clone())))
}

/// How many branches a node expands to as a union.
pub(crate) fn union_width(schema: &Schema) -> usize {
    if let SchemaKind::AnyOf(branches) = schema.kind() {
        branches.as_slice().len()
    } else {
        1
    }
}

/// The exact `Not` re-wrap of a node the walk cannot open, for a walk that accepts one.
fn keep_under_not(schema: &Schema, walk: &NegationWalk<'_>) -> Option<Schema> {
    match walk.inexpressible {
        Inexpressible::KeepEveryNode
        | Inexpressible::KeepEveryBranch
        | Inexpressible::KeepUnderNot => Some(Schema::new(SchemaKind::Not(schema.clone()))),
        Inexpressible::Decline => None,
    }
}

/// The negation of a branch that the negations of its siblings are intersected with.
fn negate_branch(
    branch: &Schema,
    walk: &mut NegationWalk<'_>,
    ctx: &CanonicalizationContext,
) -> Option<Schema> {
    negate_within(branch, walk, ctx).or_else(|| match walk.inexpressible {
        Inexpressible::KeepEveryNode | Inexpressible::KeepEveryBranch => keep_symbolic(branch),
        Inexpressible::KeepUnderNot | Inexpressible::Decline => None,
    })
}

/// Whether the node reads a target that reads itself back on the same instance. What such a target
/// accepts depends on the validator, so negating the node's parts does not negate the node.
fn reads_an_in_place_cycle(schema: &Schema, walk: &NegationWalk<'_>) -> bool {
    if walk.in_place_cycles.is_empty() {
        return false;
    }
    let mut found = Vec::new();
    emptiness::collect_classified_references(schema, emptiness::Position::InPlace, &mut found);
    found
        .iter()
        .any(|(uri, _)| walk.in_place_cycles.contains(*uri))
}

fn negate_within(
    schema: &Schema,
    walk: &mut NegationWalk<'_>,
    ctx: &CanonicalizationContext,
) -> Option<Schema> {
    negate_structurally(schema, walk, ctx).or_else(|| match walk.inexpressible {
        // A negation is no negation's negation.
        Inexpressible::KeepEveryNode
            if !matches!(schema.kind(), SchemaKind::Not(_) | SchemaKind::Raw(_)) =>
        {
            keep_symbolic(schema)
        }
        Inexpressible::KeepEveryNode
        | Inexpressible::KeepEveryBranch
        | Inexpressible::KeepUnderNot
        | Inexpressible::Decline => None,
    })
}

fn negate_structurally(
    schema: &Schema,
    walk: &mut NegationWalk<'_>,
    ctx: &CanonicalizationContext,
) -> Option<Schema> {
    match schema.kind() {
        SchemaKind::True => Some(Schema::falsy()),
        SchemaKind::False => Some(Schema::truthy()),
        SchemaKind::MultiType(set) => negate_type_set(*set, ctx),
        SchemaKind::Const(value) => negate_finite_values(std::slice::from_ref(value), ctx),
        SchemaKind::Enum(values) => negate_finite_values(values.as_slice(), ctx),
        SchemaKind::Number(leaf) => negate_number_leaf(leaf.get(), ctx),
        SchemaKind::Integer(leaf) => negate_integer_leaf(leaf.get(), ctx),
        SchemaKind::String(leaf) => negate_string_leaf(leaf.get(), ctx),
        SchemaKind::Array(leaf) => negate_array_leaf(leaf.get(), walk, ctx),
        SchemaKind::Object(leaf) => negate_object_leaf(leaf.get(), walk, ctx),
        SchemaKind::Not(inner) => {
            // A target whose negation is itself leaves nothing consistent to return.
            if let SchemaKind::Reference(uri) = inner.kind() {
                if walk.active.iter().any(|name| name == uri) {
                    return None;
                }
            }
            Some(inner.clone())
        }
        // The negation of a union is the intersection of the branch negations, so
        // one inexpressible branch declines the whole node. A union reading a target that reads
        // itself back stays symbolic instead, as a `oneOf` does.
        SchemaKind::AnyOf(_) if reads_an_in_place_cycle(schema, walk) => {
            keep_under_not(schema, walk)
        }
        SchemaKind::AnyOf(branches) => {
            let mut result = Schema::truthy();
            for branch in branches.as_slice() {
                result = algebra::intersect(result, negate_branch(branch, walk, ctx)?, ctx);
                if union_width(&result) > UNION_WIDTH_BUDGET {
                    return keep_symbolic(schema);
                }
            }
            Some(result)
        }
        // The negation of an `allOf` is the union of the branch negations; a branch without one
        // keeps the whole node under `not`, or declines.
        SchemaKind::AllOf(branches) => {
            let mut negations = Vec::with_capacity(branches.as_slice().len());
            for branch in branches.as_slice() {
                let Some(negation) = negate_within(branch, walk, ctx) else {
                    return keep_under_not(schema, walk);
                };
                negations.push(negation);
            }
            Some(algebra::union(negations, ctx))
        }
        SchemaKind::OneOf(branches) => negate_one_of(schema, branches, walk, ctx),
        SchemaKind::Reference(uri) => negate_reference(schema, uri, walk, ctx),
        SchemaKind::TypedGroup { ty, body } => negate_typed_group(*ty, body, walk, ctx),
        SchemaKind::Raw(_) => None,
    }
}

/// A `oneOf` holds where exactly one branch does, so its negation holds where no branch does and
/// where two branches share the value. Intersection is total, so every shared region is expressible
/// and only the part no branch matches rests on branch negations.
/// ```text
/// e.g.  {"not": {"oneOf": [{"$ref": "#/$defs/a"}, {"type": "integer"}]}}
///       =>  anyOf: [{"allOf": [{"type": "integer"}, {"$ref": "#/$defs/a"}]},
///                   {"allOf": [{"type": ["null", "boolean", "string", "array", "object"]},
///                              {"not": {"$ref": "#/$defs/a"}}]},
///                   {"allOf": [{"type": "number", "not": {"multipleOf": 1}},
///                              {"not": {"$ref": "#/$defs/a"}}]}]
/// ```
fn negate_one_of(
    schema: &Schema,
    branches: &[Schema],
    walk: &mut NegationWalk<'_>,
    ctx: &CanonicalizationContext,
) -> Option<Schema> {
    // A branch naming a target already being negated is the node itself, read again. What such a
    // cycle accepts is left to the validator, so the `oneOf` is kept whole under `not` rather
    // than taken apart, the way an unresolvable pointer is.
    // e.g.  {"$defs": {"x": {"oneOf": [{"$ref": "#/$defs/x"},
    //                                  {"type": "object", "required": ["a"]}]}}, "$ref": "#/$defs/x"}
    if !walk.active.is_empty() {
        for branch in branches {
            let mut found = Vec::new();
            emptiness::collect_classified_references(
                branch,
                emptiness::Position::InPlace,
                &mut found,
            );
            if found.iter().any(|(uri, position)| {
                *position == emptiness::Position::InPlace
                    && walk.active.iter().any(|name| name == *uri)
            }) {
                return keep_under_not(schema, walk);
            }
        }
    }
    let mut regions = Vec::new();
    for (index, left) in branches.iter().enumerate() {
        for right in &branches[index + 1..] {
            let shared = algebra::intersect(left.clone(), right.clone(), ctx);
            if matches!(shared.kind(), SchemaKind::False) {
                continue;
            }
            if regions.len() == OVERLAP_BUDGET {
                return None;
            }
            regions.push(shared);
        }
    }
    let depth = walk.active.len();
    let budget = walk.budget;
    let mut matched_by_none = Schema::truthy();
    for branch in branches {
        matched_by_none =
            algebra::intersect(matched_by_none, negate_branch(branch, walk, ctx)?, ctx);
        if union_width(&matched_by_none) > UNION_WIDTH_BUDGET {
            return keep_symbolic(schema);
        }
    }
    // The branch negations resolve references through the same walk, so they leave the path they
    // found and can only have spent budget on it.
    debug_assert_eq!(
        walk.active.len(),
        depth,
        "a branch negation left the negation path unbalanced"
    );
    debug_assert!(
        walk.budget <= budget,
        "a branch negation refilled the resolution budget"
    );
    regions.push(matched_by_none);
    Some(algebra::union(regions, ctx))
}

/// The negation of the reference's target. A target already being negated on the current path
/// would resolve forever, and a target this map does not name leaves the reference opaque; both
/// keep the negation symbolic. A negation that re-wraps the target is written against the pointer
/// instead, or declines in a walk that may not keep one.
fn negate_reference(
    schema: &Schema,
    uri: &Arc<str>,
    walk: &mut NegationWalk<'_>,
    ctx: &CanonicalizationContext,
) -> Option<Schema> {
    if let Resolution::Whole(definitions) = walk.resolution {
        return negate_resolving(schema, definitions, ctx).or_else(|| keep_under_not(schema, walk));
    }
    if walk.active.iter().any(|name| name == uri) {
        return keep_under_not(schema, walk);
    }
    let Some(target) = walk.definitions.get(uri.as_ref()) else {
        return keep_under_not(schema, walk);
    };
    walk.budget = walk.budget.checked_sub(1)?;
    // Every active entry is a distinct key of the map, so the walk is bounded by its size.
    debug_assert!(
        walk.active.len() < walk.definitions.len(),
        "more active negations than definitions"
    );
    walk.active.push(Arc::clone(uri));
    let negation = negate_within(target, walk, ctx);
    let finished = walk.active.pop();
    debug_assert_eq!(finished.as_ref(), Some(uri), "unbalanced negation path");
    let negation = negation?;
    // A negation that keeps the whole target under `not` is written against the pointer, which
    // names the same body. A `Decline` walk returns `None` here.
    if matches!(negation.kind(), SchemaKind::Not(inner) if inner == target) {
        return keep_under_not(schema, walk);
    }
    Some(negation)
}

/// The type and the body are required together, so the negation is the values off the type plus
/// the values of the type that the body rejects.
/// ```text
/// e.g.  draft 4: {"not": {"type": "integer", "enum": [1, 2]}}
///       =>  anyOf: [<non-integer types>, {"type": "integer", "maximum": 0},
///                   {"type": "integer", "minimum": 3}, {"type": "number", "not": {"type": "integer"}}]
/// ```
fn negate_typed_group(
    ty: JsonType,
    body: &Schema,
    walk: &mut NegationWalk<'_>,
    ctx: &CanonicalizationContext,
) -> Option<Schema> {
    let off_type = negate_type_set(JsonTypeSet::from(ty), ctx)?;
    let off_body = negate_within(body, walk, ctx)?;
    let within = algebra::intersect(type_set_schema(JsonTypeSet::from(ty)), off_body, ctx);
    Some(algebra::union(vec![off_type, within], ctx))
}

/// Negation of a finite value set, built per JSON type. `None` where a member is a non-empty array
/// or object, which no keyword can tell apart, or a numeric gap is inexpressible.
/// ```text
/// e.g.  {"not": {"const": null}}  =>  {"type": ["boolean", "number", "string", "array", "object"]}
/// e.g.  {"not": {"const": []}}
///       =>  anyOf: [<non-array types>, {"type": "array", "minItems": 1}]
/// e.g.  {"not": {"const": [1]}}  =>  unchanged: array inequality is inexpressible
/// ```
fn negate_finite_values(values: &[CanonicalJson], ctx: &CanonicalizationContext) -> Option<Schema> {
    let mut remaining = JsonTypeSet::all();
    let mut booleans = Vec::new();
    let mut numbers: Vec<Number> = Vec::new();
    let mut strings: Vec<Arc<str>> = Vec::new();
    let mut empty_array = false;
    let mut empty_object = false;
    for value in values {
        match value.as_value() {
            Value::Null => remaining = remaining.remove(JsonType::Null),
            Value::Bool(member) => {
                remaining = remaining.remove(JsonType::Boolean);
                booleans.push(*member);
            }
            Value::Number(number) => {
                remaining = remaining.remove(JsonType::Number).remove(JsonType::Integer);
                numbers.push(number.clone());
            }
            Value::String(text) => {
                remaining = remaining.remove(JsonType::String);
                strings.push(Arc::from(text.as_str()));
            }
            // An empty container is the only one of its size, so the sizes above it are the rest of
            // its type. Any other one needs a value to differ somewhere, which no keyword can
            // express.
            Value::Array(items) if items.is_empty() => {
                remaining = remaining.remove(JsonType::Array);
                empty_array = true;
            }
            Value::Object(entries) if entries.is_empty() => {
                remaining = remaining.remove(JsonType::Object);
                empty_object = true;
            }
            Value::Array(_) | Value::Object(_) => return None,
        }
    }
    let mut branches = vec![type_set_schema(remaining)];
    if empty_array {
        branches.push(algebra::array_leaf(
            ArrayLeaf {
                lengths: above_empty(),
                distinctness: Distinctness::Unconstrained,
                prefix: Vec::new(),
                items: None,
                contains: Vec::new(),
            },
            ctx,
        ));
    }
    if empty_object {
        branches.push(object_branch(
            above_empty(),
            Vec::new(),
            PropertyMap::default(),
            ctx,
        ));
    }
    if let [member] = booleans.as_slice() {
        branches.push(Schema::new(SchemaKind::Const(CanonicalJson::from_value(
            &Value::Bool(!member),
        ))));
    }
    branches.extend(number_gaps(&numbers, ctx)?);
    if !strings.is_empty() {
        strings.sort();
        strings.dedup();
        branches.push(algebra::string_leaf(
            StringLeaf {
                lengths: LengthBounds::default(),
                patterns: Vec::new(),
                excluded_patterns: Vec::new(),
                formats: Vec::new(),
                excluded_formats: Vec::new(),
                content_media_types: Vec::new(),
                content_encodings: Vec::new(),
                encoded_contents: Vec::new(),
                excluded: strings,
            },
            ctx,
        ));
    }
    Some(algebra::union(branches, ctx))
}

/// The number-line negation of a finite set of numbers: the outer rays and the open gaps
/// between neighbours. Empty input adds nothing - the whole `number` type then stays remaining.
/// A gap the integers cannot express declines the whole negation; dropping that one branch would
/// narrow the union.
fn number_gaps(numbers: &[Number], ctx: &CanonicalizationContext) -> Option<Vec<Schema>> {
    if numbers.is_empty() {
        return Some(Vec::new());
    }
    let mut ends: Vec<BoundNumber> = numbers
        .iter()
        .map(|number| BoundNumber::new(number, false))
        .collect();
    ends.sort();
    let mut branches = Vec::with_capacity(ends.len() + 1);
    let mut lower: Option<BoundNumber> = None;
    for end in ends {
        branches.push(number_window(lower.take(), Some(end.clone()), ctx)?);
        lower = Some(end);
    }
    branches.push(number_window(lower, None, ctx)?);
    Some(branches)
}

/// A window over the reals, or `None` when the integers it accepts fall outside this build's range.
/// Such a window can still be intersected with `type: integer`, where an integer window is the only
/// form left to hold it; clamping its ends into range would drop integers the window keeps.
fn number_window(
    minimum: Option<BoundNumber>,
    maximum: Option<BoundNumber>,
    ctx: &CanonicalizationContext,
) -> Option<Schema> {
    let leaf = NumberLeaf {
        minimum,
        maximum,
        multiple_of: Divisors::default(),
        not_multiple_of: ExcludedDivisors::default(),
        excludes_integers: false,
    };
    algebra::integer_bounds_within(&leaf)?;
    Some(algebra::number_leaf(leaf, ctx))
}

/// Negation of a number window: the values of every other type plus the outer rays, each
/// endpoint's inclusivity flipped. A value escapes a run of divisors as soon as it misses one, and
/// a run of exclusions as soon as it lands on one, so each `multipleOf` becomes its own
/// `not: {multipleOf}` branch and each excluded divisor its own `multipleOf` branch. `None` where a
/// flipped end leaves a ray the canonical form cannot express.
/// ```text
/// e.g.  {"not": {"type": "number", "minimum": 5}}
///       =>  anyOf: [<non-number types>, {"type": "number", "exclusiveMaximum": 5}]
/// e.g.  {"not": {"type": "number", "multipleOf": 0.5}}
///       =>  anyOf: [<non-number types>, {"type": "number", "not": {"multipleOf": 0.5}}]
/// ```
fn negate_number_leaf(leaf: &NumberLeaf, ctx: &CanonicalizationContext) -> Option<Schema> {
    let mut branches = vec![type_set_schema(
        JsonTypeSet::all()
            .remove(JsonType::Number)
            .remove(JsonType::Integer),
    )];
    if let Some(minimum) = &leaf.minimum {
        branches.push(number_window(
            None,
            Some(with_flipped_inclusivity(minimum)),
            ctx,
        )?);
    }
    if let Some(maximum) = &leaf.maximum {
        branches.push(number_window(
            Some(with_flipped_inclusivity(maximum)),
            None,
            ctx,
        )?);
    }
    if leaf.excludes_integers {
        branches.push(type_set_schema(JsonTypeSet::from(JsonType::Integer)));
    }
    branches.extend(leaf.multiple_of.as_slice().iter().map(|step| {
        algebra::number_leaf(
            NumberLeaf {
                not_multiple_of: ExcludedDivisors::one(step.clone()),
                ..NumberLeaf::default()
            },
            ctx,
        )
    }));
    branches.extend(leaf.not_multiple_of.as_slice().iter().map(|step| {
        algebra::number_leaf(
            NumberLeaf {
                multiple_of: Divisors::one(step.clone()),
                ..NumberLeaf::default()
            },
            ctx,
        )
    }));
    Some(algebra::union(branches, ctx))
}

/// Negation of an integer window: every other type, the non-integer numbers, and one branch per
/// keyword violation, or `None` where the canonical form cannot express it exactly.
/// ```text
/// e.g.  {"not": {"type": "integer", "minimum": 0}}
///       =>  anyOf: [<non-number types>,
///                   {"type": "integer", "maximum": -1},
///                   {"type": "number", "not": {"multipleOf": 1}}]
/// ```
fn negate_integer_leaf(leaf: &IntegerLeaf, ctx: &CanonicalizationContext) -> Option<Schema> {
    let mut branches = vec![type_set_schema(
        JsonTypeSet::all()
            .remove(JsonType::Number)
            .remove(JsonType::Integer),
    )];
    branches.push(non_integer_number(ctx));
    // An end at the edge of this build's integer range leaves the ray beyond it inexpressible.
    if let Some(minimum) = &leaf.bounds.minimum {
        let below = minimum.clone().checked_decrement()?;
        branches.push(integer_window(None, Some(below), ctx));
    }
    if let Some(maximum) = &leaf.bounds.maximum {
        let above = maximum.clone().checked_increment()?;
        branches.push(integer_window(Some(above), None, ctx));
    }
    branches.extend(leaf.multiple_of.as_slice().iter().map(|step| {
        algebra::integer_leaf(
            IntegerLeaf {
                not_multiple_of: ExcludedDivisors::one(step.clone()),
                ..IntegerLeaf::default()
            },
            ctx,
        )
    }));
    branches.extend(leaf.not_multiple_of.as_slice().iter().map(|step| {
        algebra::integer_leaf(
            IntegerLeaf {
                multiple_of: Divisors::one(step.clone()),
                ..IntegerLeaf::default()
            },
            ctx,
        )
    }));
    Some(algebra::union(branches, ctx))
}

/// The numbers outside the draft's integers.
fn non_integer_number(ctx: &CanonicalizationContext) -> Schema {
    algebra::number_leaf(
        NumberLeaf {
            excludes_integers: true,
            ..NumberLeaf::default()
        },
        ctx,
    )
}

fn integer_window(
    minimum: Option<BoundInteger>,
    maximum: Option<BoundInteger>,
    ctx: &CanonicalizationContext,
) -> Schema {
    algebra::integer_leaf(
        IntegerLeaf {
            bounds: IntegerBounds { minimum, maximum },
            ..IntegerLeaf::default()
        },
        ctx,
    )
}

/// The sizes a container holding something can take.
fn above_empty() -> LengthBounds {
    LengthBounds {
        minimum: Some(BoundCardinality::from(1)),
        maximum: None,
    }
}

/// A value set holding exactly these strings.
fn finite_strings(values: &[Arc<str>]) -> Schema {
    let members: Vec<CanonicalJson> = values
        .iter()
        .map(|value| CanonicalJson::from_value(&Value::String(value.to_string())))
        .collect();
    match AtLeastTwo::new(members) {
        Ok(set) => Schema::new(SchemaKind::Enum(set)),
        Err(mut single) => Schema::new(SchemaKind::Const(
            single.pop().expect("a non-empty exclusion list"),
        )),
    }
}

/// The same limit with its inclusivity flipped.
fn with_flipped_inclusivity(bound: &BoundNumber) -> BoundNumber {
    BoundNumber::new(&bound.to_number(), !bound.is_inclusive())
}

/// Negations of a count window: the ray below the minimum and the ray above the maximum. A minimum
/// of zero excludes nothing below it; a maximum with no successor in this build declines.
pub(crate) fn length_windows(lengths: &LengthBounds) -> Option<Vec<LengthBounds>> {
    let mut windows = Vec::new();
    if let Some(below) = lengths
        .minimum
        .as_ref()
        .and_then(|minimum| minimum.clone().checked_decrement())
    {
        windows.push(LengthBounds {
            minimum: None,
            maximum: Some(below),
        });
    }
    if let Some(maximum) = &lengths.maximum {
        let above = maximum.clone().checked_increment()?;
        windows.push(LengthBounds {
            minimum: Some(above),
            maximum: None,
        });
    }
    Some(windows)
}

/// A required pattern inverts into an excluded one and an excluded pattern inverts back into a
/// required one, so each pattern the leaf names contributes its own branch - exactly as formats do.
/// ```text
/// e.g.  {"not": {"type": "string", "minLength": 3}}
///       =>  anyOf: [<non-string types>, {"type": "string", "maxLength": 2}]
/// e.g.  {"not": {"type": "string", "pattern": "^a"}}
///       =>  anyOf: [<non-string types>,
///                   {"type": "string", "allOf": [{"not": {"pattern": "^a"}}]}]
/// ```
fn negate_string_leaf(leaf: &StringLeaf, ctx: &CanonicalizationContext) -> Option<Schema> {
    if !leaf.excluded.is_empty() {
        // A leaf with excluded values negates to those values plus the negation of the rest of it.
        let mut branches = vec![type_set_schema(JsonTypeSet::all().remove(JsonType::String))];
        branches.push(finite_strings(&leaf.excluded));
        let positive = StringLeaf {
            excluded: Vec::new(),
            ..leaf.clone()
        };
        branches.push(negate_string_leaf(&positive, ctx)?);
        return Some(algebra::union(branches, ctx));
    }
    if !leaf.content_media_types.is_empty()
        || !leaf.content_encodings.is_empty()
        || !leaf.encoded_contents.is_empty()
    {
        return None;
    }
    let windows = length_windows(&leaf.lengths)?;
    let mut branches = vec![type_set_schema(JsonTypeSet::all().remove(JsonType::String))];
    branches.extend(windows.into_iter().map(|lengths| {
        algebra::string_leaf(
            StringLeaf {
                lengths,
                ..StringLeaf::default()
            },
            ctx,
        )
    }));
    // A string fails a run of formats as soon as it fails one of them, so each gets its own branch
    // - and a branch excluding one format says nothing about the length or the others.
    branches.extend(leaf.formats.iter().map(|format| {
        algebra::string_leaf(
            StringLeaf {
                excluded_formats: vec![format.clone()],
                ..StringLeaf::default()
            },
            ctx,
        )
    }));
    branches.extend(leaf.excluded_formats.iter().map(|format| {
        algebra::string_leaf(
            StringLeaf {
                formats: vec![format.clone()],
                ..StringLeaf::default()
            },
            ctx,
        )
    }));
    // A string fails a run of patterns as soon as it fails one of them, so each gets its own branch
    // - and a branch excluding one pattern says nothing about the length or the others.
    branches.extend(leaf.patterns.iter().map(|pattern| {
        algebra::string_leaf(
            StringLeaf {
                excluded_patterns: vec![Arc::clone(pattern)],
                ..StringLeaf::default()
            },
            ctx,
        )
    }));
    branches.extend(leaf.excluded_patterns.iter().map(|pattern| {
        algebra::string_leaf(
            StringLeaf {
                patterns: vec![Arc::clone(pattern)],
                ..StringLeaf::default()
            },
            ctx,
        )
    }));
    Some(algebra::union(branches, ctx))
}

/// `items` fails on an array exactly when some element violates it, which is a `contains` of its
/// negation. A `contains` fails exactly when every element violates it, which is `items` of its
/// negation. A positional schema constrains only the arrays long enough to reach its index, so its
/// violation has that length as `minItems`. `uniqueItems: true` fails exactly when two elements
/// are equal, and a requirement for a repeat fails exactly when all of them differ.
/// ```text
/// e.g.  {"not": {"type": "array", "maxItems": 2}}
///       =>  anyOf: [<non-array types>, {"type": "array", "minItems": 3}]
/// e.g.  {"not": {"type": "array", "items": {"type": "string"}}}
///       =>  anyOf: [<non-array types>,
///                   {"type": "array", "contains": {"type": <every type but string>}}]
/// e.g.  {"not": {"type": "array", "contains": {"type": "string"}}}
///       =>  anyOf: [<non-array types>,
///                   {"type": "array", "items": {"type": <every type but string>}}]
/// e.g.  {"not": {"type": "array", "prefixItems": [{"type": "string"}]}}
///       =>  anyOf: [<non-array types>,
///                   {"type": "array", "prefixItems": [{"type": <every type but string>}],
///                    "minItems": 1}]
/// e.g.  {"not": {"type": "array", "uniqueItems": true}}
///       =>  anyOf: [<non-array types>,
///                   {"type": "array", "minItems": 2,
///                    "allOf": [{"not": {"type": "array", "uniqueItems": true}}]}]
/// ```
fn negate_array_leaf(
    leaf: &ArrayLeaf,
    walk: &mut NegationWalk<'_>,
    ctx: &CanonicalizationContext,
) -> Option<Schema> {
    // A `contains` entry names no position, so it cannot ask for a violation past the prefix and
    // leave the positions in front of it alone.
    if !leaf.prefix.is_empty() && leaf.items.is_some() {
        return None;
    }
    let windows = length_windows(&leaf.lengths)?;
    let mut branches = vec![type_set_schema(JsonTypeSet::all().remove(JsonType::Array))];
    let flipped = match leaf.distinctness {
        Distinctness::Unconstrained => None,
        Distinctness::AllDistinct => Some(Distinctness::SomeRepeated),
        Distinctness::SomeRepeated => Some(Distinctness::AllDistinct),
    };
    if let Some(distinctness) = flipped {
        branches.push(algebra::array_leaf(
            ArrayLeaf {
                lengths: LengthBounds::default(),
                distinctness,
                prefix: Vec::new(),
                items: None,
                contains: Vec::new(),
            },
            ctx,
        ));
    }
    debug_assert!(
        leaf.prefix.is_empty() || leaf.items.is_none(),
        "a positional leaf reached the position branches with a tail"
    );
    for (index, schema) in leaf.prefix.iter().enumerate() {
        let mut prefix = vec![Schema::truthy(); index];
        prefix.push(negate_within(schema, walk, ctx)?);
        branches.push(algebra::array_leaf(
            ArrayLeaf {
                lengths: LengthBounds {
                    minimum: Some(BoundCardinality::from(index as u64 + 1)),
                    maximum: None,
                },
                distinctness: Distinctness::Unconstrained,
                prefix,
                items: None,
                contains: Vec::new(),
            },
            ctx,
        ));
    }
    if let Some(items) = &leaf.items {
        branches.push(algebra::array_leaf(
            ArrayLeaf {
                lengths: LengthBounds::default(),
                distinctness: Distinctness::Unconstrained,
                prefix: Vec::new(),
                items: None,
                contains: vec![ContainsConstraint {
                    schema: negate_within(items, walk, ctx)?,
                    minimum: None,
                    maximum: None,
                }],
            },
            ctx,
        ));
    }
    for contains in &leaf.contains {
        // Only a `contains` with the default count negates, to `items` of its negation; a count
        // window needs counts outside it, which `items` cannot say.
        if contains.maximum.is_some() || contains.effective_minimum() != BoundCardinality::from(1) {
            return None;
        }
        branches.push(algebra::array_leaf(
            ArrayLeaf {
                lengths: LengthBounds::default(),
                distinctness: Distinctness::Unconstrained,
                prefix: Vec::new(),
                items: Some(negate_within(&contains.schema, walk, ctx)?),
                contains: Vec::new(),
            },
            ctx,
        ));
    }
    branches.extend(windows.into_iter().map(|lengths| {
        algebra::array_leaf(
            ArrayLeaf {
                lengths,
                distinctness: Distinctness::Unconstrained,
                prefix: Vec::new(),
                items: None,
                contains: Vec::new(),
            },
            ctx,
        )
    }));
    Some(algebra::union(branches, ctx))
}

/// The leaf requires every one of its keywords over objects, so its negation is the union of the
/// per-keyword negations beside the non-object types.
/// ```text
/// e.g.  {"not": {"type": "object", "required": ["a"], "minProperties": 2}}
///       =>  anyOf: [<non-object types>,
///                   {"type": "object", "properties": {"a": false}},
///                   {"type": "object", "maxProperties": 1}]
/// e.g.  {"not": {"type": "object", "propertyNames": {"enum": ["a", "b"]}}}
///       =>  anyOf: [<non-object types>, {"type": "object", "not": {"propertyNames": {"enum": ["a", "b"]}}}]
/// e.g.  {"not": {"type": "object", "required": ["id"], "patternProperties": {"^x-": {"type": "string"}}}}
///       =>  anyOf: [<non-object types>,
///                   {"type": "object", "not": {"patternProperties": {"^x-": {"type": "string"}}}},
///                   {"type": "object", "properties": {"id": false}}]
/// ```
fn negate_object_leaf(
    leaf: &ObjectLeaf,
    walk: &mut NegationWalk<'_>,
    ctx: &CanonicalizationContext,
) -> Option<Schema> {
    let mut branches = vec![type_set_schema(JsonTypeSet::all().remove(JsonType::Object))];
    for sizes in length_windows(&leaf.sizes)? {
        branches.push(object_branch(
            sizes,
            Vec::new(),
            PropertyMap::default(),
            ctx,
        ));
    }
    for key in leaf.required.iter() {
        let absent = PropertyMap::from_iter([(key.clone(), Schema::falsy())]);
        branches.push(object_branch(
            LengthBounds::default(),
            Vec::new(),
            absent,
            ctx,
        ));
    }
    for (key, schema) in &leaf.properties {
        let violating = negate_within(schema, walk, ctx)?;
        let held = PropertyMap::from_iter([(key.clone(), violating)]);
        branches.push(object_branch(
            LengthBounds::default(),
            vec![key.clone()],
            held,
            ctx,
        ));
    }
    // `propertyNames` fails on an object exactly when some key breaks it: the requirement recorded
    // below.
    if let Some(names) = &leaf.property_names {
        branches.push(algebra::object_leaf(
            ObjectLeaf {
                violations: vec![ObjectViolation::NameFails(names.clone())],
                ..ObjectLeaf::default()
            },
            ctx,
        ));
    }
    // An `additionalProperties` schema fails on an object exactly when some key outside
    // `properties` and `patternProperties` holds a value it rejects: the requirement records that
    // declared key set so which keys it applies to stays exact once reinstated.
    if let Some(additional) = &leaf.additional {
        branches.push(algebra::object_leaf(
            ObjectLeaf {
                violations: vec![ObjectViolation::UndeclaredValueFails {
                    names: leaf.properties.keys().cloned().collect(),
                    patterns: leaf.pattern_properties.keys().cloned().collect(),
                    additional: additional.clone(),
                }],
                ..ObjectLeaf::default()
            },
            ctx,
        ));
    }
    for violation in &leaf.violations {
        match violation {
            ObjectViolation::NameFails(violated) => {
                branches.push(algebra::object_leaf(
                    ObjectLeaf {
                        property_names: Some(violated.clone()),
                        ..ObjectLeaf::default()
                    },
                    ctx,
                ));
            }
            ObjectViolation::UndeclaredValueFails {
                names,
                patterns,
                additional,
            } => {
                branches.push(algebra::object_leaf(
                    ObjectLeaf {
                        properties: names
                            .iter()
                            .map(|name| (name.clone(), Schema::truthy()))
                            .collect(),
                        pattern_properties: patterns
                            .iter()
                            .map(|pattern| (pattern.clone(), Schema::truthy()))
                            .collect(),
                        additional: Some(additional.clone()),
                        ..ObjectLeaf::default()
                    },
                    ctx,
                ));
            }
            ObjectViolation::PatternValueFails { pattern, schema } => {
                branches.push(algebra::object_leaf(
                    ObjectLeaf {
                        pattern_properties: PropertyMap::from_iter([(
                            pattern.clone(),
                            schema.clone(),
                        )]),
                        ..ObjectLeaf::default()
                    },
                    ctx,
                ));
            }
        }
    }
    // A pattern entry fails on an object exactly when some key it matches holds a value it
    // rejects, and one pattern breaking is enough, so each records its own requirement.
    for (pattern, schema) in &leaf.pattern_properties {
        // An entry accepting every value constrains nothing, so no key can break it. It stays on
        // the leaf to say which keys `additionalProperties` skips.
        if matches!(schema.kind(), SchemaKind::True) {
            continue;
        }
        branches.push(algebra::object_leaf(
            ObjectLeaf {
                violations: vec![ObjectViolation::PatternValueFails {
                    pattern: pattern.clone(),
                    schema: schema.clone(),
                }],
                ..ObjectLeaf::default()
            },
            ctx,
        ));
    }
    Some(algebra::union(branches, ctx))
}

fn object_branch(
    sizes: LengthBounds,
    required: Vec<std::sync::Arc<str>>,
    properties: PropertyMap,
    ctx: &CanonicalizationContext,
) -> Schema {
    algebra::object_leaf(
        ObjectLeaf {
            sizes,
            required: required.into(),
            property_names: None,
            properties,
            pattern_properties: PropertyMap::default(),
            additional: None,
            violations: Vec::new(),
        },
        ctx,
    )
}

/// Negation of a type set over the value space. A set accepting `integer` but not `number`
/// leaves the non-integer numbers to a numeric keyword no type set can name.
/// ```text
/// e.g.  {"not": {"type": "string"}}  =>  {"type": ["null", "boolean", "number", "array", "object"]}
/// e.g.  {"not": {"type": "integer"}}
///       =>  anyOf: [<non-number types>, {"type": "number", "not": {"multipleOf": 1}}]
/// ```
fn negate_type_set(set: JsonTypeSet, ctx: &CanonicalizationContext) -> Option<Schema> {
    let mut negation = JsonTypeSet::empty();
    for ty in [
        JsonType::Null,
        JsonType::Boolean,
        JsonType::String,
        JsonType::Array,
        JsonType::Object,
    ] {
        if !set.contains(ty) {
            negation = negation.insert(ty);
        }
    }
    if set.contains(JsonType::Integer) && !set.contains(JsonType::Number) {
        let mut branches = vec![non_integer_number(ctx)];
        if !negation.is_empty() {
            branches.push(type_set_schema(negation));
        }
        return Some(algebra::union(branches, ctx));
    }
    // A set with `number` accepts every number, so its negation accepts none; a set with
    // neither numeric type accepts no number, so its negation accepts all of them.
    if !set.contains(JsonType::Number) {
        negation = negation.insert(JsonType::Number);
    }
    if negation.is_empty() {
        return Some(Schema::falsy());
    }
    // The shared constructor, so a negation written as a lone `null` or `boolean` lands on the same
    // canonical node as the directly written form.
    Some(type_set_schema(negation))
}

#[cfg(test)]
mod tests {
    use referencing::Draft;
    use serde_json::{json, Value};

    use super::*;
    use crate::{canonical::ir::BoundRational, options::PatternEngineOptions};

    fn context() -> CanonicalizationContext {
        CanonicalizationContext::new(Draft::Draft202012, PatternEngineOptions::default(), false)
    }

    const TYPES: [JsonType; 7] = [
        JsonType::Null,
        JsonType::Boolean,
        JsonType::Integer,
        JsonType::Number,
        JsonType::String,
        JsonType::Array,
        JsonType::Object,
    ];

    // One value per equivalence class of the type vocabulary; `1` and `1.5` are distinct classes
    // because an integer satisfies both `integer` and `number` while a fraction satisfies only
    // `number`.
    fn representatives() -> [Value; 7] {
        [
            json!(null),
            json!(true),
            json!(1),
            json!(1.5),
            json!("x"),
            json!([]),
            json!({}),
        ]
    }

    fn accepts(set: JsonTypeSet, value: &Value) -> bool {
        match value {
            Value::Null => set.contains(JsonType::Null),
            Value::Bool(_) => set.contains(JsonType::Boolean),
            Value::Number(number) if number.is_i64() => {
                set.contains(JsonType::Integer) || set.contains(JsonType::Number)
            }
            Value::Number(_) => set.contains(JsonType::Number),
            Value::String(_) => set.contains(JsonType::String),
            Value::Array(_) => set.contains(JsonType::Array),
            Value::Object(_) => set.contains(JsonType::Object),
        }
    }

    // Membership for the canonical shapes a negation can take: a type set, its boolean-schema
    // collapses, the value-set forms of a lone `null` or `boolean` type, and the
    // non-integer-number leaf beside its union.
    #[allow(clippy::wildcard_enum_match_arm)]
    fn negation_accepts(schema: &Schema, value: &Value) -> bool {
        match schema.kind() {
            SchemaKind::True => true,
            SchemaKind::False => false,
            SchemaKind::MultiType(set) => accepts(*set, value),
            SchemaKind::Const(constant) => {
                assert_eq!(constant.as_value(), &Value::Null);
                value.is_null()
            }
            SchemaKind::Enum(values) => {
                let members: Vec<&Value> = values
                    .as_slice()
                    .iter()
                    .map(CanonicalJson::as_value)
                    .collect();
                assert_eq!(members, [&Value::Bool(false), &Value::Bool(true)]);
                value.is_boolean()
            }
            SchemaKind::AnyOf(branches) => branches
                .as_slice()
                .iter()
                .any(|branch| negation_accepts(branch, value)),
            SchemaKind::Number(leaf) => {
                assert!(leaf.get().minimum.is_none());
                assert!(leaf.get().maximum.is_none());
                assert!(leaf.get().multiple_of.is_empty());
                let excluded: Vec<Number> = leaf
                    .get()
                    .not_multiple_of
                    .as_slice()
                    .iter()
                    .map(BoundRational::to_number)
                    .collect();
                assert_eq!(excluded, [Number::from(1)]);
                matches!(value, Value::Number(number) if !number.is_i64() && !number.is_u64())
            }
            other => {
                panic!("scaffold negation of a type set is a type-set shape, got {other:?}")
            }
        }
    }

    // Type sets form a finite domain, so the negation-membership law is proven exhaustively: for
    // every one of the 128 type sets, the negation accepts a value exactly when the original does
    // not.
    #[test]
    fn type_set_negation_partitions_the_value_space() {
        let ctx = context();
        for mask in 0u8..128 {
            let mut set = JsonTypeSet::empty();
            for ty in TYPES {
                if mask & ty as u8 != 0 {
                    set = set.insert(ty);
                }
            }
            let schema = Schema::new(SchemaKind::MultiType(set));
            let negation = negate_in_place(&schema, &DefinitionMap::new(), &ctx);
            for value in &representatives() {
                assert_ne!(
                    accepts(set, value),
                    negation_accepts(&negation, value),
                    "membership not partitioned for set {set:?} on {value}"
                );
            }
        }
    }

    #[test]
    fn boolean_schemas_negate_to_each_other() {
        let ctx = context();
        assert!(matches!(
            negate_in_place(&Schema::truthy(), &DefinitionMap::new(), &ctx).kind(),
            &SchemaKind::False
        ));
        assert!(matches!(
            negate_in_place(&Schema::falsy(), &DefinitionMap::new(), &ctx).kind(),
            &SchemaKind::True
        ));
    }
}
