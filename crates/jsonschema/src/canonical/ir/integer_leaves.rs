use crate::canonical::ir::{
    drop_covered_ranges, BoundInteger, BoundRational, Bounds, Discrete, Divisors, ExcludedDivisors,
    IntegerBounds, IntegerLeaf, Round,
};

/// Integer leaves merged per divisor and free of intervals another one covers. Inserts are
/// batched; the form is restored before any read, so the order in which leaves arrive cannot
/// change the result.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct IntegerLeaves {
    leaves: Vec<IntegerLeaf>,
    canonical: bool,
}

impl Default for IntegerLeaves {
    fn default() -> Self {
        Self {
            leaves: Vec::new(),
            canonical: true,
        }
    }
}

impl IntegerLeaves {
    pub(crate) fn insert(&mut self, leaf: IntegerLeaf) {
        self.leaves.push(leaf);
        self.canonical = false;
    }

    fn canonicalize(&mut self) {
        if self.canonical {
            return;
        }
        let was_empty = self.leaves.is_empty();
        self.leaves = merge(std::mem::take(&mut self.leaves));
        // A leaf over a wider interval whose divisors divide the other's accepts every value of it.
        // e.g.  anyOf [
        //         {"type": "integer", "multipleOf": 2},
        //         {"type": "integer", "multipleOf": 4}
        //       ]  =>  {"type": "integer", "multipleOf": 2}
        drop_covered_ranges(
            &mut self.leaves,
            |left, right| {
                left.multiple_of == right.multiple_of
                    && left.not_multiple_of == right.not_multiple_of
            },
            |left, right| left.bounds.minimum <= right.bounds.minimum,
            |outer, inner| {
                outer.bounds.covers(&inner.bounds)
                    && outer.multiple_of.divide_all(&inner.multiple_of)
                    && outer
                        .not_multiple_of
                        .excludes_no_more_than(&inner.not_multiple_of)
            },
        );
        self.canonical = true;
        // `is_empty` reads the batch without canonicalizing, which relies on this.
        debug_assert_eq!(
            self.leaves.is_empty(),
            was_empty,
            "merging emptied the leaves"
        );
    }

    pub(crate) fn clear(&mut self) {
        self.leaves.clear();
        self.canonical = true;
    }

    /// Dropping leaves can neither make two of the rest mergeable nor make one cover another.
    pub(crate) fn retain(&mut self, keep: impl FnMut(&IntegerLeaf) -> bool) {
        self.canonicalize();
        self.leaves.retain(keep);
    }

    /// Merging never removes the last leaf, so this reads the batch without canonicalizing.
    pub(crate) fn is_empty(&self) -> bool {
        self.leaves.is_empty()
    }

    pub(crate) fn as_slice(&mut self) -> &[IntegerLeaf] {
        self.canonicalize();
        &self.leaves
    }
}

impl IntoIterator for IntegerLeaves {
    type Item = IntegerLeaf;
    type IntoIter = std::vec::IntoIter<IntegerLeaf>;

    fn into_iter(mut self) -> Self::IntoIter {
        self.canonicalize();
        self.leaves.into_iter()
    }
}

/// The divisors shared by a merge group; only the interval differs within one.
struct Group {
    divisor: Divisors,
    excluded: ExcludedDivisors,
}

/// Merge the intervals of leaves with the same divisor.
/// e.g.  anyOf [
///         {"type": "integer", "multipleOf": 2, "maximum": 10},
///         {"type": "integer", "multipleOf": 2, "minimum": 10}
///       ]  =>  {"type": "integer", "multipleOf": 2}
///
/// Leaves with different divisors accept different values, so they stay apart.
/// e.g.  anyOf [
///         {"type": "integer", "multipleOf": 2},
///         {"type": "integer", "multipleOf": 3}
///       ]  =>  unchanged
fn merge(mut leaves: Vec<IntegerLeaf>) -> Vec<IntegerLeaf> {
    if leaves.len() < 2 {
        return leaves;
    }
    leaves.sort_by(|left, right| {
        left.multiple_of
            .cmp(&right.multiple_of)
            .then_with(|| left.not_multiple_of.cmp(&right.not_multiple_of))
    });
    let mut merged: Vec<IntegerLeaf> = Vec::with_capacity(leaves.len());
    let mut windows: Vec<IntegerBounds> = Vec::new();
    let mut group: Option<Group> = None;
    for leaf in leaves {
        if group.as_ref().is_none_or(|open| {
            open.divisor != leaf.multiple_of || open.excluded != leaf.not_multiple_of
        }) {
            flush_group(&mut merged, group.take(), &mut windows);
            group = Some(Group {
                divisor: leaf.multiple_of,
                excluded: leaf.not_multiple_of,
            });
        }
        windows.push(leaf.bounds);
    }
    flush_group(&mut merged, group, &mut windows);
    merged
}

/// Emit one leaf per merged interval, all with the group's divisor. A gap holding a value the
/// group accepts keeps the intervals on either side as separate branches.
///
/// A gap the progression steps over holds no such value, so those intervals merge.
/// e.g.  anyOf [
///         {"type": "integer", "multipleOf": 2, "maximum": 4},
///         {"type": "integer", "multipleOf": 2, "minimum": 6}
///       ]  =>  {"type": "integer", "multipleOf": 2}
///
/// One multiple inside the gap is enough to keep them apart.
/// e.g.  anyOf [
///         {"type": "integer", "multipleOf": 2, "maximum": 4},
///         {"type": "integer", "multipleOf": 2, "minimum": 8}
///       ]  =>  unchanged
fn flush_group(
    merged: &mut Vec<IntegerLeaf>,
    group: Option<Group>,
    windows: &mut Vec<IntegerBounds>,
) {
    let Some(Group {
        divisor: multiple_of,
        excluded: not_multiple_of,
    }) = group
    else {
        return;
    };
    // Stepping over a gap is exact integer arithmetic, which only a lone whole divisor the validator
    // reads the same way justifies. Without one, the bounds alone decide which intervals merge.
    let step = multiple_of.sole().and_then(BoundRational::exact_integer);
    let combined = Bounds::merge_all_across_vacant_gaps(std::mem::take(windows), |end, start| {
        step.as_ref()
            .is_some_and(|step| steps_over(step, end, start))
    });
    for bounds in combined {
        merged.push(IntegerLeaf {
            bounds,
            multiple_of: multiple_of.clone(),
            not_multiple_of: not_multiple_of.clone(),
        });
    }
}

/// Whether no multiple of `step` lies strictly between the two ends. A multiple the representable
/// range cannot hold leaves the result unknown, and the intervals stay apart.
fn steps_over(step: &BoundInteger, end: &BoundInteger, start: &BoundInteger) -> bool {
    let Some(above) = end.clone().checked_increment() else {
        return false;
    };
    step.multiple_beyond(&above, Round::Up)
        .is_some_and(|multiple| multiple >= *start)
}
