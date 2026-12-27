//! Containment queries over canonical IR nodes.
use std::{cell::RefCell, mem, sync::Arc};

use ahash::{AHashMap, AHashSet};

use crate::canonical::{
    algebra,
    context::CanonicalizationContext,
    ir::{
        ArrayLeaf, BoundCardinality, LengthBounds, ObjectLeaf, ObjectViolation, PropertyMap,
        Schema, SchemaKind, Verdict,
    },
    negate,
    rename::{self, Replacement},
    DefinitionMap,
};

/// Intersections negating the copy of one target may spend. A negation that needs more is rarely
/// one a value search can use, so the pointer stays under `not`.
const NEGATED_TARGET_BUDGET: u64 = 512;

/// Intersections one proof under assumption may spend, nested proofs included. A nested result
/// holds only under its assumption and is recomputed in every scope; past this the proof gives up.
const PROOF_BUDGET: u64 = 500;

/// Intersections one proof over a pair of parts may spend. A part is a leaf or a small union; a
/// pair that needs more is left to the comparison of the two whole schemas.
const PART_PROOF_BUDGET: u64 = 500;

/// Pairs of parts one proof in step may compare before it gives up.
const PARTS_IN_STEP: usize = 4096;

/// Pairs of branches one proof in step may read across the unions it compares.
const BRANCH_PAIRS_IN_STEP: usize = 1 << 20;

/// Steps down from the root, through a pointer, a branch, a property or the elements, before a
/// proof in step gives up: the bound ends a walk over two targets that hold themselves in place.
const STEPS_DOWN: usize = 32;

/// The names of two targets a proof in step is comparing, with the number of properties and
/// elements passed on the way to them.
struct OpenedPair<'a> {
    outer: &'a Arc<str>,
    inner: &'a Arc<str>,
    passed: usize,
}

/// The names of two targets, the first proven to cover the second.
#[derive(PartialEq, Eq, Hash)]
struct ProvenPair<'a> {
    outer: &'a Arc<str>,
    inner: &'a Arc<str>,
}

/// A node with the name of the last target read to reach it.
pub(crate) struct Followed<'a> {
    pub(crate) node: &'a Schema,
    pub(crate) name: Option<&'a Arc<str>>,
}

/// The node a chain of pointers ends at. A pointer naming no target stays.
pub(crate) fn follow<'a>(mut node: &'a Schema, definitions: &'a DefinitionMap) -> Followed<'a> {
    let mut name = None;
    // A chain longer than the map holds a cycle.
    for _ in 0..=definitions.len() {
        let SchemaKind::Reference(uri) = node.kind() else {
            break;
        };
        let Some(target) = definitions.get(uri) else {
            break;
        };
        name = Some(uri);
        node = target;
    }
    Followed { node, name }
}

/// Whether `branches` hold `branch`, told by the hash each node keeps before the two are read.
pub(crate) fn held_among(branches: &[Schema], branch: &Schema) -> bool {
    branches
        .iter()
        .any(|held| held.cached_hash() == branch.cached_hash() && held == branch)
}

/// State of one containment proof walking both sides in step.
struct ProofInStep<'a> {
    definitions: &'a DefinitionMap,
    ctx: &'a CanonicalizationContext,
    opened: Vec<OpenedPair<'a>>,
    /// The lowest position in `opened` of a pair assumed since the last pair in `opened` was
    /// pushed.
    lowest_assumed: usize,
    /// Pairs proven without assuming a pair compared further up.
    proven: AHashSet<ProvenPair<'a>>,
    passed: usize,
    left: usize,
    branch_pairs_left: usize,
    depth: usize,
}

