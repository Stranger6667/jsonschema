//! The `multipleOf` divisors a numeric leaf requires or excludes.
use super::BoundRational;

/// Divisors every accepted value is a multiple of.
///
/// `members` is every divisor the leaf was built from; `merged` is the same set with each pair that
/// one divisor can stand for replaced by that divisor. Both are kept: merging on the way in would
/// leave a later intersection a divisor short and make the result depend on the order the sets were
/// taken in, while merging on the way out would repeat the work at every comparison.
#[derive(Debug, Clone, Default)]
pub(crate) struct Divisors {
    members: Vec<BoundRational>,
    merged: Vec<BoundRational>,
}

// Two sets constrain the same values exactly when they merge alike, and the merged form is what a
// leaf is emitted and sorted by, so it is what equality and order read.
impl PartialEq for Divisors {
    fn eq(&self, other: &Self) -> bool {
        self.merged == other.merged
    }
}

impl Eq for Divisors {}

impl std::hash::Hash for Divisors {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        self.merged.hash(state);
    }
}

impl PartialOrd for Divisors {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for Divisors {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        self.merged.cmp(&other.merged)
    }
}

impl Divisors {
    pub(crate) fn one(step: BoundRational) -> Self {
        Self::from_members(vec![step])
    }

    /// The only way to build a set, so the merged form can never fall behind the members.
    fn from_members(mut members: Vec<BoundRational>) -> Self {
        members.sort();
        members.dedup();
        let merged = merge_pairs(members.clone());
        Self { members, merged }
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.members.is_empty()
    }

    /// Whether equality reads everything the set holds.
    pub(super) fn compares_whole(&self) -> bool {
        self.members == self.merged
    }

    /// The divisors as a leaf is emitted and compared by.
    pub(crate) fn as_slice(&self) -> &[BoundRational] {
        &self.merged
    }

    /// The divisor standing for the whole set, when one does.
    pub(crate) fn sole(&self) -> Option<&BoundRational> {
        match self.merged.as_slice() {
            [step] => Some(step),
            _ => None,
        }
    }

    /// The divisors requiring exactly what both sets require.
    pub(crate) fn intersect(mut self, other: Self) -> Self {
        self.members.extend(other.members);
        Self::from_members(self.members)
    }

    /// The divisors still constraining a whole value; the rest every integer already satisfies.
    pub(crate) fn over_integers(mut self) -> Self {
        self.members.retain(|step| !step.divides_every_integer());
        Self::from_members(self.members)
    }

    /// Whether the interval holds a multiple of every divisor. A merged divisor constrains more
    /// than each of the ones it came from, so the check runs on the merged set.
    pub(crate) fn accept_between(
        &self,
        minimum: Option<&super::BoundNumber>,
        maximum: Option<&super::BoundNumber>,
    ) -> bool {
        self.merged
            .iter()
            .all(|step| step.accepts_between(minimum, maximum))
    }

    /// Whether `value` is a multiple of every divisor, as the validator decides it.
    pub(crate) fn divide(&self, value: &serde_json::Number) -> bool {
        self.members.iter().all(|step| step.divides(value))
    }

    /// Whether every multiple of all the `other` divisors is also a multiple of all of these.
    /// Divisors taking different arithmetic are left incomparable, since neither stands for the
    /// other.
    pub(crate) fn divide_all(&self, other: &Self) -> bool {
        self.merged.iter().all(|step| {
            other
                .merged
                .iter()
                .any(|finer| step.shares_arithmetic(finer) && step.divides_divisor(finer))
        })
    }
}

/// Divisors no accepted value is a multiple of.
///
/// The dual of [`Divisors`]: each member excludes its multiples, so the set requires every one of
/// its exclusions at once and merges the other way: a member whose multiples another member's
/// already cover is dropped, where [`Divisors`] merges a pair into their least common multiple.
#[derive(Debug, Clone, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) struct ExcludedDivisors {
    members: Vec<BoundRational>,
}

impl ExcludedDivisors {
    pub(crate) fn one(step: BoundRational) -> Self {
        Self::from_members(vec![step])
    }

