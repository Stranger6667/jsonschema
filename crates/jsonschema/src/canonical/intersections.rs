//! The intersections a run has taken, for when it reaches the same pair of schemas again.
use std::cmp::Ordering;

use crate::canonical::{ir::Schema, recent_results::RecentResults};

/// How much the intersections remembered since the last turnover may hold, in the entries of their
/// schemas. An `allOf` over many branches takes one intersection per branch, each holding all
/// properties so far, so the number of results alone does not tell how much memory they need.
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

/// The intersections taken lately.
#[derive(Default)]
pub(super) struct Intersections(RecentResults<SchemaPair, Intersection, CAPACITY>);

impl Intersections {
    pub(super) fn recall(&mut self, left: &Schema, right: &Schema) -> Option<Intersection> {
        self.0
            .recall(SchemaPair::of(left.clone(), right.clone()), size_of_pair)
    }

    pub(super) fn remember(&mut self, left: Schema, right: Schema, intersection: Intersection) {
        let pair = SchemaPair::of(left, right);
        let size = size_of_pair(&pair, &intersection);
        self.0.insert(pair, intersection, size);
    }
}

fn size_of_pair(pair: &SchemaPair, intersection: &Intersection) -> usize {
    PAIR_OVERHEAD
        + pair.first.kind().own_entries()
        + pair.second.kind().own_entries()
        + intersection.result.kind().own_entries()
}