/// Whether `outer` accepts every value `inner` accepts, proven on the parts the two hold in the
/// same places: a keyword that accepts more values when its subschema does keeps the containment
/// of its subschemas. `false` proves nothing.
// e.g.  outer {"items": {"anyOf": [{"$ref": "#/$defs/a"}, {"$ref": "#/$defs/b"}]}}
//       inner {"items": {"anyOf": [{"$ref": "#/$defs/a"}, {"$ref": "#/$defs/c"}]}}
//       =>  true where `b` covers `c`
pub(crate) fn covers_in_step(
    outer: &Schema,
    inner: &Schema,
    definitions: &DefinitionMap,
    ctx: &CanonicalizationContext,
) -> bool {
    let mut proof = ProofInStep {
        definitions,
        ctx,
        opened: Vec::new(),
        lowest_assumed: usize::MAX,
        proven: AHashSet::new(),
        passed: 0,
        left: PARTS_IN_STEP,
        branch_pairs_left: BRANCH_PAIRS_IN_STEP,
        depth: 0,
    };
    proof.covers(outer, inner)
}

impl<'a> ProofInStep<'a> {
    /// Whether `outer` covers `inner`, within the pairs and the depth the proof has left.
    fn covers(&mut self, outer: &'a Schema, inner: &'a Schema) -> bool {
        if outer == inner {
            return true;
        }
        let Some(left) = self.left.checked_sub(1) else {
            return false;
        };
        self.left = left;
        if self.depth == STEPS_DOWN {
            return false;
        }
        self.depth += 1;
        let covers = self.covers_below(outer, inner);
        self.depth -= 1;
        covers
    }

    /// Compare the nodes the two name, assuming the containment of a pair of targets while the
    /// proof is on a part of the value the pair was first asked about, and taking a pair proven
    /// earlier as proven.
    fn covers_below(&mut self, outer: &'a Schema, inner: &'a Schema) -> bool {
        let outer = follow(outer, self.definitions);
        let inner = follow(inner, self.definitions);
        if outer.node == inner.node {
            return true;
        }
        let Some((outer_name, inner_name)) = outer.name.zip(inner.name) else {
            return self.covers_parts(outer.node, inner.node);
        };
        let pair = ProvenPair {
            outer: outer_name,
            inner: inner_name,
        };
        if self.proven.contains(&pair) {
            return true;
        }
        // The pair is being compared further up. Reached again past a property or an element, it
        // is asked about a proper part of the value, where the containment holds by induction on
        // the value; reached in place, it would only justify itself.
        if let Some(position) = self
            .opened
            .iter()
            .position(|opened| opened.outer == outer_name && opened.inner == inner_name)
        {
            if self.opened[position].passed < self.passed {
                self.lowest_assumed = self.lowest_assumed.min(position);
                return true;
            }
            return false;
        }
        let position = self.opened.len();
        self.opened.push(OpenedPair {
            outer: outer_name,
            inner: inner_name,
            passed: self.passed,
        });
        let assumed_before = mem::replace(&mut self.lowest_assumed, usize::MAX);
        let covers = self.covers_parts(outer.node, inner.node);
        self.opened.pop();
        // A containment that assumed no pair compared further up holds wherever the pair is
        // reached again; one that did holds only inside the comparison of that pair.
        if covers && self.lowest_assumed >= position {
            self.proven.insert(pair);
        }
        self.lowest_assumed = self.lowest_assumed.min(assumed_before);
        covers
    }

