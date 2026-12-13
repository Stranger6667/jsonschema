use crate::canonical::ir::{
    ArrayLeaf, BoundCardinality, Bounds, ContainsConstraint, Distinctness, LengthBounds, Schema,
};

/// Array leaves merged per distinctness state and item schema, free of windows another
/// one covers. Inserts are batched; the form is restored before any read, so the order in which
/// leaves arrive cannot change the result.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ArrayLeaves {
    leaves: Vec<ArrayLeaf>,
    canonical: bool,
}

impl Default for ArrayLeaves {
    fn default() -> Self {
        Self {
            leaves: Vec::new(),
            canonical: true,
        }
    }
}

impl ArrayLeaves {
    pub(crate) fn insert(&mut self, leaf: ArrayLeaf) {
        self.leaves.push(leaf);
        self.canonical = false;
    }

    fn canonicalize(&mut self) {
        if self.canonical {
            return;
        }
        let was_empty = self.leaves.is_empty();
        self.leaves = merge(std::mem::take(&mut self.leaves));
        extend_over_bare_windows(&mut self.leaves);
        hand_off_empty(&mut self.leaves);
        // Extending can overlap the windows of leaves sharing their keywords; merge those again.
        self.leaves = merge(std::mem::take(&mut self.leaves));
        merge_trivially_distinct(&mut self.leaves);
        merge_trivially_conforming(&mut self.leaves);
        drop_covered(&mut self.leaves);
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
    pub(crate) fn retain(&mut self, keep: impl FnMut(&ArrayLeaf) -> bool) {
        self.canonicalize();
        self.leaves.retain(keep);
    }

    /// Merging never removes the last leaf, so this reads the batch without canonicalizing.
    pub(crate) fn is_empty(&self) -> bool {
        self.leaves.is_empty()
    }

    pub(crate) fn as_slice(&mut self) -> &[ArrayLeaf] {
        self.canonicalize();
        &self.leaves
    }
}

impl IntoIterator for ArrayLeaves {
    type Item = ArrayLeaf;
    type IntoIter = std::vec::IntoIter<ArrayLeaf>;

