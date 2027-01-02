//! The compiled `Validator`, the `Validate` trait its keywords implement, and the per-call
//! `ValidationContext`.
use std::{collections::hash_map::Entry, mem::ManuallyDrop, sync::Arc};

use crate::{
    cycle_results::{
        is_on, AssumedResults, AssumedRun, Cycle, CycleTarget, CycleWalk, KeptCycleResults,
        Outcome, CYCLE_MIN_VISITS,
    },
    error::ErrorIterator,
    evaluation::{
        Annotations, ChildList, ErrorDescription, Evaluation, EvaluationArena, EvaluationNode,
        InstancePosition,
    },
    hash::{AHashMap, AHashSet, ProcessState},
    node::SchemaNode,
    paths::{KeywordLocation, LazyLocation, Location, RefTracker},
    regex::{RegexEngine, RegexError},
    unfinished_matches::{self, assume_each_outcome, MatchAssumptions, MatchSite},
    Draft, Json, Node, NodeIdentity, SerdeJson, ValidationError, ValidationOptions,
};
use referencing::Uri;
use serde_json::Value;

pub(crate) use crate::paths::LazyEvaluationPath;

#[derive(Default)]
struct EvaluationPathCache {
    prefix_identifiers: AHashMap<(usize, usize), usize>,
    paths: AHashMap<(usize, usize), Location>,
}

impl EvaluationPathCache {
    fn evaluation_path(&mut self, tracker: &RefTracker<'_>, location: &Location) -> Location {
        let prefix_identifier = self.prefix_identifier(tracker);
        let key = (prefix_identifier, location.as_ptr());
        match self.paths.entry(key) {
            Entry::Occupied(entry) => entry.get().clone(),
            Entry::Vacant(entry) => {
                let path = tracker.evaluation_path_with_prefix(tracker.prefix(), location);
                entry.insert(path.clone());
                path
            }
        }
    }

    fn prefix_identifier(&mut self, tracker: &RefTracker<'_>) -> usize {
        if let Some(identifier) = tracker.cached_prefix_identifier() {
            return identifier;
        }
        let parent_identifier = tracker
            .parent()
            .map_or(0, |parent| self.prefix_identifier(parent));
        let key = (parent_identifier, tracker.location().as_ptr());
        let next_identifier = self.prefix_identifiers.len() + 1;
        let identifier = match self.prefix_identifiers.entry(key) {
            Entry::Occupied(entry) => *entry.get(),
            Entry::Vacant(entry) => {
                entry.insert(next_identifier);
                next_identifier
            }
        };
        tracker.cache_prefix_identifier(identifier);
        identifier
    }
}

/// The lower of two entries of `marking`, each counted from 1 with 0 for none.
#[inline]
fn lowest_mark(left: u32, right: u32) -> u32 {
    left.wrapping_sub(1)
        .min(right.wrapping_sub(1))
        .wrapping_add(1)
}

/// What a run takes the instance for, where representations let a value contain itself.
///
/// In a tree, validation comes back to a `$ref` target it has not left only through a reference
/// cycle that stays on one instance, which the schema tells before any run. A run takes the
/// instance for a tree until it does come back and finds that the value contains itself.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum InstanceKind {
    #[default]
    Tree,
    /// This run took it for a tree and found a value that contains itself. Its outcome is dropped,
    /// and everything left in it accepts.
    NotTree,
    /// Results depend on the values validation is inside of.
    ContainsItself,
}

/// Validation state for cycle detection and memoization.
#[derive(Default)]
pub struct ValidationContext {
    validating: Vec<(usize, NodeIdentity)>,
    /// Stack of (validators, instance) pairs currently collecting evaluated properties/items,
    /// used to break cycles from self-referential `$dynamicRef`/`$recursiveRef` under
    /// `unevaluatedProperties`/`unevaluatedItems`.
    marking: Vec<(usize, NodeIdentity)>,
    /// Lazy-initialized cache for recursive schema validation; kept out of `lazy` because every
    /// `$ref` visit reads it.
    is_valid_cache: Option<AHashMap<(usize, NodeIdentity), bool>>,
    /// Visits to `$ref` targets so far; a visit's share of it decides whether its result is cached.
    ref_visits: u32,
    /// The lowest entry of `marking`, counted from 1, that the innermost visit to a `$ref` target
    /// assumed to be accepted, or 0.
    assumed_mark: u32,
    /// See [`Self::assumed_validity`].
    was_cut_short: bool,
    instance_kind: InstanceKind,
    evaluation_path_calls: u32,
    /// The walk of the instance that `$ref` targets on a cycle run on.
    cycle: CycleWalk,
    /// Instance location of the node being evaluated; only the `evaluate` path sets it.
    instance_location: Option<InstancePosition>,
    /// State most `is_valid` and `validate` calls never create, behind one pointer: each call
    /// creates and drops a context, and dropping an empty one is a single check.
    lazy: Lazy,
    /// Outcomes this run assumes for regex matches the engine could not finish; boxed and only
    /// created once one is reached, so validation without them holds a single null pointer.
    matches: Option<Box<MatchAssumptions>>,
}

#[cfg(all(target_arch = "x86_64", target_pointer_width = "64"))]
const _: () = assert!(std::mem::size_of::<ValidationContext>() == 152);

/// A visit to a `$ref` target, from [`ValidationContext::start_ref_visit`] to
/// [`ValidationContext::cache_result`].
#[derive(Clone, Copy)]
pub(crate) struct RefVisit {
    visits: u32,
    outer_assumed_mark: u32,
}

/// A visit to a `$ref` target on a container that contains itself or is in such a value, from
/// [`ValidationContext::start_assumed`] to [`ValidationContext::end_assumed`].
#[derive(Clone, Copy)]
pub(crate) struct AssumedVisit {
    run: AssumedRun,
    outer_assumed_mark: u32,
}

/// What [`ValidationContext::end_assumed`] keeps the result of a target under.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) struct AssumedKey {
    pub(crate) node_id: usize,
    pub(crate) instance: NodeIdentity,
    /// The targets on the guard that change what this one evaluates, from
    /// [`ValidationContext::entered_targets`], or 0.
    pub(crate) entered: usize,
}

/// What a `$ref` target's results for one instance are kept under.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum MemoKey {
    /// A container, for the whole run.
    Container(NodeIdentity),
    /// A scalar, by the number [`ScalarScopes`] gave it.
    Scalar(u64),
}

impl MemoKey {
    /// The key of a container; scalars have one only inside a [`MemoScope`].
    #[inline]
    pub(crate) fn container<F: Json>(instance: &F::Node<'_>) -> Option<MemoKey> {
        instance.container_identity().map(MemoKey::Container)
    }
}

/// Bytes [`ScalarScopes`] holds after which it forgets its scalars.
const SCALARS_CAPACITY: usize = 1 << 22;

/// A scalar with kept results.
#[derive(Clone)]
pub(crate) struct KeptScalar {
    value: Arc<Value>,
    number: u64,
}

impl KeptScalar {
    /// The scalar's number if `instance`, which has its identity, still holds its value. Scalars
    /// built during the run, such as property names, reuse one address for different values.
    pub(crate) fn number_of<F: Json>(&self, instance: &F::Node<'_>) -> Option<u64> {
        let unchanged = match &*self.value {
            Value::String(text) => instance.as_string().as_deref() == Some(text),
            // As written: `1` and `1.0` differ in Draft 4
            value => *instance.to_value() == *value,
        };
        unchanged.then_some(self.number)
    }
}

/// What is known of an identity that an outermost walk was on.
enum SeenScalar {
    /// One walk got results. Most scalars see no other, so nothing outlives it.
    Once,
    /// The results of later walks are kept.
    Kept(KeptScalar),
    /// It was on different values, so results kept for one would rarely serve again.
    Reused,
}

/// The scalars that the outermost walks of kept `$ref` targets running are on, and those that have
/// kept results. Nothing here reads an instance: that can run code which validates again.
///
/// Nodes alive at once never share an identity, so while the outermost walk on a scalar runs,
/// every walk on its identity is on it.
#[derive(Default)]
pub(crate) struct ScalarScopes {
    open: Vec<OpenScalar>,
    numbered: u64,
    seen: AHashMap<NodeIdentity, SeenScalar>,
    /// Bytes `seen` holds.
    held: usize,
}

/// A scalar that a walk runs on.
#[derive(Clone, Copy)]
pub(crate) struct OpenScalar {
    identity: NodeIdentity,
    number: u64,
    has_results: bool,
}

impl ScalarScopes {
    /// The key of the results of the scalar that the innermost walk is on, if that is `identity`.
    #[inline]
    pub(crate) fn running(&self, identity: NodeIdentity) -> Option<MemoKey> {
        self.open
            .last()
            .filter(|scalar| scalar.identity == identity)
            .map(|scalar| MemoKey::Scalar(scalar.number))
    }

    #[inline]
    pub(crate) fn has_seen(&self) -> bool {
        !self.seen.is_empty()
    }

    /// The scalar with kept results that `identity` was last seen on.
    pub(crate) fn kept(&self, identity: NodeIdentity) -> Option<&KeptScalar> {
        match self.seen.get(&identity)? {
            SeenScalar::Kept(scalar) => Some(scalar),
            SeenScalar::Once | SeenScalar::Reused => None,
        }
    }

    /// The number of `instance`, which has `identity`, if it has kept results.
    #[inline(never)]
    fn kept_number<F: Json>(&self, identity: NodeIdentity, instance: &F::Node<'_>) -> Option<u64> {
        self.kept(identity)?.number_of::<F>(instance)
    }

    /// Whether later walks on `identity` find the results kept under `key`.
    fn keeps(&self, identity: NodeIdentity, key: MemoKey) -> bool {
        self.kept(identity)
            .is_some_and(|scalar| MemoKey::Scalar(scalar.number) == key)
    }

    /// Starts the outermost walk on a scalar, which ends with [`Self::end`]. `number` is the one
    /// it has from an earlier walk.
    #[inline]
    pub(crate) fn start(&mut self, identity: NodeIdentity, number: Option<u64>) -> MemoKey {
        let number = number.unwrap_or_else(|| self.next_number());
        self.open.push(OpenScalar {
            identity,
            number,
            has_results: false,
        });
        MemoKey::Scalar(number)
    }

    #[inline]
    fn next_number(&mut self) -> u64 {
        self.numbered += 1;
        self.numbered
    }

    /// A result was kept for the scalar of the innermost walk.
    pub(crate) fn record_result(&mut self) {
        self.open
            .last_mut()
            .expect("a walk on a scalar runs")
            .has_results = true;
    }

    /// Ends the innermost walk. Returns its scalar if it got results.
    #[inline]
    pub(crate) fn end(&mut self) -> Option<OpenScalar> {
        self.open.pop().filter(|scalar| scalar.has_results)
    }

    /// Whether the results of `scalar`, whose walk ended, are kept from here on, with
    /// [`Self::keep`].
    pub(crate) fn comes_back(&mut self, scalar: OpenScalar) -> bool {
        if self.held >= SCALARS_CAPACITY {
            self.forget();
        }
        match self.seen.entry(scalar.identity) {
            Entry::Vacant(entry) => {
                entry.insert(SeenScalar::Once);
                self.held += std::mem::size_of::<(NodeIdentity, SeenScalar)>();
                false
            }
            Entry::Occupied(mut entry) => match entry.get() {
                SeenScalar::Once => true,
                SeenScalar::Kept(kept) => {
                    if kept.number != scalar.number {
                        entry.insert(SeenScalar::Reused);
                    }
                    false
                }
                SeenScalar::Reused => false,
            },
        }
    }

    pub(crate) fn keep(&mut self, scalar: OpenScalar, value: Value) {
        self.held += std::mem::size_of::<Value>();
        if let Value::String(text) = &value {
            self.held += text.len();
        }
        self.seen.insert(
            scalar.identity,
            SeenScalar::Kept(KeptScalar {
                value: Arc::new(value),
                number: scalar.number,
            }),
        );
    }

    fn forget(&mut self) {
        self.seen.clear();
        self.held = 0;
    }

    /// Drops what the previous run left.
    #[cfg(feature = "macros")]
    #[inline]
    pub(crate) fn clear(&mut self) {
        self.open.clear();
        if !self.seen.is_empty() {
            self.forget();
        }
    }
}

/// The key of a walk of a kept `$ref` target, until [`ValidationContext::end_memo_scope`].
#[derive(Clone, Copy)]
pub(crate) struct MemoScope {
    pub(crate) key: Option<MemoKey>,
    opened: bool,
}

impl MemoScope {
    /// Has no key for a scalar, which [`ValidationContext::start_scalar_scope`] is for.
    #[inline]
    pub(crate) fn container<F: Json>(instance: &F::Node<'_>) -> MemoScope {
        MemoScope {
            key: MemoKey::container::<F>(instance),
            opened: false,
        }
    }
}

/// Checks for the state inline when dropped: the drop glue of a plain `Option<Box<_>>` is an
/// out-of-line call even when there is nothing to free.
#[derive(Default)]
struct Lazy(ManuallyDrop<Option<Box<LazyState>>>);

impl Drop for Lazy {
    #[inline]
    fn drop(&mut self) {
        if let Some(state) = self.0.take() {
            release(state);
        }
    }
}

#[cold]
fn release(state: Box<LazyState>) {
    drop(state);
}

#[derive(Default)]
struct LazyState {
    /// Cache for ECMA regex transformation results during format "regex" validation.
    regex_validity_cache: Option<AHashMap<String, bool>>,
    evaluation_path_cache: Option<EvaluationPathCache>,
    /// Holds every node of the tree the `evaluate` path builds.
    arena: EvaluationArena,
    /// Cycle-guard entries per instance, for representations whose nodes can repeat on their own
    /// path: from when the guard outgrows `SCANNED_GUARD_ENTRIES` until it shrinks to
    /// `DROP_COUNTS_AT_ENTRIES`.
    guarded_instances: Option<AHashMap<NodeIdentity, u32>>,
    cycle_results: KeptCycleResults,
    /// `$ref` targets and containers for which `validate` and `iter_errors` report nothing.
    reports_nothing: Option<AHashSet<(usize, MemoKey)>>,
    /// `is_valid_cache` for scalars, by the number of each.
    scalar_results: Option<AHashMap<(usize, u64), bool>>,
    scalar_scopes: ScalarScopes,
    /// Only created once validation comes back to a container it is checking.
    returns: Option<Box<Returns>>,
}

/// What a run knows about the containers of an instance that may contain itself.
#[derive(Default)]
struct Returns {
    /// Containers with no value in them that contains itself.
    trees: AHashSet<NodeIdentity>,
    /// Results for containers where [`InstanceKind::ContainsItself`], by `$ref` target.
    assumed_results: AssumedResults<AssumedKey>,
    /// The number of each set of targets that was on the guard for one instance.
    entered: AHashMap<Box<[usize]>, usize>,
}

/// Whether `instance` or a value in it contains itself. Otherwise `trees` gets every container
/// in it.
pub(crate) fn contains_itself<F: Json>(
    instance: &F::Node<'_>,
    trees: &mut AHashSet<NodeIdentity>,
) -> bool {
    enum Step<N> {
        Enter(N),
        Leave(NodeIdentity),
    }
    let mut entered = AHashSet::default();
    let mut containers = Vec::new();
    let mut steps = vec![Step::Enter(instance.clone())];
    while let Some(step) = steps.pop() {
        match step {
            Step::Enter(node) => {
                let Some(identity) = node.identity().filter(|node| !trees.contains(node)) else {
                    continue;
                };
                if !entered.insert(identity) {
                    return true;
                }
                steps.push(Step::Leave(identity));
                node.push_containers(&mut containers);
                steps.extend(containers.drain(..).map(Step::Enter));
            }
            Step::Leave(identity) => {
                entered.remove(&identity);
                trees.insert(identity);
            }
        }
    }
    false
}

/// Runs `run` in the fresh `ctx`, and again if the instance turns out not to be a tree.
#[allow(clippy::inline_always)]
#[inline(always)]
fn run_in<F: Json, T>(
    ctx: &mut ValidationContext,
    mut run: impl FnMut(&mut ValidationContext) -> T,
) -> T {
    if F::ACYCLIC {
        return run(ctx);
    }
    let assumes_matches = ctx.matches.is_some();
    let result = run(ctx);
    if ctx.instance_kind == InstanceKind::Tree {
        return result;
    }
    F::forget_errors();
    *ctx = ValidationContext {
        instance_kind: InstanceKind::ContainsItself,
        matches: ctx.matches.take().filter(|_| assumes_matches),
        ..ValidationContext::default()
    };
    run(ctx)
}

/// Runs `run` in a fresh context that assumes the outcomes in `matches`.
#[inline]
fn in_context<F: Json, T>(
    matches: &mut Option<Box<MatchAssumptions>>,
    run: impl FnMut(&mut ValidationContext) -> T,
) -> T {
    let mut ctx = ValidationContext {
        matches: matches.take(),
        ..ValidationContext::default()
    };
    let result = run_in::<F, _>(&mut ctx, run);
    *matches = ctx.matches.take();
    result
}

/// A result is only cached when validating it visited this many targets.
///
/// Cheaper results cost less to recompute than to store, and a subtree that is validated again and
/// again reaches the threshold within a few levels, so repeated work stays bounded.
pub(crate) const MEMO_MIN_VISITS: u32 = 16;

/// Evaluation paths are only cached once this many have been built.
///
/// Small evaluations show little path reuse, so below this threshold the map costs more than it saves.
pub(crate) const EVALUATION_PATH_CACHE_THRESHOLD: u32 = 4096;

/// Cycle-guard entries scanned before per-instance counts replace the scan, where nodes can repeat
/// on their own path.
///
/// On Python instances the counts cost more than the scan up to 64 entries and less from 128.
const SCANNED_GUARD_ENTRIES: usize = 64;

/// Counts outlive the scan until the guard shrinks to this many entries, so each rebuild is paid
/// for by the entries pushed since the previous one.
const DROP_COUNTS_AT_ENTRIES: usize = SCANNED_GUARD_ENTRIES / 2;

impl ValidationContext {
    pub(crate) fn new() -> Self {
        Self::default()
    }

    /// Whether `regex` matches `subject`; `site` reports a match the engine cannot finish.
    #[inline]
    pub(crate) fn is_match<R: RegexEngine>(
        &mut self,
        regex: &R,
        subject: &str,
        site: impl FnOnce() -> MatchSite,
    ) -> bool {
        if self.matches.is_some() {
            return self.is_match_under_assumptions(regex, subject, site);
        }
        match regex.is_match(subject) {
            Ok(matches) => matches,
            Err(error) => self.unfinished_match(subject, error, site),
        }
    }

    /// [`Self::is_match`] once a run reached an unfinished match: a match a run could not finish
    /// skips the engine, which would only fail again.
    #[cold]
    fn is_match_under_assumptions<R: RegexEngine>(
        &mut self,
        regex: &R,
        subject: &str,
        site: impl FnOnce() -> MatchSite,
    ) -> bool {
        let matches = self
            .matches
            .as_mut()
            .expect("the caller checked for assumptions");
        if let Some(pattern) = regex
            .pattern()
            .filter(|pattern| matches.is_unfinished(pattern, subject))
        {
            return matches.resolve_unfinished(pattern, subject, site);
        }
        match regex.is_match(subject) {
            Ok(matches) => matches,
            Err(error) => matches.resolve(subject, error, site),
        }
    }