    /// Compare what the two nodes hold in the same places, then the two as wholes.
    fn covers_parts(&mut self, outer: &'a Schema, inner: &'a Schema) -> bool {
        // Pairs of kinds: every pair not listed is left to the proof on the two nodes.
        #[allow(clippy::wildcard_enum_match_arm)]
        let in_step = match (outer.kind(), inner.kind()) {
            (SchemaKind::Object(this), SchemaKind::Object(other)) => {
                self.object_covers(this.get(), other.get())
            }
            (SchemaKind::Array(this), SchemaKind::Array(other)) => {
                self.array_covers(this.get(), other.get())
            }
            (SchemaKind::AnyOf(these), SchemaKind::AnyOf(others)) => {
                self.some_branch_covers_each(these.as_slice(), others.as_slice())
            }
            // Exactly one branch accepts a value the `oneOf` accepts, so its branches hold it.
            (SchemaKind::AnyOf(these), SchemaKind::OneOf(others)) => {
                self.some_branch_covers_each(these.as_slice(), others)
            }
            (SchemaKind::AnyOf(these), _) => these
                .as_slice()
                .iter()
                .any(|branch| self.covers(branch, inner)),
            // No two branches of `outer` share a value, so it accepts what their union does; or
            // the branches the two do not share never decide a value.
            (SchemaKind::OneOf(these), SchemaKind::OneOf(others)) => {
                (self.branches_share_no_value(outer, these.len())
                    && self.some_branch_covers_each(these, others))
                    || self.differing_branches_never_match_alone(these, others)
            }
            (SchemaKind::OneOf(these), SchemaKind::AnyOf(others)) => {
                self.branches_share_no_value(outer, these.len())
                    && self.some_branch_covers_each(these, others.as_slice())
            }
            (SchemaKind::OneOf(these), _) => {
                self.branches_share_no_value(outer, these.len())
                    && these.iter().any(|branch| self.covers(branch, inner))
            }
            // Each requirement of `outer` holds for a value meeting one requirement of `inner`.
            (SchemaKind::AllOf(these), SchemaKind::AllOf(others)) => {
                these.as_slice().iter().all(|branch| {
                    others
                        .as_slice()
                        .iter()
                        .any(|counterpart| self.covers(branch, counterpart))
                })
            }
            (SchemaKind::AllOf(these), _) => these
                .as_slice()
                .iter()
                .all(|branch| self.covers(branch, inner)),
            (_, SchemaKind::AllOf(others)) => others
                .as_slice()
                .iter()
                .any(|counterpart| self.covers(outer, counterpart)),
            (_, SchemaKind::AnyOf(others)) => others
                .as_slice()
                .iter()
                .all(|branch| self.covers(outer, branch)),
            (_, SchemaKind::OneOf(others)) => {
                others.iter().all(|branch| self.covers(outer, branch))
            }
            _ => false,
        };
        in_step || self.proves(outer, inner)
    }

    /// Whether the proof on the two nodes as wholes holds within its allowance.
    fn proves(&self, outer: &Schema, inner: &Schema) -> bool {
        let ((verdict, inexact), outgrew) = self.ctx.capped(PART_PROOF_BUDGET, || {
            self.ctx.probe(|| covers(outer, inner, self.ctx))
        });
        verdict == Verdict::Accepts && !inexact && !outgrew
    }

    /// Whether no two branches of the `oneOf` share a value, decided within the allowance.
    fn branches_share_no_value(&mut self, one_of: &Schema, branches: usize) -> bool {
        if !self.reads_branch_pairs(branches, branches) {
            return false;
        }
        let (apart, outgrew) = self.ctx.capped(PART_PROOF_BUDGET, || {
            algebra::union_branches(one_of, self.ctx).is_some()
        });
        apart && !outgrew
    }

    /// Whether each of `inner` is a branch of `outer` or lies inside one.
    fn some_branch_covers_each(&mut self, outer: &'a [Schema], inner: &'a [Schema]) -> bool {
        if !self.reads_branch_pairs(outer.len(), inner.len()) {
            return false;
        }
        let only_inner: Vec<&Schema> = inner
            .iter()
            .filter(|branch| !held_among(outer, branch))
            .collect();
        let only_outer: Vec<&Schema> = outer
            .iter()
            .filter(|branch| !held_among(inner, branch))
            .collect();
        only_inner.iter().enumerate().all(|(index, branch)| {
            // Two versions of one union keep their branches in step, so the search starts beside
            // the branch, and reads the branches both sides hold last.
            (0..only_outer.len())
                .map(|offset| only_outer[(index + offset) % only_outer.len()])
                .chain(
                    outer
                        .iter()
                        .filter(|candidate| held_among(inner, candidate)),
                )
                .any(|candidate| {
                    !algebra::pinned_apart(candidate, branch) && self.covers(candidate, branch)
                })
        })
    }

