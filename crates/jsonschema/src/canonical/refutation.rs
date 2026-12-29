//! Values that refute a containment, built at the places where the two schemas differ.
use std::{
    cell::{Cell, OnceCell},
    iter,
    ops::ControlFlow,
    sync::Arc,
};

use serde_json::{Map, Value};

use crate::{
    canonical::{
        algebra, candidates,
        containment::{follow, held_among},
        context::CanonicalizationContext,
        ir::{
            ArrayLeaf, BoundCardinality, ObjectLeaf, Schema, SchemaKind, UncheckableKeyword,
            Verdict,
        },
        schema::CanonicalSchema,
        DefinitionMap,
    },
    JsonTypeSet,
};

/// Differing places one search reads. Two versions of one document differ in a few places, and
/// each further place costs a candidate search of its own.
const PLACES: usize = 16;

/// Values one source offers for a place. The shortest values come first, and a place is told
/// apart by one of them or by none.
const VALUES_PER_SOURCE: usize = 16;

/// Values of one place checked against both whole schemas. Only values the two sides of the place
/// disagree on get that far, and where the first of them refute nothing the rest rarely do: what
/// stands in the way is the schema around the place.
const WHOLE_VALUE_CHECKS_PER_PLACE: usize = 2;

/// Values one search checks against both whole schemas. Each check reads the value against two
/// whole documents, which is what a search that finds nothing spends most of its time on, so the
/// count stays small next to a comparison that goes on to take the difference.
const WHOLE_VALUE_CHECKS: usize = 8;

/// Nodes one candidate walk may visit: enough for the required keys of a wide object, far below
/// what a search for any instance at all spends.
const CANDIDATE_NODES: u32 = 256;

/// Intersections one difference at a place may spend. Leaves and small objects fit; a place
/// holding a whole document's worth of targets is left to its other sources.
const PLACE_DIFFERENCE_BUDGET: u64 = 256;

/// Steps down from the root, through a pointer, a branch, a property or the elements, before the
/// walk stops. A candidate is built [`candidates::DEPTH`] levels deep, so a deeper place adds
/// nesting no value needs, and the bound ends a walk over two targets that hold themselves.
const WALK_DEPTH: usize = 32;

/// The two sides of a containment question and the targets their pointers name.
pub(crate) struct Operands<'a> {
    pub(crate) covering: &'a Schema,
    pub(crate) covered: &'a Schema,
    pub(crate) definitions: &'a DefinitionMap,
    pub(crate) same_document: bool,
}

/// One step from a value to a part of it, with the node of the covered schema describing the
/// value.
#[derive(Clone, Copy)]
enum Step<'a> {
    Property {
        key: &'a Arc<str>,
        holder: &'a Schema,
    },
    Element {
        index: usize,
        holder: &'a Schema,
    },
}

/// Two schemas describing the same part of a value differently.
struct DifferingPlace<'a> {
    path: Vec<Step<'a>>,
    covering: &'a Schema,
    covered: &'a Schema,
    /// The innermost `oneOf` both sides hold that the place lies in a branch of.
    one_of: Option<EnclosingOneOf<'a>>,
}

/// A `oneOf` both sides hold at the same place.
#[derive(Clone, Copy)]
struct EnclosingOneOf<'a> {
    /// Steps from the root to the value the `oneOf` describes.
    depth: usize,
    covering_branches: &'a [Schema],
    covered_branches: &'a [Schema],
}

/// What a value found at a place is tried beside, inside the containers built along its path.
#[derive(Clone, Copy)]
enum Beside<'a> {
    Nothing,
    /// The keys a branch of the `oneOf` both sides hold requires.
    SharedBranches(EnclosingOneOf<'a>),
}

/// The two sides of a place in the order a value is looked for: one `accepting` takes and
/// `rejecting` does not.
#[derive(Clone, Copy)]
struct Sides<'a> {
    accepting: &'a Schema,
    rejecting: &'a Schema,
}

/// The names of two targets being compared.
#[derive(PartialEq)]
struct TargetPair<'a> {
    covering: &'a Arc<str>,
    covered: &'a Arc<str>,
}

