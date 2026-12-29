//! Why each branch of an `anyOf` or `oneOf` accepts no value beside the schema around it.
use std::collections::BTreeMap;

use ahash::{AHashMap, AHashSet};
use serde_json::{Map, Value};

use super::{
    address, algebra, applying, drill, kept_parts_for, union_branches, CanonicalizationContext,
    Kept, NodeReading, Operand, PartKind, RecordedCause, RecordedReason, Schema, SchemaKind,
};
use crate::canonical::{context::Allowance, ref_merge::MergedDocument};

/// Branches one reason explains, with those of the unions inside them. Unions nested through
/// references multiply their branches at every level.
const EXPLAINED_BRANCHES: usize = 256;

/// Intersections one reason may take to explain its branches; past it the rest are left out.
const EXPLANATION_BUDGET: u64 = 40_000;

/// The branches of the union `kind` as `map` writes them; empty for any other family.
pub(super) fn written(map: &Map<String, Value>, kind: PartKind) -> &[Value] {
    if !kind.is_union() {
        return &[];
    }
    kind.keywords()
        .first()
        .and_then(|keyword| map.get(*keyword))
        .and_then(Value::as_array)
        .map_or(&[], Vec::as_slice)
}

/// Adds the branches to the causes that name a union, reading what the parse kept.
pub(crate) struct Explainer<'p> {
    /// The schemas holding every node a cause may name.
    pub(crate) roots: &'p [&'p Value],
    /// What each branch accepts.
    pub(crate) accepted: &'p AHashMap<NodeReading, Schema>,
    pub(crate) kept: Kept<'p>,
    pub(crate) ctx: &'p CanonicalizationContext,
    /// Resolves the branches where the reasons were found with every body known.
    pub(crate) resolved: Option<&'p MergedDocument>,
}

/// The schema objects holding an `anyOf` or `oneOf`, by address.
type Unions<'p> = AHashMap<usize, &'p Map<String, Value>>;

fn branches_of<'p>(cause: &RecordedCause, unions: &Unions<'p>) -> &'p [Value] {
    cause.kind.map_or(&[], |kind| {
        unions
            .get(&cause.node.node)
            .map_or(&[], |map| written(map, kind))
    })
}

/// Why a branch fails. The first `around` causes are outside the branch.
struct Explained {
    reason: RecordedReason,
    around: usize,
}

impl Explained {
    /// No value satisfies all of `outside` and `inside` together, which leaves out those that do not
    /// apply to what the others leave.
    fn conflict(
        outside: &[RecordedCause],
        inside: Vec<RecordedCause>,
        ctx: &CanonicalizationContext,
    ) -> Self {
        let mut causes = outside.to_vec();
        causes.extend(inside);
        let applies = applying(&causes, ctx);
        let around = applies[..outside.len()]
            .iter()
            .filter(|applies| **applies)
            .count();
        let mut applies = applies.into_iter();
        causes.retain(|_| applies.next().expect("one answer per cause"));
        Explained {
            reason: RecordedReason::Conflict(causes),
            around,
        }
    }
}

impl<'p> Explainer<'p> {
    /// Explain the unions named by `reasons`, given with the node each is for.
    pub(crate) fn explain<'r>(
        &self,
        reasons: impl Iterator<Item = (NodeReading, &'r mut RecordedReason)>,
    ) {
        let mut unexplained: AHashMap<usize, BTreeMap<usize, &mut RecordedReason>> =
            AHashMap::default();
        for (NodeReading { node, scope }, reason) in reasons {
            if reason.causes().iter().any(RecordedCause::is_union) {
                unexplained.entry(node).or_default().insert(scope, reason);
            }
        }
        if unexplained.is_empty() {
            return;
        }
        // What one reason computes is remembered for the next, so they go in an order that depends on
        // the document alone.
        let mut unions = Unions::default();
        let mut ordered = Vec::with_capacity(unexplained.len());
        let mut pending = self.roots.to_vec();
        while let Some(value) = pending.pop() {
            ordered.extend(
                unexplained
                    .remove(&address(value))
                    .into_iter()
                    .flat_map(BTreeMap::into_values),
            );
            match value {
                Value::Object(map) => {
                    if map.contains_key("anyOf") || map.contains_key("oneOf") {
                        unions.insert(address(value), map);
                    }
                    pending.extend(map.values());
                }
                Value::Array(items) => pending.extend(items),
                Value::Null | Value::Bool(_) | Value::Number(_) | Value::String(_) => {}
            }
        }
        for reason in ordered {
            let outer = self
                .ctx
                .replace_allowance(Allowance::of(EXPLANATION_BUDGET));
            let mut left = EXPLAINED_BRANCHES;
            self.explain_inside(reason, 0, &unions, &mut left);
            self.ctx.replace_allowance(outer);
        }
    }