    /// Whether the two `oneOf`s accept the same values because each branch only one of them holds
    /// lies inside two branches both hold: a value it accepts matches those two as well, so it is
    /// never the single match, and taking it away changes no value's verdict.
    // e.g.  outer oneOf [{"type": "object"},
    //                    {"type": "object", "required": ["a"]},
    //                    {"type": "object", "required": ["a", "b"]}]
    //       inner the same with "required": ["a", "b", "c"] in the last branch
    //       =>  true, both accept the objects without `a`
    fn differing_branches_never_match_alone(
        &mut self,
        outer: &'a [Schema],
        inner: &'a [Schema],
    ) -> bool {
        if !self.reads_branch_pairs(outer.len(), inner.len()) {
            return false;
        }
        // Each inner branch takes one equal outer branch, so a branch written twice is held twice.
        let mut taken = vec![false; outer.len()];
        let mut only_inner = Vec::new();
        for branch in inner {
            let equal = outer.iter().enumerate().position(|(index, held)| {
                !taken[index] && held.cached_hash() == branch.cached_hash() && held == branch
            });
            match equal {
                Some(index) => taken[index] = true,
                None => only_inner.push(branch),
            }
        }
        let shared: Vec<&Schema> = outer
            .iter()
            .zip(&taken)
            .filter_map(|(branch, taken)| taken.then_some(branch))
            .collect();
        let differing: Vec<&Schema> = outer
            .iter()
            .zip(&taken)
            .filter_map(|(branch, taken)| (!taken).then_some(branch))
            .chain(only_inner)
            .collect();
        if shared.len() < 2 || !self.reads_branch_pairs(differing.len(), shared.len()) {
            return false;
        }
        differing.into_iter().all(|branch| {
            shared
                .iter()
                .copied()
                .filter(|candidate| {
                    !algebra::pinned_apart(candidate, branch) && self.covers(candidate, branch)
                })
                .nth(1)
                .is_some()
        })
    }

    /// Whether `outer` covers `inner` once each property it holds a wider schema for takes the
    /// schema `inner` gives it: `outer` accepts whatever that object schema accepts.
    fn object_covers(&mut self, outer: &'a ObjectLeaf, inner: &'a ObjectLeaf) -> bool {
        let mut narrowed = false;
        let mut properties = Vec::with_capacity(outer.properties.len());
        for (key, child) in outer.properties.as_slice() {
            let counterpart = inner
                .properties
                .get(key)
                .filter(|counterpart| *counterpart != child);
            match counterpart {
                Some(counterpart) if self.in_part(|proof| proof.covers(child, counterpart)) => {
                    narrowed = true;
                    properties.push((Arc::clone(key), counterpart.clone()));
                }
                Some(_) | None => properties.push((Arc::clone(key), child.clone())),
            }
        }
        if !narrowed {
            return false;
        }
        let narrowed = ObjectLeaf {
            properties: PropertyMap::from_sorted(properties),
            ..outer.clone()
        };
        if narrowed == *inner {
            return true;
        }
        let ((narrowed, inner), inexact) = self.ctx.probe(|| {
            (
                algebra::object_leaf(narrowed, self.ctx),
                algebra::object_leaf(inner.clone(), self.ctx),
            )
        });
        !inexact && self.proves(&narrowed, &inner)
    }

    /// As for an object, over the schema both give the elements.
    fn array_covers(&mut self, outer: &'a ArrayLeaf, inner: &'a ArrayLeaf) -> bool {
        let (Some(items), Some(counterpart)) = (&outer.items, &inner.items) else {
            return false;
        };
        if items == counterpart || !self.in_part(|proof| proof.covers(items, counterpart)) {
            return false;
        }
        let narrowed = ArrayLeaf {
            items: Some(counterpart.clone()),
            ..outer.clone()
        };
        if narrowed == *inner {
            return true;
        }
        let ((narrowed, inner), inexact) = self.ctx.probe(|| {
            (
                algebra::array_leaf(narrowed, self.ctx),
                algebra::array_leaf(inner.clone(), self.ctx),
            )
        });
        !inexact && self.proves(&narrowed, &inner)
    }