/// State of one walk over the two sides in step.
struct PlaceWalk<'a> {
    definitions: &'a DefinitionMap,
    /// The schema of a position neither `prefixItems` nor `items` describes.
    anything: &'a Schema,
    path: Vec<Step<'a>>,
    opened: Vec<TargetPair<'a>>,
    /// Comparisons left to the same pair of targets being compared further up.
    left_to_opened: usize,
    /// The `oneOf`s the walk is in a branch of, outermost first.
    one_ofs: Vec<EnclosingOneOf<'a>>,
    places: Vec<DifferingPlace<'a>>,
}

/// A value `covered` accepts and `covering` rejects, or `None` where the search finds none. Both
/// checks are definite, so the value proves `covering` does not cover `covered`.
// e.g.  covering {"properties": {"a": {"items": {"type": "string", "maxLength": 3}}}}
//       covered  {"properties": {"a": {"items": {"type": "string"}}}}
//       =>  {"a": ["aaaa"]}
pub(crate) fn refuting_value(
    operands: &Operands<'_>,
    ctx: &CanonicalizationContext,
) -> Option<Value> {
    let anything = Schema::truthy();
    let mut walk = PlaceWalk {
        definitions: operands.definitions,
        anything: &anything,
        path: Vec::new(),
        opened: Vec::new(),
        left_to_opened: 0,
        one_ofs: Vec::new(),
        places: Vec::new(),
    };
    walk.compare(operands.covering, operands.covered, WALK_DEPTH);
    let checks = Cell::new(WHOLE_VALUE_CHECKS);
    let found = walk.places.iter().find_map(|place| {
        refuting_value_at(
            place,
            || values_at(place, operands, ctx),
            Beside::Nothing,
            operands,
            &checks,
            ctx,
        )
    });
    if found.is_some() {
        return found;
    }
    let under_one_of: Vec<(&DifferingPlace<'_>, EnclosingOneOf<'_>)> = walk
        .places
        .iter()
        .filter_map(|place| Some((place, place.one_of?)))
        .collect();
    let offered: Vec<OnceCell<Vec<Value>>> = under_one_of.iter().map(|_| OnceCell::new()).collect();
    let values_only_covering_takes =
        |place: &DifferingPlace<'_>, offered: &OnceCell<Vec<Value>>| {
            offered
                .get_or_init(|| values_only_covering_takes_at(place, operands, ctx))
                .clone()
        };
    // Read after every place had its turn above, on checks of their own.
    let checks = Cell::new(WHOLE_VALUE_CHECKS);
    let found = under_one_of
        .iter()
        .zip(&offered)
        .find_map(|((place, _), offered)| {
            refuting_value_at(
                place,
                || values_only_covering_takes(place, offered),
                Beside::Nothing,
                operands,
                &checks,
                ctx,
            )
        });
    if found.is_some() {
        return found;
    }
    // Last and on checks of their own, so the searches above spend what they spent without it.
    let checks = Cell::new(WHOLE_VALUE_CHECKS);
    under_one_of
        .iter()
        .zip(&offered)
        .find_map(|((place, one_of), offered)| {
            refuting_value_at(
                place,
                || values_only_covering_takes(place, offered),
                Beside::SharedBranches(*one_of),
                operands,
                &checks,
                ctx,
            )
        })
}

impl<'a> PlaceWalk<'a> {
    /// Record the places where the two differ, innermost first. A place is left out where its
    /// parts account for the whole difference, or where it differs only in a pair of targets being
    /// compared further up: what tells that pair apart is recorded there.
    fn compare(&mut self, covering: &'a Schema, covered: &'a Schema, depth: usize) {
        if covering == covered || self.places.len() == PLACES {
            return;
        }
        let Some(depth) = depth.checked_sub(1) else {
            return;
        };
        let covering = follow(covering, self.definitions);
        let covered = follow(covered, self.definitions);
        if covering.node == covered.node {
            return;
        }
        let pair = covering
            .name
            .zip(covered.name)
            .map(|(covering, covered)| TargetPair { covering, covered });
        // The pair is already being compared further up.
        if pair.as_ref().is_some_and(|pair| self.opened.contains(pair)) {
            self.left_to_opened += 1;
            return;
        }
        let opens = pair.is_some();
        self.opened.extend(pair);
        let recorded = self.places.len();
        let left_to_opened = self.left_to_opened;
        let differs_here = self.compare_parts(covering.node, covered.node, depth);
        if opens {
            self.opened.pop();
        }
        let nothing_below = self.places.len() == recorded && self.left_to_opened == left_to_opened;
        if (differs_here || nothing_below) && self.places.len() < PLACES {
            self.places.push(DifferingPlace {
                path: self.path.clone(),
                covering: covering.node,
                covered: covered.node,
                one_of: self.one_ofs.last().copied(),
            });
        }
    }

