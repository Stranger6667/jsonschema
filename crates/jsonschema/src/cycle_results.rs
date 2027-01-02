//! Results of `$ref` targets on cycles that stay on one instance.
//!
//! The cycle guard accepts a target entered again on its instance, so what a target on such a
//! cycle gives depends on the targets the guard holds for the instance. Only targets on its own
//! cycle make a difference: validation cannot come back from it to any other.
use std::{collections::hash_map::Entry, hash::Hash, sync::Arc};

use crate::hash::AHashMap;

use crate::{validator::MemoKey, NodeIdentity};

/// Visits to targets on cycles, on one instance, before the instance's walk keeps their results.
/// Few schemas come back to an instance more often, and keeping costs more than a visit.
pub(crate) const CYCLE_MIN_VISITS: u32 = 16;

/// Results of one target that every lookup compares with what runs on the instance. Further ones
/// are looked up by exactly what ran, as comparing them all costs more than the target.
const MAX_COMPARED_RESULTS: usize = 8;

/// Targets being validated with their instances, innermost last.
type Guard = [(usize, NodeIdentity)];

/// The targets on one cycle, by address in ascending order.
pub(crate) struct Cycle(Box<[usize]>);

impl Cycle {
    pub(crate) fn new(targets: impl Iterator<Item = usize>) -> Cycle {
        let mut targets: Vec<usize> = targets.collect();
        targets.sort_unstable();
        targets.dedup();
        Cycle(targets.into())
    }
}

/// A target on a cycle that is about to run.
#[derive(Clone, Copy)]
pub(crate) struct CycleTarget<'a> {
    pub(crate) node_id: usize,
    /// `None` if any other target of the schema can make a difference to its results.
    pub(crate) cycle: Option<&'a Arc<Cycle>>,
    /// Whether accepting more in one subschema of the cycle can make another accept less.
    pub(crate) inverting: bool,
    /// Whether the target's guard entry is on top.
    pub(crate) guarded: bool,
}

/// The walk of one instance through targets on cycles.
#[derive(Clone, Copy)]
pub(crate) struct CycleWalk {
    pub(crate) instance: NodeIdentity,
    /// Visits so far; zero outside a walk.
    pub(crate) visits: u32,
}

impl Default for CycleWalk {
    fn default() -> Self {
        CycleWalk {
            instance: NodeIdentity::new(0),
            visits: 0,
        }
    }
}

impl CycleWalk {
    #[inline]
    pub(crate) fn is_on(&self, instance: NodeIdentity) -> bool {
        self.visits > 0 && self.instance == instance
    }

    #[inline]
    pub(crate) fn keeps_results(&self) -> bool {
        self.visits > CYCLE_MIN_VISITS
    }
}

/// Results kept for scalars whose walk ended after which they are all dropped.
const SCALAR_RESULTS_CAPACITY: usize = 1 << 16;

/// The results of every instance whose [`CycleWalk`] keeps them.
#[derive(Default)]
pub(crate) struct KeptCycleResults {
    /// Of the instances being walked, innermost last.
    running: Vec<CycleResults>,
    /// Of containers whose walk ended.
    containers: AHashMap<NodeIdentity, CycleResults>,
    /// Of scalars whose walk ended, by the number of each.
    scalars: AHashMap<u64, CycleResults>,
    /// How many results `scalars` holds.
    held_for_scalars: usize,
}

impl KeptCycleResults {
    /// Starts the results of an instance, or takes up those its last walk left. Without a `key`
    /// they end with the walk.
    pub(crate) fn start(&mut self, key: Option<MemoKey>) {
        let mut results = match key {
            Some(MemoKey::Container(identity)) => {
                self.containers.remove(&identity).unwrap_or_default()
            }
            Some(MemoKey::Scalar(number)) => self.scalars.remove(&number).unwrap_or_default(),
            None => CycleResults::default(),
        };
        if let Some(MemoKey::Scalar(_)) = key {
            self.held_for_scalars -= results.len();
        }
        results.key = key;
        self.running.push(results);
    }

    /// Starts the results of a scalar if its last walk left any.
    pub(crate) fn resume_scalar(&mut self, number: u64) -> bool {
        let has_results = self.scalars.contains_key(&number);
        if has_results {
            self.start(Some(MemoKey::Scalar(number)));
        }
        has_results
    }