    /// Whether the proof may still read every pair of branches of two unions of these sizes.
    fn reads_branch_pairs(&mut self, first: usize, second: usize) -> bool {
        let Some(left) = self
            .branch_pairs_left
            .checked_sub(first.saturating_mul(second))
        else {
            return false;
        };
        self.branch_pairs_left = left;
        true
    }

    /// Run `proof` on a part of the value: under a property or among the elements.
    fn in_part(&mut self, proof: impl FnOnce(&mut Self) -> bool) -> bool {
        self.passed += 1;
        let covers = proof(self);
        self.passed -= 1;
        covers
    }
}

/// Whether `outer` accepts every value `inner` accepts.
///
/// Intersecting the two and getting `inner` back proves it; two pointers to recursive targets are
/// compared through their bodies, with the containment assumed where the bodies reach the pair
/// again. Anything else is `Unknown`, since two schemas can accept the same values in different
/// forms.
pub(crate) fn covers(outer: &Schema, inner: &Schema, ctx: &CanonicalizationContext) -> Verdict {
    if ctx.assumes_any() && covers_branch_by_branch(outer, inner, ctx) {
        return Verdict::Accepts;
    }
    let verdict = covers_as_written(outer, inner, ctx);
    if verdict == Verdict::Accepts {
        return verdict;
    }
    // Pointers to two recursive targets never compare as equal: whether one holds the other rests
    // on the bodies, which reach the same pair again further down.
    let (SchemaKind::Reference(_), SchemaKind::Reference(_)) = (outer.kind(), inner.kind()) else {
        return verdict;
    };
    let outer = algebra::follow_references(outer.clone(), ctx);
    let inner = algebra::follow_references(inner.clone(), ctx);
    match (outer.kind(), inner.kind()) {
        // Skip a pair the intersection above already tried inside an enclosing proof.
        (SchemaKind::Reference(outer), SchemaKind::Reference(inner))
            if !ctx.was_attempted(inner, outer) && contained_by_assumption(outer, inner, ctx) =>
        {
            Verdict::Accepts
        }
        _ => verdict,
    }
}

/// Whether every branch of the union `inner` lies inside one branch of `outer`, which proves
/// `outer` covers it without intersecting the two unions as wholes. `false` proves nothing: a
/// branch may still be covered by several outer branches together.
fn covers_branch_by_branch(outer: &Schema, inner: &Schema, ctx: &CanonicalizationContext) -> bool {
    let inner = algebra::follow_references(inner.clone(), ctx);
    let Some(branches) = algebra::union_branches(&inner, ctx) else {
        return false;
    };
    let outer = algebra::follow_references(outer.clone(), ctx);
    let candidates = algebra::union_branches(&outer, ctx).unwrap_or_else(|| vec![outer]);
    let count = candidates.len();
    branches.iter().enumerate().all(|(index, branch)| {
        // Two versions of one union keep their branches in step, so the search starts beside
        // the branch.
        (0..count).any(|offset| {
            let candidate = &candidates[(index + offset) % count];
            candidate == branch
                || (!algebra::pinned_apart(candidate, branch)
                    && covers(candidate, branch, ctx) == Verdict::Accepts)
        })
    })
}

fn covers_as_written(outer: &Schema, inner: &Schema, ctx: &CanonicalizationContext) -> Verdict {
    match intersection_and_inner(outer, inner, ctx) {
        Some((intersection, inner)) if intersection == inner => Verdict::Accepts,
        _ => Verdict::Unknown,
    }
}