    /// Compare what the two nodes hold under the same key, at the elements, or in the branches
    /// only one of them has. Returns whether they also differ in something else.
    fn compare_parts(&mut self, covering: &'a Schema, covered: &'a Schema, depth: usize) -> bool {
        match (covering.kind(), covered.kind()) {
            (SchemaKind::Object(this), SchemaKind::Object(other)) => {
                let (this, other) = (this.get(), other.get());
                for (key, child) in this.properties.as_slice() {
                    if let Some(counterpart) = other.properties.get(key) {
                        self.path.push(Step::Property {
                            key,
                            holder: covered,
                        });
                        self.compare(child, counterpart, depth);
                        self.path.pop();
                    }
                }
                differ_beside_shared_properties(this, other)
            }
            (SchemaKind::Array(this), SchemaKind::Array(other)) => {
                let (this, other) = (this.get(), other.get());
                // Each position of either prefix, then the first one past both.
                for index in 0..=this.prefix.len().max(other.prefix.len()) {
                    self.path.push(Step::Element {
                        index,
                        holder: covered,
                    });
                    self.compare(
                        position_schema(this, index).unwrap_or(self.anything),
                        position_schema(other, index).unwrap_or(self.anything),
                        depth,
                    );
                    self.path.pop();
                }
                differ_beside_elements(this, other)
            }
            (SchemaKind::AllOf(these), SchemaKind::AllOf(others))
            | (SchemaKind::AnyOf(these), SchemaKind::AnyOf(others)) => {
                self.compare_branches(these.as_slice(), others.as_slice(), depth)
            }
            (SchemaKind::OneOf(these), SchemaKind::OneOf(others)) => {
                self.one_ofs.push(EnclosingOneOf {
                    depth: self.path.len(),
                    covering_branches: these,
                    covered_branches: others,
                });
                let differ = self.compare_branches(these, others, depth);
                self.one_ofs.pop();
                differ
            }
            (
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
                | SchemaKind::AnyOf(_)
                | SchemaKind::OneOf(_)
                | SchemaKind::Reference(_)
                | SchemaKind::True
                | SchemaKind::False
                | SchemaKind::Raw(_),
                _,
            ) => true,
        }
    }

    /// Compare the branches only one side has, in the order each side holds them. Returns whether
    /// they do not pair up.
    fn compare_branches(
        &mut self,
        covering: &'a [Schema],
        covered: &'a [Schema],
        depth: usize,
    ) -> bool {
        let only_covering: Vec<&Schema> = covering
            .iter()
            .filter(|branch| !held_among(covered, branch))
            .collect();
        let only_covered: Vec<&Schema> = covered
            .iter()
            .filter(|branch| !held_among(covering, branch))
            .collect();
        if only_covering.len() != only_covered.len() {
            return true;
        }
        for (branch, counterpart) in only_covering.into_iter().zip(only_covered) {
            self.compare(branch, counterpart, depth);
        }
        false
    }
}

/// Whether two object leaves differ in anything but the schemas of the keys both name.
fn differ_beside_shared_properties(this: &ObjectLeaf, other: &ObjectLeaf) -> bool {
    this.sizes != other.sizes
        || this.required != other.required
        || this.property_names != other.property_names
        || this.pattern_properties != other.pattern_properties
        || this.additional != other.additional
        || this.violations != other.violations
        || !this.properties.keys().eq(other.properties.keys())
}

/// Whether two array leaves differ in anything but the schemas of their positions.
fn differ_beside_elements(this: &ArrayLeaf, other: &ArrayLeaf) -> bool {
    this.lengths != other.lengths
        || this.distinctness != other.distinctness
        || this.contains != other.contains
}

/// The schema the element at `index` is checked against, or `None` where nothing checks it.
fn position_schema(leaf: &ArrayLeaf, index: usize) -> Option<&Schema> {
    leaf.prefix.get(index).or(leaf.items.as_ref())
}