    pub(crate) fn end(&mut self) {
        let results = self.running.pop().expect("the walk keeps its results");
        match results.key {
            Some(MemoKey::Container(identity)) => {
                self.containers.insert(identity, results);
            }
            Some(MemoKey::Scalar(number)) => {
                if self.held_for_scalars >= SCALAR_RESULTS_CAPACITY {
                    self.scalars.clear();
                    self.held_for_scalars = 0;
                }
                self.held_for_scalars += results.len();
                self.scalars.insert(number, results);
            }
            None => {}
        }
    }

    pub(crate) fn innermost(&mut self) -> &mut CycleResults {
        self.running.last_mut().expect("the walk keeps its results")
    }
}

/// The results of targets on one instance.
#[derive(Default)]
pub(crate) struct CycleResults {
    /// What later walks find the results under, if they outlive this one.
    key: Option<MemoKey>,
    /// The cycles validation is on, innermost last. Several only where the ones before the last
    /// lead to it, or no target has a [`CycleTarget::cycle`].
    entered: Vec<EnteredCycle>,
    /// The targets running without a kept result, innermost last.
    running: Vec<RunningTarget>,
    positive: PositiveResults,
    inverting: InvertingResults,
}

/// A cycle from the outermost of its targets that runs to keep its result.
struct EnteredCycle {
    /// See [`CycleTarget::cycle`].
    cycle: Option<Arc<Cycle>>,
    /// Set if the cycle is not inverting.
    positive: Option<PositiveRun>,
}

impl EnteredCycle {
    fn is_of(&self, target: CycleTarget<'_>) -> bool {
        match (&self.cycle, target.cycle) {
            (Some(entered), Some(cycle)) => Arc::ptr_eq(entered, cycle),
            _ => self.positive.is_none() == target.inverting,
        }
    }
}

/// Results of targets on cycles where accepting more in one subschema never makes another accept
/// less.
///
/// They hold under the guard entries `is_valid` started with.
#[derive(Default)]
struct PositiveResults {
    /// The number of each set of the cycle's targets on the guard when `is_valid` started.
    starts: AHashMap<Box<[usize]>, usize>,
    /// By target and start.
    assumed: AssumedResults<(usize, usize)>,
}

/// Results of targets that ran while the guard counted the targets on it as accepting.
///
/// Such a result holds if the guarded targets it came back to do accept, and is dropped when one
/// of them rejects.
pub(crate) struct AssumedResults<K> {
    results: AHashMap<K, AssumedResult>,
    /// The keys of results that a guard entry still running can change, oldest first.
    provisional: Vec<K>,
    /// The lowest guard entry the target running came back to.
    lowest: usize,
}

#[derive(Clone, Copy)]
struct AssumedResult {
    accepts: bool,
    /// The lowest guard entry the target came back to.
    lowest: usize,
}

/// What [`AssumedResults`] held when a target started.
#[derive(Clone, Copy)]
pub(crate) struct AssumedRun {
    provisional: usize,
    outer_lowest: usize,
}

/// An `is_valid` running on a positive cycle.
#[derive(Clone, Copy)]
struct PositiveRun {
    start: usize,
    /// The guard's length when it started.
    guard_len: usize,
}

/// The entry of a target that came back to no guard entry.
const NO_ENTRY: usize = usize::MAX;

/// What a target runs for.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum Outcome {
    IsValid,
    /// Whether the errors path reports nothing. Only results that do are kept: the others have
    /// errors to report again.
    ReportsNothing,
}

/// Results of targets on cycles where a subschema can accept because another rejects.
#[derive(Default)]
struct InvertingResults {
    /// Up to [`MAX_COMPARED_RESULTS`] for each target.
    compared: AHashMap<(usize, Outcome), Vec<InvertingResult>>,
    /// The other results, by [`entries_hash`] of what ran on the instance.
    exact: AHashMap<ExactKey, InvertingResult>,
    /// Inside the targets running, targets that rejected and keywords that were not already
    /// collecting evaluated members.
    entered: Vec<usize>,
    /// Targets and collecting keywords that the targets running came back to.
    cut: Vec<usize>,
}

type ExactKey = (usize, Outcome, u64);

/// Holds whenever the guard has every target in `cut` and none in `entered`: the target then
/// walks the same way.
struct InvertingResult {
    entered: Box<[usize]>,
    cut: Box<[usize]>,
    accepts: bool,
}

impl InvertingResult {
    fn holds_under(&self, entries: &[usize]) -> bool {
        self.cut.iter().all(|target| entries.contains(target))
            && entries
                .iter()
                .all(|target| self.entered.binary_search(target).is_err())
    }
}

/// A target running without a kept result, until [`CycleResults::keep`].
struct RunningTarget {
    node_id: usize,
    guarded: bool,
    /// Whether it is the outermost one running on its cycle.
    outermost: bool,
    run: TargetRun,
}

