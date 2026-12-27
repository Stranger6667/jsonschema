//! Results of `$ref` targets on cycles that stay on one instance.
//!
//! The cycle guard accepts a target entered again on its instance, so what a target on such a
//! cycle gives depends on the targets the guard holds for the instance.
use crate::hash::AHashMap;

use crate::NodeIdentity;

/// Visits to targets on cycles, on one instance, before the instance's walk keeps their results.
/// Few schemas come back to an instance more often, and keeping costs more than a visit.
pub(crate) const CYCLE_MIN_VISITS: u32 = 16;

/// Results of one target that every lookup compares with what runs on the instance. Further ones
/// are looked up by exactly what ran, as comparing them all costs more than the target.
const MAX_COMPARED_RESULTS: usize = 8;

/// Targets being validated with their instances, innermost last.
type Guard = [(usize, NodeIdentity)];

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

/// The results of every instance whose [`CycleWalk`] keeps them.
#[derive(Default)]
pub(crate) struct KeptCycleResults {
    /// Of the instances being walked, innermost last.
    running: Vec<CycleResults>,
    /// Of containers whose walk ended.
    ended: AHashMap<NodeIdentity, CycleResults>,
}

impl KeptCycleResults {
    /// Starts the results of `instance`, or takes up those its last walk left.
    pub(crate) fn start(&mut self, instance: NodeIdentity) {
        let results = self.ended.remove(&instance).unwrap_or_default();
        self.running.push(results);
    }

    /// `container` identifies the instance if it keeps its identity for the whole run.
    pub(crate) fn end(&mut self, container: Option<NodeIdentity>) {
        let results = self.running.pop().expect("the walk keeps its results");
        if let Some(container) = container {
            self.ended.insert(container, results);
        }
    }

    pub(crate) fn innermost(&mut self) -> &mut CycleResults {
        self.running.last_mut().expect("the walk keeps its results")
    }
}

/// The results of targets on one instance.
#[derive(Default)]
pub(crate) struct CycleResults {
    positive: PositiveResults,
    inverting: InvertingResults,
}

/// Results of targets on cycles where accepting more in one subschema never makes another accept
/// less.
///
/// They hold under the guard entries `is_valid` started with. There a target that rejects while
/// targets on the guard count as accepting rejects anywhere. One that accepts does so only if the
/// guarded targets it came back to accept too, so its result is dropped when one of them rejects.
#[derive(Default)]
struct PositiveResults {
    /// The number of each set of targets on the guard when `is_valid` started.
    starts: AHashMap<Box<[usize]>, usize>,
    running: Option<PositiveRun>,
    /// By target and start. An accepting target has the lowest guard entry it came back to.
    results: AHashMap<(usize, usize), Option<usize>>,
    /// The keys of accepting results that a guard entry still running can change, oldest first.
    provisional: Vec<(usize, usize)>,
    /// The lowest guard entry the target running came back to.
    lowest: usize,
}

/// An `is_valid` running on a positive cycle.
#[derive(Clone, Copy)]
struct PositiveRun {
    start: usize,
    /// The guard's length when it started.
    guard_len: usize,
}

/// The entry of an accepting target that came back to no guard entry.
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
    running: u32,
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

/// A target running without a kept result, which goes to [`CycleResults::keep`].
pub(crate) struct CycleTarget {
    node_id: usize,
    /// Whether the target's guard entry is on top.
    guarded: bool,
    run: TargetRun,
}