    /// Explain the unions `reason` names past its first `around` causes: every branch of each, then
    /// the unions inside the branches.
    fn explain_inside(
        &self,
        reason: &mut RecordedReason,
        around: usize,
        unions: &Unions<'p>,
        left: &mut usize,
    ) {
        let causes = reason.causes_mut();
        let mut inside = Vec::new();
        for index in around..causes.len() {
            let branches = branches_of(&causes[index], unions);
            if branches.is_empty() || *left == 0 {
                continue;
            }
            let mut others = causes.to_vec();
            others.remove(index);
            for other in &mut others {
                other.branches.clear();
            }
            let together = self.accepted_together(&others);
            let scope = causes[index].node.scope;
            for branch in branches.iter().take(*left) {
                let reading = NodeReading {
                    node: address(branch),
                    scope,
                };
                if let Some(explained) = self.explain_branch(reading, &others, together.as_ref()) {
                    inside.push((index, causes[index].branches.len(), explained.around));
                    causes[index]
                        .branches
                        .push((reading.node, explained.reason));
                }
            }
            *left -= branches.len().min(*left);
        }
        for (index, branch, around) in inside {
            self.explain_inside(&mut causes[index].branches[branch].1, around, unions, left);
        }
    }

    /// Why `branch` accepts none of the values that every one of `others` accepts, or `None` where
    /// that is not proven.
    fn explain_branch(
        &self,
        branch: NodeReading,
        others: &[RecordedCause],
        together: Option<&Schema>,
    ) -> Option<Explained> {
        let accepted = self.accepted.get(&branch)?;
        let accepted = self
            .resolved
            .and_then(|resolved| resolved.merge(accepted))
            .unwrap_or_else(|| accepted.clone());
        let whole = RecordedCause::whole(branch, accepted.clone());
        if matches!(accepted.kind(), SchemaKind::False) {
            return Some(Explained {
                reason: RecordedReason::Empty(whole),
                around: 0,
            });
        }
        let inside = Operand {
            schema: &accepted,
            parts: kept_parts_for(&whole, &accepted, &self.kept),
            cause: whole,
        };
        for other in others {
            if !self.shares_nothing(&other.schema, &accepted) {
                continue;
            }
            let outside = Operand {
                schema: &other.schema,
                cause: other.clone(),
                parts: kept_parts_for(other, &other.schema, &self.kept),
            };
            return Some(match drill(&outside, &inside, self.ctx) {
                Some(pair) => Explained {
                    reason: RecordedReason::Conflict(pair.into()),
                    around: 1,
                },
                None => {
                    Explained::conflict(std::slice::from_ref(other), parts_of(&inside), self.ctx)
                }
            });
        }
        if !self.shares_nothing(together?, &accepted) {
            return None;
        }
        Some(Explained::conflict(others, parts_of(&inside), self.ctx))
    }

    /// What all of `others` accept together. `None` for a single one, which is compared on its own,
    /// and where the form cannot express it.
    fn accepted_together(&self, others: &[RecordedCause]) -> Option<Schema> {
        if others.len() < 2 {
            return None;
        }
        algebra::computed_exactly(self.ctx, || {
            others
                .iter()
                .map(|other| other.schema.clone())
                .reduce(|left, right| algebra::intersect(left, right, self.ctx))
        })
        .flatten()
    }

    /// Whether no value satisfies both, without approximating.
    fn shares_nothing(&self, left: &Schema, right: &Schema) -> bool {
        union_branches(left).iter().all(|left| {
            union_branches(right).iter().all(|right| {
                algebra::computed_exactly(self.ctx, || {
                    algebra::intersect(left.clone(), right.clone(), self.ctx)
                })
                .is_some_and(|both| matches!(both.kind(), SchemaKind::False))
            })
        })
    }
}

/// The keyword groups of a branch, or the branch itself where they are not known.
fn parts_of(branch: &Operand<'_>) -> Vec<RecordedCause> {
    let mut seen = AHashSet::default();
    branch
        .expanded()
        .into_iter()
        .map(|(_, cause)| cause)
        .filter(|cause| seen.insert((cause.node, cause.kind)))
        .collect()
}