    fn into_iter(mut self) -> Self::IntoIter {
        self.canonicalize();
        self.leaves.into_iter()
    }
}

/// Merge the length windows of leaves that agree on every other keyword.
/// e.g.  anyOf [
///         {"type": "array", "uniqueItems": true, "maxItems": 2},
///         {"type": "array", "uniqueItems": true, "minItems": 3}
///       ]  =>  {"type": "array", "uniqueItems": true}
///
/// One requiring distinct items accepts fewer arrays, so those leaves stay apart.
/// e.g.  anyOf [
///         {"type": "array", "uniqueItems": true, "items": {"type": "integer"}, "maxItems": 2},
///         {"type": "array", "items": {"type": "integer"}, "minItems": 3}
///       ]  =>  unchanged
fn merge(mut leaves: Vec<ArrayLeaf>) -> Vec<ArrayLeaf> {
    if leaves.len() < 2 {
        return leaves;
    }
    leaves.sort_by(|left, right| {
        (left.distinctness, &left.prefix, &left.items, &left.contains).cmp(&(
            right.distinctness,
            &right.prefix,
            &right.items,
            &right.contains,
        ))
    });
    let mut merged: Vec<ArrayLeaf> = Vec::with_capacity(leaves.len());
    let mut windows: Vec<LengthBounds> = Vec::new();
    let mut current: Option<Group> = None;
    for leaf in leaves {
        if current.as_ref().is_none_or(|group| {
            group.distinctness != leaf.distinctness
                || group.prefix != leaf.prefix
                || group.items != leaf.items
                || group.contains != leaf.contains
        }) {
            flush_group(&mut merged, current.take(), &mut windows);
            current = Some(Group {
                distinctness: leaf.distinctness,
                prefix: leaf.prefix,
                items: leaf.items,
                contains: leaf.contains,
            });
        }
        windows.push(leaf.lengths);
    }
    flush_group(&mut merged, current, &mut windows);
    merged
}

/// The keywords shared by a merge group; only the length window differs within one.
struct Group {
    distinctness: Distinctness,
    prefix: Vec<Schema>,
    items: Option<Schema>,
    contains: Vec<ContainsConstraint>,
}

/// Emit one leaf per merged window, all with the group's keywords.
fn flush_group(merged: &mut Vec<ArrayLeaf>, group: Option<Group>, windows: &mut Vec<LengthBounds>) {
    let Some(Group {
        distinctness,
        prefix,
        items,
        contains,
    }) = group
    else {
        return;
    };
    let mut lengths = Bounds::merge_all(std::mem::take(windows));
    let last = lengths.pop().expect("a group holds at least one window");
    for window in lengths {
        merged.push(ArrayLeaf {
            lengths: window,
            distinctness,
            prefix: prefix.clone(),
            items: items.clone(),
            contains: contains.clone(),
        });
    }
    merged.push(ArrayLeaf {
        lengths: last,
        distinctness,
        prefix,
        items,
        contains,
    });
}

/// Whether the leaf accepts every array whose length sits in its window.
fn constrains_only_length(leaf: &ArrayLeaf) -> bool {
    matches!(leaf.distinctness, Distinctness::Unconstrained)
        && leaf.prefix.is_empty()
        && leaf.items.is_none()
        && leaf.contains.is_empty()
}

/// Widen a window with other keywords over a bare sibling window it touches: the lengths gained lie
/// inside the bare window, which accepts those arrays with any content, so the union is unchanged.
/// The boundary between the two then has one form, whatever the other leaf's window said.
/// ```text
/// e.g.  anyOf [
///         {"type": "array", "maxItems": 1},
///         {"type": "array", "items": {"type": "integer"}, "minItems": 2}
///       ]  =>  anyOf [
///         {"type": "array", "maxItems": 1},
///         {"type": "array", "items": {"type": "integer"}}
///       ]
/// ```
fn extend_over_bare_windows(leaves: &mut [ArrayLeaf]) {
    let bare: Vec<LengthBounds> = leaves
        .iter()
        .filter(|leaf| constrains_only_length(leaf))
        .map(|leaf| leaf.lengths.clone())
        .collect();
    if bare.is_empty() {
        return;
    }
    for leaf in leaves.iter_mut() {
        if constrains_only_length(leaf) {
            continue;
        }
        // A grown window can reach the next bare window, so retry until none applies.
        loop {
            let mut grown = false;
            for window in &bare {
                let merged = Bounds::merge_all(vec![leaf.lengths.clone(), window.clone()]);
                if let Ok([merged]) = <[_; 1]>::try_from(merged) {
                    if merged != leaf.lengths {
                        leaf.lengths = merged;
                        grown = true;
                    }
                }
            }
            if !grown {
                break;
            }
        }
    }
}

/// Drop a `minItems: 1` when another branch accepts the empty array: the drop adds only `[]`, which
/// that branch accepts and which has no items to break any item schema or distinctness.
/// ```text
/// e.g.  anyOf [
///         {"type": "array", "uniqueItems": true, "minItems": 1},
///         {"type": "array", "items": {"type": "integer"}}
///       ]  =>  anyOf [
///         {"type": "array", "uniqueItems": true},
///         {"type": "array", "items": {"type": "integer"}}
///       ]
/// ```
fn hand_off_empty(leaves: &mut [ArrayLeaf]) {
    // A `contains` can require items on its own, so such a leaf rejects the empty array even with
    // no window minimum.
    if !leaves.iter().any(|leaf| {
        leaf.lengths
            .minimum
            .as_ref()
            .is_none_or(BoundCardinality::is_zero)
            && leaf
                .contains
                .iter()
                .all(|contains| contains.effective_minimum().is_zero())
    }) {
        return;
    }
    let one = BoundCardinality::from(1);
    for leaf in leaves.iter_mut() {
        if leaf.lengths.minimum.as_ref() == Some(&one) {
            leaf.lengths.minimum = None;
        }
    }
}

/// A window of at most one item holds nothing that can repeat, so its arrays are distinct already:
/// widen a neighbouring leaf that requires distinctness over it.
/// e.g.  anyOf [
///         {"type": "array", "maxItems": 1},
///         {"type": "array", "uniqueItems": true, "minItems": 2}
///       ]  =>  {"type": "array", "uniqueItems": true}
///
/// A gap between the two leaves keeps them apart, since the lengths between them allow repeats.
/// e.g.  anyOf [
///         {"type": "array", "maxItems": 1},
///         {"type": "array", "uniqueItems": true, "minItems": 4}
///       ]  =>  unchanged
fn merge_trivially_distinct(leaves: &mut Vec<ArrayLeaf>) {
    let Some(trivial) = leaves.iter().position(|leaf| {
        constrains_only_length(leaf)
            && leaf
                .lengths
                .maximum
                .as_ref()
                .is_some_and(|max| *max <= BoundCardinality::from(1))
    }) else {
        return;
    };
    let window = leaves[trivial].lengths.clone();
    // Merging the pair yields one window exactly when they overlap or touch. An element-constrained
    // leaf cannot widen over arrays of one item, whose element it never checked; a `contains` leaf
    // cannot widen over the empty array, which its `contains` rejects.
    let Some((target, widened)) = leaves.iter().enumerate().find_map(|(index, leaf)| {
        // Short arrays never repeat an element, so only a leaf requiring distinct elements widens.
        let met_by_short_arrays = match leaf.distinctness {
            Distinctness::AllDistinct => true,
            Distinctness::Unconstrained | Distinctness::SomeRepeated => false,
        };
        if !met_by_short_arrays
            || leaf.items.is_some()
            || !leaf.prefix.is_empty()
            || !leaf.contains.is_empty()
        {
            return None;
        }
        let mut merged = Bounds::merge_all(vec![leaf.lengths.clone(), window.clone()]);
        (merged.len() == 1).then(|| (index, merged.pop().expect("a merged window")))
    }) else {
        return;
    };
    leaves[target].lengths = widened;
    leaves.remove(trivial);
}

/// A window of no items holds only the empty array, which has no elements to break any item schema:
/// widen a neighbouring item-constrained leaf over it.
/// ```text
/// e.g.  anyOf [
///         {"const": []},
///         {"type": "array", "items": {"type": "integer"}, "minItems": 1}
///       ]  =>  {"type": "array", "items": {"type": "integer"}}
/// ```
///
/// A gap between the two windows keeps them apart: widening would accept the lengths between them.
/// ```text
/// e.g.  anyOf [
///         {"const": []},
///         {"type": "array", "items": {"type": "integer"}, "minItems": 2}
///       ]  =>  unchanged
/// ```
fn merge_trivially_conforming(leaves: &mut Vec<ArrayLeaf>) {
    let Some(trivial) = leaves.iter().position(|leaf| {
        constrains_only_length(leaf)
            && leaf
                .lengths
                .maximum
                .as_ref()
                .is_some_and(BoundCardinality::is_zero)
    }) else {
        return;
    };
    let window = leaves[trivial].lengths.clone();
    // Merging the pair yields one window exactly when they overlap or touch. A `contains` leaf
    // stays apart: the empty array fails its `contains`, so widening over it would accept too much.
    let Some((target, widened)) = leaves
        .iter()
        .enumerate()
        .filter(|(_, leaf)| {
            (leaf.items.is_some() || !leaf.prefix.is_empty()) && leaf.contains.is_empty()
        })
        .find_map(|(index, leaf)| {
            let merged = Bounds::merge_all(vec![leaf.lengths.clone(), window.clone()]);
            match <[_; 1]>::try_from(merged) {
                Ok([widened]) => Some((index, widened)),
                Err(_) => None,
            }
        })
    else {
        return;
    };
    leaves[target].lengths = widened;
    leaves.remove(trivial);
}

/// Drop a leaf whose arrays another leaf already accepts: a window that contains it, saying nothing
/// about distinctness the leaf does not say too.
/// e.g.  anyOf [
///         {"type": "array"},
///         {"type": "array", "uniqueItems": true}
///       ]  =>  {"type": "array"}
fn drop_covered(leaves: &mut Vec<ArrayLeaf>) {
    if leaves.len() < 2 {
        return;
    }
    let mut keep = vec![true; leaves.len()];
    for (index, leaf) in leaves.iter().enumerate() {
        for (other_index, other) in leaves.iter().enumerate() {
            if index == other_index || !keep[other_index] || !keep[index] {
                continue;
            }
            // Element constraints are compared only for equality: this pass has no context to run
            // `containment::covers` with. So `other` is looser exactly when its per-index schemas
            // are an equal prefix of `leaf`'s, it places nothing beyond them, and every
            // `contains` it has is one `leaf` repeats verbatim, while `leaf` constrains further.
            let repeats_contains = other
                .contains
                .iter()
                .all(|entry| leaf.contains.contains(entry));
            let looser_items = other.items.is_none()
                && repeats_contains
                && leaf.prefix.starts_with(&other.prefix)
                && (leaf.items.is_some()
                    || leaf.prefix.len() > other.prefix.len()
                    || leaf.contains.len() > other.contains.len());
            let same_elements = other.prefix == leaf.prefix
                && other.items == leaf.items
                && other.contains == leaf.contains;
            // A window of at most one item holds nothing that can repeat, so required distinct
            // elements are met there whatever the leaf says.
            let distinct_already = leaf
                .lengths
                .maximum
                .as_ref()
                .is_some_and(|max| *max <= BoundCardinality::from(1));
            let looser_distinctness = match other.distinctness {
                Distinctness::Unconstrained => true,
                Distinctness::AllDistinct => match leaf.distinctness {
                    Distinctness::AllDistinct => true,
                    Distinctness::Unconstrained | Distinctness::SomeRepeated => distinct_already,
                },
                Distinctness::SomeRepeated => match leaf.distinctness {
                    Distinctness::SomeRepeated => true,
                    Distinctness::Unconstrained | Distinctness::AllDistinct => false,
                },
            };
            let wider = other.lengths.covers(&leaf.lengths)
                && looser_distinctness
                && (looser_items || same_elements);
            // Leaves agreeing on every keyword but the window were already merged, so one of the
            // keywords is strictly looser here and decides which leaf goes.
            debug_assert!(
                !wider || other.distinctness != leaf.distinctness || !same_elements,
                "merging left two leaves with the same keywords"
            );
            let free_of_distinctness = matches!(other.distinctness, Distinctness::Unconstrained)
                && !matches!(leaf.distinctness, Distinctness::Unconstrained);
            if wider && (free_of_distinctness || looser_items) {
                keep[index] = false;
            }
        }
    }
    let mut index = 0;
    leaves.retain(|_| {
        let keeps = keep[index];
        index += 1;
        keeps
    });
}
