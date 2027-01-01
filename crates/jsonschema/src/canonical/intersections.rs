//! The intersections a run has taken, for when it reaches the same pair of schemas again.
use std::{cmp::Ordering, mem};

use ahash::AHashMap;

use crate::canonical::ir::Schema;

/// How much the intersections remembered since the last turnover may hold, counted as
/// [`size_of_pair`] does. An `allOf` over many branches takes one intersection per branch, each
/// holding all properties so far, so the pairs alone do not tell how much memory they need.
const CAPACITY: usize = 1 << 21;

/// What remembering a pair costs beside the three schemas.
const PAIR_OVERHEAD: usize = 4;

/// One pair's intersection, beside whether the form could only approximate it and whether it rests
/// on a keyword no checker covers.
#[derive(Clone)]
pub(super) struct Intersection {
    pub(super) result: Schema,
    pub(super) inexact: bool,
    pub(super) unchecked: bool,
}

/// Two schemas in an order that does not depend on which one came first.
#[derive(Clone, PartialEq, Eq, Hash)]
pub(super) struct SchemaPair {
    first: Schema,
    second: Schema,
}

impl SchemaPair {
    pub(super) fn of(left: Schema, right: Schema) -> Self {
        let (first, second) = match left.cached_hash().cmp(&right.cached_hash()) {
            Ordering::Greater => (right, left),
            Ordering::Equal if left > right => (right, left),
            Ordering::Less | Ordering::Equal => (left, right),
        };
        Self { first, second }
    }
}

/// The intersections taken lately. Once `recent` holds [`CAPACITY`] it becomes `older`, and the
/// pairs of `older` nobody asked about since are forgotten.
#[derive(Default)]
pub(super) struct Intersections {
    recent: AHashMap<SchemaPair, Intersection>,
    older: AHashMap<SchemaPair, Intersection>,
    /// What `recent` holds.
    held: usize,
}

impl Intersections {
    pub(super) fn recall(&mut self, left: &Schema, right: &Schema) -> Option<Intersection> {
        let pair = SchemaPair::of(left.clone(), right.clone());
        if let Some(known) = self.recent.get(&pair) {
            return Some(known.clone());
        }
        let known = self.older.remove(&pair)?;
        self.insert(pair, known.clone());
        Some(known)
    }

    pub(super) fn remember(&mut self, left: Schema, right: Schema, intersection: Intersection) {
        self.insert(SchemaPair::of(left, right), intersection);
    }

    fn insert(&mut self, pair: SchemaPair, intersection: Intersection) {
        self.held += size_of_pair(&pair, &intersection.result);
        self.recent.insert(pair, intersection);
        if self.held > CAPACITY {
            self.older = mem::take(&mut self.recent);
            self.held = 0;
        }
    }
}

fn size_of_pair(pair: &SchemaPair, result: &Schema) -> usize {
    PAIR_OVERHEAD
        + pair.first.kind().own_entries()
        + pair.second.kind().own_entries()
        + result.kind().own_entries()
}