/// What the results held when a target started.
enum TargetRun {
    Positive {
        run: PositiveRun,
        assumed: AssumedRun,
    },
    Inverting {
        outcome: Outcome,
        entered: usize,
        cut: usize,
        /// The key of the result if the target has enough compared ones.
        exact: Option<ExactKey>,
    },
}

impl CycleResults {
    /// How many results these are, counting those [`InvertingResults`] compares by target.
    fn len(&self) -> usize {
        self.positive.assumed.results.len()
            + self.inverting.compared.len()
            + self.inverting.exact.len()
    }

    /// The kept `outcome` of `target` on `instance` under `guard`. Without one the target has to
    /// run and give [`Self::keep`] its result. `marking` lists the keywords collecting evaluated
    /// members, with their instances.
    pub(crate) fn get(
        &mut self,
        target: CycleTarget<'_>,
        outcome: Outcome,
        instance: NodeIdentity,
        guard: &Guard,
        marking: &Guard,
    ) -> Option<bool> {
        let entered = self.entered.iter().rfind(|entered| entered.is_of(target));
        let outermost = entered.is_none();
        let mut positive = None;
        let result = if target.inverting {
            let entries = running_on(target.cycle, instance, guard, marking);
            self.inverting.get(target, outcome, outermost, &entries)
        } else {
            let run = if let Some(run) = entered.and_then(|entered| entered.positive) {
                run
            } else {
                // The target's own entry makes no difference to its result: a target that accepts
                // where coming back to it counts as accepting accepts
                let guard_len = guard.len() - usize::from(target.guarded);
                let entries = entries_on(target.cycle, instance, &guard[..guard_len]).collect();
                self.positive.start(entries, guard_len)
            };
            positive = Some(run);
            self.positive.get(target.node_id, run)
        };
        match result {
            Ok(accepts) => Some(accepts),
            Err(run) => {
                if outermost {
                    self.entered.push(EnteredCycle {
                        cycle: target.cycle.cloned(),
                        positive,
                    });
                }
                self.running.push(RunningTarget {
                    node_id: target.node_id,
                    guarded: target.guarded,
                    outermost,
                    run,
                });
                None
            }
        }
    }

    /// Keeps the result of the innermost target that [`Self::get`] had none for; `guard_len` is
    /// the guard's length.
    pub(crate) fn keep(&mut self, accepts: bool, guard_len: usize) {
        let target = self.running.pop().expect("a target runs");
        match target.run {
            TargetRun::Positive { run, assumed } => {
                let own = if target.guarded {
                    Some(guard_len - 1)
                } else {
                    // Every guard entry since then has ended
                    target.outermost.then_some(run.guard_len)
                };
                if !accepts {
                    // Where the targets it came back to reject too, it rejects all the same
                    self.positive.assumed.depend_on_nothing();
                }
                let key = (target.node_id, run.start);
                self.positive
                    .assumed
                    .keep(Some(key), own, accepts, accepts, assumed);
            }
            TargetRun::Inverting {
                outcome,
                entered,
                cut,
                exact,
            } => {
                self.inverting
                    .keep((target.node_id, outcome), exact, accepts, entered, cut);
                if target.outermost {
                    // What the target came back to makes no difference outside its cycle
                    self.inverting.entered.truncate(entered);
                    self.inverting.cut.truncate(cut);
                } else if target.guarded {
                    self.inverting.leave(target.node_id, cut, accepts);
                }
            }
        }
        if target.outermost {
            self.entered.pop();
        }
    }

    /// The guard accepted `node_id`, which it holds at `entry`.
    pub(crate) fn record_cut(&mut self, node_id: usize, entry: usize) {
        for entered in &self.entered {
            // A target that comes back only to itself gives the same result either way
            if !is_on(entered.cycle.as_ref(), node_id) {
                continue;
            }
            match entered.positive {
                Some(run) if entry >= run.guard_len => self.positive.assumed.depend_on(entry),
                Some(_) => {}
                None => self.inverting.cut.push(node_id),
            }
        }
    }

    /// Whether a target on an inverting cycle runs.
    fn is_inverting(&self) -> bool {
        self.entered
            .iter()
            .any(|entered| entered.positive.is_none())
    }

    /// The result being computed depends on whether the keyword `validators_id` is collecting
    /// evaluated members, which it is on a `cycle`.
    pub(crate) fn record_marking(&mut self, validators_id: usize, cycle: bool) {
        if !self.is_inverting() {
            return;
        }
        let recorded = if cycle {
            &mut self.inverting.cut
        } else {
            &mut self.inverting.entered
        };
        recorded.push(marking_id(validators_id));
    }

