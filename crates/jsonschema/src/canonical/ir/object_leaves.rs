use std::{cmp::Ordering, sync::Arc};

use crate::canonical::ir::{BoundCardinality, Bounds, LengthBounds, ObjectLeaf, Schema};

/// Object branches of one `anyOf`, merged where only their size windows differ. Inserts are
/// batched; the form is restored before any read, so the order in which leaves arrive cannot
/// change the result.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ObjectLeaves {
    leaves: Vec<Branch>,
    canonical: bool,
}

/// A leaf with the node it came from, kept while no merge changes the leaf.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Branch {
    pub(crate) leaf: ObjectLeaf,
    pub(crate) built: Option<Schema>,
}

impl Default for ObjectLeaves {
    fn default() -> Self {
        Self {
            leaves: Vec::new(),
            canonical: true,
        }
    }
}

impl ObjectLeaves {
    pub(crate) fn insert(&mut self, leaf: ObjectLeaf) {
        self.leaves.push(Branch { leaf, built: None });
        self.canonical = false;
    }

    /// Insert the leaf of `built`, a node already in normal form.
    pub(crate) fn insert_built(&mut self, leaf: ObjectLeaf, built: Schema) {
        self.leaves.push(Branch {
            leaf,
            built: Some(built),
        });
        self.canonical = false;
    }

    fn canonicalize(&mut self) {
        if self.canonical {
            return;
        }
        let was_empty = self.leaves.is_empty();
        merge(&mut self.leaves);
        let extended = extend_over_bare_windows(&mut self.leaves);
        let handed_off = hand_off_empty(&mut self.leaves);
        // Extending can overlap the windows of leaves sharing their keywords; merge those again.
        if extended || handed_off {
            merge(&mut self.leaves);
        }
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

    /// Merging never removes the last leaf, so this reads the batch without canonicalizing.
    pub(crate) fn is_empty(&self) -> bool {
        self.leaves.is_empty()
    }
}

impl IntoIterator for ObjectLeaves {
    type Item = Branch;
    type IntoIter = std::vec::IntoIter<Branch>;