    /// The only way to build a set, so the dominated members can never linger.
    /// e.g.  not multipleOf 2, not multipleOf 4  =>  not multipleOf 2
    ///       (every multiple of 4 is a multiple of 2, so the wider exclusion covers it)
    fn from_members(mut members: Vec<BoundRational>) -> Self {
        members.sort();
        members.dedup();
        // A divisor is at most its multiples, so a dominator sorts before what it dominates and one
        // forward pass keeps exactly the undominated members.
        let mut kept: Vec<BoundRational> = Vec::with_capacity(members.len());
        for member in members {
            if !kept
                .iter()
                .any(|prior| prior.shares_arithmetic(&member) && prior.divides_divisor(&member))
            {
                kept.push(member);
            }
        }
        Self { members: kept }
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.members.is_empty()
    }

    pub(crate) fn as_slice(&self) -> &[BoundRational] {
        &self.members
    }

    /// The exclusions rejecting exactly the values either set rejects.
    pub(crate) fn intersect(mut self, other: Self) -> Self {
        self.members.extend(other.members);
        Self::from_members(self.members)
    }

    /// Whether `value` is a multiple of any excluded divisor, as the validator decides it.
    pub(crate) fn excludes(&self, value: &serde_json::Number) -> bool {
        self.members.iter().any(|step| step.divides(value))
    }

    /// Whether every multiple of the required divisors is excluded, which leaves the leaf empty.
    pub(crate) fn conflicts(&self, required: &Divisors) -> bool {
        self.members.iter().any(|excluded| {
            required
                .as_slice()
                .iter()
                .any(|step| excluded.shares_arithmetic(step) && excluded.divides_divisor(step))
        })
    }

    /// Whether every integer is a multiple of some excluded divisor, which leaves no integer.
    pub(crate) fn empties_integers(&self) -> bool {
        self.members
            .iter()
            .any(BoundRational::divides_every_integer)
    }

    /// Whether every value these exclusions reject, `other` rejects too.
    pub(crate) fn excludes_no_more_than(&self, other: &Self) -> bool {
        self.members.iter().all(|excluded| {
            other
                .members
                .iter()
                .any(|finer| finer.shares_arithmetic(excluded) && finer.divides_divisor(excluded))
        })
    }
}

/// Merge pairs one divisor can stand for until none is left. Merging starts from the sorted set and
/// always takes the first mergeable pair, so the divisors a leaf was built from decide the result
/// and the order they arrived in does not.
fn merge_pairs(mut divisors: Vec<BoundRational>) -> Vec<BoundRational> {
    // Merging drops a divisor and stripping shrinks one, so neither can run forever.
    loop {
        if let Some((left, right, lcm)) = first_mergeable_pair(&divisors) {
            divisors[left] = lcm;
            divisors.remove(right);
        } else if let Some((index, stripped)) = first_strippable(&divisors) {
            divisors[index] = stripped;
        } else {
            break;
        }
        divisors.sort();
        divisors.dedup();
    }
    // Every multiple of a whole divisor is whole, so "whole" beside one adds nothing.
    if divisors
        .iter()
        .any(|step| step.accepts_only_whole() && !step.is_identity())
    {
        divisors.retain(|step| !step.is_identity());
    }
    divisors
}

/// The first divisor with factors another one already has, in sorted order.
fn first_strippable(divisors: &[BoundRational]) -> Option<(usize, BoundRational)> {
    divisors.iter().enumerate().find_map(|(index, step)| {
        divisors
            .iter()
            .enumerate()
            .filter(|(other, _)| *other != index)
            .find_map(|(_, other)| step.without_factors_of(other))
            .map(|stripped| (index, stripped))
    })
}

fn first_mergeable_pair(divisors: &[BoundRational]) -> Option<(usize, usize, BoundRational)> {
    divisors.iter().enumerate().find_map(|(left, step)| {
        divisors
            .iter()
            .enumerate()
            .skip(left + 1)
            .find_map(|(right, other)| step.checked_lcm(other).map(|lcm| (left, right, lcm)))
    })
}
