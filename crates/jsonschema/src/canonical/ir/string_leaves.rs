use std::sync::Arc;

use crate::canonical::ir::{
    BoundCardinality, Bounds, EncodedContent, LengthBounds, StringFormat, StringLeaf,
};

/// String leaves merged per pattern set and free of windows another one covers. Inserts are
/// batched; the form is restored before any read, so the order in which leaves arrive cannot
/// change the result.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct StringLeaves {
    leaves: Vec<StringLeaf>,
    canonical: bool,
}

impl Default for StringLeaves {
    fn default() -> Self {
        Self {
            leaves: Vec::new(),
            canonical: true,
        }
    }
}

impl StringLeaves {
    pub(crate) fn insert(&mut self, leaf: StringLeaf) {
        self.leaves.push(leaf);
        self.canonical = false;
    }

    fn canonicalize(&mut self) {
        if self.canonical {
            return;
        }
        let was_empty = self.leaves.is_empty();
        // Each step can set up the other: one exclusion list across a group lets its windows
        // merge, and a merged window can match another leaf's. Both only remove leaves.
        loop {
            let before = self.leaves.len();
            self.leaves = merge(keep_shared_exclusions(std::mem::take(&mut self.leaves)));
            if self.leaves.len() == before {
                break;
            }
        }
        drop_covered(&mut self.leaves, |narrow, wide| narrow == wide);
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
    pub(crate) fn retain(&mut self, keep: impl FnMut(&StringLeaf) -> bool) {
        self.canonicalize();
        self.leaves.retain(keep);
    }

    /// Rewrite leaves in place; `rewrite` returns whether it changed the leaf. A changed leaf may
    /// merge with another or cover one, so the form is restored before the next read.
    pub(crate) fn rewrite(&mut self, mut rewrite: impl FnMut(&mut StringLeaf) -> bool) {
        self.canonicalize();
        let mut changed = false;
        for leaf in &mut self.leaves {
            changed |= rewrite(leaf);
        }
        self.canonical = !changed;
    }

    /// Merging never removes the last leaf, so this reads the batch without canonicalizing.
    pub(crate) fn is_empty(&self) -> bool {
        self.leaves.is_empty()
    }

    /// Drop a leaf whose strings another leaf accepts, reading a pattern as matching only strings
    /// another one matches where `within` says so.
    pub(crate) fn drop_covered_by_patterns(
        &mut self,
        within: impl Fn(&Arc<str>, &Arc<str>) -> bool,
    ) {
        self.canonicalize();
        drop_covered(&mut self.leaves, within);
    }

    pub(crate) fn as_slice(&mut self) -> &[StringLeaf] {
        self.canonicalize();
        &self.leaves
    }
}

impl IntoIterator for StringLeaves {
    type Item = StringLeaf;
    type IntoIter = std::vec::IntoIter<StringLeaf>;