    #[cold]
    fn unfinished_match(
        &mut self,
        subject: &str,
        error: impl RegexError,
        site: impl FnOnce() -> MatchSite,
    ) -> bool {
        self.matches
            .get_or_insert_with(Box::default)
            .resolve(subject, error, site)
    }

    /// The outcomes this run assumes, once one reached an unfinished match.
    #[inline]
    pub(crate) fn matches(&mut self) -> Option<&mut MatchAssumptions> {
        self.matches.as_deref_mut()
    }

    #[inline]
    fn lazy(&mut self) -> &mut LazyState {
        if self.lazy.0.is_none() {
            self.create_lazy();
        }
        self.lazy.0.as_mut().expect("created above")
    }

    #[cold]
    #[inline(never)]
    fn create_lazy(&mut self) {
        *self.lazy.0 = Some(Box::default());
    }

    /// Holds every node of the tree the `evaluate` path builds.
    #[inline]
    pub(crate) fn arena(&mut self) -> &mut EvaluationArena {
        &mut self.lazy().arena
    }

    #[inline]
    pub(crate) fn enter_instance_location(
        &mut self,
        position: InstancePosition,
    ) -> Option<InstancePosition> {
        self.instance_location.replace(position)
    }

    #[inline]
    pub(crate) fn leave_instance_location(&mut self, previous: Option<InstancePosition>) {
        self.instance_location = previous;
    }

    /// The position of `location`, rendered now since its parent position is not known.
    pub(crate) fn instance_position(&mut self, location: &LazyLocation) -> InstancePosition {
        if location.parent().is_none() {
            return InstancePosition::ROOT;
        }
        self.arena().rendered_position(location.into())
    }

    /// The position being evaluated: a keyword runs inside its schema node's evaluation, which
    /// records it.
    pub(crate) fn current_instance_position(&self) -> InstancePosition {
        self.instance_location
            .expect("keywords are evaluated inside their schema node")
    }

    /// The position one segment below the one being evaluated, rendered only when read.
    pub(crate) fn instance_position_below(&mut self, location: &LazyLocation) -> InstancePosition {
        match self.instance_location {
            Some(parent) => self.arena().position_below(parent, location.segment()),
            None => self.instance_position(location),
        }
    }

    /// Returns `true` if cycle detected. `None` identity disables cycle tracking for this node.
    #[inline]
    pub(crate) fn enter<F: Json>(
        &mut self,
        node_id: usize,
        instance_identity: Option<NodeIdentity>,
    ) -> bool {
        let Some(identity) = instance_identity else {
            return false;
        };
        let key = (node_id, identity);
        if F::ACYCLIC {
            // Validation only descends, so the entries for this instance are the topmost.
            let mut entries = self.validating.iter().rev();
            if let Some(&(entered, instance)) = entries.next() {
                if instance == identity {
                    if entered == node_id {
                        return true;
                    }
                    if entries
                        .take_while(|entry| entry.1 == identity)
                        .any(|entry| entry.0 == node_id)
                    {
                        return true;
                    }
                }
            }
            self.validating.push(key);
            return false;
        }
        if self.instance_kind == InstanceKind::NotTree {
            return true;
        }
        if self.validating.len() > SCANNED_GUARD_ENTRIES
            || (self.validating.len() > DROP_COUNTS_AT_ENTRIES && self.has_guard_counts())
        {
            return self.enter_counted(key);
        }
        if self.validating.contains(&key) {
            return true;
        }
        self.validating.push(key);
        if self.validating.len() > SCANNED_GUARD_ENTRIES {
            self.count_guarded_instances();
        }
        false
    }

    /// How many entries on top of the guard hold `key`'s instance, or `None` if one of them is
    /// `key` itself.
    ///
    /// Validation only descends, so the entries for an instance being validated are the topmost.
    #[inline]
    fn topmost_entries(&self, key: (usize, NodeIdentity)) -> Option<u32> {
        let mut topmost = 0;
        for &entered in self.validating.iter().rev() {
            if entered.1 != key.1 {
                break;
            }
            if entered == key {
                return None;
            }
            topmost += 1;
        }
        Some(topmost)
    }

    #[inline]
    fn has_guard_counts(&self) -> bool {
        self.lazy
            .0
            .as_ref()
            .is_some_and(|state| state.guarded_instances.is_some())
    }

    fn guarded_instances(&mut self) -> &mut AHashMap<NodeIdentity, u32> {
        self.lazy()
            .guarded_instances
            .as_mut()
            .expect("counted past the scan")
    }

    /// [`Self::enter`] once the guard is counted, where nodes can repeat on their own path.
    #[cold]
    #[inline(never)]
    fn enter_counted(&mut self, key: (usize, NodeIdentity)) -> bool {
        let Some(topmost) = self.topmost_entries(key) else {
            return true;
        };
        // The instance can also sit deeper on its own path, as in a self-referencing list.
        let deeper = self
            .guarded_instances()
            .get(&key.1)
            .is_some_and(|&count| count > topmost);
        if deeper && self.validating.contains(&key) {
            return true;
        }
        *self.guarded_instances().entry(key.1).or_insert(0) += 1;
        self.validating.push(key);
        false
    }

    #[cold]
    #[inline(never)]
    fn count_guarded_instances(&mut self) {
        let mut counts =
            AHashMap::with_capacity_and_hasher(self.validating.len(), ProcessState::default());
        for &(_, identity) in &self.validating {
            *counts.entry(identity).or_insert(0) += 1;
        }
        self.lazy().guarded_instances = Some(counts);
    }

    #[inline]
    pub(crate) fn exit<F: Json>(
        &mut self,
        node_id: usize,
        instance_identity: Option<NodeIdentity>,
    ) {
        let Some(identity) = instance_identity else {
            return;
        };
        let popped = self.validating.pop();
        debug_assert_eq!(
            popped,
            Some((node_id, identity)),
            "ValidationContext::exit called out of order"
        );
        if !F::ACYCLIC && self.validating.len() >= DROP_COUNTS_AT_ENTRIES && self.has_guard_counts()
        {
            self.exit_counted(identity);
        }
    }

    #[cold]
    #[inline(never)]
    fn exit_counted(&mut self, identity: NodeIdentity) {
        if self.validating.len() == DROP_COUNTS_AT_ENTRIES {
            self.lazy().guarded_instances = None;
        } else if let Entry::Occupied(mut count) = self.guarded_instances().entry(identity) {
            if *count.get() == 1 {
                count.remove();
            } else {
                *count.get_mut() -= 1;
            }
        }
    }

    fn returns(&mut self) -> &mut Returns {
        self.lazy().returns.get_or_insert_default()
    }

    /// Whether the run takes the instance for a tree.
    #[inline]
    pub(crate) fn is_on_tree<F: Json>(&self) -> bool {
        F::ACYCLIC || self.instance_kind == InstanceKind::Tree
    }

    /// Validation came back to `instance` before it was through with it. Looks for a value that
    /// contains itself the first time a run does.
    #[cold]
    #[inline(never)]
    fn come_back_to<F: Json>(&mut self, instance: &F::Node<'_>) {
        if self.instance_kind == InstanceKind::Tree
            && instance.container_identity().is_some()
            && contains_itself::<F>(instance, &mut self.returns().trees)
        {
            self.instance_kind = InstanceKind::NotTree;
        }
    }

    /// The number of the set of targets on `cycle` that the guard holds for `instance`.
    pub(crate) fn entered_targets(
        &mut self,
        cycle: Option<&Arc<Cycle>>,
        instance: NodeIdentity,
    ) -> usize {
        let mut targets: Vec<usize> = self
            .validating
            .iter()
            .filter(|&&(target, on)| on == instance && is_on(cycle, target))
            .map(|&(target, _)| target)
            .collect();
        targets.sort_unstable();
        let entered = &mut self.returns().entered;
        let next = entered.len();
        *entered.entry(targets.into()).or_insert(next)
    }

    /// The kept result of a target on a container, where the value contains itself.
    pub(crate) fn assumed_result(&mut self, key: AssumedKey) -> Option<bool> {
        if self.instance_kind == InstanceKind::NotTree {
            return Some(true);
        }
        self.returns().assumed_results.get(key)
    }

    /// Starts a target [`Self::assumed_result`] has no accepting result for.
    pub(crate) fn start_assumed(&mut self) -> AssumedVisit {
        AssumedVisit {
            run: self.returns().assumed_results.start(),
            outer_assumed_mark: std::mem::take(&mut self.assumed_mark),
        }
    }

    /// Ends `visit`, keeping its result under `key`. `guarded` tells whether the target's guard
    /// entry is on top.
    pub(crate) fn end_assumed(
        &mut self,
        visit: AssumedVisit,
        key: Option<AssumedKey>,
        guarded: bool,
        accepts: bool,
    ) {
        let own = guarded.then(|| self.validating.len() - 1);
        let assumed_mark = self.assumed_mark;
        self.assumed_mark = lowest_mark(visit.outer_assumed_mark, assumed_mark);
        let key = key.filter(|_| assumed_mark == 0);
        self.returns()
            .assumed_results
            .keep(key, own, accepts, accepts, visit.run);
    }

    /// Whether validation came back to a schema on an instance it was checking, which it then
    /// assumes to be valid.
    #[inline]
    pub(crate) fn assumed_validity(&self) -> bool {
        self.was_cut_short || self.assumed_mark != 0
    }

    /// Returns `true` if this `(validators, instance)` pair is already being marked (cycle).
    #[inline]
    pub(crate) fn enter_marking<F: Json>(
        &mut self,
        validators_id: usize,
        instance: &F::Node<'_>,
    ) -> bool {
        let Some(identity) = instance.identity() else {
            return false;
        };
        let key = (validators_id, identity);
        let entry = self.marking.iter().position(|&entry| entry == key);
        self.record_marking(validators_id, identity, entry.is_some());
        let Some(entry) = entry else {
            self.marking.push(key);
            return false;
        };
        self.was_cut_short = true;
        if !F::ACYCLIC {
            self.come_back_to::<F>(instance);
            if self.instance_kind == InstanceKind::ContainsItself {
                self.assume_entry(entry);
            }
        }
        true
    }

    #[inline]
    fn record_marking(&mut self, validators_id: usize, identity: NodeIdentity, cycle: bool) {
        if self.cycle.keeps_results() {
            self.keep_marking(validators_id, identity, cycle);
        }
    }

    #[inline(never)]
    fn keep_marking(&mut self, validators_id: usize, identity: NodeIdentity, cycle: bool) {
        if self.cycle.instance == identity {
            self.lazy()
                .cycle_results
                .innermost()
                .record_marking(validators_id, cycle);
        }
    }

    #[inline(never)]
    fn keep_marking_end(&mut self, validators_id: usize, identity: NodeIdentity) {
        if self.cycle.instance == identity {
            self.lazy()
                .cycle_results
                .innermost()
                .end_marking(validators_id);
        }
    }

    /// Whether what `validators_id` evaluates in the instance is being marked. The result of the
    /// walk around this then assumes that it accepts the instance.
    #[inline]
    pub(crate) fn assume_marking<F: Json>(
        &mut self,
        validators_id: usize,
        instance: &F::Node<'_>,
    ) -> bool {
        (!self.marking.is_empty() || self.cycle.keeps_results())
            && self.assume_mark::<F>(validators_id, instance)
    }

    fn assume_mark<F: Json>(&mut self, validators_id: usize, instance: &F::Node<'_>) -> bool {
        let Some(identity) = instance.identity() else {
            return false;
        };
        let Some(index) = self
            .marking
            .iter()
            .position(|&entry| entry == (validators_id, identity))
        else {
            // The keyword accepts the instance wherever it is being marked
            self.record_marking(validators_id, identity, false);
            return false;
        };
        if !F::ACYCLIC {
            self.come_back_to::<F>(instance);
        }
        self.assume_entry(index);
        self.record_marking(validators_id, identity, true);
        true
    }

    /// The result being computed depends on `marking` holding its entry at `index`.
    fn assume_entry(&mut self, index: usize) {
        let mark = u32::try_from(index + 1).expect("marks nest fewer than u32::MAX deep");
        self.assumed_mark = lowest_mark(self.assumed_mark, mark);
    }

    #[inline]
    pub(crate) fn exit_marking(&mut self) {
        let (validators_id, identity) = self.marking.pop().expect("a keyword is collecting");
        if self.cycle.keeps_results() {
            self.keep_marking_end(validators_id, identity);
        }
        if self.assumed_mark as usize > self.marking.len() {
            self.assumed_mark = 0;
        }
    }

    /// The key a scalar's results are kept under while a kept target walks it; the scope ends with
    /// [`Self::end_memo_scope`].
    #[inline]
    pub(crate) fn start_scalar_scope<F: Json>(&mut self, instance: &F::Node<'_>) -> MemoScope {
        let Some(identity) = instance.identity() else {
            return MemoScope {
                key: None,
                opened: false,
            };
        };
        let scopes = &mut self.lazy().scalar_scopes;
        if let Some(key) = scopes.running(identity) {
            return MemoScope {
                key: Some(key),
                opened: false,
            };
        }
        let number = if scopes.has_seen() {
            scopes.kept_number::<F>(identity, instance)
        } else {
            None
        };
        MemoScope {
            key: Some(scopes.start(identity, number)),
            opened: true,
        }
    }

    #[inline]
    pub(crate) fn end_memo_scope<F: Json>(&mut self, scope: MemoScope, instance: &F::Node<'_>) {
        if scope.opened {
            self.end_scalar_scope::<F>(instance);
        }
    }

    #[inline]
    fn end_scalar_scope<F: Json>(&mut self, instance: &F::Node<'_>) {
        if let Some(scalar) = self.lazy().scalar_scopes.end() {
            self.keep_scalar::<F>(scalar, instance);
        }
    }

    #[inline(never)]
    fn keep_scalar<F: Json>(&mut self, scalar: OpenScalar, instance: &F::Node<'_>) {
        let scopes = &mut self.lazy().scalar_scopes;
        if scopes.comes_back(scalar) {
            scopes.keep(scalar, instance.to_value().into_owned());
        }
    }

    // With `#[inline]` alone it stays a call on the `$ref` cycle path.
    #[allow(clippy::inline_always)]
    #[inline(always)]
    pub(crate) fn get_cached_result(&self, node_id: usize, key: Option<MemoKey>) -> Option<bool> {
        match key? {
            MemoKey::Container(identity) => {
                let cache = self.is_valid_cache.as_ref()?;
                cache.get(&(node_id, identity)).copied()
            }
            MemoKey::Scalar(number) => self.cached_scalar_result(node_id, number),
        }
    }

    #[inline(never)]
    fn cached_scalar_result(&self, node_id: usize, number: u64) -> Option<bool> {
        let state = self.lazy.0.as_ref()?;
        state
            .scalar_results
            .as_ref()?
            .get(&(node_id, number))
            .copied()
    }

    /// Starts the walk of `instance` through targets on cycles, unless it runs already. The walk
    /// it interrupts goes to [`Self::end_cycle_walk`].
    #[inline]
    pub(crate) fn start_cycle_walk(&mut self, instance: NodeIdentity) -> Option<CycleWalk> {
        if self.cycle.is_on(instance) {
            return None;
        }
        let walk = CycleWalk {
            instance,
            visits: 1,
        };
        Some(std::mem::replace(&mut self.cycle, walk))
    }

    #[inline]
    pub(crate) fn end_cycle_walk(&mut self, interrupted: CycleWalk) {
        if self.cycle.keeps_results() {
            self.lazy().cycle_results.end();
        }
        self.cycle = interrupted;
    }

    /// Counts a visit to a target on a cycle if the walk of `instance` runs and is too short for
    /// kept results.
    #[inline]
    pub(crate) fn is_short_revisit(&mut self, instance: Option<NodeIdentity>) -> bool {
        let short = (1..CYCLE_MIN_VISITS).contains(&self.cycle.visits)
            && instance == Some(self.cycle.instance);
        if short {
            self.cycle.visits += 1;
            self.ref_visits = self.ref_visits.wrapping_add(1);
        }
        short
    }

    /// Counts a visit to a target past those [`Self::is_short_revisit`] counts, from which on the
    /// walk keeps results.
    #[inline]
    pub(crate) fn revisit_cycle<F: Json>(&mut self, instance: &F::Node<'_>) {
        if self.cycle.visits == CYCLE_MIN_VISITS {
            self.cycle.visits += 1;
            self.start_cycle_results::<F>(instance);
        }
    }

    /// Whether the walk that just started on `instance` takes up the results an earlier walk left
    /// for a scalar. It then keeps its own from the first visit on.
    #[inline]
    pub(crate) fn resume_scalar_walk<F: Json>(&mut self, instance: &F::Node<'_>) -> bool {
        // A container can have the address of an earlier scalar
        instance.container_identity().is_none() && self.resume_kept_scalar::<F>(instance)
    }

    #[inline(never)]
    fn resume_kept_scalar<F: Json>(&mut self, instance: &F::Node<'_>) -> bool {
        let identity = self.cycle.instance;
        let state = self.lazy();
        let resumes = state
            .scalar_scopes
            .kept_number::<F>(identity, instance)
            .is_some_and(|number| state.cycle_results.resume_scalar(number));
        if resumes {
            self.cycle.visits = CYCLE_MIN_VISITS + 1;
        }
        resumes
    }

    #[inline(never)]
    fn start_cycle_results<F: Json>(&mut self, instance: &F::Node<'_>) {
        let key = MemoKey::container::<F>(instance).or_else(|| self.scalar_walk_key::<F>(instance));
        self.lazy().cycle_results.start(key);
    }

    /// The key of the running walk's results if they outlive it.
    #[inline(never)]
    fn scalar_walk_key<F: Json>(&mut self, instance: &F::Node<'_>) -> Option<MemoKey> {
        let scope = self.start_scalar_scope::<F>(instance);
        self.lazy().scalar_scopes.record_result();
        self.end_memo_scope::<F>(scope, instance);
        let identity = self.cycle.instance;
        scope
            .key
            .filter(|&key| self.lazy().scalar_scopes.keeps(identity, key))
    }

    /// Whether a keyword is collecting the evaluated members of `instance`.
    #[inline]
    pub(crate) fn is_marking(&self, instance: NodeIdentity) -> bool {
        self.marking.iter().any(|entry| entry.1 == instance)
    }

    /// The guard cut short a target entered again on `instance`.
    #[inline]
    pub(crate) fn record_cut<F: Json>(&mut self, node_id: usize, instance: &F::Node<'_>) {
        if !F::ACYCLIC {
            self.come_back_to::<F>(instance);
            if self.instance_kind != InstanceKind::Tree {
                self.record_assumed_cut(node_id, instance.identity());
            }
        }
        if self.cycle.keeps_results()
            && self.instance_kind != InstanceKind::NotTree
            && instance.identity() == Some(self.cycle.instance)
        {
            self.record_kept_cut(node_id);
        }
    }

    #[inline(never)]
    fn record_assumed_cut(&mut self, node_id: usize, instance: Option<NodeIdentity>) {
        self.was_cut_short = true;
        let entry = self
            .validating
            .iter()
            .position(|&(entered, on)| entered == node_id && Some(on) == instance);
        if let Some(entry) = entry {
            self.returns().assumed_results.depend_on(entry);
        }
    }