/// [`covers`] for a `piece` cut from an object, one of many the caller asks about once each. The
/// piece has every key `outer` requires.
pub(crate) fn covers_piece(outer: &Schema, piece: &Schema, ctx: &CanonicalizationContext) -> bool {
    if let (SchemaKind::Object(this), SchemaKind::Object(other)) = (outer.kind(), piece.kind()) {
        if is_plain(this.get()) && is_plain(other.get()) {
            // The pair costs what intersecting it would, so the walk over the pieces gives up at
            // the same size either way.
            return ctx.take_intersection()
                && intersection_keeps_object(this.get(), other.get(), ctx)
                && !adds_unchecked_keyword(outer, piece, ctx);
        }
    }
    covers(outer, piece, ctx) == Verdict::Accepts
}

/// Whether the object holds no keyword but `required`, `properties` and the size bounds.
fn is_plain(leaf: &ObjectLeaf) -> bool {
    leaf.property_names.is_none()
        && leaf.pattern_properties.is_empty()
        && leaf.additional.is_none()
        && leaf.violations.is_empty()
}

/// Whether intersecting the two plain objects gives `inner` back, decided part by part: `inner` may
/// be one of many cut from a wide object, and each intersection would be another copy of it.
// e.g.  outer {"properties": {"a": {"type": "string"}}}
//       inner {"properties": {"a": {"const": "x"}, "b": {"type": "null"}}, "required": ["b"]}
//       =>  true: "a" keeps its entry, and `outer` says nothing about the rest
fn intersection_keeps_object(
    outer: &ObjectLeaf,
    inner: &ObjectLeaf,
    ctx: &CanonicalizationContext,
) -> bool {
    let is_required = |key: &Arc<str>| inner.required.binary_search(key).is_ok();
    debug_assert!(
        outer.required.iter().all(is_required),
        "a piece missing a key the other object requires is passed over before the two are compared"
    );
    // A minimum the required keys already reach is dropped from the intersection.
    let sizes = inner.sizes.clone().intersect(outer.sizes.clone());
    let required_count = inner.required_count();
    if sizes.maximum != inner.sizes.maximum
        || (sizes.minimum != inner.sizes.minimum
            && sizes
                .minimum
                .as_ref()
                .is_some_and(|minimum| *minimum > required_count))
    {
        return false;
    }
    // Required keys filling `maxProperties` leave no other key an object could hold.
    let holds_required_alone = sizes.maximum == Some(required_count);
    // An entry only `outer` has is new to `inner`, which takes no intersection to see.
    if outer.properties.keys().any(|key| {
        !inner.properties.contains_key(key) && (!holds_required_alone || is_required(key))
    }) {
        return false;
    }
    algebra::computed_exactly(ctx, || {
        outer.properties.iter().all(|(key, entry)| {
            inner.properties.get(key).is_none_or(|held| {
                entry == held
                    || matches!(held.kind(), SchemaKind::False)
                    || algebra::intersect(entry.clone(), held.clone(), ctx) == *held
            })
        })
    })
    .unwrap_or(false)
}

/// [`covers`] with every pointer read as the target it names, so a pointer and a copy of its
/// target compare as equal.
pub(crate) fn covers_through_pointers(
    outer: &Schema,
    inner: &Schema,
    ctx: &CanonicalizationContext,
) -> Verdict {
    let targets = ReadTargets {
        ctx,
        read: RefCell::new(AHashMap::new()),
    };
    // Two sides that read as one form accept the same values, which an intersection taken around
    // their pointers may write differently.
    if rename::replace_references(outer, &targets) == rename::replace_references(inner, &targets) {
        return Verdict::Accepts;
    }
    let Some((intersection, inner)) = intersection_and_inner(outer, inner, ctx) else {
        return Verdict::Unknown;
    };
    if rename::replace_references(&intersection, &targets)
        == rename::replace_references(&inner, &targets)
    {
        Verdict::Accepts
    } else {
        Verdict::Unknown
    }
}

/// `schema` with every pointer replaced by the target it names. A pointer to a target on a cycle
/// stays.
pub(crate) fn read_through_pointers(schema: &Schema, ctx: &CanonicalizationContext) -> Schema {
    let targets = ReadTargets {
        ctx,
        read: RefCell::new(AHashMap::new()),
    };
    rename::replace_references(schema, &targets)
}