/// A refuting value holding, at the place, one of `values` its two sides disagree on, beside what
/// `beside` names. Each value checked against the whole schemas is taken from `checks`.
fn refuting_value_at(
    place: &DifferingPlace<'_>,
    values: impl FnOnce() -> Vec<Value>,
    beside: Beside<'_>,
    operands: &Operands<'_>,
    checks: &Cell<usize>,
    ctx: &CanonicalizationContext,
) -> Option<Value> {
    if checks.get() == 0 {
        return None;
    }
    let disagreed = values()
        .into_iter()
        .filter(|value| sides_disagree(place, value, ctx));
    // Built for the first value that gets this far: most places offer none.
    let mut containers: Option<Vec<Value>> = None;
    let mut shared_objects: Option<Vec<Map<String, Value>>> = None;
    let mut checked_here = 0;
    for value in disagreed {
        let containers =
            containers.get_or_insert_with(|| containers_along(&place.path, operands, ctx));
        let wholes = match beside {
            Beside::Nothing => vec![held_along(&place.path, containers, value)],
            Beside::SharedBranches(one_of) => {
                let shared_objects = shared_objects
                    .get_or_insert_with(|| objects_of_shared_branches(one_of, operands, ctx));
                beside_shared_branches(
                    one_of,
                    shared_objects,
                    place,
                    containers,
                    &value,
                    WHOLE_VALUE_CHECKS_PER_PLACE - checked_here,
                )
            }
        };
        for whole in wholes {
            let left = checks.get().checked_sub(1)?;
            if ctx.outgrew_distribution() {
                return None;
            }
            checks.set(left);
            if refutes(&whole, operands, ctx) {
                return Some(whole);
            }
            checked_here += 1;
            if checked_here == WHOLE_VALUE_CHECKS_PER_PLACE {
                return None;
            }
        }
    }
    None
}

/// Up to `wanted` whole values holding `value` at the place and, beside it, the keys one of
/// `shared_objects` holds: a value only the covering side of the place takes then matches a second
/// branch of the covering `oneOf`, which rejects it, where the covered one matches that branch
/// alone.
fn beside_shared_branches(
    one_of: EnclosingOneOf<'_>,
    shared_objects: &[Map<String, Value>],
    place: &DifferingPlace<'_>,
    containers: &[Value],
    value: &Value,
    wanted: usize,
) -> Vec<Value> {
    let (around, below) = place.path.split_at(one_of.depth);
    let (around_containers, below_containers) = containers.split_at(one_of.depth);
    let Value::Object(object) = held_along(below, below_containers, value.clone()) else {
        return Vec::new();
    };
    let mut wholes = Vec::new();
    for shared in shared_objects {
        if wholes.len() == wanted {
            break;
        }
        // Nothing to add: the value alone was tried before.
        if shared.keys().all(|key| object.contains_key(key)) {
            continue;
        }
        let mut combined = shared.clone();
        combined.extend(object.iter().map(|(key, part)| (key.clone(), part.clone())));
        wholes.push(held_along(
            around,
            around_containers,
            Value::Object(combined),
        ));
    }
    wholes
}