    #[inline(never)]
    fn record_kept_cut(&mut self, node_id: usize) {
        let entry = self
            .validating
            .iter()
            .rposition(|&entered| entered == (node_id, self.cycle.instance))
            .expect("the guard holds the target");
        self.lazy()
            .cycle_results
            .innermost()
            .record_cut(node_id, entry);
    }

    /// The kept `outcome` of `target` on the instance of the running walk. Without one the target
    /// has to run and give [`Self::keep_cycle_result`] its result.
    pub(crate) fn kept_cycle_result(
        &mut self,
        target: CycleTarget<'_>,
        outcome: Outcome,
    ) -> Option<bool> {
        let state = self.lazy.0.as_mut().expect("the walk keeps its results");
        state.cycle_results.innermost().get(
            target,
            outcome,
            self.cycle.instance,
            &self.validating,
            &self.marking,
        )
    }

    /// Keeps the result of the innermost target [`Self::kept_cycle_result`] had none for.
    pub(crate) fn keep_cycle_result(&mut self, accepts: bool) {
        let guard_len = self.validating.len();
        self.lazy()
            .cycle_results
            .innermost()
            .keep(accepts, guard_len);
    }

    /// Counts a visit to a `$ref` target, returning the count before it.
    #[inline]
    pub(crate) fn count_ref_visit(&mut self) -> u32 {
        let visits = self.ref_visits;
        self.ref_visits = visits.wrapping_add(1);
        visits
    }

    /// Starts an `is_valid` visit to a `$ref` target, which goes to [`Self::cache_result`].
    #[inline]
    pub(crate) fn start_ref_visit(&mut self) -> RefVisit {
        let visits = self.count_ref_visit();
        RefVisit {
            visits,
            outer_assumed_mark: std::mem::take(&mut self.assumed_mark),
        }
    }

    #[allow(clippy::inline_always)]
    #[inline(always)]
    pub(crate) fn cache_result(
        &mut self,
        node_id: usize,
        key: Option<MemoKey>,
        result: bool,
        visit: RefVisit,
    ) {
        let assumed_mark = self.assumed_mark;
        self.assumed_mark = lowest_mark(visit.outer_assumed_mark, assumed_mark);
        let Some(key) = key else {
            return;
        };
        if assumed_mark != 0 || self.ref_visits.wrapping_sub(visit.visits) < MEMO_MIN_VISITS {
            return;
        }
        match key {
            MemoKey::Container(identity) => {
                self.is_valid_cache
                    .get_or_insert_with(AHashMap::default)
                    .insert((node_id, identity), result);
            }
            MemoKey::Scalar(number) => self.cache_scalar_result(node_id, number, result),
        }
    }

    #[inline(never)]
    fn cache_scalar_result(&mut self, node_id: usize, number: u64, result: bool) {
        let state = self.lazy();
        state.scalar_scopes.record_result();
        state
            .scalar_results
            .get_or_insert_with(AHashMap::default)
            .insert((node_id, number), result);
    }

    /// Whether an earlier errors-path visit of `node_id` reported nothing for the instance.
    #[inline]
    pub(crate) fn reports_nothing(&self, node_id: usize, key: MemoKey) -> bool {
        self.lazy
            .0
            .as_ref()
            .and_then(|state| state.reports_nothing.as_ref())
            .is_some_and(|targets| targets.contains(&(node_id, key)))
    }

    /// Records that the errors-path visit of `node_id` that [`Self::count_ref_visit`] returned
    /// `visits` for reported nothing.
    #[inline]
    pub(crate) fn record_nothing_reported(&mut self, node_id: usize, key: MemoKey, visits: u32) {
        if self.ref_visits.wrapping_sub(visits) >= MEMO_MIN_VISITS {
            self.keep_nothing_reported(node_id, key);
        }
    }

    #[inline(never)]
    fn keep_nothing_reported(&mut self, node_id: usize, key: MemoKey) {
        let state = self.lazy();
        if matches!(key, MemoKey::Scalar(_)) {
            state.scalar_scopes.record_result();
        }
        state
            .reports_nothing
            .get_or_insert_with(AHashSet::default)
            .insert((node_id, key));
    }

    /// Evaluation path for `location` under `tracker`, cached across instance nodes.
    ///
    /// Keying on addresses is sound because none of them can be freed and reused mid-run: keyword
    /// locations live in the compiled schema, and a `$ref` keyword's location belongs to one
    /// validator, which fixes the target below it.
    pub(crate) fn evaluation_path(
        &mut self,
        tracker: &RefTracker<'_>,
        location: &Location,
    ) -> Location {
        self.evaluation_path_calls = self.evaluation_path_calls.saturating_add(1);
        if self.evaluation_path_calls < EVALUATION_PATH_CACHE_THRESHOLD {
            return tracker.evaluation_path_with_prefix(tracker.prefix(), location);
        }
        self.lazy()
            .evaluation_path_cache
            .get_or_insert_with(EvaluationPathCache::default)
            .evaluation_path(tracker, location)
    }

    /// Whether `pattern` is a valid regex as `check` reads it. One validator always passes the
    /// same `check`.
    pub(crate) fn is_valid_regex(
        &mut self,
        pattern: &str,
        check: impl FnOnce(&str) -> bool,
    ) -> bool {
        if let Some(cache) = self
            .lazy
            .0
            .as_ref()
            .and_then(|lazy| lazy.regex_validity_cache.as_ref())
        {
            if let Some(&result) = cache.get(pattern) {
                return result;
            }
        }
        let result = check(pattern);
        self.lazy()
            .regex_validity_cache
            .get_or_insert_with(AHashMap::default)
            .insert(pattern.to_owned(), result);
        result
    }
}

/// A compiled validator: a predicate over an instance that also reports errors and output units.
///
/// `is_valid` returns whether the instance is valid, `validate` returns the first error,
/// `collect_errors` every error, and `evaluate` the output units with their annotations.
///
/// If you are implementing `Validate` it is often sufficient to implement `validate` and
/// `is_valid`. `evaluate` is only necessary for validators which compose other validators.
pub(crate) trait Validate<F: Json = SerdeJson>: Send + Sync {
    fn collect_errors<'i>(
        &self,
        instance: &F::Node<'i>,
        location: &LazyLocation,
        tracker: Option<&RefTracker>,
        ctx: &mut ValidationContext,
        errors: &mut Vec<ValidationError<'i>>,
    ) {
        if let Err(error) = self.validate(instance, location, tracker, ctx) {
            errors.push(error);
        }
    }

    fn is_valid(&self, instance: &F::Node<'_>, ctx: &mut ValidationContext) -> bool;

    fn validate<'i>(
        &self,
        instance: &F::Node<'i>,
        location: &LazyLocation,
        tracker: Option<&RefTracker>,
        ctx: &mut ValidationContext,
    ) -> Result<(), ValidationError<'i>>;

    /// `evaluate`, where the caller has already rendered this instance position.
    ///
    /// Rendering a JSON Pointer walks the whole location chain, and every schema node at one
    /// instance position renders the same one. Implementors that stay at that position should
    /// forward `instance_location` instead of rebuilding it.
    fn evaluate_with_location(
        &self,
        instance: &F::Node<'_>,
        location: &LazyLocation,
        instance_location: InstancePosition,
        tracker: Option<&RefTracker>,
        ctx: &mut ValidationContext,
    ) -> EvaluationResult {
        let _ = instance_location;
        self.evaluate(instance, location, tracker, ctx)
    }

    fn evaluate(
        &self,
        instance: &F::Node<'_>,
        _location: &LazyLocation,
        _tracker: Option<&RefTracker>,
        ctx: &mut ValidationContext,
    ) -> EvaluationResult {
        let mut collected = Vec::new();
        // An `ErrorDescription` keeps only the keyword and the message, which depend on the error
        // kind and the instance alone, so collecting at the root renders no paths.
        self.collect_errors(instance, &LazyLocation::new(), None, ctx, &mut collected);
        let errors: Vec<ErrorDescription> = collected
            .iter()
            .map(ErrorDescription::from_validation_error)
            .collect();
        if errors.is_empty() {
            EvaluationResult::valid_empty()
        } else {
            EvaluationResult::invalid_empty(errors)
        }
    }

    /// Returns the canonical location for this validator's schemaLocation output.
    ///
    /// Per JSON Schema spec, schemaLocation "MUST NOT include by-reference applicators
    /// such as `$ref` or `$dynamicRef`". For most validators, the keyword location is the
    /// canonical location, so this returns `None` by default.
    ///
    /// `RefValidator` and similar by-reference validators override this to return
    /// the target schema's location within its resource (e.g., `/$defs/item` instead of
    /// `/properties/foo/$ref`), together with its absolute URI when the resource has one.
    fn canonical_location(&self) -> Option<(&Location, Option<&Arc<Uri<String>>>)> {
        None
    }

    /// Whether `is_valid` gives the result for this keyword alone. `false` when it lets through
    /// instances a sibling keyword always rejects, so it cannot stand in for `validate`.
    fn is_valid_alone(&self) -> bool {
        true
    }

    /// The output units of the keywords this validator checks, its own included, in priority
    /// order; returns whether any of them fails.
    fn evaluate_units(
        &self,
        _instance: &F::Node<'_>,
        _location: &LazyLocation,
        _instance_location: InstancePosition,
        _tracker: Option<&RefTracker>,
        _ctx: &mut ValidationContext,
        _children: &mut ChildList,
    ) -> bool {
        false
    }

    /// The types this validator accepts when all it checks is `type`.
    fn accepted_types(&self) -> Option<crate::types::JsonTypeSet> {
        None
    }

    /// Every set of `oneOf` or `anyOf` branches that run together on some object; `None` when
    /// they all run on every object.
    fn object_candidates(&self) -> Option<Vec<&[usize]>> {
        None
    }

    /// The compiled target when this validator is a `$ref` that owns it.
    fn owned_ref_target(&self) -> Option<&crate::node::SchemaNode<F>> {
        None
    }

    /// This validator as a compiled node, for `owned_ref_target`.
    fn as_owned_node(&self) -> Option<&crate::node::SchemaNode<F>> {
        None
    }

    /// Adds what this validator checks to `part` when it checks nothing but an object's members,
    /// so `allOf` can check such branches in one pass over the object.
    fn collect_object_part<'a>(
        &'a self,
        part: &mut crate::keywords::all_of::ObjectPart<'a, F>,
    ) -> bool {
        let _ = part;
        false
    }
}

/// `evaluate` for a keyword that asserts on the instance alone and annotates nothing: a valid
/// instance skips building errors.
pub(crate) fn evaluate_assertion<F: Json, V: Validate<F>>(
    validator: &V,
    instance: &F::Node<'_>,
    ctx: &mut ValidationContext,
) -> EvaluationResult {
    if validator.is_valid(instance, ctx) {
        return EvaluationResult::valid_empty();
    }
    // The description depends on the error kind and the instance alone; see `Validate::evaluate`.
    match validator.validate(instance, &LazyLocation::new(), None, ctx) {
        Ok(()) => EvaluationResult::valid_empty(),
        Err(error) => {
            EvaluationResult::invalid_empty(vec![ErrorDescription::from_validation_error(&error)])
        }
    }
}

/// The result of evaluating a validator, without the locations its node adds.
#[derive(PartialEq)]
pub(crate) enum EvaluationResult {
    Valid {
        /// Annotations produced by this validator
        annotations: Option<Annotations>,
        children: ChildList,
    },
    Invalid {
        /// Errors which caused this schema to be invalid
        errors: Vec<ErrorDescription>,
        children: ChildList,
        /// Potential annotations that should be reported as dropped on failure
        annotations: Option<Annotations>,
    },
}

impl EvaluationResult {
    pub(crate) fn valid_empty() -> EvaluationResult {
        EvaluationResult::Valid {
            annotations: None,
            children: ChildList::default(),
        }
    }

    pub(crate) fn invalid_empty(errors: Vec<ErrorDescription>) -> EvaluationResult {
        EvaluationResult::Invalid {
            errors,
            children: ChildList::default(),
            annotations: None,
        }
    }

    /// Sets the annotation; an invalid result reports it as dropped.
    pub(crate) fn annotate(&mut self, new_annotations: Annotations) {
        match self {
            Self::Valid { annotations, .. } | Self::Invalid { annotations, .. } => {
                *annotations = Some(new_annotations);
            }
        }
    }

    pub(crate) fn from_children(children: ChildList) -> EvaluationResult {
        if children.all_valid() {
            EvaluationResult::Valid {
                annotations: None,
                children,
            }
        } else {
            EvaluationResult::Invalid {
                errors: Vec::new(),
                children,
                annotations: None,
            }
        }
    }
}

impl EvaluationResult {
    pub(crate) fn from_node(arena: &mut EvaluationArena, node: EvaluationNode) -> Self {
        let valid = node.valid;
        let children = ChildList::of(arena, node);
        if valid {
            EvaluationResult::Valid {
                annotations: None,
                children,
            }
        } else {
            EvaluationResult::Invalid {
                errors: Vec::new(),
                children,
                annotations: None,
            }
        }
    }
}

/// A compiled JSON Schema validator.
pub struct Validator<F: Json = SerdeJson> {
    pub(crate) root: SchemaNode<F>,
    /// `$ref` targets compiled off the call stack. Owning them here drops a long `$ref` chain
    /// one target at a time; `root` drops first, so each target is released from this list.
    pub(crate) targets: Vec<SchemaNode<F>>,
    /// The nodes of every validator of the [`ValidatorMap`] this one belongs to, the latest
    /// compiled validator first. A `$ref` in one of them may point at a node another one compiled
    /// without owning it; dropped last, the list releases those nodes one at a time too.
    pub(crate) map_nodes: Option<Arc<[SchemaNode<F>]>>,
    pub(crate) draft: Draft,
}

impl<F: Json> Clone for Validator<F> {
    fn clone(&self) -> Self {
        Self {
            root: self.root.clone(),
            targets: self.targets.clone(),
            map_nodes: self.map_nodes.clone(),
            draft: self.draft,
        }
    }
}

impl<F: Json> std::fmt::Debug for Validator<F> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Validator")
            .field("root", &self.root)
            .field("draft", &self.draft)
            .finish_non_exhaustive()
    }
}

impl Validator<SerdeJson> {
    /// Create a default [`ValidationOptions`] for configuring JSON Schema validation.
    ///
    /// Use this to set the draft version and other validation parameters.
    ///
    /// # Example
    ///
    /// ```rust
    /// # use jsonschema::Draft;
    /// # let schema = serde_json::json!({});
    /// let validator = jsonschema::options()
    ///     .with_draft(Draft::Draft7)
    ///     .build(&schema);
    /// ```
    #[must_use]
    pub fn options<'i>() -> ValidationOptions<'i> {
        ValidationOptions::default()
    }
    /// Create a default [`ValidationOptions`] configured for async validation.
    ///
    /// Use this to set the draft version and other validation parameters when working
    /// with schemas that require async reference resolution.
    ///
    /// # Example
    ///
    /// ```rust
    /// # use serde_json::json;
    /// # use jsonschema::Draft;
    /// # async fn example() -> Result<(), Box<dyn std::error::Error>> {
    /// let schema = json!({
    ///     "$ref": "https://example.com/schema.json"
    /// });
    ///
    /// let validator = jsonschema::async_options()
    ///     .with_draft(Draft::Draft202012)
    ///     .build(&schema)
    ///     .await?;
    /// # Ok(())
    /// # }
    /// ```
    ///
    /// For sync validation, use [`options()`](crate::options()) instead.
    #[cfg(feature = "resolve-async")]
    #[must_use]
    pub fn async_options<'i>(
    ) -> ValidationOptions<'i, std::sync::Arc<dyn referencing::AsyncRetrieve>> {
        ValidationOptions::default()
    }
    /// Create a validator using the default options.
    ///
    /// # Errors
    ///
    /// Returns an error if the provided `schema` is invalid for the selected draft or references cannot be resolved.
    pub fn new(schema: &Value) -> Result<Validator, ValidationError<'static>> {
        Self::options().build(schema)
    }
    /// Create a validator using the default async options.
    #[cfg(feature = "resolve-async")]
    ///
    /// # Errors
    ///
    /// Returns an error if the provided `schema` is invalid for the selected draft or references cannot be resolved.
    pub async fn async_new(schema: &Value) -> Result<Validator, ValidationError<'static>> {
        Self::async_options().build(schema).await
    }
}

// `F::Node` is a borrow handle (`&Value` for `serde_json`); taking it by value keeps the serde
// call ergonomics (`&Value`, not `&&Value`) across every representation.
#[allow(clippy::needless_pass_by_value)]
impl<F: Json> Validator<F> {
    /// Validate `instance` and return the first error, if any.
    ///
    /// # Errors
    ///
    /// Returns the first [`ValidationError`] describing why `instance` does not satisfy the schema.
    #[inline]
    pub fn validate<'i>(&self, instance: F::Node<'i>) -> Result<(), ValidationError<'i>> {
        let mut ctx = ValidationContext::new();
        let entry = self.entry();
        let result = run_in::<F, _>(&mut ctx, |ctx| {
            self.root
                .validate(&instance, &LazyLocation::new(), entry.as_ref(), ctx)
        });
        match ctx.matches {
            None => result,
            Some(first) => self
                .errors_under_every_outcome(&instance, *first)
                .into_iter()
                .next()
                .map_or(Ok(()), Err),
        }
    }
    /// Run validation against `instance` and return an iterator over [`ValidationError`] in the error case.
    #[inline]
    #[must_use]
    pub fn iter_errors<'i>(&'i self, instance: F::Node<'i>) -> ErrorIterator<'i> {
        let mut ctx = ValidationContext::new();
        let entry = self.entry();
        let mut errors = run_in::<F, _>(&mut ctx, |ctx| {
            let mut errors = Vec::new();
            self.root.collect_errors(
                &instance,
                &LazyLocation::new(),
                entry.as_ref(),
                ctx,
                &mut errors,
            );
            errors
        });
        if let Some(first) = ctx.matches {
            errors = self.errors_under_every_outcome(&instance, *first);
        }
        ErrorIterator::from_iterator(errors.into_iter())
    }
    /// Whether `instance` is valid; builds no errors, so it is cheaper than
    /// [`Validator::validate`].
    #[must_use]
    #[inline]
    pub fn is_valid(&self, instance: F::Node<'_>) -> bool {
        let mut ctx = ValidationContext::new();
        let valid = run_in::<F, _>(&mut ctx, |ctx| self.root.is_valid(&instance, ctx));
        match ctx.matches {
            None => valid,
            Some(first) => self.valid_under_every_outcome(&instance, *first),
        }
    }

    #[cold]
    fn valid_under_every_outcome(&self, instance: &F::Node<'_>, first: MatchAssumptions) -> bool {
        unfinished_matches::validity(assume_each_outcome(
            |matches| in_context::<F, _>(matches, |ctx| self.root.is_valid(instance, ctx)),
            first,
        ))
    }

    #[cold]
    fn errors_under_every_outcome<'i>(
        &self,
        instance: &F::Node<'i>,
        first: MatchAssumptions,
    ) -> Vec<ValidationError<'i>> {
        let entry = self.entry();
        let outcomes = assume_each_outcome(
            |matches| {
                in_context::<F, _>(matches, |ctx| {
                    let mut errors = Vec::new();
                    self.root.collect_errors(
                        instance,
                        &LazyLocation::new(),
                        entry.as_ref(),
                        ctx,
                        &mut errors,
                    );
                    errors
                })
            },
            first,
        );
        unfinished_matches::errors(outcomes, || {
            self.root
                .false_schema_error(instance, &LazyLocation::new(), entry.as_ref())
        })
    }
    /// Evaluate the schema and expose structured output formats.
    #[must_use]
    #[inline]
    pub fn evaluate(&self, instance: F::Node<'_>) -> Evaluation {
        let mut ctx = ValidationContext::new();
        let entry = self.entry();
        let root = run_in::<F, _>(&mut ctx, |ctx| {
            self.root
                .evaluate_instance(&instance, &LazyLocation::new(), entry.as_ref(), ctx)
        });
        match ctx.matches.take() {
            None => {
                let arena = ctx.arena();
                let root = arena.push(root);
                Evaluation::new(std::mem::take(arena), root)
            }
            // What the instance evaluates to depends on the unfinished matches; only the errors
            // shared by every outcome are known.
            Some(first) => Self::evaluation_from_errors(
                self.root.formatted_location(),
                &self.errors_under_every_outcome(&instance, *first),
            ),
        }
    }

    /// A root at `root_location` with one child per error and no annotations.
    #[cold]
    pub(crate) fn evaluation_from_errors(
        root_location: Arc<str>,
        errors: &[ValidationError<'_>],
    ) -> Evaluation {
        let mut arena = EvaluationArena::default();
        let root = arena.rendered_position(Location::new());
        if errors.is_empty() {
            return Evaluation::with_root(
                arena,
                EvaluationNode::valid(
                    Location::new(),
                    None,
                    root_location,
                    root,
                    None,
                    ChildList::default(),
                ),
            );
        }
        let mut children = ChildList::default();
        for error in errors {
            let position = arena.rendered_position(error.instance_path().clone());
            children.push(
                &mut arena,
                EvaluationNode::invalid(
                    error.evaluation_path().clone(),
                    None,
                    crate::evaluation::format_keyword_location(
                        error.schema_path(),
                        error.absolute_keyword_location_uri(),
                    ),
                    position,
                    None,
                    vec![ErrorDescription::from_validation_error(error)],
                    ChildList::default(),
                ),
            );
        }
        Evaluation::with_root(
            arena,
            EvaluationNode::invalid(
                Location::new(),
                None,
                root_location,
                root,
                None,
                Vec::new(),
                children,
            ),
        )
    }
    /// The `$ref` a validator for a subschema below the document root stands for, so its
    /// evaluation paths start at that subschema.
    #[inline]
    fn entry(&self) -> Option<RefTracker<'_>> {
        let location = self.root.location();
        (!location.is_empty()).then(|| RefTracker::new(KeywordLocation::empty(), location, None))
    }
    /// The [`Draft`] this validator applies: the one set via `with_draft`, else the one `$schema`
    /// declares, else the default.
    #[must_use]
    pub fn draft(&self) -> Draft {
        self.draft
    }
}