/// Whether `outer` holds a keyword no checker covers and `inner` does not. Such a keyword reads as
/// satisfied, so getting `inner` back from the intersection would prove a containment a validator
/// with that checker does not have.
fn adds_unchecked_keyword(outer: &Schema, inner: &Schema, ctx: &CanonicalizationContext) -> bool {
    let unchecked = algebra::uncheckable_string_keywords(outer, ctx);
    !unchecked.is_empty() && !unchecked.is_subset(&algebra::uncheckable_string_keywords(inner, ctx))
}

/// The intersection of the two beside `inner`, each read through the pointer it is; getting
/// `inner` back proves `outer` covers it. `None` where the intersection proves nothing.
fn intersection_and_inner(
    outer: &Schema,
    inner: &Schema,
    ctx: &CanonicalizationContext,
) -> Option<(Schema, Schema)> {
    if adds_unchecked_keyword(outer, inner, ctx) {
        return None;
    }
    let (intersection, inexact) =
        ctx.probe(|| algebra::intersect(outer.clone(), inner.clone(), ctx));
    // An intersection this call could only approximate may be wider than the real one, which would
    // make the equality prove nothing.
    if inexact {
        return None;
    }
    // Both sides are compared through what their pointers name, or a pointer would never be found
    // to cover what it names - itself included.
    let inner = algebra::follow_references(inner.clone(), ctx);
    Some((
        algebra::follow_references(intersection, ctx),
        algebra::disjoint_one_of(&inner, ctx).unwrap_or(inner),
    ))
}

/// Every pointer replaced by the target it names, read the same way. A pointer to a target on a
/// cycle stays.
struct ReadTargets<'a> {
    ctx: &'a CanonicalizationContext,
    read: RefCell<AHashMap<Arc<str>, Schema>>,
}