    /// The keyword `validators_id` stops collecting evaluated members.
    pub(crate) fn end_marking(&mut self, validators_id: usize) {
        if self.is_inverting() {
            // What came back to the keyword does so wherever the keyword starts again
            let ended = marking_id(validators_id);
            self.inverting.cut.retain(|&entry| entry != ended);
        }
    }
}

impl PositiveResults {
    /// `entries` are the targets of the cycle on the first `guard_len` entries of the guard.
    fn start(&mut self, mut entries: Vec<usize>, guard_len: usize) -> PositiveRun {
        entries.sort_unstable();
        let next = self.starts.len();
        PositiveRun {
            start: *self.starts.entry(entries.into()).or_insert(next),
            guard_len,
        }
    }

    fn get(&mut self, node_id: usize, run: PositiveRun) -> Result<bool, TargetRun> {
        match self.assumed.get((node_id, run.start)) {
            Some(accepts) => Ok(accepts),
            None => Err(TargetRun::Positive {
                run,
                assumed: self.assumed.start(),
            }),
        }
    }
}

impl<K> Default for AssumedResults<K> {
    fn default() -> Self {
        AssumedResults {
            results: AHashMap::default(),
            provisional: Vec::new(),
            lowest: NO_ENTRY,
        }
    }
}

impl<K: Copy + Eq + Hash> AssumedResults<K> {
    pub(crate) fn get(&mut self, key: K) -> Option<bool> {
        let AssumedResult { accepts, lowest } = *self.results.get(&key)?;
        self.depend_on(lowest);
        Some(accepts)
    }

    /// Starts a target without a kept result, which goes to [`Self::keep`].
    pub(crate) fn start(&mut self) -> AssumedRun {
        AssumedRun {
            provisional: self.provisional.len(),
            outer_lowest: std::mem::replace(&mut self.lowest, NO_ENTRY),
        }
    }

    /// The target running depends on what a target with this lowest entry depends on.
    pub(crate) fn depend_on(&mut self, entry: usize) {
        self.lowest = self.lowest.min(entry);
    }

    /// The target running gives its result whatever the guarded targets do.
    fn depend_on_nothing(&mut self) {
        self.lowest = NO_ENTRY;
    }

    /// Ends `run`. Guard entries from `own` on have ended, or are the target's own. Without a
    /// `key` the result itself is not kept. `holds` tells whether the target gives what was
    /// assumed where validation came back to it.
    pub(crate) fn keep(
        &mut self,
        key: Option<K>,
        own: Option<usize>,
        accepts: bool,
        holds: bool,
        run: AssumedRun,
    ) {
        let lowest = match own {
            Some(own) if self.lowest >= own => NO_ENTRY,
            _ => self.lowest,
        };
        if let Some(own) = own {
            // What came back to this target now depends on what the target itself does
            let mut kept = run.provisional;
            for index in run.provisional..self.provisional.len() {
                let inner = self.provisional[index];
                let Entry::Occupied(mut result) = self.results.entry(inner) else {
                    continue;
                };
                let entry = &mut result.get_mut().lowest;
                if !holds {
                    result.remove();
                    continue;
                }
                *entry = if *entry >= own {
                    lowest
                } else {
                    lowest.min(*entry)
                };
                if *entry != NO_ENTRY {
                    self.provisional[kept] = inner;
                    kept += 1;
                }
            }
            self.provisional.truncate(kept);
        }
        if let Some(key) = key {
            if lowest != NO_ENTRY {
                self.provisional.push(key);
            }
            self.results.insert(key, AssumedResult { accepts, lowest });
        }
        self.lowest = run.outer_lowest.min(lowest);
    }
}