/// A map of compiled JSON Schema validators keyed by URI-fragment JSON pointers.
///
/// Built via [`ValidationOptions::build_map`] or the [`validator_map_for`](crate::validator_map_for)
/// convenience function.
///
/// Each key is a URI-fragment JSON pointer (e.g. `"#"`, `"#/$defs/User"`).
/// The root schema is always present under the key `"#"`.
///
/// A validator below the root validates as a `$ref` from the root to its pointer: its errors
/// report schema locations in the document, such as `/$defs/User/required`, and evaluation paths
/// from the subschema, such as `/required`.
pub struct ValidatorMap<F: Json = SerdeJson> {
    pub(crate) validators: AHashMap<String, Validator<F>>,
}

impl<F: Json> std::fmt::Debug for ValidatorMap<F> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ValidatorMap")
            .field("validators", &self.validators)
            .finish()
    }
}

impl<F: Json> ValidatorMap<F> {
    /// Returns the validator for the given URI-fragment pointer, or `None` if not found.
    #[must_use]
    pub fn get(&self, pointer: &str) -> Option<&Validator<F>> {
        self.validators.get(pointer)
    }

    /// Returns `true` if the map contains a validator for the given pointer.
    #[must_use]
    pub fn contains_key(&self, pointer: &str) -> bool {
        self.validators.contains_key(pointer)
    }

    /// Returns an iterator over all URI-fragment pointers in the map.
    pub fn keys(&self) -> impl Iterator<Item = &str> {
        self.validators.keys().map(String::as_str)
    }

    /// Returns the number of compiled subschema validators in the map.
    #[must_use]
    pub fn len(&self) -> usize {
        self.validators.len()
    }

    /// Returns `true` if the map contains no validators.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.validators.is_empty()
    }
}

impl<F: Json> std::ops::Index<&str> for ValidatorMap<F> {
    type Output = Validator<F>;

    /// # Panics
    ///
    /// Panics if the pointer is not found in the map.
    fn index(&self, pointer: &str) -> &Validator<F> {
        self.validators
            .get(pointer)
            .unwrap_or_else(|| panic!("JSON pointer '{pointer}' not found in ValidatorMap"))
    }
}

#[cfg(test)]
mod tests {
    use crate::{
        canonical, error::ValidationError, keywords::custom::Keyword, paths::Location,
        tests_util::before_and_at_thread_exit, Draft, PatternOptions, PatternSyntax, Validator,
        ValidatorMap,
    };
    #[cfg(feature = "jsonb")]
    use crate::{json::jsonb::take_pending_error, json::Jsonb};
    use fancy_regex::Regex;
    #[cfg(feature = "jsonb")]
    use jsonschema_value::jsonb::encode::{encode, encode_nested_arrays};
    use jsonschema_value::num_cmp::NumCmp;
    use serde_json::{json, Map, Value};
    use std::sync::LazyLock;
    use test_case::test_case;