/// What the results held when a target started.
enum TargetRun {
    Positive {
        /// Whether the target's `is_valid` is the outermost one.
        outermost: bool,
        provisional: usize,
        outer_lowest: usize,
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
    /// The result of `node_id` on `instance` under `guard`, or the target to run. `marking` lists
    /// the keywords collecting evaluated members, with their instances.
    pub(crate) fn get(
        &mut self,
        node_id: usize,
        guarded: bool,
        inverting: bool,
        instance: NodeIdentity,
        guard: &Guard,
        marking: &Guard,
    ) -> Result<bool, CycleTarget> {
        let result = if inverting {
            let entries = running_on(instance, guard, marking);
            self.inverting
                .get(node_id, Outcome::IsValid, guarded, &entries)
        } else {
            self.positive.get(node_id, guarded, instance, guard)
        };
        result.map_err(|run| CycleTarget {
            node_id,
            guarded,
            run,
        })
    }

    /// Whether the errors path of `node_id` is known to report nothing, or the target to run.
    pub(crate) fn reports_nothing(
        &mut self,
        node_id: usize,
        guarded: bool,
        instance: NodeIdentity,
        guard: &Guard,
        marking: &Guard,
    ) -> Result<(), CycleTarget> {
        let entries = running_on(instance, guard, marking);
        self.inverting
            .get(node_id, Outcome::ReportsNothing, guarded, &entries)
            .map(|_| ())
            .map_err(|run| CycleTarget {
                node_id,
                guarded,
                run,
            })
    }

    /// Keeps the result of a target from [`Self::get`] or [`Self::reports_nothing`]; `guard_len` is
    /// the guard's length.
    pub(crate) fn keep(&mut self, target: &CycleTarget, accepts: bool, guard_len: usize) {
        match target.run {
            TargetRun::Positive {
                outermost,
                provisional,
                outer_lowest,
            } => {
                let own = target.guarded.then(|| guard_len - 1);
                self.positive
                    .keep(target.node_id, own, accepts, provisional, outer_lowest);
                if outermost {
                    self.positive.running = None;
                }
            }
            TargetRun::Inverting {
                outcome,
                entered,
                cut,
                exact,
            } => {
                self.inverting
                    .keep((target.node_id, outcome), exact, accepts, entered, cut);
                if target.guarded {
                    self.inverting.leave(target.node_id, cut, accepts);
                }
            }
        }
    }

    /// The guard accepted `node_id`, which it holds at `entry`.
    pub(crate) fn record_cut(&mut self, node_id: usize, entry: usize) {
        if let Some(run) = self.positive.running {
            if entry >= run.guard_len {
                self.positive.depend_on(entry);
            }
        }
        if self.inverting.running > 0 {
            self.inverting.cut.push(node_id);
        }
    }

    /// The result being computed depends on whether the keyword `validators_id` is collecting
    /// evaluated members, which it is on a `cycle`.
    pub(crate) fn record_marking(&mut self, validators_id: usize, cycle: bool) {
        if self.inverting.running == 0 {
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
        if self.inverting.running > 0 {
            // What came back to the keyword does so wherever the keyword starts again
            let ended = marking_id(validators_id);
            self.inverting.cut.retain(|&entry| entry != ended);
        }
    }
}

impl PositiveResults {
    fn get(
        &mut self,
        node_id: usize,
        guarded: bool,
        instance: NodeIdentity,
        guard: &Guard,
    ) -> Result<bool, TargetRun> {
        let outermost = self.running.is_none();
        let run = self.running.unwrap_or_else(|| {
            // The target's own entry makes no difference to its result: a target that accepts
            // where coming back to it counts as accepting accepts
            let guard_len = guard.len() - usize::from(guarded);
            let mut entries: Vec<usize> = entries_on(instance, &guard[..guard_len]).collect();
            entries.sort_unstable();
            let next = self.starts.len();
            self.lowest = NO_ENTRY;
            self.provisional.clear();
            PositiveRun {
                start: *self.starts.entry(entries.into()).or_insert(next),
                guard_len,
            }
        });
        if let Some(&accepting) = self.results.get(&(node_id, run.start)) {
            if let Some(lowest) = accepting {
                self.depend_on(lowest);
            }
            return Ok(accepting.is_some());
        }
        self.running = Some(run);
        Err(TargetRun::Positive {
            outermost,
            provisional: self.provisional.len(),
            outer_lowest: std::mem::replace(&mut self.lowest, NO_ENTRY),
        })
    }

    /// The target running depends on what a target with this lowest entry depends on.
    fn depend_on(&mut self, entry: usize) {
        self.lowest = self.lowest.min(entry);
    }

    /// `own` is the target's guard entry, `provisional` and `outer_lowest` are from when it started.
    fn keep(
        &mut self,
        node_id: usize,
        own: Option<usize>,
        accepts: bool,
        provisional: usize,
        outer_lowest: usize,
    ) {
        let run = self.running.expect("the target runs");
        let key = (node_id, run.start);
        if !accepts {
            if own.is_some() {
                for inner in self.provisional.drain(provisional..) {
                    self.results.remove(&inner);
                }
            }
            self.results.insert(key, None);
            self.lowest = outer_lowest;
            return;
        }
        let lowest = match own {
            Some(own) if self.lowest >= own => NO_ENTRY,
            _ => self.lowest,
        };
        if let Some(own) = own {
            // What came back to this target now depends on what the target itself does
            let mut kept = provisional;
            for index in provisional..self.provisional.len() {
                let inner = self.provisional[index];
                let entry = self
                    .results
                    .get_mut(&inner)
                    .and_then(Option::as_mut)
                    .expect("a provisional result accepts");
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
        if lowest != NO_ENTRY {
            self.provisional.push(key);
        }
        self.results.insert(key, Some(lowest));
        self.lowest = outer_lowest.min(lowest);
    }
}

impl InvertingResults {
    /// `entries` are the targets and keywords running on the instance.
    fn get(
        &mut self,
        node_id: usize,
        outcome: Outcome,
        guarded: bool,
        entries: &[usize],
    ) -> Result<bool, TargetRun> {
        if self.running == 0 {
            self.entered.clear();
            self.cut.clear();
        }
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
            self.running += 1;
            return Err(TargetRun::Inverting {
                outcome,
                entered,
                cut,
                exact,
            });
        };
        self.entered.extend_from_slice(&kept.entered);
        self.cut.extend_from_slice(&kept.cut);
        let accepts = kept.accepts;
        if guarded {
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
        self.running -= 1;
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

/// The targets and the keywords collecting evaluated members that run on `instance`.
fn running_on(instance: NodeIdentity, guard: &Guard, marking: &Guard) -> Vec<usize> {
    entries_on(instance, guard)
        .chain(
            marking
                .iter()
                .filter(|entry| entry.1 == instance)
                .map(|entry| marking_id(entry.0)),
        )
        .collect()
}

/// The targets `guard` holds for `instance`. Validation only descends, so they are the topmost.
fn entries_on(instance: NodeIdentity, guard: &Guard) -> impl Iterator<Item = usize> + '_ {
    guard
        .iter()
        .rev()
        .take_while(move |entry| entry.1 == instance)
        .map(|entry| entry.0)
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