impl Replacement for ReadTargets<'_> {
    fn reference(&self, uri: &Arc<str>) -> Option<Schema> {
        if let Some(known) = self.read.borrow().get(uri) {
            return Some(known.clone());
        }
        let target = rename::replace_references(self.ctx.definition(uri)?, self);
        self.read
            .borrow_mut()
            .insert(Arc::clone(uri), target.clone());
        Some(target)
    }

    // A negated pointer reads as the negation of the copy of its target does, where that negation
    // fits its allowance.
    fn not(&self, body: Schema) -> Schema {
        let negation = self.ctx.definitions().and_then(|definitions| {
            let ((negation, inexact), outgrew) = self.ctx.capped(NEGATED_TARGET_BUDGET, || {
                self.ctx
                    .probe(|| negate::negate_in_place(&body, definitions, self.ctx))
            });
            negation.filter(|_| !inexact && !outgrew)
        });
        negation.unwrap_or_else(|| Schema::new(SchemaKind::Not(body)))
    }

    // A branch that was a pointer combines with its neighbours as the copy of its target does.
    fn all_of(&self, branches: Vec<Schema>) -> Schema {
        let (combined, inexact) = self.ctx.probe(|| {
            branches
                .iter()
                .cloned()
                .reduce(|left, right| algebra::intersect(left, right, self.ctx))
                .expect("an `allOf` holds branches")
        });
        if inexact {
            rename::branches_under(branches, SchemaKind::AllOf)
        } else {
            combined
        }
    }

    // A branch that was a pointer merges with its neighbours as the copy of its target does.
    fn any_of(&self, branches: Vec<Schema>) -> Schema {
        let (combined, inexact) = self
            .ctx
            .probe(|| algebra::union(branches.clone(), self.ctx));
        if inexact {
            rename::branches_under(branches, SchemaKind::AnyOf)
        } else {
            combined
        }
    }

    // Branches that were pointers exclude each other as the copies of their targets do. A pointer
    // left in place keeps the `oneOf` as written.
    fn one_of(&self, branches: Vec<Schema>) -> Schema {
        let expanded = match self.ctx.definitions() {
            Some(definitions) if !branches.iter().any(algebra::contains_reference) => {
                let (expanded, inexact) = self
                    .ctx
                    .probe(|| algebra::concrete_one_of(branches.clone(), definitions, self.ctx));
                expanded.filter(|_| !inexact)
            }
            _ => None,
        };
        expanded.unwrap_or_else(|| Schema::new(SchemaKind::OneOf(branches)))
    }

    // A keyword that was a pointer merges into the leaf as the copy of its target does; the union
    // reads a leaf left accepting every array as the bare type.
    fn array(&self, leaf: ArrayLeaf) -> Schema {
        let (packed, inexact) = self
            .ctx
            .probe(|| algebra::union(vec![algebra::array_leaf(leaf.clone(), self.ctx)], self.ctx));
        if inexact {
            rename::array_node(leaf)
        } else {
            packed
        }
    }

    // As for an array leaf.
    fn object(&self, mut leaf: ObjectLeaf) -> Schema {
        // No object has a key breaking a schema every key satisfies.
        if leaf.violations.iter().any(algebra::no_key_breaks) {
            return Schema::falsy();
        }
        // Every key breaks a schema no key satisfies, so that requirement only asks for a key.
        let violation_count = leaf.violations.len();
        leaf.violations.retain(|violation| match violation {
            ObjectViolation::NameFails(names) => !matches!(names.kind(), SchemaKind::False),
            ObjectViolation::UndeclaredValueFails { .. }
            | ObjectViolation::PatternValueFails { .. } => true,
        });
        if leaf.violations.len() < violation_count {
            leaf.sizes = leaf.sizes.intersect(LengthBounds {
                minimum: Some(BoundCardinality::from(1)),
                maximum: None,
            });
        }
        let (packed, inexact) = self
            .ctx
            .probe(|| algebra::union(vec![algebra::object_leaf(leaf.clone(), self.ctx)], self.ctx));
        if inexact {
            rename::object_node(leaf)
        } else {
            packed
        }
    }
}

/// Whether the target `inner` names lies inside the one `outer` names: assumed by a proof in
/// progress, or proven on the two bodies with it assumed.
fn contained_by_assumption(
    outer: &Arc<str>,
    inner: &Arc<str>,
    ctx: &CanonicalizationContext,
) -> bool {
    if ctx.assumes_contained(inner, outer) {
        return true;
    }
    if let Some(held) = ctx.decided_containment(inner, outer) {
        return held;
    }
    let (Some(outer_body), Some(inner_body)) =
        (ctx.guarded_target(outer), ctx.guarded_target(inner))
    else {
        return false;
    };
    let (proven, outgrew) = ctx.capped(PROOF_BUDGET, || {
        ctx.assuming_contained(inner, outer, || covers(outer_body, inner_body, ctx))
    });
    if outgrew {
        ctx.record_proof_outgrew();
    }
    let held = !outgrew && proven == Some(Verdict::Accepts);
    ctx.record_containment(inner, outer, held);
    held
}

/// The narrower of two pointers a containment proof in progress reaches, where it holds one inside
/// the other. Outside a proof it returns `None` after one check.
pub(crate) fn narrower<'a>(
    first: &'a Arc<str>,
    second: &'a Arc<str>,
    ctx: &CanonicalizationContext,
) -> Option<&'a Arc<str>> {
    if !ctx.assumes_any() {
        return None;
    }
    // A proof intersects its outer side with its inner one, so the pointer it wants back arrives
    // second, and wins where both directions are assumed.
    if ctx.assumes_contained(second, first) {
        return Some(second);
    }
    if ctx.assumes_contained(first, second) {
        return Some(first);
    }
    // Only the direction the proof wants is proven: trying both would explore every failing pair
    // below twice over, once per level.
    ctx.note_attempt(second, first);
    contained_by_assumption(first, second, ctx).then_some(second)
}