impl InvertingResults {
    /// `entries` are the targets of the cycle and the keywords running on the instance.
    /// `outermost` tells whether no other target of the cycle runs without a kept result.
    fn get(
        &mut self,
        target: CycleTarget<'_>,
        outcome: Outcome,
        outermost: bool,
        entries: &[usize],
    ) -> Result<bool, TargetRun> {
        let node_id = target.node_id;
        let (entered, cut) = (self.entered.len(), self.cut.len());
        let compared = self
            .compared
            .get(&(node_id, outcome))
            .map_or(&[][..], Vec::as_slice);
        let mut kept = compared.iter().find(|kept| kept.holds_under(entries));
        let mut exact = None;
        if kept.is_none() && compared.len() == MAX_COMPARED_RESULTS {
            let key = (node_id, outcome, entries_hash(entries));
            // Different entries can have one hash
            kept = self
                .exact
                .get(&key)
                .filter(|kept| kept.holds_under(entries));
            exact = Some(key);
        }
        let Some(kept) = kept else {
            return Err(TargetRun::Inverting {
                outcome,
                entered,
                cut,
                exact,
            });
        };
        let accepts = kept.accepts;
        if outermost {
            return Ok(accepts);
        }
        self.entered.extend_from_slice(&kept.entered);
        self.cut.extend_from_slice(&kept.cut);
        if target.guarded {
            self.leave(node_id, cut, accepts);
        }
        Ok(accepts)
    }

    /// `entered` and `cut` are the lengths of those lists from when the target started.
    fn keep(
        &mut self,
        key: (usize, Outcome),
        exact: Option<ExactKey>,
        accepts: bool,
        entered: usize,
        cut: usize,
    ) {
        sort_tail(&mut self.entered, entered);
        sort_tail(&mut self.cut, cut);
        if accepts || key.1 == Outcome::IsValid {
            let result = InvertingResult {
                entered: self.entered[entered..].into(),
                cut: self.cut[cut..].into(),
                accepts,
            };
            if let Some(exact) = exact {
                self.exact.insert(exact, result);
            } else {
                let compared = self.compared.entry(key).or_default();
                // Targets inside this one can have filled the list
                if compared.len() < MAX_COMPARED_RESULTS {
                    compared.push(result);
                }
            }
        }
    }

    /// The guard entry of `node_id`, whose cuts start at `cut`, is about to go.
    fn leave(&mut self, node_id: usize, cut: usize, accepts: bool) {
        // Where the guard holds a target that accepts, it accepts all the same
        if !accepts {
            self.entered.push(node_id);
        }
        let mut kept = cut;
        for index in cut..self.cut.len() {
            if self.cut[index] != node_id {
                self.cut[kept] = self.cut[index];
                kept += 1;
            }
        }
        self.cut.truncate(kept);
    }
}

/// The targets of `cycle` and the keywords collecting evaluated members that run on `instance`.
fn running_on(
    cycle: Option<&Arc<Cycle>>,
    instance: NodeIdentity,
    guard: &Guard,
    marking: &Guard,
) -> Vec<usize> {
    entries_on(cycle, instance, guard)
        .chain(
            marking
                .iter()
                .filter(|entry| entry.1 == instance)
                .map(|entry| marking_id(entry.0)),
        )
        .collect()
}

/// The targets of `cycle` that `guard` holds for `instance`, as validation gets to one of them.
///
/// Validation only descends, so the entries for `instance` are the topmost. Among those, it left
/// everything outside the cycle before it got to the cycle. Where the instance contains itself,
/// entries can be missing here: [`InstanceKind`](crate::validator::InstanceKind) has the results
/// dropped once validation comes back to one.
fn entries_on<'g>(
    cycle: Option<&'g Arc<Cycle>>,
    instance: NodeIdentity,
    guard: &'g Guard,
) -> impl Iterator<Item = usize> + 'g {
    guard
        .iter()
        .rev()
        .take_while(move |entry| entry.1 == instance)
        .map(|entry| entry.0)
        .take_while(move |&target| is_on(cycle, target))
}

/// Whether the target `node_id` can make a difference to results on `cycle`.
pub(crate) fn is_on(cycle: Option<&Arc<Cycle>>, node_id: usize) -> bool {
    cycle.is_none_or(|cycle| cycle.0.binary_search(&node_id).is_ok())
}

/// A hash of `entries` that doesn't depend on their order.
fn entries_hash(entries: &[usize]) -> u64 {
    entries.iter().fold(0, |hash: u64, &entry| {
        let mut mixed = (entry as u64).wrapping_mul(0x9e37_79b9_7f4a_7c15);
        mixed ^= mixed >> 32;
        hash.wrapping_add(mixed.wrapping_mul(0xd6e8_feb8_6659_fd93))
    })
}

/// Sorts what `values` holds from `start` on and drops repeats.
fn sort_tail(values: &mut Vec<usize>, start: usize) {
    let mut tail = values.split_off(start);
    tail.sort_unstable();
    tail.dedup();
    values.append(&mut tail);
}

/// What tells a keyword collecting evaluated members apart from a `$ref` target in
/// [`InvertingResults`]: both are aligned addresses.
fn marking_id(validators_id: usize) -> usize {
    validators_id | 1
}