    fn into_iter(mut self) -> Self::IntoIter {
        self.canonicalize();
        self.leaves.into_iter()
    }
}

/// Merge leaves that differ only in the values they exclude: a string either one accepts is one
/// that some leaf does not exclude, so the merged leaf excludes the values all of them do.
/// ```text
/// e.g.  anyOf [
///         {"type": "string", "not": {"enum": ["a", "b"]}},
///         {"type": "string", "not": {"enum": ["b", "c"]}}
///       ]  =>  {"type": "string", "not": {"enum": ["b"]}}
/// ```
/// `minLength: 1` is how a leaf excludes the empty string, so it counts as one more excluded value
/// beside a leaf with no `minLength`.
/// ```text
/// e.g.  anyOf [
///         {"type": "string", "minLength": 1},
///         {"type": "string", "not": {"enum": ["a"]}}
///       ]  =>  {"type": "string"}
/// ```
fn keep_shared_exclusions(leaves: Vec<StringLeaf>) -> Vec<StringLeaf> {
    if leaves.len() < 2 || leaves.iter().all(|leaf| leaf.excluded.is_empty()) {
        return leaves;
    }
    let excludes_empty = |minimum: &Option<BoundCardinality>| {
        minimum
            .as_ref()
            .is_some_and(|minimum| *minimum == BoundCardinality::from(1))
    };
    let same_but_exclusions = |left: &StringLeaf, right: &StringLeaf| {
        left.lengths.maximum == right.lengths.maximum
            && (left.lengths.minimum == right.lengths.minimum
                || (left.lengths.minimum.is_none() && excludes_empty(&right.lengths.minimum))
                || (right.lengths.minimum.is_none() && excludes_empty(&left.lengths.minimum)))
            && left.patterns == right.patterns
            && left.excluded_patterns == right.excluded_patterns
            && left.formats == right.formats
            && left.excluded_formats == right.excluded_formats
            && left.content_media_types == right.content_media_types
            && left.content_encodings == right.content_encodings
            && left.encoded_contents == right.encoded_contents
    };
    let mut merged: Vec<StringLeaf> = Vec::with_capacity(leaves.len());
    for leaf in leaves {
        match merged
            .iter_mut()
            .find(|existing| same_but_exclusions(existing, &leaf))
        {
            Some(existing) => {
                existing
                    .excluded
                    .retain(|value| leaf.excluded.contains(value));
                if leaf.lengths.minimum.is_none() {
                    existing.lengths.minimum = None;
                }
            }
            None => merged.push(leaf),
        }
    }
    merged
}

/// The keywords shared by a merge group; only the length window differs within one.
struct Group {
    patterns: Vec<Arc<str>>,
    excluded_patterns: Vec<Arc<str>>,
    formats: Vec<StringFormat>,
    excluded_formats: Vec<StringFormat>,
    content_media_types: Vec<Arc<str>>,
    content_encodings: Vec<Arc<str>>,
    encoded_contents: Vec<EncodedContent>,
    excluded: Vec<Arc<str>>,
}

/// Merge the length windows of leaves that agree on every other keyword.
/// e.g.  anyOf [
///         {"type": "string", "minLength": 3, "maxLength": 5},
///         {"type": "string", "minLength": 6, "maxLength": 9}
///       ]  =>  {"type": "string", "minLength": 3, "maxLength": 9}
///
/// Different patterns constrain different string sets, so those leaves stay apart.
/// e.g.  anyOf [
///         {"type": "string", "maxLength": 2, "pattern": "^a"},
///         {"type": "string", "minLength": 3}
///       ]  =>  unchanged
fn merge(mut leaves: Vec<StringLeaf>) -> Vec<StringLeaf> {
    if leaves.len() < 2 {
        return leaves;
    }
    leaves.sort_by(|left, right| {
        (
            &left.patterns,
            &left.excluded_patterns,
            &left.formats,
            &left.excluded_formats,
            &left.content_media_types,
            &left.content_encodings,
            &left.encoded_contents,
            &left.excluded,
        )
            .cmp(&(
                &right.patterns,
                &right.excluded_patterns,
                &right.formats,
                &right.excluded_formats,
                &right.content_media_types,
                &right.content_encodings,
                &right.encoded_contents,
                &right.excluded,
            ))
    });
    let mut merged: Vec<StringLeaf> = Vec::with_capacity(leaves.len());
    let mut windows: Vec<LengthBounds> = Vec::new();
    let mut current: Option<Group> = None;
    for leaf in leaves {
        if current.as_ref().is_none_or(|group| {
            group.patterns != leaf.patterns
                || group.excluded_patterns != leaf.excluded_patterns
                || group.formats != leaf.formats
                || group.excluded_formats != leaf.excluded_formats
                || group.content_media_types != leaf.content_media_types
                || group.content_encodings != leaf.content_encodings
                || group.encoded_contents != leaf.encoded_contents
                || group.excluded != leaf.excluded
        }) {
            flush_group(&mut merged, current.take(), &mut windows);
            current = Some(Group {
                patterns: leaf.patterns,
                excluded_patterns: leaf.excluded_patterns,
                formats: leaf.formats,
                excluded_formats: leaf.excluded_formats,
                content_media_types: leaf.content_media_types,
                content_encodings: leaf.content_encodings,
                encoded_contents: leaf.encoded_contents,
                excluded: leaf.excluded,
            });
        }
        windows.push(leaf.lengths);
    }
    flush_group(&mut merged, current, &mut windows);
    merged
}

/// Emit one leaf per merged window, cloning the patterns onto each and moving them into the last.
/// A gap between two windows keeps them as separate branches, both keeping the pattern.
/// e.g.  anyOf [
///         {"type": "string", "maxLength": 2, "pattern": "^a"},
///         {"type": "string", "minLength": 5, "pattern": "^a"}
///       ]  =>  unchanged
fn flush_group(
    merged: &mut Vec<StringLeaf>,
    group: Option<Group>,
    windows: &mut Vec<LengthBounds>,
) {
    let Some(Group {
        patterns,
        excluded_patterns,
        formats,
        excluded_formats,
        content_media_types,
        content_encodings,
        encoded_contents,
        excluded,
    }) = group
    else {
        return;
    };
    let mut lengths = Bounds::merge_all(std::mem::take(windows));
    let last = lengths.pop().expect("a group holds at least one window");
    for window in lengths {
        merged.push(StringLeaf {
            lengths: window,
            patterns: patterns.clone(),
            excluded_patterns: excluded_patterns.clone(),
            formats: formats.clone(),
            excluded_formats: excluded_formats.clone(),
            content_media_types: content_media_types.clone(),
            content_encodings: content_encodings.clone(),
            encoded_contents: encoded_contents.clone(),
            excluded: excluded.clone(),
        });
    }
    merged.push(StringLeaf {
        lengths: last,
        patterns,
        excluded_patterns,
        formats,
        excluded_formats,
        content_media_types,
        content_encodings,
        encoded_contents,
        excluded,
    });
}

/// Drop a leaf whose strings another leaf already accepts: a window that contains it, under
/// patterns that constrain no more. Extra patterns only narrow, so the pattern-free leaf swallows
/// the other.
/// e.g.  anyOf [
///         {"type": "string", "minLength": 2},
///         {"type": "string", "minLength": 2, "pattern": "^a"}
///       ]  =>  {"type": "string", "minLength": 2}
/// `within(narrow, wide)` says whether every string the pattern `narrow` matches, `wide` matches
/// too. An excluded pattern constrains no more than another one that matches every string it does.
fn drop_covered(leaves: &mut Vec<StringLeaf>, within: impl Fn(&Arc<str>, &Arc<str>) -> bool) {
    if leaves.len() < 2 {
        return;
    }
    let covers = |wide: &StringLeaf, narrow: &StringLeaf| {
        wide.lengths.covers(&narrow.lengths)
            && wide
                .patterns
                .iter()
                .all(|pattern| narrow.patterns.iter().any(|kept| within(kept, pattern)))
            && wide.excluded_patterns.iter().all(|pattern| {
                narrow
                    .excluded_patterns
                    .iter()
                    .any(|kept| within(pattern, kept))
            })
            && wide
                .formats
                .iter()
                .all(|format| narrow.formats.contains(format))
            && wide
                .excluded_formats
                .iter()
                .all(|format| narrow.excluded_formats.contains(format))
            && wide
                .content_media_types
                .iter()
                .all(|media_type| narrow.content_media_types.contains(media_type))
            && wide.content_encodings.iter().all(|encoding| {
                narrow.content_encodings.contains(encoding)
                    || narrow
                        .encoded_contents
                        .iter()
                        .any(|content| content.encoding == *encoding)
            })
            && wide
                .encoded_contents
                .iter()
                .all(|content| narrow.encoded_contents.contains(content))
            && wide
                .excluded
                .iter()
                .all(|value| narrow.excluded.contains(value))
    };
    // Encoded content counts as two keywords, so an encoding alone, which covers it, always has
    // fewer.
    let keyword_count = |leaf: &StringLeaf| {
        leaf.patterns.len()
            + leaf.excluded_patterns.len()
            + leaf.formats.len()
            + leaf.excluded_formats.len()
            + leaf.content_media_types.len()
            + leaf.content_encodings.len()
            + 2 * leaf.encoded_contents.len()
            + leaf.excluded.len()
    };
    let mut keep = vec![true; leaves.len()];
    for (index, leaf) in leaves.iter().enumerate() {
        for (other_index, other) in leaves.iter().enumerate() {
            if index == other_index || !keep[other_index] || !keep[index] {
                continue;
            }
            // Two leaves accepting the same strings keep the one written with fewer keywords.
            if covers(other, leaf)
                && (!covers(leaf, other)
                    || keyword_count(other) < keyword_count(leaf)
                    || index > other_index)
            {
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