    fn into_iter(mut self) -> Self::IntoIter {
        self.canonicalize();
        self.leaves.into_iter()
    }
}

/// Merge the size windows of leaves that agree on every other keyword.
/// ```text
/// e.g.  anyOf [
///         {"type": "object", "required": ["a"], "maxProperties": 2},
///         {"type": "object", "required": ["a"], "minProperties": 3}
///       ]  =>  {"type": "object", "required": ["a"]}
/// ```
///
/// Leaves requiring different keys accept different objects, so they stay apart.
/// ```text
/// e.g.  anyOf [
///         {"type": "object", "required": ["a"]},
///         {"type": "object", "required": ["b"]}
///       ]  =>  unchanged
/// ```
fn merge(leaves: &mut Vec<Branch>) {
    if leaves.len() < 2 {
        return;
    }
    // Leaves with equal keywords differ only in their windows, which merging orders itself.
    leaves.sort_unstable_by(|left, right| compare_keywords(&left.leaf, &right.leaf));
    let mut kept = 0;
    let mut start = 0;
    while start < leaves.len() {
        let end = start
            + 1
            + leaves[start + 1..]
                .iter()
                .take_while(|branch| same_keywords(&branch.leaf, &leaves[start].leaf))
                .count();
        // The leaves of a group differ only in their windows, so each merged window goes back onto
        // one of them and the rest are dropped.
        let count = if end - start == 1 {
            1
        } else {
            let windows = leaves[start..end]
                .iter_mut()
                .map(|branch| {
                    branch.built = None;
                    std::mem::take(&mut branch.leaf.sizes)
                })
                .collect();
            let merged = Bounds::merge_all(windows);
            let count = merged.len();
            for (branch, window) in leaves[start..end].iter_mut().zip(merged) {
                branch.leaf.sizes = window;
            }
            count
        };
        for offset in 0..count {
            leaves.swap(kept, start + offset);
            kept += 1;
        }
        start = end;
    }
    leaves.truncate(kept);
}

/// Order leaves by every keyword but the size window, so leaves sharing them sit together.
fn compare_keywords(left: &ObjectLeaf, right: &ObjectLeaf) -> Ordering {
    compare_keys(&left.required, &right.required).then_with(|| {
        (
            &left.property_names,
            &left.properties,
            &left.pattern_properties,
            &left.additional,
            &left.violations,
        )
            .cmp(&(
                &right.property_names,
                &right.properties,
                &right.pattern_properties,
                &right.additional,
                &right.violations,
            ))
    })
}

/// Order key lists as `Vec` does, skipping the byte comparison for keys that share an allocation.
fn compare_keys(left: &[Arc<str>], right: &[Arc<str>]) -> Ordering {
    for (left_key, right_key) in left.iter().zip(right) {
        if Arc::ptr_eq(left_key, right_key) {
            continue;
        }
        let ordering = left_key.cmp(right_key);
        if ordering.is_ne() {
            return ordering;
        }
    }
    left.len().cmp(&right.len())
}

/// Whether two leaves agree on every keyword but the size window.
fn same_keywords(left: &ObjectLeaf, right: &ObjectLeaf) -> bool {
    left.required == right.required
        && left.property_names == right.property_names
        && left.properties == right.properties
        && left.pattern_properties == right.pattern_properties
        && left.additional == right.additional
        && left.violations == right.violations
}

/// Widen a window with other keywords over a bare sibling window it touches: the sizes gained lie
/// inside the bare window, which accepts those objects with any content, so the union is unchanged.
/// The boundary between the two then has one form, whatever the other leaf's window said.
/// ```text
/// e.g.  anyOf [
///         {"type": "object", "maxProperties": 1},
///         {"type": "object", "properties": {"a": {"type": "integer"}}, "minProperties": 2}
///       ]  =>  anyOf [
///         {"type": "object", "maxProperties": 1},
///         {"type": "object", "properties": {"a": {"type": "integer"}}}
///       ]
/// ```
/// Reports whether any window grew.
fn extend_over_bare_windows(leaves: &mut [Branch]) -> bool {
    // A violation requires a key that breaks a rule, so its leaf accepts only some objects of
    // that size, not every one of them - it is a constraint, not a bare window.
    let bare: Vec<LengthBounds> = leaves
        .iter()
        .map(|branch| &branch.leaf)
        .filter(|leaf| {
            leaf.required.is_empty()
                && leaf.property_names.is_none()
                && leaf.properties.is_empty()
                && leaf.pattern_properties.is_empty()
                && leaf.additional.is_none()
                && leaf.violations.is_empty()
        })
        .map(|leaf| leaf.sizes.clone())
        .collect();
    if bare.is_empty() {
        return false;
    }
    let mut changed = false;
    for branch in leaves.iter_mut() {
        let leaf = &mut branch.leaf;
        if leaf.required.is_empty()
            && leaf.property_names.is_none()
            && leaf.properties.is_empty()
            && leaf.pattern_properties.is_empty()
            && leaf.additional.is_none()
            && leaf.violations.is_empty()
        {
            continue;
        }
        // A grown window can reach the next bare window, so retry until none applies.
        loop {
            let mut grown = false;
            for window in &bare {
                let merged = Bounds::merge_all(vec![leaf.sizes.clone(), window.clone()]);
                if let Ok([merged]) = <[_; 1]>::try_from(merged) {
                    if merged != leaf.sizes {
                        leaf.sizes = merged;
                        branch.built = None;
                        grown = true;
                    }
                }
            }
            if !grown {
                break;
            }
            changed = true;
        }
    }
    changed
}

/// Drop a `minProperties: 1` when another branch accepts the empty object: the drop adds only `{}`,
/// which that branch accepts and which has no keys to break any constraint. A leaf requiring a
/// key never has that minimum, since it merges into the required count.
/// ```text
/// e.g.  anyOf [
///         {"type": "object", "properties": {"a": {"type": "integer"}}},
///         {"type": "object", "propertyNames": {"maxLength": 3}, "minProperties": 1}
///       ]  =>  anyOf [
///         {"type": "object", "properties": {"a": {"type": "integer"}}},
///         {"type": "object", "propertyNames": {"maxLength": 3}}
///       ]
/// ```
/// Reports whether any window changed.
fn hand_off_empty(leaves: &mut [Branch]) -> bool {
    // A violation requires a key, so the empty object never satisfies it, whatever `sizes` says.
    if !leaves.iter().map(|branch| &branch.leaf).any(|leaf| {
        leaf.required.is_empty()
            && leaf.violations.is_empty()
            && leaf
                .sizes
                .minimum
                .as_ref()
                .is_none_or(BoundCardinality::is_zero)
    }) {
        return false;
    }
    let one = BoundCardinality::from(1);
    let mut changed = false;
    for branch in leaves.iter_mut() {
        if branch.leaf.sizes.minimum.as_ref() == Some(&one) {
            branch.leaf.sizes.minimum = None;
            branch.built = None;
            changed = true;
        }
    }
    changed
}