/// `part` placed where `path` leads, inside the containers built for its steps.
fn held_along(path: &[Step<'_>], containers: &[Value], part: Value) -> Value {
    path.iter()
        .zip(containers)
        .rev()
        .fold(part, |part, (step, container)| {
            held_in(container.clone(), step, part)
        })
}

/// For the first branches both sides of `one_of` hold, the object holding the keys each requires,
/// where it requires any.
fn objects_of_shared_branches(
    one_of: EnclosingOneOf<'_>,
    operands: &Operands<'_>,
    ctx: &CanonicalizationContext,
) -> Vec<Map<String, Value>> {
    one_of
        .covered_branches
        .iter()
        .filter(|branch| held_among(one_of.covering_branches, branch))
        .take(VALUES_PER_SOURCE)
        .map(|branch| first_object(branch, operands.definitions, ctx))
        .filter(|object| !object.is_empty())
        .collect()
}

/// Whether one side of the place accepts `value` and the other rejects it. A value both read
/// alike changes nothing in what the two whole schemas say.
fn sides_disagree(
    place: &DifferingPlace<'_>,
    value: &Value,
    ctx: &CanonicalizationContext,
) -> bool {
    algebra::computed_exactly(ctx, || {
        let covering =
            algebra::accepts_value(place.covering, value, UncheckableKeyword::Undecided, ctx);
        let covered =
            algebra::accepts_value(place.covered, value, UncheckableKeyword::Undecided, ctx);
        matches!(
            (covering, covered),
            (Verdict::Accepts, Verdict::Rejects) | (Verdict::Rejects, Verdict::Accepts)
        )
    })
    .unwrap_or(false)
}

/// Whether `covered` accepts `value` as written and `covering` accepts no value equal to it,
/// whatever a checker says about a keyword this draft has none for.
fn refutes(value: &Value, operands: &Operands<'_>, ctx: &CanonicalizationContext) -> bool {
    algebra::computed_exactly(ctx, || {
        algebra::accepts_written_value(
            operands.covered,
            value,
            UncheckableKeyword::Undecided,
            ctx,
        ) == Verdict::Accepts
            && algebra::accepts_value(
                operands.covering,
                value,
                UncheckableKeyword::Undecided,
                ctx,
            ) == Verdict::Rejects
            // Draft 4 accepts `1` where it rejects `1.0`, which the check above reads as a
            // rejection of the pair.
            && (ctx.integer_valued_numbers_are_integers()
                || algebra::rejects_value(operands.covering, value, ctx))
            // The rejection may rest on a keyword without a checker read as one that fails.
            && !algebra::value_reaches_uncheckable_keyword(operands.covering, value, ctx)
    })
    .unwrap_or(false)
}

/// Values worth trying at the place: objects holding a key only the covering side describes, then
/// values of the difference of the two sides, then values of each side, then values only one
/// branch of the covered `oneOf` takes.
fn values_at(
    place: &DifferingPlace<'_>,
    operands: &Operands<'_>,
    ctx: &CanonicalizationContext,
) -> Vec<Value> {
    let mut values = Vec::new();
    let mut offer = |offered: Vec<Value>| {
        for value in offered {
            if !values.contains(&value) {
                values.push(value);
            }
        }
    };
    let sides = Sides {
        accepting: place.covered,
        rejecting: place.covering,
    };
    offer(objects_with_undescribed_keys(sides, operands, ctx));
    offer(values_of_difference(sides, operands, ctx));
    offer(arrays_past_a_contains_maximum(sides, operands, ctx));
    for side in [place.covering, place.covered] {
        offer(candidates_of(
            side,
            candidates::Keys::WithOptional,
            operands.definitions,
            ctx,
        ));
    }
    offer(values_one_branch_takes(place, operands, ctx));
    values
}

/// Values worth trying at a place under a `oneOf`, which the covering side takes and the covered
/// side does not: where another branch takes such a value too, the covering `oneOf` rejects it
/// for matching twice and the covered one accepts it.
// e.g.  covering {"oneOf": [{"type": "object"}, {}]}
//       covered  {"oneOf": [{"type": "object", "properties": {"a": {"type": "string"}}}, {}]}
//       =>  {"a": null} at the first branch
fn values_only_covering_takes_at(
    place: &DifferingPlace<'_>,
    operands: &Operands<'_>,
    ctx: &CanonicalizationContext,
) -> Vec<Value> {
    let sides = Sides {
        accepting: place.covering,
        rejecting: place.covered,
    };
    let mut values = objects_with_undescribed_keys(sides, operands, ctx);
    for value in values_of_difference(sides, operands, ctx) {
        if !values.contains(&value) {
            values.push(value);
        }
    }
    values
}

/// Values only one branch of the covered `oneOf` takes, for each branch it holds once and the
/// covering `oneOf` holds more than once. The covered `oneOf` accepts such a value, and the
/// covering one rejects it for matching twice.
fn values_one_branch_takes(
    place: &DifferingPlace<'_>,
    operands: &Operands<'_>,
    ctx: &CanonicalizationContext,
) -> Vec<Value> {
    let (SchemaKind::OneOf(covering), SchemaKind::OneOf(covered)) =
        (place.covering.kind(), place.covered.kind())
    else {
        return Vec::new();
    };
    let mut values = Vec::new();
    for (index, branch) in covered.iter().enumerate() {
        if times_held(covered, branch) != 1 || times_held(covering, branch) < 2 {
            continue;
        }
        let others: Vec<&Schema> = covered
            .iter()
            .enumerate()
            .filter(|(other, _)| *other != index)
            .map(|(_, other)| other)
            .collect();
        for value in values_left_over(branch, &others, operands, ctx) {
            if !values.contains(&value) {
                values.push(value);
            }
        }
    }
    values
}

/// How many of `branches` equal `branch`.
fn times_held(branches: &[Schema], branch: &Schema) -> usize {
    branches
        .iter()
        .filter(|held| held.cached_hash() == branch.cached_hash() && *held == branch)
        .count()
}

/// Values of the difference of the two sides, where it is worked out exactly within its allowance.
fn values_of_difference(
    sides: Sides<'_>,
    operands: &Operands<'_>,
    ctx: &CanonicalizationContext,
) -> Vec<Value> {
    values_left_over(sides.accepting, &[sides.rejecting], operands, ctx)
}

/// Values of `taken` that none of `removed` accepts, where each difference is worked out exactly
/// within its allowance. Taken away one at a time, so each difference negates a single schema.
fn values_left_over(
    taken: &Schema,
    removed: &[&Schema],
    operands: &Operands<'_>,
    ctx: &CanonicalizationContext,
) -> Vec<Value> {
    let left_over = removed
        .iter()
        .try_fold(taken.clone(), |left_over, removed| {
            let ((difference, inexact), outgrew) = ctx.capped(PLACE_DIFFERENCE_BUDGET, || {
                ctx.probe(|| {
                    CanonicalSchema::difference(
                        &left_over,
                        removed,
                        ctx,
                        operands.definitions,
                        operands.same_document,
                    )
                })
            });
            difference.filter(|_| !inexact && !outgrew)
        });
    match left_over {
        Some(left_over) => candidates_of(
            &left_over,
            candidates::Keys::WithOptional,
            operands.definitions,
            ctx,
        ),
        None => Vec::new(),
    }
}

/// The accepting side's object with one more key, which only the rejecting side describes, holding
/// the shortest value of each type in turn.
fn objects_with_undescribed_keys(
    sides: Sides<'_>,
    operands: &Operands<'_>,
    ctx: &CanonicalizationContext,
) -> Vec<Value> {
    let (SchemaKind::Object(describing), SchemaKind::Object(accepting)) =
        (sides.rejecting.kind(), sides.accepting.kind())
    else {
        return Vec::new();
    };
    let mut undescribed = describing
        .get()
        .properties
        .keys()
        .filter(|key| !accepting.get().properties.contains_key(key))
        .peekable();
    if undescribed.peek().is_none() {
        return Vec::new();
    }
    let object = first_object(sides.accepting, operands.definitions, ctx);
    let any_type = Schema::new(SchemaKind::MultiType(JsonTypeSet::all()));
    let shortest = candidates_of(
        &any_type,
        candidates::Keys::Required,
        operands.definitions,
        ctx,
    );
    let mut objects = Vec::new();
    for key in undescribed {
        for value in &shortest {
            if objects.len() == VALUES_PER_SOURCE {
                return objects;
            }
            let mut object = object.clone();
            object.insert(key.to_string(), value.clone());
            objects.push(Value::Object(object));
        }
    }
    objects
}

/// The accepting side's array with elements added past a `maxContains` of the rejecting side: each
/// matches that `contains` and no `contains` of the accepting side bounded by a `maxContains`, so
/// the accepting side still counts what it counted before.
// e.g.  accepting {"type": "array", "contains": {"const": 1}, "minContains": 0, "maxContains": 1}
//       rejecting {"type": "array", "contains": {"type": "integer"}, "minContains": 0, "maxContains": 1}
//       =>  [1, 0, 0]
fn arrays_past_a_contains_maximum(
    sides: Sides<'_>,
    operands: &Operands<'_>,
    ctx: &CanonicalizationContext,
) -> Vec<Value> {
    let (SchemaKind::Array(rejecting), SchemaKind::Array(accepting)) =
        (sides.rejecting.kind(), sides.accepting.kind())
    else {
        return Vec::new();
    };
    let counted: Vec<&Schema> = accepting
        .get()
        .contains
        .iter()
        .filter(|entry| entry.maximum.is_some())
        .map(|entry| &entry.schema)
        .collect();
    let mut arrays = Vec::new();
    for entry in &rejecting.get().contains {
        let Some(count) = entry
            .maximum
            .as_ref()
            .and_then(BoundCardinality::to_usize)
            .and_then(|maximum| maximum.checked_add(1))
            .filter(|count| *count <= VALUES_PER_SOURCE)
        else {
            continue;
        };
        let Some(Value::Array(elements)) = candidates_of(
            sides.accepting,
            candidates::Keys::Required,
            operands.definitions,
            ctx,
        )
        .into_iter()
        .find(Value::is_array) else {
            continue;
        };
        for added in values_left_over(&entry.schema, &counted, operands, ctx) {
            if arrays.len() == VALUES_PER_SOURCE {
                return arrays;
            }
            let mut array = elements.clone();
            array.extend(iter::repeat_n(added, count));
            arrays.push(Value::Array(array));
        }
    }
    arrays
}

/// The first values a candidate search offers for `node`.
fn candidates_of(
    node: &Schema,
    keys: candidates::Keys,
    definitions: &DefinitionMap,
    ctx: &CanonicalizationContext,
) -> Vec<Value> {
    let mut found = Vec::new();
    // Collected before any is checked: a check may search for candidates of its own, and a search
    // started inside another offers nothing.
    let _ = candidates::search(
        node,
        &|uri| definitions.get(uri),
        candidates::DEPTH,
        keys,
        &Cell::new(CANDIDATE_NODES),
        ctx,
        &mut |candidate| {
            if !found.contains(&candidate) {
                found.push(candidate);
            }
            if found.len() == VALUES_PER_SOURCE {
                ControlFlow::Break(())
            } else {
                ControlFlow::Continue(())
            }
        },
    );
    found
}

/// The object holding the keys `node` requires, or an empty one where the search builds none.
fn first_object(
    node: &Schema,
    definitions: &DefinitionMap,
    ctx: &CanonicalizationContext,
) -> Map<String, Value> {
    candidates_of(node, candidates::Keys::Required, definitions, ctx)
        .into_iter()
        .find_map(|candidate| match candidate {
            Value::Object(object) => Some(object),
            Value::Null
            | Value::Bool(_)
            | Value::Number(_)
            | Value::String(_)
            | Value::Array(_) => None,
        })
        .unwrap_or_default()
}

/// For each step of `path`, the value the covered schema asks for around the part the step leads
/// to: an object with its required keys, or an array holding an element at each position before
/// the one the step leads to.
fn containers_along(
    path: &[Step<'_>],
    operands: &Operands<'_>,
    ctx: &CanonicalizationContext,
) -> Vec<Value> {
    path.iter()
        .map(|step| match step {
            Step::Property { holder, .. } => {
                Value::Object(first_object(holder, operands.definitions, ctx))
            }
            Step::Element { index, holder } => {
                let mut elements = candidates_of(
                    holder,
                    candidates::Keys::Required,
                    operands.definitions,
                    ctx,
                )
                .into_iter()
                .find_map(|candidate| match candidate {
                    Value::Array(elements) => Some(elements),
                    Value::Null
                    | Value::Bool(_)
                    | Value::Number(_)
                    | Value::String(_)
                    | Value::Object(_) => None,
                })
                .unwrap_or_default();
                let SchemaKind::Array(leaf) = holder.kind() else {
                    unreachable!("an element step is taken only from an array leaf")
                };
                for position in elements.len()..*index {
                    let element = position_schema(leaf.get(), position)
                        .and_then(|schema| {
                            candidates_of(
                                schema,
                                candidates::Keys::Required,
                                operands.definitions,
                                ctx,
                            )
                            .into_iter()
                            .next()
                        })
                        .unwrap_or(Value::Null);
                    elements.push(element);
                }
                Value::Array(elements)
            }
        })
        .collect()
}

/// `container` with `part` where the step leads: under the key, or at the position.
fn held_in(mut container: Value, step: &Step<'_>, part: Value) -> Value {
    match (&mut container, step) {
        (Value::Object(object), Step::Property { key, .. }) => {
            object.insert(key.to_string(), part);
        }
        (Value::Array(elements), Step::Element { index, .. }) => {
            debug_assert!(
                *index <= elements.len(),
                "the container holds an element before the position"
            );
            match elements.get_mut(*index) {
                Some(element) => *element = part,
                None => elements.push(part),
            }
        }
        (
            Value::Null
            | Value::Bool(_)
            | Value::Number(_)
            | Value::String(_)
            | Value::Array(_)
            | Value::Object(_),
            Step::Property { .. } | Step::Element { .. },
        ) => unreachable!("a container is built for the kind of its step"),
    }
    container
}