    #[test_case(&json!({"properties": {"a": {"type": "string"}}}), json!({"a": 1}) ; "nested error")]
    #[test_case(&json!({"propertyNames": {"minLength": 2}}), json!({"a": 1}) ; "property names")]
    #[test_case(&json!({"format": "regex"}), json!("(?<=a)b") ; "regex format")]
    #[test_case(&json!({"$defs": {"known": {"properties": {"a": true}}}, "$ref": "#/$defs/known", "unevaluatedProperties": false}), json!({"a": 1, "b": 1}) ; "unevaluated properties")]
    #[test_case(&json!({"$defs": {"known": {"prefixItems": [true]}}, "$ref": "#/$defs/known", "unevaluatedItems": false}), json!([1, 2]) ; "unevaluated items")]
    #[cfg_attr(target_arch = "wasm32", ignore = "wasm targets have no threads")]
    fn results_at_thread_exit(schema: &Value, instance: Value) {
        let validator = crate::options()
            .with_pattern_options(PatternOptions::regex().syntax(PatternSyntax::Engine))
            .should_validate_formats(true)
            .build(schema)
            .expect("valid schema");
        let report = move || {
            let error_report = |error: &ValidationError<'_>| {
                json!([
                    error.to_string(),
                    error.schema_path().as_str(),
                    error.instance_path().as_str()
                ])
            };
            let errors: Vec<_> = validator.iter_errors(&instance).collect();
            json!([
                validator.is_valid(&instance),
                validator
                    .validate(&instance)
                    .err()
                    .as_ref()
                    .map(error_report),
                errors.iter().map(error_report).collect::<Vec<_>>(),
                validator.evaluate(&instance).hierarchical(),
            ])
        };
        let expected = report();
        assert_eq!(expected[0], json!(false));
        assert_eq!(
            before_and_at_thread_exit(report),
            [expected.clone(), expected]
        );
    }

    #[test_case(json!({"allOf": [true, {"properties": {"a": true}}]}), json!({"$schema": "https://json-schema.org/draft/2020-12/schema"}) ; "accepts everything")]
    #[test_case(json!({"allOf": [false, {"type": "string"}]}), json!({"$schema": "https://json-schema.org/draft/2020-12/schema", "not": {}}) ; "rejects everything")]
    #[cfg_attr(target_arch = "wasm32", ignore = "wasm targets have no threads")]
    fn canonicalize_at_thread_exit(schema: Value, expected: Value) {
        let canonicalize = move || {
            canonical::options()
                .canonicalize(&schema)
                .expect("canonicalizes")
                .to_json_schema()
        };
        assert_eq!(
            before_and_at_thread_exit(canonicalize),
            [expected.clone(), expected]
        );
    }

    #[cfg(feature = "jsonb")]
    #[test]
    #[cfg_attr(target_arch = "wasm32", ignore = "wasm targets have no threads")]
    fn jsonb_results_at_thread_exit() {
        let validator = crate::options_for::<Jsonb>()
            .build(&json!({"type": "object", "propertyNames": {"minLength": 2}}))
            .expect("valid schema");
        let report = move || {
            let instance = encode(&json!({"a": 1}));
            let nested = encode_nested_arrays(200);
            let error = validator
                .validate(Jsonb::root(&nested))
                .expect_err("an array is not an object");
            let _ = error.instance();
            (
                validator.is_valid(Jsonb::root(&instance)),
                take_pending_error(),
            )
        };
        let expected = (
            false,
            Some("Exceeded maximum nesting depth (128)".to_owned()),
        );
        assert_eq!(
            before_and_at_thread_exit(report),
            [expected.clone(), expected]
        );
    }

    #[test]
    fn evaluation_paths_match_across_cache_threshold() {
        // Large enough that early paths are built directly and later ones come from the cache.
        const ELEMENTS: usize = 5000;

        let schema = json!({
            "type": "array",
            "items": {"$ref": "#/$defs/entry"},
            "$defs": {
                "entry": {
                    "type": "object",
                    "properties": {"value": {"$ref": "#/$defs/leaf"}}
                },
                "leaf": {"type": "integer"}
            }
        });
        let validator = crate::validator_for(&schema).expect("Valid schema");
        let instance = Value::Array((0..ELEMENTS).map(|_| json!({"value": "no"})).collect());

        let evaluation = validator.evaluate(&instance);
        let list = serde_json::to_value(evaluation.list()).expect("Serializable");
        let failures: Vec<_> = list["details"]
            .as_array()
            .expect("`details` is an array")
            .iter()
            .filter(|unit| unit.get("errors").is_some())
            .collect();

        assert_eq!(failures.len(), ELEMENTS);
        for (idx, unit) in failures.iter().enumerate() {
            assert_eq!(
                unit["evaluationPath"],
                "/items/$ref/properties/value/$ref/type"
            );
            assert_eq!(unit["instanceLocation"], format!("/{idx}/value"));
            assert_eq!(unit["schemaLocation"], "/$defs/leaf/type");
        }
    }

    // Two `$ref`s to one target keep their own evaluation paths past the cache threshold.
    #[test]
    fn cached_evaluation_paths_keep_each_reference() {
        const ELEMENTS: usize = 5000;

        let schema = json!({
            "items": {"properties": {"a": {"$ref": "#/$defs/leaf"}, "b": {"$ref": "#/$defs/leaf"}}},
            "$defs": {"leaf": {"type": "integer"}}
        });
        let validator = crate::validator_for(&schema).expect("Valid schema");
        let instance = Value::Array(
            (0..ELEMENTS)
                .map(|_| json!({"a": "no", "b": "no"}))
                .collect(),
        );

        let list =
            serde_json::to_value(validator.evaluate(&instance).list()).expect("Serializable");
        let paths: Vec<Value> = list["details"]
            .as_array()
            .expect("`details` is an array")
            .iter()
            .filter(|unit| unit.get("errors").is_some())
            .map(|unit| unit["evaluationPath"].clone())
            .collect();
        let expected: Vec<Value> = (0..ELEMENTS)
            .flat_map(|_| {
                [
                    json!("/items/properties/a/$ref/type"),
                    json!("/items/properties/b/$ref/type"),
                ]
            })
            .collect();
        assert_eq!(paths, expected);
    }

    #[test]
    fn debug_shows_root_and_draft() {
        let validator = crate::validator_for(&json!(true)).expect("Valid schema");
        assert_eq!(
            format!("{validator:?}"),
            r#"Validator { root: SchemaNode { inner: SchemaNodeInner { validators: Boolean, .. }, location: Location(""), .. }, draft: Draft202012, .. }"#
        );
    }

    fn schema_declaring(uri: Option<&str>) -> Value {
        match uri {
            Some(uri) => json!({"$schema": uri, "type": "string"}),
            None => json!({"type": "string"}),
        }
    }

    #[test_case(None, None, Draft::Draft202012; "no schema default")]
    #[test_case(Some("http://json-schema.org/draft-04/schema#"), None, Draft::Draft4; "draft 4")]
    #[test_case(Some("http://json-schema.org/draft-06/schema#"), None, Draft::Draft6; "draft 6")]
    #[test_case(Some("http://json-schema.org/draft-07/schema#"), None, Draft::Draft7; "draft 7")]
    #[test_case(Some("https://json-schema.org/draft/2019-09/schema"), None, Draft::Draft201909; "draft 2019-09")]
    #[test_case(Some("https://json-schema.org/draft/2020-12/schema"), None, Draft::Draft202012; "draft 2020-12")]
    #[test_case(Some("https://json-schema.org/schema"), None, Draft::Draft202012; "version-less")]
    #[test_case(None, Some(Draft::Draft4), Draft::Draft4; "no schema explicit draft 4")]
    #[test_case(Some("http://json-schema.org/draft-04/schema#"), Some(Draft::Draft4), Draft::Draft4; "explicit draft 4 matching")]
    #[test_case(Some("http://json-schema.org/draft-07/schema#"), Some(Draft::Draft4), Draft::Draft4; "explicit draft 4 over draft 7")]
    #[test_case(Some("http://json-schema.org/draft-04/schema#"), Some(Draft::Draft202012), Draft::Draft202012; "explicit draft 2020-12 over draft 4")]
    #[test_case(Some("https://json-schema.org/draft/2020-12/schema"), Some(Draft::Draft6), Draft::Draft6; "explicit draft 6 over draft 2020-12")]
    fn reports_draft_used_to_validate(uri: Option<&str>, explicit: Option<Draft>, expected: Draft) {
        let schema = schema_declaring(uri);
        let mut options = crate::options();
        if let Some(draft) = explicit {
            options = options.with_draft(draft);
        }
        let validator = options.build(&schema).expect("Valid schema");
        let map = options.build_map(&schema).expect("Valid schema");
        let root = map.get("#").expect("Root is present");
        assert_eq!([validator.draft(), root.draft()], [expected; 2]);
    }

    #[test]
    fn validator_for_reports_declared_draft() {
        let schema = schema_declaring(Some("http://json-schema.org/draft-04/schema#"));
        let validator = crate::validator_for(&schema).expect("Valid schema");
        assert_eq!(validator.draft(), Draft::Draft4);
    }

    #[test]
    fn draft_constructors_report_their_draft() {
        let schema = schema_declaring(Some("https://json-schema.org/draft/2020-12/schema"));
        let drafts = [
            crate::draft4::new(&schema).expect("Valid schema").draft(),
            crate::draft6::new(&schema).expect("Valid schema").draft(),
            crate::draft7::new(&schema).expect("Valid schema").draft(),
            crate::draft201909::new(&schema)
                .expect("Valid schema")
                .draft(),
            crate::draft202012::new(&schema)
                .expect("Valid schema")
                .draft(),
        ];
        assert_eq!(
            drafts,
            [
                Draft::Draft4,
                Draft::Draft6,
                Draft::Draft7,
                Draft::Draft201909,
                Draft::Draft202012
            ]
        );
    }

    #[test]
    fn meta_validators_report_their_draft() {
        let drafts = [
            crate::draft4::meta::validator().draft(),
            crate::draft6::meta::validator().draft(),
            crate::draft7::meta::validator().draft(),
            crate::draft201909::meta::validator().draft(),
            crate::draft202012::meta::validator().draft(),
        ];
        assert_eq!(
            drafts,
            [
                Draft::Draft4,
                Draft::Draft6,
                Draft::Draft7,
                Draft::Draft201909,
                Draft::Draft202012
            ]
        );
    }

    #[test]
    fn custom_meta_schema_reports_the_draft_it_builds_on() {
        let meta_schema = crate::Resource::from_contents(json!({
            "$id": "https://example.com/meta",
            "$schema": "http://json-schema.org/draft-07/schema#",
            "type": "object"
        }));
        let registry = crate::Registry::new()
            .add("https://example.com/meta", meta_schema)
            .expect("Valid resource")
            .prepare()
            .expect("Valid registry");
        let schema = schema_declaring(Some("https://example.com/meta"));
        let validator = crate::options()
            .with_registry(&registry)
            .build(&schema)
            .expect("Valid schema");
        assert_eq!(validator.draft(), Draft::Draft7);
    }

    #[cfg(all(feature = "resolve-async", not(target_family = "wasm")))]
    #[tokio::test]
    async fn async_custom_meta_schema_reports_the_draft_it_builds_on() {
        let registry = crate::Registry::new()
            .add(
                "https://example.com/meta",
                json!({"$schema": "https://example.com/base-meta"}),
            )
            .expect("Valid resource")
            .add(
                "https://example.com/base-meta",
                json!({"$schema": "http://json-schema.org/draft-07/schema#"}),
            )
            .expect("Valid resource")
            .prepare()
            .expect("Valid registry");
        let validator = crate::async_options()
            .with_registry(&registry)
            .build(&schema_declaring(Some("https://example.com/meta")))
            .await
            .expect("Valid schema");
        assert_eq!(validator.draft(), Draft::Draft7);
    }

    #[test]
    fn unknown_meta_schema_is_rejected() {
        let schema = schema_declaring(Some("https://example.com/unknown"));
        assert!(crate::options().offline().build(&schema).is_err());
    }

    #[cfg(all(feature = "resolve-async", not(target_family = "wasm")))]
    #[tokio::test]
    async fn async_build_reports_declared_draft() {
        let schema = schema_declaring(Some("http://json-schema.org/draft-04/schema#"));
        let validator = crate::async_validator_for(&schema)
            .await
            .expect("Valid schema");
        assert_eq!(validator.draft(), Draft::Draft4);
    }

    #[test]
    fn only_keyword() {
        let schema = json!({"type": "string"});
        let validator = crate::validator_for(&schema).unwrap();
        let value1 = json!("AB");
        let value2 = json!(1);
        assert_eq!(validator.root.validators().len(), 1);
        assert!(validator.validate(&value1).is_ok());
        assert!(validator.validate(&value2).is_err());
    }

    #[test]
    fn validate_ref() {
        let schema = json!({
            "properties": {"foo": {"type": "integer"}, "bar": {"$ref": "#/properties/foo"}}
        });
        let value = json!({"bar": 3});
        let validator = crate::validator_for(&schema).unwrap();
        assert!(validator.validate(&value).is_ok());
        let value = json!({"bar": true});
        assert!(validator.validate(&value).is_err());
    }

    #[test]
    fn wrong_schema_type() {
        let schema = json!([1]);
        let validator = crate::validator_for(&schema);
        assert!(validator.is_err());
    }

    #[test]
    fn multiple_errors() {
        let schema = json!({"minProperties": 2, "propertyNames": {"minLength": 3}});
        let value = json!({"a": 3});
        let validator = crate::validator_for(&schema).unwrap();
        let errors: Vec<_> = validator.iter_errors(&value).collect();
        assert_eq!(errors.len(), 2);
        assert_eq!(
            errors[0].to_string(),
            r#"{"a":3} has less than 2 properties"#
        );
        assert_eq!(errors[1].to_string(), r#""a" is shorter than 3 characters"#);
    }

    #[test]
    fn custom_keyword_definition() {
        // Define a custom validator that verifies the object's keys consist of
        // only ASCII representable characters.
        // NOTE: This could be done with `propertyNames` + `pattern` but will be slower due to
        // regex usage.
        struct CustomObjectValidator;
        impl<'i> Keyword<'i> for CustomObjectValidator {
            fn validate(&self, instance: &'i Value) -> Result<(), ValidationError<'i>> {
                for key in instance.as_object().unwrap().keys() {
                    if !key.is_ascii() {
                        return Err(ValidationError::custom("Key is not ASCII"));
                    }
                }
                Ok(())
            }

            fn is_valid(&self, instance: &'i Value) -> bool {
                for (key, _value) in instance.as_object().unwrap() {
                    if !key.is_ascii() {
                        return false;
                    }
                }
                true
            }
        }

        fn custom_object_type_factory<'a>(
            _: &'a Map<String, Value>,
            schema: &'a Value,
            _path: Location,
        ) -> Result<Box<dyn for<'i> Keyword<'i>>, ValidationError<'a>> {
            const EXPECTED: &str = "ascii-keys";
            if schema.as_str() == Some(EXPECTED) {
                Ok(Box::new(CustomObjectValidator))
            } else {
                Err(ValidationError::schema(format!(
                    "Expected '{EXPECTED}', got {schema}"
                )))
            }
        }

        // Define a JSON schema that enforces the top level object has ASCII keys and has at least 1 property
        let schema =
            json!({ "custom-object-type": "ascii-keys", "type": "object", "minProperties": 1 });
        let validator = crate::options()
            .with_keyword("custom-object-type", custom_object_type_factory)
            .build(&schema)
            .unwrap();

        let instance = json!({});
        assert!(validator.validate(&instance).is_err());
        assert!(!validator.is_valid(&instance));

        let instance = json!({ "a" : 1 });
        assert!(validator.validate(&instance).is_ok());
        assert!(validator.is_valid(&instance));

        let instance = json!({ "å" : 1 });
        let error = validator.validate(&instance).expect_err("Should fail");
        assert_eq!(error.to_string(), "Key is not ASCII");
        assert!(!validator.is_valid(&instance));
    }

    #[test]
    fn custom_keyword_iter_errors() {
        // A custom keyword that reports every non-ASCII key at once via `iter_errors`.
        struct NonAsciiKeys;
        impl<'i> Keyword<'i> for NonAsciiKeys {
            fn validate(&self, instance: &'i Value) -> Result<(), ValidationError<'i>> {
                self.iter_errors(instance).next().map_or(Ok(()), Err)
            }

            fn is_valid(&self, instance: &'i Value) -> bool {
                instance
                    .as_object()
                    .is_none_or(|obj| obj.keys().all(|key| key.is_ascii()))
            }

            fn iter_errors(
                &self,
                instance: &'i Value,
            ) -> Box<dyn Iterator<Item = ValidationError<'i>> + 'i> {
                let errors: Vec<_> = instance
                    .as_object()
                    .into_iter()
                    .flat_map(|obj| obj.keys())
                    .filter(|key| !key.is_ascii())
                    .map(|key| ValidationError::custom(format!("Key {key:?} is not ASCII")))
                    .collect();
                Box::new(errors.into_iter())
            }
        }

        fn factory<'a>(
            _: &'a Map<String, Value>,
            _: &'a Value,
            _: Location,
        ) -> Result<Box<dyn for<'i> Keyword<'i>>, ValidationError<'a>> {
            Ok(Box::new(NonAsciiKeys))
        }

        let schema = json!({ "ascii-keys": true });
        let validator = crate::options()
            .with_keyword("ascii-keys", factory)
            .build(&schema)
            .unwrap();

        let instance = json!({ "å": 1, "ø": 2, "ok": 3 });
        let errors: Vec<_> = validator.iter_errors(&instance).collect();
        assert_eq!(errors.len(), 2);
        assert_eq!(errors[0].to_string(), r#"Key "å" is not ASCII"#);
        assert_eq!(errors[1].to_string(), r#"Key "ø" is not ASCII"#);

        // `validate` yields the first error; `is_valid` short-circuits.
        assert!(!validator.is_valid(&instance));
        assert_eq!(
            validator.validate(&instance).unwrap_err().to_string(),
            r#"Key "å" is not ASCII"#
        );

        let valid = json!({ "ok": 1 });
        assert!(validator.is_valid(&valid));
        assert!(validator.validate(&valid).is_ok());
    }

    #[test]
    fn custom_keyword_iter_errors_default() {
        // A keyword that does NOT override `iter_errors`, exercising the default
        // that yields at most one error from `validate`.
        struct NonEmpty;
        impl<'i> Keyword<'i> for NonEmpty {
            fn validate(&self, instance: &'i Value) -> Result<(), ValidationError<'i>> {
                if self.is_valid(instance) {
                    Ok(())
                } else {
                    Err(ValidationError::custom("must not be empty"))
                }
            }

            fn is_valid(&self, instance: &'i Value) -> bool {
                instance.as_object().is_none_or(|obj| !obj.is_empty())
            }
        }

        fn factory<'a>(
            _: &'a Map<String, Value>,
            _: &'a Value,
            _: Location,
        ) -> Result<Box<dyn for<'i> Keyword<'i>>, ValidationError<'a>> {
            Ok(Box::new(NonEmpty))
        }

        let validator = crate::options()
            .with_keyword("non-empty", factory)
            .build(&json!({ "non-empty": true }))
            .unwrap();

        let empty = json!({});
        let errors: Vec<_> = validator.iter_errors(&empty).collect();
        assert_eq!(errors.len(), 1);
        assert_eq!(errors[0].to_string(), "must not be empty");

        let non_empty = json!({ "a": 1 });
        assert_eq!(validator.iter_errors(&non_empty).count(), 0);
    }

    #[test]
    fn custom_format_and_override_keyword() {
        // Check that a string has some number of digits followed by a dot followed by exactly 2 digits.
        fn currency_format_checker(s: &str) -> bool {
            static CURRENCY_RE: LazyLock<Regex> = LazyLock::new(|| {
                Regex::new("^(0|([1-9]+[0-9]*))(\\.[0-9]{2})$").expect("Invalid regex")
            });
            CURRENCY_RE.is_match(s).expect("Invalid regex")
        }
        // A custom keyword validator that overrides "minimum"
        // so that "minimum" may apply to "currency"-formatted strings as well.
        struct CustomMinimumValidator {
            limit: f64,
            with_currency_format: bool,
        }

        impl<'i> Keyword<'i> for CustomMinimumValidator {
            fn validate(&self, instance: &'i Value) -> Result<(), ValidationError<'i>> {
                if self.is_valid(instance) {
                    Ok(())
                } else {
                    Err(ValidationError::custom(format!(
                        "value is less than the minimum of {}",
                        self.limit
                    )))
                }
            }

            fn is_valid(&self, instance: &'i Value) -> bool {
                match instance {
                    // Numbers compare as the built-in `minimum` does
                    Value::Number(instance) => {
                        if let Some(item) = instance.as_u64() {
                            !NumCmp::num_lt(item, self.limit)
                        } else if let Some(item) = instance.as_i64() {
                            !NumCmp::num_lt(item, self.limit)
                        } else {
                            let item = instance.as_f64().expect("Always valid");
                            !NumCmp::num_lt(item, self.limit)
                        }
                    }
                    // String comparison should cast currency-formatted
                    Value::String(instance)
                        if self.with_currency_format && currency_format_checker(instance) =>
                    {
                        // all preconditions for minimum applying are met
                        let value = instance
                            .parse::<f64>()
                            .expect("format validated by regex checker");
                        !NumCmp::num_lt(value, self.limit)
                    }
                    // In all other cases, the "minimum" keyword should not apply
                    _ => true,
                }
            }
        }

        // Build a validator that overrides the standard `minimum` keyword
        fn custom_minimum_factory<'a>(
            parent: &'a Map<String, Value>,
            schema: &'a Value,
            _path: Location,
        ) -> Result<Box<dyn for<'i> Keyword<'i>>, ValidationError<'a>> {
            let limit = if let Value::Number(limit) = schema {
                limit.as_f64().expect("Always valid")
            } else {
                return Err(ValidationError::schema("minimum must be a number"));
            };
            let with_currency_format = parent
                .get("format")
                .is_some_and(|format| format == "currency");
            Ok(Box::new(CustomMinimumValidator {
                limit,
                with_currency_format,
            }))
        }

        // Schema includes both the custom format and the overridden keyword
        let schema = json!({ "minimum": 2, "type": "string", "format": "currency" });
        let validator = crate::options()
            .with_format("currency", currency_format_checker)
            .with_keyword("minimum", custom_minimum_factory)
            .with_keyword("minimum-2", custom_minimum_factory)
            .should_validate_formats(true)
            .build(&schema)
            .expect("Invalid schema");

        let instance = json!(15);
        assert!(validator.validate(&instance).is_err());
        assert!(!validator.is_valid(&instance));

        let instance = json!("not a currency");
        assert!(validator.validate(&instance).is_err());
        assert!(!validator.is_valid(&instance));

        let instance = json!("3.00");
        assert!(validator.validate(&instance).is_ok());
        assert!(validator.is_valid(&instance));

        let instance = json!("1.99");
        assert!(validator.validate(&instance).is_err());
        assert!(!validator.is_valid(&instance));

        // Applied to an integer, `minimum` behaves as the built-in keyword does
        let schema = json!({ "minimum": 2, "type": "integer" });
        let validator = crate::options()
            .with_format("currency", currency_format_checker)
            .with_keyword("minimum", custom_minimum_factory)
            .build(&schema)
            .expect("Invalid schema");

        let instance = json!(3);
        assert!(validator.validate(&instance).is_ok());
        assert!(validator.is_valid(&instance));

        let instance = json!(1);
        assert!(validator.validate(&instance).is_err());
        assert!(!validator.is_valid(&instance));

        // Invalid `minimum` value - meta-schema validation catches this first
        let schema = json!({ "minimum": "foo" });
        let error = crate::options()
            .with_keyword("minimum", custom_minimum_factory)
            .build(&schema)
            .expect_err("Should fail");
        assert_eq!(error.to_string(), "\"foo\" is not of type \"number\"");
    }

    // Messages shorter and longer than the buffer `evaluate` formats into first.
    #[test_case(&json!({"const": "x"}); "short")]
    #[test_case(&json!({"const": "x".repeat(113)}); "fills the buffer")]
    #[test_case(&json!({"const": "x".repeat(114)}); "one past the buffer")]
    #[test_case(&json!({"const": "x".repeat(300)}); "far past the buffer")]
    fn evaluate_message_matches_validate(schema: &Value) {
        let validator = crate::validator_for(schema).expect("Valid schema");
        let instance = json!("y");
        let expected = validator
            .validate(&instance)
            .expect_err("Should fail")
            .to_string();
        let evaluation = validator.evaluate(&instance);
        let messages: Vec<_> = evaluation
            .iter_errors()
            .map(|entry| entry.error.message())
            .collect();
        assert_eq!(messages, vec![expected.as_str()]);
    }

    // Expected paths are those a built-in keyword such as `minimum` reports in the same place.
    #[test_case(
        &json!({"properties": {"name": {"alwaysFail": true}}}),
        &json!({"name": "test"}),
        "/name",
        "/properties/name/alwaysFail",
        "/properties/name/alwaysFail";
        "in place"
    )]
    #[test_case(
        &json!({"$ref": "#/$defs/x", "$defs": {"x": {"alwaysFail": true}}}),
        &json!("test"),
        "",
        "/$defs/x/alwaysFail",
        "/$ref/alwaysFail";
        "through a reference"
    )]
    #[test_case(
        &json!({
            "properties": {"name": {"$ref": "#/$defs/x"}},
            "$defs": {"x": {"$ref": "#/$defs/y"}, "y": {"alwaysFail": true}}
        }),
        &json!({"name": "test"}),
        "/name",
        "/$defs/y/alwaysFail",
        "/properties/name/$ref/$ref/alwaysFail";
        "through two references"
    )]
    fn custom_keyword_validation_error_paths(
        schema: &Value,
        instance: &Value,
        instance_path: &str,
        schema_path: &str,
        evaluation_path: &str,
    ) {
        struct AlwaysFailValidator;
        impl<'i> Keyword<'i> for AlwaysFailValidator {
            fn validate(&self, _instance: &'i Value) -> Result<(), ValidationError<'i>> {
                Err(ValidationError::custom("always fails"))
            }
            fn is_valid(&self, _instance: &'i Value) -> bool {
                false
            }
        }

        fn always_fail_factory<'a>(
            _: &'a Map<String, Value>,
            _: &'a Value,
            _: Location,
        ) -> Result<Box<dyn for<'i> Keyword<'i>>, ValidationError<'a>> {
            Ok(Box::new(AlwaysFailValidator))
        }

        fn paths<'e>(error: &'e ValidationError<'_>) -> (&'e str, &'e str, &'e str, &'e str) {
            (
                error.kind().keyword(),
                error.instance_path().as_str(),
                error.schema_path().as_str(),
                error.evaluation_path().as_str(),
            )
        }

        let validator = crate::options()
            .with_keyword("alwaysFail", always_fail_factory)
            .build(schema)
            .expect("Valid schema");

        let expected = ("alwaysFail", instance_path, schema_path, evaluation_path);
        let error = validator.validate(instance).expect_err("Should fail");
        assert_eq!(paths(&error), expected);
        let errors: Vec<_> = validator.iter_errors(instance).collect();
        assert_eq!(errors.iter().map(paths).collect::<Vec<_>>(), vec![expected]);

        let evaluation = validator.evaluate(instance);
        let descriptions: Vec<_> = evaluation
            .iter_errors()
            .map(|entry| (entry.error.keyword(), entry.error.message()))
            .collect();
        assert_eq!(descriptions, vec![("alwaysFail", "always fails")]);
    }

    #[test]
    fn custom_keyword_factory_error_schema_path() {
        fn failing_factory<'a>(
            _: &'a Map<String, Value>,
            _: &'a Value,
            _: Location,
        ) -> Result<Box<dyn for<'i> Keyword<'i>>, ValidationError<'a>> {
            Err(ValidationError::schema("invalid schema value"))
        }

        let schema = json!({
            "properties": {
                "field": { "myKeyword": "bad-value" }
            }
        });
        let error = crate::options()
            .with_keyword("myKeyword", failing_factory)
            .build(&schema)
            .expect_err("Should fail");
        assert_eq!(error.to_string(), "invalid schema value");
        assert_eq!(error.schema_path().as_str(), "/properties/field/myKeyword");
    }

    #[test]
    fn custom_keyword_factory_forwards_nested_build_error() {
        fn failing_factory<'a>(
            _: &'a Map<String, Value>,
            value: &'a Value,
            _: Location,
        ) -> Result<Box<dyn for<'i> Keyword<'i>>, ValidationError<'a>> {
            Err(crate::validator_for(value).expect_err("Invalid subschema"))
        }

        let schema = json!({"properties": {"a": {"inner": {"minLength": "1"}}}});
        let error = crate::options()
            .with_keyword("inner", failing_factory)
            .build(&schema)
            .expect_err("Should fail");
        assert_eq!(
            (
                error.to_string(),
                error.kind().keyword(),
                error.schema_path().as_str(),
            ),
            (
                r#"{"minLength":"1"} is not of type "integer""#.to_string(),
                "type",
                "/properties/a/inner",
            )
        );
    }

    struct Delegate(Validator);

    impl<'i> Keyword<'i> for Delegate {
        fn validate(&self, instance: &'i Value) -> Result<(), ValidationError<'i>> {
            self.0.validate(instance)
        }
        fn is_valid(&self, instance: &'i Value) -> bool {
            self.0.is_valid(instance)
        }
    }

    fn delegate<'a>(
        _: &'a Map<String, Value>,
        value: &'a Value,
        _: Location,
    ) -> Result<Box<dyn for<'i> Keyword<'i>>, ValidationError<'a>> {
        let validator = crate::validator_for(value).map_err(ValidationError::to_owned)?;
        Ok(Box::new(Delegate(validator)))
    }

    #[test]
    fn custom_keyword_forwards_nested_error_kind() {
        let validator = crate::options()
            .with_keyword("inner", delegate)
            .build(&json!({"properties": {"a": {"inner": {"minimum": 3}}}}))
            .expect("Valid schema");
        let instance = json!({"a": 1});
        let error = validator.validate(&instance).expect_err("Should fail");
        assert_eq!(
            (
                error.to_string(),
                error.kind().keyword(),
                error.instance_path().as_str(),
                error.schema_path().as_str(),
                error.evaluation_path().as_str(),
            ),
            (
                "1 is less than the minimum of 3".to_string(),
                "minimum",
                "/a",
                "/properties/a/inner",
                "/properties/a/inner",
            )
        );
    }

    #[test]
    fn custom_keyword_masks_forwarded_property_names_error() {
        let validator = crate::options()
            .with_keyword("inner", delegate)
            .build(&json!({"inner": {"propertyNames": {"maxLength": 3}}}))
            .expect("Valid schema");
        let instance = json!({"secret": 1});
        let error = validator.validate(&instance).expect_err("Should fail");
        let evaluation = validator.evaluate(&instance);
        let entry = evaluation.iter_errors().next().expect("One error");
        assert_eq!(
            entry.error.to_string(),
            r#""secret" is longer than 3 characters"#
        );
        let expected = "[REDACTED] is longer than 3 characters";
        assert_eq!(error.masked_with("[REDACTED]").to_string(), expected);
        assert_eq!(entry.error.masked_with("[REDACTED]").to_string(), expected);
    }

    struct RejectAny;

    impl<'i> Keyword<'i> for RejectAny {
        fn validate(&self, _: &'i Value) -> Result<(), ValidationError<'i>> {
            Err(ValidationError::custom("rejected"))
        }

        fn is_valid(&self, _: &'i Value) -> bool {
            false
        }
    }

    struct AcceptAny;

    impl<'i> Keyword<'i> for AcceptAny {
        fn validate(&self, _: &'i Value) -> Result<(), ValidationError<'i>> {
            Ok(())
        }

        fn is_valid(&self, _: &'i Value) -> bool {
            true
        }
    }

    const ARRAY_SHAPE: &str =
        r#"{"type": "array", "minItems": 2, "maxItems": 3, "items": {"type": "number"}}"#;
    const LENGTH_RANGE: &str = r#"{"minLength": 2, "maxLength": 3}"#;
    const PROPERTIES_REQUIRED_2: &str =
        r#"{"properties": {"a": {"type": "integer"}}, "required": ["a", "b"]}"#;
    const PROPERTIES_CLOSED_REQUIRED_1: &str = r#"{"properties": {"a": {"type": "integer"}}, "additionalProperties": false, "required": ["a"]}"#;
    const PROPERTIES_ADDITIONAL_SCHEMA: &str =
        r#"{"properties": {"a": {"type": "integer"}}, "additionalProperties": {"type": "string"}}"#;
    const PATTERN_PROPERTIES_CLOSED: &str =
        r#"{"patternProperties": {"^a": {"type": "integer"}}, "additionalProperties": false}"#;
    const EXCLUSIVE_BOUNDS: &str = r#"{"$schema": "http://json-schema.org/draft-04/schema#", "minimum": 1, "exclusiveMinimum": true, "maximum": 3, "exclusiveMaximum": true}"#;
    const ENCODED_JSON: &str = r#"{"$schema": "http://json-schema.org/draft-07/schema#", "contentMediaType": "application/json", "contentEncoding": "base64"}"#;
    const CONTAINS_TWO: &str =
        r#"{"contains": {"type": "integer"}, "minContains": 2, "maxContains": 2}"#;
    const CONTAINS_OPTIONAL: &str = r#"{"contains": {"type": "integer"}, "minContains": 0}"#;
    const CONDITIONAL: &str =
        r#"{"if": {"type": "integer"}, "then": {"minimum": 2}, "else": {"minLength": 2}}"#;

    #[test_case(ARRAY_SHAPE, "type", &json!("abc"), true; "array shape: custom type replaces the type check")]
    #[test_case(ARRAY_SHAPE, "minItems", &json!([1]), true; "array shape: custom minItems replaces the lower bound")]
    #[test_case(ARRAY_SHAPE, "maxItems", &json!([1, 2, 3, 4]), true; "array shape: custom maxItems replaces the upper bound")]
    #[test_case(ARRAY_SHAPE, "items", &json!(["a", "b"]), true; "array shape: custom items replaces the element check")]
    #[test_case(ARRAY_SHAPE, "items", &json!("abc"), false; "array shape: custom items keeps type")]
    #[test_case(ARRAY_SHAPE, "items", &json!([1]), false; "array shape: custom items keeps minItems")]
    #[test_case(ARRAY_SHAPE, "items", &json!([1, 2, 3, 4]), false; "array shape: custom items keeps maxItems")]
    #[test_case(LENGTH_RANGE, "minLength", &json!("a"), true; "length range: custom minLength replaces the lower bound")]
    #[test_case(LENGTH_RANGE, "minLength", &json!("abcd"), false; "length range: custom minLength keeps maxLength")]
    #[test_case(LENGTH_RANGE, "maxLength", &json!("abcd"), true; "length range: custom maxLength replaces the upper bound")]
    #[test_case(LENGTH_RANGE, "maxLength", &json!("a"), false; "length range: custom maxLength keeps minLength")]
    #[test_case(PROPERTIES_REQUIRED_2, "required", &json!({}), true; "properties with required: custom required replaces the presence check")]
    #[test_case(PROPERTIES_REQUIRED_2, "required", &json!({"a": "x", "b": 1}), false; "properties with required: custom required keeps properties")]
    #[test_case(PROPERTIES_REQUIRED_2, "properties", &json!({"a": "x", "b": 1}), true; "properties with required: custom properties replaces the value check")]
    #[test_case(PROPERTIES_REQUIRED_2, "properties", &json!({}), false; "properties with required: custom properties keeps required")]
    #[test_case(PROPERTIES_CLOSED_REQUIRED_1, "required", &json!({}), true; "closed object: custom required replaces the presence check")]
    #[test_case(PROPERTIES_CLOSED_REQUIRED_1, "additionalProperties", &json!({"a": 1, "z": 2}), true; "closed object: custom additionalProperties accepts extra keys")]
    #[test_case(PROPERTIES_CLOSED_REQUIRED_1, "additionalProperties", &json!({}), false; "closed object: custom additionalProperties keeps required")]
    #[test_case(PROPERTIES_CLOSED_REQUIRED_1, "additionalProperties", &json!({"a": "x"}), false; "closed object: custom additionalProperties keeps properties")]
    #[test_case(PROPERTIES_ADDITIONAL_SCHEMA, "additionalProperties", &json!({"a": "x"}), false; "additionalProperties schema: custom additionalProperties keeps properties")]
    #[test_case(PATTERN_PROPERTIES_CLOSED, "additionalProperties", &json!({"zz": 1}), true; "closed patterns: custom additionalProperties accepts unmatched keys")]
    #[test_case(PATTERN_PROPERTIES_CLOSED, "additionalProperties", &json!({"ab": "x"}), false; "closed patterns: custom additionalProperties keeps patternProperties")]
    #[test_case(EXCLUSIVE_BOUNDS, "exclusiveMinimum", &json!(1), true; "exclusive bounds: custom exclusiveMinimum accepts the lower bound")]
    #[test_case(EXCLUSIVE_BOUNDS, "exclusiveMinimum", &json!(0), false; "exclusive bounds: custom exclusiveMinimum keeps minimum")]
    #[test_case(EXCLUSIVE_BOUNDS, "exclusiveMinimum", &json!(3), false; "exclusive bounds: custom exclusiveMinimum keeps exclusiveMaximum")]
    #[test_case(EXCLUSIVE_BOUNDS, "exclusiveMaximum", &json!(3), true; "exclusive bounds: custom exclusiveMaximum accepts the upper bound")]
    #[test_case(EXCLUSIVE_BOUNDS, "exclusiveMaximum", &json!(4), false; "exclusive bounds: custom exclusiveMaximum keeps maximum")]
    #[test_case(ENCODED_JSON, "contentEncoding", &json!("{}"), true; "encoded JSON: custom contentEncoding replaces the decoding")]
    #[test_case(ENCODED_JSON, "contentEncoding", &json!("{"), false; "encoded JSON: custom contentEncoding keeps contentMediaType")]
    #[test_case(ENCODED_JSON, "contentMediaType", &json!("ew=="), true; "encoded JSON: custom contentMediaType replaces the JSON check")]
    #[test_case(ENCODED_JSON, "contentMediaType", &json!("{"), false; "encoded JSON: custom contentMediaType keeps contentEncoding")]
    #[test_case(CONTAINS_TWO, "minContains", &json!([1]), true; "contains: custom minContains replaces the lower bound")]
    #[test_case(CONTAINS_TWO, "minContains", &json!([1, 2, 3]), false; "contains: custom minContains keeps maxContains")]
    #[test_case(CONTAINS_TWO, "maxContains", &json!([1, 2, 3]), true; "contains: custom maxContains replaces the upper bound")]
    #[test_case(CONTAINS_TWO, "maxContains", &json!([1]), false; "contains: custom maxContains keeps minContains")]
    #[test_case(CONTAINS_OPTIONAL, "minContains", &json!([]), false; "contains: custom minContains keeps contains")]
    #[test_case(CONDITIONAL, "then", &json!(1), true; "conditional: custom then replaces the subschema")]
    #[test_case(CONDITIONAL, "then", &json!("a"), false; "conditional: custom then keeps else")]
    #[test_case(CONDITIONAL, "else", &json!("a"), true; "conditional: custom else replaces the subschema")]
    #[test_case(CONDITIONAL, "else", &json!(1), false; "conditional: custom else keeps then")]
    fn fused_validators_yield_to_custom_keywords(
        schema: &str,
        keyword: &str,
        instance: &Value,
        expected: bool,
    ) {
        let schema: Value = serde_json::from_str(schema).expect("Invalid JSON");
        let validator = crate::options()
            .with_keyword(keyword, |_, _, _| Ok(Box::new(AcceptAny)))
            .build(&schema)
            .expect("Invalid schema");
        assert_eq!(validator.is_valid(instance), expected);
        assert_eq!(validator.validate(instance).is_ok(), expected);
        assert_eq!(validator.iter_errors(instance).count() == 0, expected);
    }

    #[test_case("exclusiveMinimum", &json!(0), "/minimum")]
    #[test_case("exclusiveMaximum", &json!(4), "/maximum")]
    fn custom_exclusive_bound_keeps_the_location_of_the_limit(
        keyword: &str,
        instance: &Value,
        expected: &str,
    ) {
        let schema = serde_json::from_str(EXCLUSIVE_BOUNDS).expect("Invalid JSON");
        let validator = crate::options()
            .with_keyword(keyword, |_, _, _| Ok(Box::new(AcceptAny)))
            .build(&schema)
            .expect("Invalid schema");
        let error = validator
            .validate(instance)
            .expect_err("the limit rejects it");
        assert_eq!(error.schema_path().as_str(), expected);
        let evaluation = validator.evaluate(instance);
        let locations: Vec<_> = evaluation
            .iter_errors()
            .map(|entry| entry.schema_location)
            .collect();
        assert_eq!(locations, [expected]);
    }

    #[test_case("unevaluatedProperties"; "unevaluatedProperties")]
    #[test_case("unevaluatedItems"; "unevaluatedItems")]
    fn custom_keyword_replaces_unevaluated_with_true(keyword: &str) {
        let schema = json!({keyword: true});
        let validator = crate::options()
            .with_keyword(keyword, |_, _, _| Ok(Box::new(RejectAny)))
            .build(&schema)
            .expect("Invalid schema");
        assert!(!validator.is_valid(&json!(1)));
        assert_eq!(
            serde_json::to_value(validator.evaluate(&json!(1)).list()).expect("list output"),
            json!({
                "valid": false,
                "details": [
                    {"valid": false, "evaluationPath": "", "schemaLocation": "", "instanceLocation": ""},
                    {
                        "valid": false,
                        "evaluationPath": format!("/{keyword}"),
                        "schemaLocation": format!("/{keyword}"),
                        "instanceLocation": "",
                        "errors": {keyword: "rejected"}
                    }
                ]
            })
        );
    }

    #[test]
    fn custom_additional_properties_does_not_duplicate_required() {
        let schema = json!({"properties": {"a": {"type": "integer"}}, "additionalProperties": false, "required": ["a", "b"]});
        let validator = crate::options()
            .with_keyword("additionalProperties", |_, _, _| Ok(Box::new(AcceptAny)))
            .build(&schema)
            .expect("Invalid schema");
        assert_eq!(validator.iter_errors(&json!({})).count(), 2);
    }

    #[test]
    fn test_validator_is_send_and_sync() {
        fn assert_send_sync<T: Send + Sync>() {}
        assert_send_sync::<Validator>();
    }

    #[test]
    fn test_validator_map_is_send_and_sync() {
        fn assert_send_sync<T: Send + Sync>() {}
        assert_send_sync::<ValidatorMap>();
    }

    #[test]
    fn test_validator_clone() {
        let schema = json!({"type": "string", "minLength": 3});
        let validator = crate::validator_for(&schema).expect("Valid schema");

        let cloned = validator.clone();

        // Both validators should work independently
        assert!(validator.is_valid(&json!("hello")));
        assert!(!validator.is_valid(&json!("hi")));

        assert!(cloned.is_valid(&json!("hello")));
        assert!(!cloned.is_valid(&json!("hi")));

        // Verify they validate the same way
        assert_eq!(
            validator.is_valid(&json!("test")),
            cloned.is_valid(&json!("test"))
        );
    }

    // Every missing name reports the evaluation path through `$ref`
    #[test_case(&["name", "age"]; "two names")]
    #[test_case(&["name", "age", "email"]; "three names")]
    #[test_case(&["n00", "n01", "n02", "n03", "n04", "n05", "n06", "n07", "n08", "n09", "n10", "n11", "n12", "n13", "n14", "n15", "n16", "n17", "n18", "n19"]; "many names")]
    fn required_errors_under_ref_have_its_evaluation_path(names: &[&str]) {
        let schema = json!({
            "$defs": {
                "Person": {
                    "type": "object",
                    "required": names
                }
            },
            "$ref": "#/$defs/Person"
        });
        let validator = crate::validator_for(&schema).expect("Valid schema");

        let paths: Vec<_> = validator
            .iter_errors(&json!({}))
            .map(|error| {
                (
                    error.schema_path().to_string(),
                    error.evaluation_path().to_string(),
                )
            })
            .collect();

        assert_eq!(
            paths,
            vec![
                (
                    "/$defs/Person/required".to_owned(),
                    "/$ref/required".to_owned()
                );
                names.len()
            ]
        );
    }

    #[test]
    fn test_validator_map_get_existing() {
        let schema = json!({
            "$defs": {
                "User": {"type": "object", "required": ["name"]}
            }
        });
        let map = crate::validator_map_for(&schema).unwrap();
        let v = map.get("#/$defs/User").unwrap();
        assert!(v.is_valid(&json!({"name": "Alice"})));
        assert!(!v.is_valid(&json!({})));
    }

    #[test]
    fn test_validator_map_root_always_present() {
        let schema = json!({"type": "string"});
        let map = crate::validator_map_for(&schema).unwrap();
        assert!(map.get("#").unwrap().is_valid(&json!("hello")));
        assert!(!map.get("#").unwrap().is_valid(&json!(42)));
    }

    #[test]
    fn test_validator_map_get_missing_returns_none() {
        let schema = json!({"type": "object"});
        let map = crate::validator_map_for(&schema).unwrap();
        assert!(map.get("#/nonexistent").is_none());
    }

    #[test]
    fn test_validator_map_contains_key() {
        let schema = json!({"$defs": {"Foo": {"type": "string"}}});
        let map = crate::validator_map_for(&schema).unwrap();
        assert!(map.contains_key("#/$defs/Foo"));
        assert!(!map.contains_key("#/missing"));
    }

    #[test]
    fn test_validator_map_keys_includes_root_and_defs() {
        let schema = json!({
            "type": "object",
            "$defs": {"Foo": {"type": "string"}}
        });
        let map = crate::validator_map_for(&schema).unwrap();
        let keys: std::collections::HashSet<&str> = map.keys().collect();
        assert!(keys.contains("#"));
        assert!(keys.contains("#/$defs/Foo"));
    }

    #[test]
    fn test_validator_map_entry_vocabularies() {
        const DRAFT202012: &str = "https://json-schema.org/draft/2020-12/schema";
        let meta_schema = json!({
            "$id": "http://x/meta",
            "$schema": DRAFT202012,
            "$vocabulary": {
                "https://json-schema.org/draft/2020-12/vocab/core": true,
                "https://json-schema.org/draft/2020-12/vocab/applicator": true
            }
        });
        let registry = crate::Registry::new()
            .add("http://x/meta", &meta_schema)
            .expect("Valid resource")
            .prepare()
            .expect("Valid registry");
        let schema = json!({
            "$schema": "http://x/meta",
            "allOf": [{"$id": "http://x/nested.json", "$schema": DRAFT202012, "type": "boolean"}]
        });
        let map = crate::options()
            .with_registry(&registry)
            .build_map(&schema)
            .expect("Valid schema");
        assert!(map["#/allOf/0"].is_valid(&json!(true)));
        assert!(!map["#/allOf/0"].is_valid(&json!(1)));
    }

    #[test]
    fn test_validator_map_index() {
        let schema = json!({"$defs": {"Bar": {"type": "integer"}}});
        let map = crate::validator_map_for(&schema).unwrap();
        assert!(map["#/$defs/Bar"].is_valid(&json!(42)));
        assert!(!map["#/$defs/Bar"].is_valid(&json!("nope")));
    }

    #[test]
    #[should_panic(expected = "JSON pointer '#/nonexistent' not found in ValidatorMap")]
    fn test_validator_map_index_panics_on_missing() {
        let schema = json!({"type": "object"});
        let map = crate::validator_map_for(&schema).unwrap();
        let _ = &map["#/nonexistent"];
    }

    #[test]
    fn test_validator_map_via_options() {
        let schema = json!({"$defs": {"S": {"type": "string"}}});
        let map = crate::options().build_map(&schema).unwrap();
        assert!(map.get("#/$defs/S").unwrap().is_valid(&json!("hello")));
    }

    // The definition compiles, and the root fails as it does in `validator_for`
    #[test_case(&json!({"$ref": "#/$defs/missing", "$defs": {"a": {}}}); "missing definition")]
    #[test_case(&json!({"$ref": "#missing", "$defs": {"a": {}}}); "missing anchor")]
    #[test_case(&json!({"$ref": "#/x/a", "x": {"a": {"type": "nope"}}, "$defs": {"a": {}}}); "invalid target")]
    fn test_validator_map_root_error(schema: &Value) {
        let error = crate::validator_map_for(schema).expect_err("the root does not compile");
        let expected = crate::validator_for(schema).expect_err("the root does not compile");
        assert_eq!(error.to_string(), expected.to_string());
        assert_eq!(error.schema_path(), expected.schema_path());
        assert_eq!(error.instance_path(), expected.instance_path());
    }

    // Draft 4 has no `const`, so it accepts any value
    #[test_case(&json!({"$schema": DRAFT202012, "const": 1}), "#"; "root")]
    #[test_case(&json!({"$schema": DRAFT202012, "$defs": {"a": {"const": 1}}}), "#/$defs/a"; "definition")]
    fn test_validator_map_with_draft(schema: &Value, pointer: &str) {
        let options = crate::options().with_draft(Draft::Draft4);
        let map = options.build_map(schema).expect("Valid schema");
        assert_eq!(map[pointer].draft(), Draft::Draft4);
        assert!(map[pointer].is_valid(&json!(2)));
    }

    #[test_case("#", Draft::Draft202012; "root")]
    #[test_case("#/$defs/a", Draft::Draft7; "own")]
    #[test_case("#/$defs/a/definitions/b", Draft::Draft7; "of the schema around it")]
    #[test_case("#/$defs/c", Draft::Draft202012; "of the root")]
    #[test_case("#/x/a", Draft::Draft7; "own under an unknown keyword")]
    fn test_validator_map_entry_draft(pointer: &str, expected: Draft) {
        let schema = json!({"$schema": DRAFT202012, "$defs": {
            "a": {"$schema": DRAFT7, "definitions": {"b": {"type": "string"}}},
            "c": {"type": "string"}
        }, "x": {"a": {"$schema": DRAFT7, "type": "string"}}});
        let map = crate::validator_map_for(&schema).expect("Valid schema");
        assert_eq!(map[pointer].draft(), expected);
    }

    // A validator outlives the map it is taken from, with `$ref` cycles through other entries
    #[test_case("#/$defs/A")]
    #[test_case("#/$defs/B")]
    #[test_case("#/$defs/A/properties/next")]
    #[test_case("#/$defs/B/properties/next")]
    fn test_validator_map_entry_outlives_map(pointer: &str) {
        let schema = json!({"$defs": {
            "A": {"properties": {"next": {"$ref": "#/$defs/B"}, "id": {"type": "integer"}}},
            "B": {"properties": {"next": {"$ref": "#/$defs/A"}, "id": {"type": "integer"}}}
        }});
        let map = crate::validator_map_for(&schema).unwrap();
        let validator = map[pointer].clone();
        drop(map);
        assert!(validator.is_valid(&json!({"next": {"next": {"next": {"id": 1}}}})));
        assert!(!validator.is_valid(&json!({"next": {"next": {"next": {"id": "1"}}}})));
    }

    // A subschema that fails to compile leaves out the entries that reach it and no other
    #[test]
    fn test_validator_map_without_entries_reaching_an_invalid_subschema() {
        let schema = json!({"x-schemas": {
            "Invalid": {"properties": {"self": {"$ref": "#/x-schemas/Invalid"}}, "type": "nope"},
            "Missing": {"$ref": "#/x-schemas/Nothing"},
            "ReachesInvalid": {"items": {"$ref": "#/x-schemas/Invalid"}},
            "Valid": {"properties": {"self": {"$ref": "#/x-schemas/Valid"}}, "type": "object"}
        }});
        let map = crate::validator_map_for(&schema).unwrap();
        let mut keys: Vec<&str> = map.keys().collect();
        keys.sort_unstable();
        assert_eq!(
            keys,
            [
                "#",
                "#/x-schemas",
                "#/x-schemas/Invalid/properties",
                "#/x-schemas/Valid",
                "#/x-schemas/Valid/properties",
                "#/x-schemas/Valid/properties/self",
            ]
        );
        let validator = &map["#/x-schemas/Valid/properties/self"];
        assert!(validator.is_valid(&json!({"self": {"self": {}}})));
        assert!(!validator.is_valid(&json!({"self": {"self": 1}})));
    }

    // `Rejected` compiles first and fails after both targets, so the other entries compile them again
    #[test]
    fn test_validator_map_entries_sharing_targets_with_an_invalid_subschema() {
        let schema = json!({"x-schemas": {
            "ClosedList": {"$ref": "#/x-schemas/List", "unevaluatedItems": false},
            "ClosedObject": {"$ref": "#/x-schemas/Object", "unevaluatedProperties": false},
            "List": {"prefixItems": [{"$ref": "#/x-schemas/ClosedList"}]},
            "Object": {"properties": {"child": {"$ref": "#/x-schemas/ClosedObject"}}},
            "Rejected": {"allOf": [
                {"$ref": "#/x-schemas/ClosedList"},
                {"$ref": "#/x-schemas/ClosedObject"},
                {"type": "nope"}
            ]}
        }});
        let map = crate::validator_map_for(&schema).expect("Valid schema");
        assert!(!map.contains_key("#/x-schemas/Rejected"));
        let errors = |pointer: &str, instance: &Value| {
            map[pointer]
                .iter_errors(instance)
                .map(|error| (error.schema_path().to_string(), error.to_string()))
                .collect::<Vec<_>>()
        };
        assert_eq!(
            errors("#/x-schemas/ClosedList", &json!([[], 1])),
            vec![(
                "/x-schemas/ClosedList/unevaluatedItems".to_owned(),
                "Unevaluated items are not allowed ('1' was unexpected)".to_owned()
            )]
        );
        assert_eq!(
            errors(
                "#/x-schemas/ClosedObject",
                &json!({"child": {}, "extra": 1})
            ),
            vec![(
                "/x-schemas/ClosedObject/unevaluatedProperties".to_owned(),
                "Unevaluated properties are not allowed ('extra' was unexpected)".to_owned()
            )]
        );
    }

    // `Closed` refers to schemas that another entry reaches only through `patternProperties`
    #[test_case(
        &json!({
            "$defs": {
                "Closed": {"$dynamicRef": "#", "unevaluatedProperties": {}},
                "Tree": {"if": {"patternProperties": {"": {"$ref": "#", "unevaluatedItems": {}}}}}
            },
            "$ref": "#/$defs/Tree",
            "patternProperties": {"": {"$ref": "#", "unevaluatedItems": false}}
        }),
        &json!({"child": []}),
        &json!({"child": [1]}),
        "/patternProperties//unevaluatedItems",
        "Unevaluated items are not allowed ('1' was unexpected)";
        "unevaluatedItems"
    )]
    #[test_case(
        &json!({
            "$defs": {
                "Children": {"patternProperties": {"a": {"$ref": "#"}}},
                "Closed": {"$ref": "#/$defs/Children/patternProperties/a", "unevaluatedProperties": {}}
            },
            "unevaluatedProperties": {
                "$ref": "#/$defs/Children",
                "unevaluatedProperties": {"type": "integer"}
            }
        }),
        &json!({"child": {"b": 1}}),
        &json!({"child": {"b": "x"}}),
        "/unevaluatedProperties",
        "Unevaluated properties are not allowed ('child' was unexpected)";
        "reference to a pattern"
    )]
    fn test_validator_map_entry_sharing_references_under_patterns(
        schema: &Value,
        valid: &Value,
        invalid: &Value,
        schema_path: &str,
        message: &str,
    ) {
        let map = crate::validator_map_for(schema).expect("Valid schema");
        let validator = &map["#/$defs/Closed"];
        assert!(validator.is_valid(valid));
        assert!(validator.evaluate(valid).flag().valid);
        assert!(!validator.is_valid(invalid));
        assert!(!validator.evaluate(invalid).flag().valid);
        let errors: Vec<_> = validator
            .iter_errors(invalid)
            .map(|error| (error.schema_path().to_string(), error.to_string()))
            .collect();
        assert_eq!(errors, [(schema_path.to_owned(), message.to_owned())]);
    }

    #[test]
    fn test_validator_map_entry_with_recursive_reference_to_the_root() {
        let schema = json!({
            "$schema": "https://json-schema.org/draft/2019-09/schema",
            "$recursiveAnchor": true,
            "type": "object",
            "properties": {"child": {"$recursiveRef": "#"}}
        });
        let map = crate::validator_map_for(&schema).expect("Valid schema");
        let instance = json!({"child": {"child": 1}});
        let errors: Vec<_> = map["#/properties/child"]
            .iter_errors(&instance)
            .map(|error| {
                (
                    error.to_string(),
                    error.instance_path().to_string(),
                    error.schema_path().to_string(),
                )
            })
            .collect();
        assert_eq!(
            errors,
            vec![(
                r#"1 is not of type "object""#.to_owned(),
                "/child/child".to_owned(),
                "/type".to_owned()
            )]
        );
    }

    #[test]
    fn test_validator_map_with_registry_and_unretrievable_reference() {
        let registry = crate::Registry::new()
            .prepare()
            .expect("registry build failed");
        let error = crate::options()
            .with_registry(&registry)
            .build_map(&json!({"$defs": {"A": {"$ref": "htt://example.com/a.json"}}}))
            .expect_err("the reference does not resolve");
        assert_eq!(
            error.to_string(),
            "Resource 'htt://example.com/a.json' is not present in a registry and retrieving it failed: Unknown scheme htt"
        );
    }

    #[cfg(all(feature = "resolve-async", not(target_family = "wasm")))]
    #[tokio::test]
    async fn test_async_validator_map_for() {
        let schema = json!({"$defs": {"T": {"type": "string"}}});
        let map = crate::async_validator_map_for(&schema).await.unwrap();
        assert!(map["#/$defs/T"].is_valid(&json!("hello")));
        assert!(!map["#/$defs/T"].is_valid(&json!(42)));
    }

    #[cfg(all(feature = "resolve-async", not(target_family = "wasm")))]
    #[tokio::test]
    async fn test_async_build_map_via_options() {
        let schema = json!({"$defs": {"N": {"type": "integer"}}});
        let map = crate::async_options().build_map(&schema).await.unwrap();
        assert!(map["#/$defs/N"].is_valid(&json!(7)));
        assert!(!map["#/$defs/N"].is_valid(&json!("not an int")));
    }

    #[test]
    fn test_validator_map_len() {
        let schema = json!({
            "$defs": {
                "A": {"type": "string"},
                "B": {"type": "integer"}
            }
        });
        let map = crate::validator_map_for(&schema).unwrap();
        assert!(map.len() >= 3); // root + A + B
    }

    #[test]
    fn test_validator_map_is_empty_false() {
        let schema = json!({"type": "string"});
        let map = crate::validator_map_for(&schema).unwrap();
        assert!(!map.is_empty());
    }

    #[test]
    fn test_validator_map_nested_pointer() {
        let schema = json!({
            "properties": {
                "name": {"type": "string", "minLength": 2}
            }
        });
        let map = crate::validator_map_for(&schema).unwrap();
        assert!(map["#/properties/name"].is_valid(&json!("Al")));
        assert!(!map["#/properties/name"].is_valid(&json!("A")));
    }

    // Message, schema path, evaluation path without `prefix`, and absolute location of each error.
    fn located_errors<'i>(
        errors: impl Iterator<Item = ValidationError<'i>>,
        prefix: &str,
    ) -> Vec<(String, String, String, Option<String>)> {
        errors
            .map(|error| {
                let evaluation_path = error
                    .evaluation_path()
                    .as_str()
                    .strip_prefix(prefix)
                    .expect("Evaluation path starts with the prefix")
                    .to_owned();
                (
                    error.to_string(),
                    error.schema_path().as_str().to_owned(),
                    evaluation_path,
                    error.absolute_keyword_location().map(ToString::to_string),
                )
            })
            .collect()
    }

    // The document with a root `$ref` to `pointer`.
    fn via_ref(document: &Value, pointer: &str) -> Validator {
        let mut document = document.clone();
        document
            .as_object_mut()
            .expect("Document is an object")
            .insert("$ref".to_owned(), json!(pointer));
        crate::validator_for(&document).expect("Valid schema")
    }

    #[test_case(
        &json!({"$defs": {"x": {"not": {"$ref": "#/$defs/x"}}}}),
        "#/$defs/x",
        &json!(1) ;
        "not over a self reference"
    )]
    #[test_case(
        &json!({"$defs": {"x": {"minimum": 5, "allOf": [{"$ref": "#/$defs/x"}]}}}),
        "#/$defs/x",
        &json!(1) ;
        "allOf over a self reference"
    )]
    #[test_case(
        &json!({"$id": "https://example.com/doc", "$defs": {"x": {"minimum": 5}}}),
        "#/$defs/x",
        &json!(1) ;
        "document with a base URI"
    )]
    #[test_case(
        &json!({
            "$id": "https://example.com/doc",
            "$defs": {"x": {"minimum": 5, "allOf": [{"$ref": "#/$defs/x"}]}}
        }),
        "#/$defs/x",
        &json!(1) ;
        "self reference in a document with a base URI"
    )]
    #[test_case(
        &json!({"$defs": {"r": {"$id": "http://example.com/r", "properties": {"a": {"type": "integer"}}}}}),
        "#/$defs/r/properties/a",
        &json!("s") ;
        "keyword in an embedded resource"
    )]
    #[test_case(
        &json!({"$defs": {"r": {
            "$id": "http://example.com/r",
            "properties": {"a": {"$ref": "#/$defs/y"}},
            "$defs": {"y": {"type": "integer"}}
        }}}),
        "#/$defs/r/properties/a",
        &json!("s") ;
        "pointer reference in an embedded resource"
    )]
    #[test_case(
        &json!({"$defs": {"r": {
            "$id": "http://example.com/r",
            "properties": {"a": {"$ref": "#y"}},
            "$defs": {"y": {"$anchor": "y", "type": "integer"}}
        }}}),
        "#/$defs/r/properties/a",
        &json!("s") ;
        "anchor reference in an embedded resource"
    )]
    fn test_validator_map_entry_matches_ref(document: &Value, pointer: &str, instance: &Value) {
        let map = crate::validator_map_for(document).expect("Valid schema");
        let entry = &map[pointer];
        let reference = via_ref(document, pointer);
        assert_eq!(entry.is_valid(instance), reference.is_valid(instance));
        assert_eq!(
            located_errors(entry.validate(instance).err().into_iter(), ""),
            located_errors(reference.validate(instance).err().into_iter(), "/$ref"),
        );
        assert_eq!(
            located_errors(entry.iter_errors(instance), ""),
            located_errors(reference.iter_errors(instance), "/$ref"),
        );
    }

    #[test]
    fn test_validator_map_entry_under_a_key_with_uri_delimiters() {
        let document = json!({"$defs": {"a b%/c": {"minimum": 5}}});
        let map = crate::validator_map_for(&document).expect("Valid schema");
        assert_eq!(
            located_errors(map["#/$defs/a b%~1c"].iter_errors(&json!(1)), ""),
            vec![(
                "1 is less than the minimum of 5".to_owned(),
                "/$defs/a b%~1c/minimum".to_owned(),
                "/minimum".to_owned(),
                None
            )]
        );
    }

    #[test]
    fn test_validator_map_entry_evaluate_locations() {
        let document = json!({"$id": "https://example.com/doc", "$defs": {"x": {"minimum": 5}}});
        let map = crate::validator_map_for(&document).expect("Valid schema");
        let evaluation = map["#/$defs/x"].evaluate(&json!(1));
        assert_eq!(
            serde_json::to_value(evaluation.list()).expect("Serializable"),
            json!({"valid": false, "details": [
                {
                    "valid": false,
                    "evaluationPath": "",
                    "schemaLocation": "https://example.com/doc#/$defs/x",
                    "instanceLocation": ""
                },
                {
                    "valid": false,
                    "evaluationPath": "/minimum",
                    "schemaLocation": "https://example.com/doc#/$defs/x/minimum",
                    "instanceLocation": "",
                    "errors": {"minimum": "1 is less than the minimum of 5"}
                }
            ]})
        );
    }

    // With `backtrack_limit(1)` the engine cannot finish matching `(?<=ab)c` against "abc", so the
    // `maxLength` error is the one either outcome reports.
    #[test]
    fn test_validator_map_entry_unfinished_match_locations() {
        let document = json!({"$defs": {"x": {"pattern": "(?<=ab)c", "maxLength": 1}}});
        let map = crate::options()
            .with_pattern_options(PatternOptions::fancy_regex().backtrack_limit(1))
            .build_map(&document)
            .expect("Valid schema");
        let entry = &map["#/$defs/x"];
        let instance = json!("abc");
        let expected = vec![(
            r#""abc" is longer than 1 character"#.to_owned(),
            "/$defs/x/maxLength".to_owned(),
            "/maxLength".to_owned(),
            None,
        )];
        assert_eq!(
            located_errors(entry.validate(&instance).err().into_iter(), ""),
            expected
        );
        assert_eq!(located_errors(entry.iter_errors(&instance), ""), expected);
        assert_eq!(
            serde_json::to_value(entry.evaluate(&instance).list()).expect("Serializable"),
            json!({"valid": false, "details": [
                {"valid": false, "evaluationPath": "", "schemaLocation": "/$defs/x", "instanceLocation": ""},
                {
                    "valid": false,
                    "evaluationPath": "/maxLength",
                    "schemaLocation": "/$defs/x/maxLength",
                    "instanceLocation": "",
                    "errors": {"maxLength": r#""abc" is longer than 1 character"#}
                }
            ]})
        );
    }

    const DRAFT4: &str = "http://json-schema.org/draft-04/schema#";
    const DRAFT6: &str = "http://json-schema.org/draft-06/schema#";
    const DRAFT7: &str = "http://json-schema.org/draft-07/schema#";
    const DRAFT201909: &str = "https://json-schema.org/draft/2019-09/schema";
    const DRAFT202012: &str = "https://json-schema.org/draft/2020-12/schema";

    // An entry below a subschema keeps the vocabularies its `$schema` declares: `minimum` is off.
    #[test_case("#/$defs/x" ; "subschema")]
    #[test_case("#/$defs/x/allOf/0" ; "child")]
    #[test_case("#/properties/a" ; "child through anchor")]
    fn test_validator_map_entry_in_the_vocabularies_its_schema_declares(pointer: &str) {
        let meta_schema = json!({
            "$id": "json-schema:///meta/no-validation",
            "$schema": DRAFT202012,
            "$vocabulary": {
                "https://json-schema.org/draft/2020-12/vocab/core": true,
                "https://json-schema.org/draft/2020-12/vocab/applicator": true,
                "https://json-schema.org/draft/2020-12/vocab/validation": false
            }
        });
        let registry = crate::Registry::new()
            .add("json-schema:///meta/no-validation", &meta_schema)
            .expect("Valid resource")
            .prepare()
            .expect("Registry builds");
        let document = json!({
            "properties": {"a": {"$ref": "#c"}},
            "$defs": {"x": {
                "$schema": "json-schema:///meta/no-validation",
                "allOf": [{"$anchor": "c", "minimum": 5}]
            }}
        });
        let map = crate::options()
            .with_registry(&registry)
            .build_map(&document)
            .expect("Valid schema");
        assert!(map[pointer].is_valid(&json!(1)));
    }

    // An entry is in the draft its subschema's `$schema` names, as a `$ref` to it is.
    #[test_case(DRAFT202012, &json!({"$schema": DRAFT4, "type": "integer"}), &json!(1.0), false ; "draft 4 type under 2020-12")]
    #[test_case(DRAFT201909, &json!({"$schema": DRAFT4, "type": "integer"}), &json!(1.0), false ; "draft 4 type under 2019-09")]
    #[test_case(DRAFT7, &json!({"$schema": DRAFT4, "type": "integer"}), &json!(1.0), false ; "draft 4 type under draft 7")]
    #[test_case(DRAFT202012, &json!({"$schema": DRAFT4, "maximum": 5, "exclusiveMaximum": true}), &json!(5), false ; "draft 4 boolean exclusiveMaximum under 2020-12")]
    #[test_case(DRAFT201909, &json!({"$schema": DRAFT4, "maximum": 5, "exclusiveMaximum": true}), &json!(5), false ; "draft 4 boolean exclusiveMaximum under 2019-09")]
    #[test_case(DRAFT7, &json!({"$schema": DRAFT4, "maximum": 5, "exclusiveMaximum": true}), &json!(5), false ; "draft 4 boolean exclusiveMaximum under draft 7")]
    #[test_case(DRAFT7, &json!({"$schema": DRAFT201909, "dependentRequired": {"foo": ["bar"]}}), &json!({"foo": 1}), false ; "2019-09 dependentRequired under draft 7")]
    #[test_case(DRAFT202012, &json!({"$schema": DRAFT201909, "prefixItems": [{"type": "string"}]}), &json!([1]), true ; "2019-09 prefixItems under 2020-12")]
    #[test_case(DRAFT202012, &json!({"$schema": DRAFT7, "prefixItems": [{"type": "string"}]}), &json!([1]), true ; "draft 7 prefixItems under 2020-12")]
    #[test_case(DRAFT201909, &json!({"$schema": DRAFT202012, "prefixItems": [{"type": "string"}]}), &json!([1]), false ; "2020-12 prefixItems under 2019-09")]
    #[test_case(DRAFT7, &json!({"$schema": DRAFT202012, "prefixItems": [{"type": "string"}]}), &json!([1]), false ; "2020-12 prefixItems under draft 7")]
    #[test_case(DRAFT202012, &json!({"$schema": DRAFT201909, "items": [{"type": "string"}]}), &json!([1]), false ; "2019-09 array items under 2020-12")]
    #[test_case(DRAFT202012, &json!({"$schema": DRAFT7, "items": [{"type": "string"}]}), &json!([1]), false ; "draft 7 array items under 2020-12")]
    #[test_case(DRAFT202012, &json!({"$schema": DRAFT7, "allOf": [{"$ref": "#/definitions/any", "type": "integer"}]}), &json!("x"), true ; "draft 7 keyword beside ref under 2020-12")]
    #[test_case(DRAFT201909, &json!({"$schema": DRAFT7, "allOf": [{"$ref": "#/definitions/any", "type": "integer"}]}), &json!("x"), true ; "draft 7 keyword beside ref under 2019-09")]
    #[test_case(DRAFT7, &json!({"$schema": DRAFT201909, "allOf": [{"$ref": "#/definitions/any", "type": "integer"}]}), &json!("x"), false ; "2019-09 keyword beside ref under draft 7")]
    #[test_case(DRAFT7, &json!({"$schema": DRAFT202012, "allOf": [{"$ref": "#/definitions/any", "type": "integer"}]}), &json!("x"), false ; "2020-12 keyword beside ref under draft 7")]
    #[test_case(DRAFT7, &json!({"$schema": DRAFT201909, "type": "string"}), &json!(1), false ; "2019-09 type under draft 7")]
    #[test_case(DRAFT6, &json!({"$schema": DRAFT202012, "type": "string"}), &json!(1), false ; "2020-12 type under draft 6")]
    #[test_case(DRAFT4, &json!({"$schema": DRAFT202012, "type": "string"}), &json!(1), false ; "2020-12 type under draft 4")]
    #[test_case(DRAFT202012, &json!({"$id": "https://example.com/x", "id": "https://example.com/x", "$schema": DRAFT4, "type": "integer"}), &json!(1.0), false ; "draft 4 resource under 2020-12")]
    #[test_case(DRAFT7, &json!({"$id": "https://example.com/x", "$schema": DRAFT201909, "dependentRequired": {"foo": ["bar"]}}), &json!({"foo": 1}), false ; "2019-09 resource under draft 7")]
    #[test_case(DRAFT7, &json!({"$id": "https://example.com/x", "$schema": DRAFT202012, "prefixItems": [{"type": "string"}]}), &json!([1]), false ; "2020-12 resource under draft 7")]
    fn test_validator_map_entry_in_the_draft_its_schema_names(
        root: &str,
        body: &Value,
        instance: &Value,
        expected: bool,
    ) {
        let inline =
            json!({"$schema": root, "properties": {"a": body}, "definitions": {"any": {}}});
        let target = json!({"$schema": root, "definitions": {"x": body, "any": {}}});
        let inline_map = crate::validator_map_for(&inline).expect("Valid schema");
        let target_map = crate::validator_map_for(&target).expect("Valid schema");
        assert_eq!(
            [
                inline_map["#/properties/a"].is_valid(instance),
                via_ref(&inline, "#/properties/a").is_valid(instance),
                target_map["#/definitions/x"].is_valid(instance),
                via_ref(&target, "#/definitions/x").is_valid(instance),
            ],
            [expected; 4]
        );
    }

    #[test]
    fn test_validator_map_with_registry() {
        let address_schema = json!({
            "type": "object",
            "properties": {
                "city": {"type": "string"},
                "zip": {"type": "string"}
            },
            "required": ["city"]
        });
        let registry = crate::Registry::new()
            .add("https://example.com/address.json", &address_schema)
            .expect("valid resource")
            .prepare()
            .expect("registry build failed");

        let schema = json!({
            "$defs": {
                "Address": {"$ref": "https://example.com/address.json"}
            }
        });
        let map = crate::options()
            .with_registry(&registry)
            .build_map(&schema)
            .unwrap();

        let v = map.get("#/$defs/Address").unwrap();
        assert!(v.is_valid(&json!({"city": "NYC", "zip": "10001"})));
        assert!(!v.is_valid(&json!({"zip": "10001"}))); // missing required "city"
    }

    #[test]
    fn test_validator_map_with_registry_multiple_refs() {
        let user_schema = json!({
            "type": "object",
            "properties": {"name": {"type": "string"}},
            "required": ["name"]
        });
        let role_schema = json!({
            "type": "string",
            "enum": ["admin", "user", "guest"]
        });
        let registry = crate::Registry::new()
            .add("https://example.com/user.json", &user_schema)
            .expect("valid resource")
            .add("https://example.com/role.json", &role_schema)
            .expect("valid resource")
            .prepare()
            .expect("registry build failed");

        let schema = json!({
            "$defs": {
                "User": {"$ref": "https://example.com/user.json"},
                "Role": {"$ref": "https://example.com/role.json"}
            }
        });
        let map = crate::options()
            .with_registry(&registry)
            .build_map(&schema)
            .unwrap();

        assert!(map["#/$defs/User"].is_valid(&json!({"name": "Alice"})));
        assert!(!map["#/$defs/User"].is_valid(&json!({})));
        assert!(map["#/$defs/Role"].is_valid(&json!("admin")));
        assert!(!map["#/$defs/Role"].is_valid(&json!("superuser")));
    }

    #[cfg(all(feature = "resolve-async", not(target_family = "wasm")))]
    #[tokio::test]
    async fn test_async_validator_map_with_registry() {
        let address_schema = json!({
            "type": "object",
            "properties": {"city": {"type": "string"}},
            "required": ["city"]
        });
        let registry = crate::Registry::new()
            .add("https://example.com/address.json", &address_schema)
            .expect("valid resource")
            .prepare()
            .expect("registry build failed");

        let schema = json!({
            "$defs": {
                "Address": {"$ref": "https://example.com/address.json"}
            }
        });
        let map = crate::async_options()
            .with_registry(&registry)
            .build_map(&schema)
            .await
            .unwrap();

        let v = map.get("#/$defs/Address").unwrap();
        assert!(v.is_valid(&json!({"city": "NYC"})));
        assert!(!v.is_valid(&json!({})));
    }

    #[cfg(all(feature = "resolve-async", not(target_family = "wasm")))]
    #[tokio::test]
    async fn test_async_validator_map_with_registry_multiple_refs() {
        let user_schema = json!({
            "type": "object",
            "properties": {"name": {"type": "string"}},
            "required": ["name"]
        });
        let role_schema = json!({
            "type": "string",
            "enum": ["admin", "user", "guest"]
        });
        let registry = crate::Registry::new()
            .add("https://example.com/user.json", &user_schema)
            .expect("valid resource")
            .add("https://example.com/role.json", &role_schema)
            .expect("valid resource")
            .prepare()
            .expect("registry build failed");

        let schema = json!({
            "$defs": {
                "User": {"$ref": "https://example.com/user.json"},
                "Role": {"$ref": "https://example.com/role.json"}
            }
        });
        let map = crate::async_options()
            .with_registry(&registry)
            .build_map(&schema)
            .await
            .unwrap();

        assert!(map["#/$defs/User"].is_valid(&json!({"name": "Alice"})));
        assert!(!map["#/$defs/User"].is_valid(&json!({})));
        assert!(map["#/$defs/Role"].is_valid(&json!("admin")));
        assert!(!map["#/$defs/Role"].is_valid(&json!("superuser")));
    }

    #[test_case(&json!({"minItems": 2}), &json!([1, 2]), &json!({"valid": true, "details": [
        {"valid": true, "evaluationPath": "", "schemaLocation": "", "instanceLocation": ""},
        {"valid": true, "evaluationPath": "/minItems", "schemaLocation": "/minItems", "instanceLocation": ""}
    ]}); "minItems valid")]
    #[test_case(&json!({"minItems": 2}), &json!([1]), &json!({"valid": false, "details": [
        {"valid": false, "evaluationPath": "", "schemaLocation": "", "instanceLocation": ""},
        {"valid": false, "evaluationPath": "/minItems", "schemaLocation": "/minItems", "instanceLocation": "",
         "errors": {"minItems": "[1] has less than 2 items"}}
    ]}); "minItems invalid")]
    #[test_case(&json!({"maxItems": 1}), &json!([1, 2]), &json!({"valid": false, "details": [
        {"valid": false, "evaluationPath": "", "schemaLocation": "", "instanceLocation": ""},
        {"valid": false, "evaluationPath": "/maxItems", "schemaLocation": "/maxItems", "instanceLocation": "",
         "errors": {"maxItems": "[1,2] has more than 1 item"}}
    ]}); "maxItems invalid")]
    #[test_case(&json!({"minLength": 2}), &json!("a"), &json!({"valid": false, "details": [
        {"valid": false, "evaluationPath": "", "schemaLocation": "", "instanceLocation": ""},
        {"valid": false, "evaluationPath": "/minLength", "schemaLocation": "/minLength", "instanceLocation": "",
         "errors": {"minLength": "\"a\" is shorter than 2 characters"}}
    ]}); "minLength invalid")]
    #[test_case(&json!({"maxLength": 1}), &json!("ab"), &json!({"valid": false, "details": [
        {"valid": false, "evaluationPath": "", "schemaLocation": "", "instanceLocation": ""},
        {"valid": false, "evaluationPath": "/maxLength", "schemaLocation": "/maxLength", "instanceLocation": "",
         "errors": {"maxLength": "\"ab\" is longer than 1 character"}}
    ]}); "maxLength invalid")]
    #[test_case(&json!({"minProperties": 1}), &json!({}), &json!({"valid": false, "details": [
        {"valid": false, "evaluationPath": "", "schemaLocation": "", "instanceLocation": ""},
        {"valid": false, "evaluationPath": "/minProperties", "schemaLocation": "/minProperties", "instanceLocation": "",
         "errors": {"minProperties": "{} has less than 1 property"}}
    ]}); "minProperties invalid")]
    #[test_case(&json!({"maxProperties": 0}), &json!({"a": 1}), &json!({"valid": false, "details": [
        {"valid": false, "evaluationPath": "", "schemaLocation": "", "instanceLocation": ""},
        {"valid": false, "evaluationPath": "/maxProperties", "schemaLocation": "/maxProperties", "instanceLocation": "",
         "errors": {"maxProperties": "{\"a\":1} has more than 0 properties"}}
    ]}); "maxProperties invalid")]
    fn size_keyword_output(schema: &Value, instance: &Value, expected: &Value) {
        let validator = crate::validator_for(schema).expect("Valid schema");
        let list = serde_json::to_value(validator.evaluate(instance).list()).expect("List output");
        assert_eq!(&list, expected);
    }

    #[test_case(&json!({"type": "null"}), &json!("secret"); "null")]
    #[test_case(&json!({"type": "boolean"}), &json!("secret"); "boolean")]
    #[test_case(&json!({"type": "string"}), &json!(["secret"]); "string")]
    #[test_case(&json!({"type": "array"}), &json!("secret"); "array")]
    #[test_case(&json!({"type": "array", "items": {"type": "string"}}), &json!("secret"); "array with items")]
    #[test_case(&json!({"type": "object"}), &json!("secret"); "object")]
    #[test_case(&json!({"type": "number"}), &json!("secret"); "number")]
    #[test_case(&json!({"type": "integer"}), &json!("secret"); "integer")]
    #[test_case(&json!({"type": ["integer", "null"]}), &json!("secret"); "several types")]
    #[test_case(&json!({"minLength": 10}), &json!("secret"); "min length")]
    #[test_case(&json!({"maxLength": 1}), &json!("secret".repeat(30)); "message longer than the stack buffer")]
    fn evaluate_masked_message_matches_validate(schema: &Value, instance: &Value) {
        let validator = crate::validator_for(schema).expect("Valid schema");
        let expected = validator
            .validate(instance)
            .expect_err("Should fail")
            .masked_with("[REDACTED]")
            .to_string();
        let evaluation = validator.evaluate(instance);
        let messages: Vec<_> = evaluation
            .iter_errors()
            .map(|entry| entry.error.masked_with("[REDACTED]").to_string())
            .collect();
        assert_eq!(messages, vec![expected]);
    }

    #[test_case(&json!({"type": "integer"}), &json!("secret"); "type")]
    #[test_case(&json!({"type": ["integer", "null"]}), &json!("secret"); "several types")]
    #[test_case(&json!({"enum": ["x", "y"]}), &json!("secret"); "enum")]
    #[test_case(&json!({"minLength": 10}), &json!("secret"); "min length")]
    #[test_case(&json!({"format": "email"}), &json!("secret"); "format")]
    #[test_case(&json!({"oneOf": [{"type": "string"}, {"minLength": 1}]}), &json!("secret"); "one of")]
    #[test_case(&json!({"anyOf": [{"type": "integer"}, {"const": 1}]}), &json!("secret"); "any of")]
    #[test_case(&json!({"not": {"type": "string"}}), &json!("secret"); "not")]
    #[test_case(&json!({"properties": {"a": false}}), &json!({"a": "secret"}); "false property")]
    #[test_case(&json!({"properties": {"a": {"type": "integer"}}}), &json!({"a": "secret"}); "property")]
    #[test_case(&json!({"additionalProperties": false}), &json!({"a": "secret"}); "additional properties")]
    #[test_case(&json!({"propertyNames": {"maxLength": 1}}), &json!({"secret": 1}); "property names")]
    #[test_case(&json!({"unevaluatedProperties": false}), &json!({"a": "secret"}); "unevaluated properties")]
    #[test_case(&json!({"prefixItems": [true], "items": false}), &json!([1, "secret"]); "false items")]
    #[test_case(&json!({"$schema": "https://json-schema.org/draft/2019-09/schema", "items": [true], "additionalItems": {"type": "integer"}}), &json!([1, "secret"]); "additional items")]
    #[test_case(&json!({"type": "array", "minItems": 2, "items": {"type": "string"}}), &json!(["secret"]); "min items")]
    #[test_case(&json!({"type": "array", "items": {"type": "string"}}), &json!("secret"); "array type")]
    #[test_case(&json!({"contains": {"type": "integer"}}), &json!(["secret"]); "contains")]
    #[test_case(&json!({"contains": {"type": "string"}, "maxContains": 0}), &json!(["secret"]); "max contains")]
    #[test_case(&json!({"unevaluatedItems": false}), &json!(["secret"]); "unevaluated items")]
    #[test_case(&json!({"dependentSchemas": {"a": {"properties": {"a": {"type": "integer"}}}}}), &json!({"a": "secret"}); "dependent schemas")]
    #[test_case(&json!({"$schema": "http://json-schema.org/draft-07/schema#", "dependencies": {"a": {"properties": {"a": {"type": "integer"}}}}}), &json!({"a": "secret"}); "dependencies")]
    #[test_case(&json!({"$ref": "#/$defs/a", "$defs": {"a": {"type": "integer"}}}), &json!("secret"); "reference")]
    fn evaluate_messages_masked(schema: &Value, instance: &Value) {
        let validator = crate::options()
            .should_validate_formats(true)
            .build(schema)
            .expect("Valid schema");
        let evaluation = validator.evaluate(instance);
        let plain: Vec<_> = evaluation
            .iter_errors()
            .map(|entry| entry.error.to_string())
            .collect();
        let masked: Vec<_> = evaluation
            .iter_errors()
            .map(|entry| entry.error.masked_with("[REDACTED]").to_string())
            .collect();
        assert!(plain.iter().any(|message| message.contains("secret")));
        assert!(
            masked.iter().all(|message| !message.contains("secret")),
            "{masked:?}"
        );
        assert!(masked.iter().any(|message| message.contains("[REDACTED]")));
    }

    #[test]
    fn evaluate_masked_message_reworded() {
        // The masked message counts the unexpected items instead of listing them.
        let validator =
            crate::validator_for(&json!({"unevaluatedItems": false})).expect("Valid schema");
        let evaluation = validator.evaluate(&json!(["secret"]));
        let messages: Vec<_> = evaluation
            .iter_errors()
            .map(|entry| entry.error.masked_with("[REDACTED]").to_string())
            .collect();
        assert_eq!(
            messages,
            vec![
                "Unevaluated items are not allowed (1 item)",
                "False schema does not allow [REDACTED]",
            ]
        );
    }

    #[test_case(&json!({"unevaluatedItems": false}), &json!(["a"]); "masked message reworded")]
    #[test_case(&json!({"items": {"maxLength": 1}}), &json!(["ab"]); "masked value inside the message")]
    fn evaluate_message_into_inner_leaves_out_the_masked_message(schema: &Value, instance: &Value) {
        let validator = crate::validator_for(schema).expect("Valid schema");
        let evaluation = validator.evaluate(instance);
        let messages: Vec<_> = evaluation
            .iter_errors()
            .map(|entry| entry.error.clone().into_inner())
            .collect();
        let displayed: Vec<_> = evaluation
            .iter_errors()
            .map(|entry| entry.error.to_string())
            .collect();
        assert_eq!(messages, displayed);
    }

    #[test_case(|evaluation: &crate::Evaluation| serde_json::to_string(&evaluation.list()).expect("List output"), |evaluation: &crate::Evaluation| serde_json::to_string(&evaluation.list().masked_with("[REDACTED]")).expect("List output"); "list")]
    #[test_case(|evaluation: &crate::Evaluation| serde_json::to_string(&evaluation.hierarchical()).expect("Hierarchical output"), |evaluation: &crate::Evaluation| serde_json::to_string(&evaluation.hierarchical().masked_with("[REDACTED]")).expect("Hierarchical output"); "hierarchical")]
    #[test_case(|evaluation: &crate::Evaluation| evaluation.iter_errors().map(|entry| entry.to_string()).collect(), |evaluation: &crate::Evaluation| evaluation.iter_errors().map(|entry| entry.masked_with("[REDACTED]").to_string()).collect(); "entries")]
    fn evaluate_outputs_masked(
        plain: fn(&crate::Evaluation) -> String,
        masked: fn(&crate::Evaluation) -> String,
    ) {
        let validator = crate::validator_for(&json!({
            "properties": {"password": {"minLength": 8}, "items": {"unevaluatedItems": false}}
        }))
        .expect("Valid schema");
        let evaluation = validator.evaluate(&json!({"password": "secret", "items": ["secret"]}));
        let masked = masked(&evaluation);
        assert!(plain(&evaluation).contains("secret"));
        assert!(!masked.contains("secret"), "{masked}");
        assert!(masked.contains("[REDACTED]"), "{masked}");
    }

    #[test_case(|evaluation: &crate::Evaluation| evaluation.iter_errors().map(|entry| entry.error.masked().to_string()).collect(), |evaluation: &crate::Evaluation| evaluation.iter_errors().map(|entry| entry.error.masked_with("value").to_string()).collect(); "descriptions")]
    #[test_case(|evaluation: &crate::Evaluation| evaluation.iter_errors().map(|entry| entry.masked().to_string()).collect(), |evaluation: &crate::Evaluation| evaluation.iter_errors().map(|entry| entry.masked_with("value").to_string()).collect(); "entries")]
    #[test_case(|evaluation: &crate::Evaluation| serde_json::to_string(&evaluation.list().masked()).expect("List output"), |evaluation: &crate::Evaluation| serde_json::to_string(&evaluation.list().masked_with("value")).expect("List output"); "list")]
    #[test_case(|evaluation: &crate::Evaluation| serde_json::to_string(&evaluation.hierarchical().masked()).expect("Hierarchical output"), |evaluation: &crate::Evaluation| serde_json::to_string(&evaluation.hierarchical().masked_with("value")).expect("Hierarchical output"); "hierarchical")]
    fn evaluate_outputs_masked_with_value_by_default(
        masked: fn(&crate::Evaluation) -> String,
        explicit: fn(&crate::Evaluation) -> String,
    ) {
        let validator = crate::validator_for(&json!({"properties": {"a": {"type": "integer"}}}))
            .expect("Valid schema");
        let evaluation = validator.evaluate(&json!({"a": "secret"}));
        let masked = masked(&evaluation);
        assert!(!masked.contains("secret"), "{masked}");
        assert_eq!(masked, explicit(&evaluation));
    }

    #[test]
    fn evaluate_entries_masked() {
        let validator = crate::validator_for(&json!({
            "properties": {"a": {"type": "integer"}},
            "minProperties": 2
        }))
        .expect("Valid schema");
        let evaluation = validator.evaluate(&json!({"a": "secret"}));
        let entries: Vec<_> = evaluation
            .iter_errors()
            .map(|entry| entry.masked_with("[REDACTED]").to_string())
            .collect();
        assert_eq!(
            entries,
            vec![
                "[REDACTED] has less than 2 properties",
                r#"/a: [REDACTED] is not of type "integer""#,
            ]
        );
    }
}
