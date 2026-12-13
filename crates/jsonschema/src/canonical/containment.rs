//! Containment queries over canonical IR nodes.
use std::{cell::RefCell, sync::Arc};

use ahash::AHashMap;

use crate::canonical::{
    algebra,
    context::CanonicalizationContext,
    ir::{
        ArrayLeaf, BoundCardinality, LengthBounds, ObjectLeaf, ObjectViolation, Schema, SchemaKind,
        Verdict,
    },
    negate,
    rename::{self, Replacement},
};

/// Intersections negating the copy of one target may spend. A negation that needs more is rarely
/// one a value search can use, so the pointer stays under `not`.
const NEGATED_TARGET_BUDGET: u64 = 512;

/// Intersections one proof under assumption may spend, nested proofs included. A nested result
/// holds only under its assumption and is recomputed in every scope; past this the proof gives up.
const PROOF_BUDGET: u64 = 500;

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
    let outer = algebra::resolved(outer.clone(), ctx);
    let inner = algebra::resolved(inner.clone(), ctx);
    match (outer.kind(), inner.kind()) {
        // Skip a pair the intersection above already tried inside an enclosing proof.
        (SchemaKind::Reference(outer), SchemaKind::Reference(inner))
            if !ctx.attempted(inner, outer) && contained_by_assumption(outer, inner, ctx) =>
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
    let inner = algebra::resolved(inner.clone(), ctx);
    let Some(branches) = algebra::union_branches(&inner, ctx) else {
        return false;
    };
    let outer = algebra::resolved(outer.clone(), ctx);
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
    match intersected(outer, inner, ctx) {
        Some((intersection, inner)) if intersection == inner => Verdict::Accepts,
        _ => Verdict::Unknown,
    }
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
    let Some((intersection, inner)) = intersected(outer, inner, ctx) else {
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

/// The intersection of the two beside `inner`, each read through the pointer it is; getting
/// `inner` back proves `outer` covers it. `None` where the intersection proves nothing.
fn intersected(
    outer: &Schema,
    inner: &Schema,
    ctx: &CanonicalizationContext,
) -> Option<(Schema, Schema)> {
    // A keyword no checker covers reads here as satisfied, so the equality would prove a
    // containment a validator with that checker does not have - unless `inner` has those keywords
    // too, so its own values satisfy them.
    let unchecked = algebra::uncheckable_string_keywords(outer, ctx);
    if !unchecked.is_empty()
        && !unchecked.is_subset(&algebra::uncheckable_string_keywords(inner, ctx))
    {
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
    let inner = algebra::resolved(inner.clone(), ctx);
    Some((
        algebra::resolved(intersection, ctx),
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
