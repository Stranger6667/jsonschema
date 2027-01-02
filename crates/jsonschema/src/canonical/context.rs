//! Shared state for one canonicalization run.
use std::{
    borrow::Cow,
    cell::{Cell, OnceCell, RefCell},
    collections::{BTreeMap, BTreeSet},
    mem,
    sync::{
        atomic::{AtomicU64, Ordering as AtomicOrdering},
        Arc, Mutex,
    },
};

use ahash::{AHashMap, AHashSet};

use jsonschema_regex::{SearchLengths, StringSearch};
use referencing::Draft;

use crate::{
    canonical::{
        emptiness,
        intersections::{Intersection, Intersections, SchemaPair},
        ir::{NodeSharing, NumberForm, Schema, StringFormat, UncheckableKeyword, Verdict},
        schema::DefinitionMap,
        value_checks::{CheckedValue, PastCheck, ValueCheck, ValueChecks},
    },
    compiler::formats_are_assertions_by_default,
    keywords::format::BuiltinFormat,
    options::{PatternEngineOptions, PatternSyntax},
    regex::{Compiled, RegexEngine},
};

/// Containment pairs the proofs of one run may assume at once. Each nested pair opens two more
/// bodies one level deeper on the stack, and a proof needing more decides nothing.
pub(crate) const ASSUMED_PAIRS: usize = 64;

/// Two definition keys, `(inner, outer)`: a target and one a containment proof holds it inside.
type TargetPair = (Arc<str>, Arc<str>);

/// Past this many remembered nodes a run walks them again rather than grow without end.
const UNCHECKABLE_CACHE_CAPACITY: usize = 1 << 16;

/// Patterns compiled under one document's engine, shared by every run over it.
pub(crate) type SharedRegexes = Arc<Mutex<AHashMap<Arc<str>, Option<Arc<CompiledMatcher>>>>>;

pub(crate) enum CompiledMatcher {
    Regex(Compiled<regex::Regex>),
    FancyRegex(Compiled<fancy_regex::Regex>),
}

impl CompiledMatcher {
    /// `None` where the engine cannot finish the match, e.g. on reaching the backtrack limit.
    fn is_match(&self, text: &str) -> Option<bool> {
        match self {
            Self::Regex(regex) => regex.is_match(text).ok(),
            Self::FancyRegex(regex) => regex.is_match(text).ok(),
        }
    }
}

/// Which numbers `integer` accepts.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) enum IntegerRule {
    /// Every number without a fractional part, `1.0` included.
    WholeNumbers,
    /// Only a number written without a fraction, which is what Draft 4 says. `1.0` is a number
    /// that is not an integer.
    WrittenWithoutFraction,
}

impl IntegerRule {
    pub(crate) fn of(draft: Draft) -> Self {
        if matches!(draft, Draft::Draft4) {
            Self::WrittenWithoutFraction
        } else {
            Self::WholeNumbers
        }
    }
}

/// The values a custom `format` check reads; others pass it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) enum CheckedValues {
    Strings,
    Numbers,
}

/// How formats without a built-in check are read.
#[derive(Clone, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) struct FormatSettings {
    /// Whether a format without a check asserts nothing.
    pub(crate) ignores_unknown: bool,
    /// The formats that a check of the caller's own decides. `None` where there are none.
    custom: Option<Arc<BTreeMap<String, CheckedValues>>>,
}

impl FormatSettings {
    pub(crate) fn add_custom(&mut self, name: String, checked: CheckedValues) {
        Arc::make_mut(self.custom.get_or_insert_default()).insert(name, checked);
    }
}

/// The draft a resource is written in and whether its `format` is an assertion.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) struct Dialect {
    pub(crate) draft: Draft,
    pub(crate) asserts_formats: bool,
}

impl Dialect {
    /// The dialect of a resource written in `draft` inside a document of this one.
    /// `format_assertion` is what the caller said about asserting `format`, which holds in every
    /// resource.
    pub(crate) fn of_resource(self, draft: Draft, format_assertion: Option<bool>) -> Self {
        if draft == self.draft {
            return self;
        }
        Self {
            draft,
            asserts_formats: format_assertion
                .unwrap_or_else(|| formats_are_assertions_by_default(draft)),
        }
    }
}

/// The next value [`CanonicalizationContext::generation`] hands out; zero is never one.
static NEXT_GENERATION: AtomicU64 = AtomicU64::new(1);

fn next_generation() -> u64 {
    NEXT_GENERATION.fetch_add(1, AtomicOrdering::Relaxed)
}

pub(crate) struct CanonicalizationContext {
    /// Changes whenever what the context can read changes, so a node normalized under one
    /// generation is known to stay normal under it alone.
    generation: u64,
    draft: Draft,
    integers: IntegerRule,
    pattern_options: PatternEngineOptions,
    /// When false `format` is an annotation, constrains nothing, and is dropped.
    validate_formats: bool,
    /// Whether the caller said to assert `format` or not, which then holds in every resource.
    /// `None` leaves it to each resource's draft.
    format_assertion: Option<bool>,
    formats: FormatSettings,
    /// The draft of the resource the schema this run reads belongs to, where the run reads a
    /// schema selected out of a document rather than the document.
    selected_from: Option<Draft>,
    /// `None` caches a rejected pattern so callers don't recompile it.
    regex_cache: RefCell<AHashMap<Arc<str>, Option<Arc<CompiledMatcher>>>>,
    /// The compiled patterns of the document this run reads, which outlive it: every run over that
    /// document translates and compiles the same texts under the same engine.
    shared_regexes: Option<SharedRegexes>,
    /// `None` caches a pattern no lengths are derived for.
    pattern_lengths: RefCell<AHashMap<Arc<str>, Option<SearchLengths>>>,
    /// Whether every string the first pattern finds a match in the second one finds one in too,
    /// `false` where undecided. Asked for far more often than [`Self::pattern_strings`], whose key
    /// allocates.
    pattern_inclusions: RefCell<AHashMap<PatternPair, bool>>,
    /// The result of each search for a string that some patterns match and others do not.
    pattern_strings: RefCell<AHashMap<PatternSets, StringSearch>>,
    /// An `allOf` over unions takes the product of their branches, which reaches the same pair
    /// of nodes many times.
    intersections: RefCell<Intersections>,
    /// Verdicts on values checked against a schema.
    value_checks: RefCell<ValueChecks>,
    /// The intersections being computed. A union compares its branches by intersecting them, and a
    /// branch may be a `$ref` whose target leads back to a pair further up the stack.
    unfinished: RefCell<AHashSet<SchemaPair>>,
    /// The union each `oneOf` read so far accepts the same values as, or `None` where it has none.
    /// Kept like `intersections`: what an assumption decided is gone with it.
    one_of_unions: RefCell<AHashMap<Schema, Option<Schema>>>,
    /// Every containment query reads the keywords of the node it asks about, and the object walks
    /// ask about the same handful of nodes once per piece they cut out.
    uncheckable_keywords: RefCell<AHashMap<Schema, Arc<BTreeSet<Arc<str>>>>>,
    /// An intersection reached during this run that the canonical form cannot express exactly.
    /// Nodes built around it may already be wrong, so the whole run is discarded rather than the site.
    inexact_intersection: Cell<bool>,
    /// A string was decided by a keyword no checker covers, which a validator with that checker may
    /// not agree with. Nothing proven through such a reading holds.
    unchecked_reading: Cell<bool>,
    /// The targets an intersection may read through. Absent while a document is being canonicalized,
    /// where bodies are still arriving.
    definitions: Option<Arc<DefinitionMap>>,
    /// The targets that lie on a reference cycle, which no walk reads through: it would not
    /// terminate. Every other target of the same map is read through as usual.
    cyclic: BTreeSet<Arc<str>>,
    /// The targets a containment proof may assume one inside another. Found over `definitions` on
    /// the first pair a proof asks about.
    guarded: OnceCell<AHashSet<Arc<str>>>,
    /// The pairs the containment proofs in progress assume, outermost first.
    assumed: RefCell<Vec<TargetPair>>,
    /// The pairs decided by a proof that started with nothing assumed, and whether each held. Those
    /// outcomes rest on no assumption, so they hold for the whole run. A list: a run starts a
    /// handful of such proofs, and creating a hashed map costs every run that starts none.
    decided: RefCell<Vec<(TargetPair, bool)>>,
    /// The pairs a nested proof was started for under the assumptions now in force.
    attempted: RefCell<Vec<TargetPair>>,
    /// The targets whose bodies are being read in place of their pointers, outermost first.
    opened: RefCell<Vec<Arc<str>>>,
    /// Whether a containment proof took every intersection it was allowed.
    proof_outgrew: Cell<bool>,
    /// Whether each node asked about so far names a target this run cannot read, itself or through
    /// the targets it names. A value is checked against one schema at every level of the value, and
    /// each check asks about the same nodes.
    unreadable: RefCell<AHashMap<Schema, bool>>,
    /// Intersections this run may still take before giving up. An `allOf` over unions multiplies them.
    intersections_left: Cell<u64>,
    /// Variants the conditional splits of this run may still produce. Nesting multiplies them.
    variants_left: Cell<u64>,
    /// Intersections this run has taken, which a run that gives up early leaves short of the budget.
    #[cfg(test)]
    intersections_taken: Cell<u64>,
    /// Set where a conditional split asked for more cases than were left.
    outgrew_cases: Cell<bool>,
    /// Address of the first subschema whose parse declined, for the pointer naming it. Compared
    /// against the document's nodes, never read through.
    declined_at: Cell<Option<usize>>,
    /// Whether a search for candidate instances is running.
    searching_candidates: Cell<bool>,
    /// This run's settings reading no targets, built on first use.
    written: OnceCell<Box<CanonicalizationContext>>,
    _node_sharing: NodeSharing,
}

/// Intersections one run may take before giving up and leaving the document `Raw`; a row of
/// `allOf`s over unions exceeds it.
const INTERSECTION_BUDGET: u64 = 1_000_000;

/// Variants the conditional splits of one run may produce before the document stays `Raw`.
const VARIANT_BUDGET: u64 = 4096;

/// What a run may still spend, and what it gave up on so far.
#[derive(Clone, Copy)]
pub(crate) struct Allowance {
    intersections_left: u64,
    variants_left: u64,
    outgrew_cases: bool,
    inexact_intersection: bool,
}

impl Allowance {
    /// What a run starts with.
    pub(crate) fn whole_run() -> Self {
        Self::of(INTERSECTION_BUDGET)
    }

    pub(crate) fn of(intersections: u64) -> Self {
        Self {
            intersections_left: intersections,
            variants_left: VARIANT_BUDGET,
            outgrew_cases: false,
            inexact_intersection: false,
        }
    }

    /// Whether what the run built is exact: it approximated nothing and did not run out.
    pub(crate) fn is_exact(&self) -> bool {
        !self.inexact_intersection && self.intersections_left > 0
    }
}

impl CanonicalizationContext {
    pub(crate) fn new(
        draft: Draft,
        pattern_options: PatternEngineOptions,
        validate_formats: bool,
    ) -> Self {
        Self {
            generation: next_generation(),
            draft,
            integers: IntegerRule::of(draft),
            pattern_options,
            validate_formats,
            format_assertion: None,
            formats: FormatSettings::default(),
            selected_from: None,
            regex_cache: RefCell::new(AHashMap::new()),
            shared_regexes: None,
            pattern_lengths: RefCell::new(AHashMap::new()),
            pattern_inclusions: RefCell::new(AHashMap::new()),
            pattern_strings: RefCell::new(AHashMap::new()),
            intersections: RefCell::default(),
            value_checks: RefCell::default(),
            unfinished: RefCell::new(AHashSet::new()),
            one_of_unions: RefCell::new(AHashMap::new()),
            uncheckable_keywords: RefCell::new(AHashMap::new()),
            inexact_intersection: Cell::new(false),
            unchecked_reading: Cell::new(false),
            intersections_left: Cell::new(INTERSECTION_BUDGET),
            variants_left: Cell::new(VARIANT_BUDGET),
            #[cfg(test)]
            intersections_taken: Cell::new(0),
            outgrew_cases: Cell::new(false),
            declined_at: Cell::new(None),
            searching_candidates: Cell::new(false),
            definitions: None,
            cyclic: BTreeSet::new(),
            guarded: OnceCell::new(),
            assumed: RefCell::new(Vec::new()),
            decided: RefCell::new(Vec::new()),
            attempted: RefCell::new(Vec::new()),
            opened: RefCell::new(Vec::new()),
            proof_outgrew: Cell::new(false),
            unreadable: RefCell::new(AHashMap::new()),
            written: OnceCell::new(),
            _node_sharing: NodeSharing::start(),
        }
    }

    /// The same context, keeping what it compiles for the next run over the same document.
    pub(crate) fn sharing_regexes(mut self, regexes: SharedRegexes) -> Self {
        self.shared_regexes = Some(regexes);
        self
    }

    /// The same context, reading intersections through `definitions`. The caller passes a map only
    /// when it is complete, and names the targets on a cycle, which stay unread.
    pub(crate) fn resolving(
        mut self,
        definitions: Arc<DefinitionMap>,
        cyclic: BTreeSet<Arc<str>>,
    ) -> Self {
        self.definitions = Some(definitions);
        self.cyclic = cyclic;
        self.generation = next_generation();
        self.written = OnceCell::new();
        self
    }

    /// Identifies what this context can read; see [`Schema::normal_object`].
    pub(crate) fn generation(&self) -> u64 {
        self.generation
    }

    /// The same context, allowed `budget` intersections rather than a whole document's worth.
    pub(crate) fn within(mut self, budget: u64) -> Self {
        self.intersections_left = Cell::new(budget);
        self.generation = next_generation();
        self
    }

    /// The targets this run reads through.
    pub(crate) fn targets(&self) -> &DefinitionMap {
        self.definitions
            .as_deref()
            .expect("a merge run reads targets")
    }

    /// The targets, for a merge pass to update. What the run already remembers stays: a pass
    /// merges a body only after every body it reads is in its final form.
    pub(crate) fn targets_mut(&mut self) -> &mut DefinitionMap {
        let definitions = self
            .definitions
            .as_mut()
            .expect("a merge run reads targets");
        // Held here alone, so the edit lands in place instead of copying the map per body.
        debug_assert_eq!(
            Arc::strong_count(definitions),
            1,
            "a merge run holds its targets alone"
        );
        // Found over the bodies, so an edited map is asked again.
        self.generation = next_generation();
        self.guarded.take();
        self.decided.get_mut().clear();
        self.unreadable.get_mut().clear();
        self.value_checks.take();
        Arc::make_mut(definitions)
    }

    pub(crate) fn into_targets(self) -> DefinitionMap {
        Arc::unwrap_or_clone(self.definitions.expect("a merge run reads targets"))
    }

    pub(crate) fn pattern_options(&self) -> PatternEngineOptions {
        self.pattern_options
    }

    /// Whether `text` satisfies `format`, or `None` when the format is not one of the built-ins.
    pub(crate) fn format_accepts(&self, format: &StringFormat, text: &str) -> Option<bool> {
        if self.pattern_options.syntax() == PatternSyntax::Engine
            && matches!(format, StringFormat::Builtin(BuiltinFormat::Regex))
        {
            return Some(crate::keywords::format::engine_accepts_regex(
                self.pattern_options,
                text,
            ));
        }
        format.is_valid(text)
    }

    /// The targets a set operation reads through; absent while a document is being canonicalized.
    pub(crate) fn definitions(&self) -> Option<&DefinitionMap> {
        self.definitions.as_deref()
    }

    /// The body `uri` names, or `None` where this run reads no targets and where reading through
    /// this one would not terminate.
    pub(crate) fn definition(&self, uri: &str) -> Option<&Schema> {
        if self.cyclic.contains(uri) {
            return None;
        }
        self.definitions.as_ref()?.get(uri)
    }

    /// Whether `schema` holds a pointer this run cannot read, where
    /// [`Self::remember_unreadable`] recorded it.
    pub(crate) fn holds_unreadable(&self, schema: &Schema) -> Option<bool> {
        self.unreadable.borrow().get(schema).copied()
    }

    pub(crate) fn remember_unreadable(&self, schema: &Schema, unreadable: bool) {
        self.unreadable
            .borrow_mut()
            .insert(schema.clone(), unreadable);
    }

    /// The body `uri` names where a containment proof may assume it inside another target, cycle
    /// or not: a proof opens it once per assumption and reads the pointer inside as assumed.
    pub(crate) fn guarded_target(&self, uri: &str) -> Option<&Schema> {
        if !self.guards(uri) {
            return None;
        }
        self.definitions.as_ref()?.get(uri)
    }

    /// Runs `proof` with target `inner` assumed inside `outer`; the assumption is gone when
    /// it returns. `None` where either target is not guarded, where an assumption in force already
    /// holds `inner` inside or `outer` around something, or past [`ASSUMED_PAIRS`].
    ///
    /// The intersections taken meanwhile rest on the assumption, so they are remembered only while
    /// it holds.
    pub(crate) fn assuming_contained<T>(
        &self,
        inner: &Arc<str>,
        outer: &Arc<str>,
        proof: impl FnOnce() -> T,
    ) -> Option<T> {
        // Sound by induction on the value. Every cycle through a guarded target passes a property
        // value, an array element or a property name, so a proof reaches an assumed pair again on a
        // proper part of the value it started from, or in place on a pair of targets these reach
        // in place - never on these two themselves. A cycle closing in place would reach the pair on
        // the same value, where the assumption would only justify itself.
        if !self.guards(inner) || !self.guards(outer) {
            return None;
        }
        let depth = {
            let assumed = self.assumed.borrow();
            // Each target enters each side once, so nesting stays within the targets a parse
            // already walked; otherwise every pair of targets a union reaches nests another level.
            if assumed.len() >= ASSUMED_PAIRS
                || assumed.iter().any(|(assumed_inner, assumed_outer)| {
                    assumed_inner == inner || assumed_outer == outer
                })
            {
                return None;
            }
            assumed.len()
        };
        self.assumed
            .borrow_mut()
            .push((Arc::clone(inner), Arc::clone(outer)));
        let _held = Held {
            ctx: self,
            depth,
            outside: self.intersections.take(),
            outside_checks: self.value_checks.take(),
            unfinished: self.unfinished.take(),
            outside_unions: self.one_of_unions.take(),
            attempted: self.attempted.take(),
        };
        Some(proof())
    }

    /// Whether a proof of `inner` inside `outer` started with nothing assumed held, where this run
    /// has one. Asked with assumptions in force there is none: an outcome under them is theirs.
    pub(crate) fn decided_containment(&self, inner: &Arc<str>, outer: &Arc<str>) -> Option<bool> {
        if self.assumes_any() {
            return None;
        }
        self.decided
            .borrow()
            .iter()
            .find(|((known_inner, known_outer), _)| known_inner == inner && known_outer == outer)
            .map(|(_, held)| *held)
    }

    /// Record how a proof of `inner` inside `outer` ended, kept only where it started with nothing
    /// assumed.
    pub(crate) fn record_containment(&self, inner: &Arc<str>, outer: &Arc<str>, held: bool) {
        if self.assumes_any() {
            return;
        }
        debug_assert!(
            self.decided_containment(inner, outer).is_none(),
            "a decided pair is read back, not proven again"
        );
        self.decided
            .borrow_mut()
            .push(((Arc::clone(inner), Arc::clone(outer)), held));
    }

    /// Note that a nested proof of `inner` inside `outer` starts under the assumptions in force.
    pub(crate) fn note_attempt(&self, inner: &Arc<str>, outer: &Arc<str>) {
        debug_assert!(self.assumes_any(), "nested proofs start inside a proof");
        if !self.was_attempted(inner, outer) {
            self.attempted
                .borrow_mut()
                .push((Arc::clone(inner), Arc::clone(outer)));
        }
    }

    /// Whether a nested proof of `inner` inside `outer` already ran under the assumptions in force.
    pub(crate) fn was_attempted(&self, inner: &Arc<str>, outer: &Arc<str>) -> bool {
        self.assumes_any()
            && self
                .attempted
                .borrow()
                .iter()
                .any(|(attempted_inner, attempted_outer)| {
                    attempted_inner == inner && attempted_outer == outer
                })
    }

    /// Runs `read` on the body `uri` names, a guarded target on a cycle included. `None` where it
    /// has no such body, or where that body is being read already: it reaches itself further down.
    pub(crate) fn reading_target<T>(
        &self,
        uri: &Arc<str>,
        read: impl FnOnce(&Schema) -> T,
    ) -> Option<T> {
        let body = self.definition(uri).or_else(|| self.guarded_target(uri))?;
        if self.opened.borrow().contains(uri) {
            return None;
        }
        self.opened.borrow_mut().push(Arc::clone(uri));
        let result = self.with_no_unfinished(|| read(body));
        self.opened.borrow_mut().pop();
        Some(result)
    }

    /// The union `one_of` accepts the same values as, computed once per assumption in force.
    pub(crate) fn one_of_union(
        &self,
        one_of: &Schema,
        compute: impl FnOnce() -> Option<Schema>,
    ) -> Option<Schema> {
        if let Some(known) = self.one_of_unions.borrow().get(one_of) {
            return known.clone();
        }
        let union = compute();
        self.one_of_unions
            .borrow_mut()
            .insert(one_of.clone(), union.clone());
        union
    }

    pub(crate) fn record_proof_outgrew(&self) {
        self.proof_outgrew.set(true);
    }

    pub(crate) fn proof_outgrew(&self) -> bool {
        self.proof_outgrew.get()
    }

    /// Whether a containment proof in progress assumes `inner` inside `outer`.
    pub(crate) fn assumes_contained(&self, inner: &str, outer: &str) -> bool {
        self.assumed
            .borrow()
            .iter()
            .any(|(assumed_inner, assumed_outer)| {
                debug_assert!(self.guards(assumed_inner), "an assumed target is guarded");
                debug_assert!(self.guards(assumed_outer), "an assumed target is guarded");
                **assumed_inner == *inner && **assumed_outer == *outer
            })
    }

    /// Whether a containment proof is in progress.
    pub(crate) fn assumes_any(&self) -> bool {
        !self.assumed.borrow().is_empty()
    }

    fn guards(&self, uri: &str) -> bool {
        let Some(definitions) = self.definitions.as_deref() else {
            return false;
        };
        self.guarded
            .get_or_init(|| emptiness::guarded_targets(definitions))
            .contains(uri)
    }

    /// The dialect of the document this run reads, before any resource of its own says otherwise.
    pub(crate) fn root_dialect(&self) -> Dialect {
        Dialect {
            draft: self.draft,
            asserts_formats: self.validate_formats,
        }
    }

    /// Whether `1.0` is an integer.
    pub(crate) fn integer_valued_numbers_are_integers(&self) -> bool {
        self.integers == IntegerRule::WholeNumbers
    }

    /// The same context reading `integer` by `integers`, whatever the draft of the document says.
    #[must_use]
    pub(crate) fn reading_integers(mut self, integers: IntegerRule) -> Self {
        self.integers = integers;
        self.generation = next_generation();
        self.written = OnceCell::new();
        self
    }

    /// The same context reading a schema selected out of a resource written in `draft`.
    #[must_use]
    pub(crate) fn selecting_from(mut self, draft: Draft) -> Self {
        self.selected_from = Some(draft);
        self.generation = next_generation();
        self
    }

    pub(crate) fn selected_from(&self) -> Option<Draft> {
        self.selected_from
    }

    /// Run `search` unless a search for candidate instances is already running. A search builds
    /// schemas of its own, and one started for those would start more without end.
    pub(crate) fn outermost_candidate_search<T>(&self, search: impl FnOnce() -> T) -> Option<T> {
        if self.searching_candidates.replace(true) {
            return None;
        }
        let found = self.with_no_unfinished(search);
        self.searching_candidates.set(false);
        Some(found)
    }

    /// This run's settings reading no targets: what it proves, the parse of the written form
    /// proves too.
    pub(crate) fn reading_no_targets(&self) -> &Self {
        if self.definitions.is_none() {
            return self;
        }
        self.written.get_or_init(|| {
            let written = self.fresh();
            Box::new(match &self.shared_regexes {
                Some(regexes) => written.sharing_regexes(Arc::clone(regexes)),
                None => written,
            })
        })
    }

    /// A run with the same settings and nothing remembered.
    pub(crate) fn fresh(&self) -> Self {
        Self::new(self.draft, self.pattern_options, self.validate_formats)
            .reading_integers(self.integers)
            .asserting_formats_as_told(self.format_assertion)
            .reading_formats(self.formats.clone())
    }

    /// The same context reading formats without a built-in check as `formats` says.
    #[must_use]
    pub(crate) fn reading_formats(mut self, formats: FormatSettings) -> Self {
        self.formats = formats;
        self.generation = next_generation();
        self.written = OnceCell::new();
        self
    }

    /// Whether `format` asserts nothing: it has no checker and the caller said none will check it.
    pub(crate) fn ignores_format(&self, format: &StringFormat) -> bool {
        self.formats.ignores_unknown && matches!(format, StringFormat::Unknown(_))
    }

    pub(crate) fn has_custom_formats(&self) -> bool {
        self.formats.custom.is_some()
    }

    /// The values a check of the caller's own reads under the format `name`, if there is one.
    pub(crate) fn custom_format(&self, name: &str) -> Option<CheckedValues> {
        self.formats.custom.as_ref()?.get(name).copied()
    }

    #[must_use]
    pub(crate) fn asserting_formats_as_told(mut self, format_assertion: Option<bool>) -> Self {
        self.format_assertion = format_assertion;
        self.written = OnceCell::new();
        self
    }

    pub(crate) fn format_assertion(&self) -> Option<bool> {
        self.format_assertion
    }

    pub(crate) fn record_inexact_intersection(&self) {
        self.inexact_intersection.set(true);
    }

    pub(crate) fn saw_inexact_intersection(&self) -> bool {
        self.inexact_intersection.get()
    }

    /// Whether `matcher` matches `text`. A match the engine cannot finish may go either way, so the
    /// run is discarded as an approximated one is, and the `false` returned decides nothing.
    pub(crate) fn matches(&self, matcher: &CompiledMatcher, text: &str) -> bool {
        matcher.is_match(text).unwrap_or_else(|| {
            self.record_inexact_intersection();
            false
        })
    }

    /// Run `probe`, reporting whether it reached an intersection the canonical form cannot express
    /// exactly. The flag is left as it was, so what a probe reaches decides nothing beyond its own
    /// result. The intersection budget is not restored: it bounds the work one run may do, and
    /// speculative work is work.
    pub(crate) fn probe<T>(&self, probe: impl FnOnce() -> T) -> (T, bool) {
        let before = self.inexact_intersection.replace(false);
        let result = probe();
        let inexact = self.inexact_intersection.replace(before);
        (result, inexact)
    }

    pub(crate) fn record_unchecked_reading(&self) {
        self.unchecked_reading.set(true);
    }

    /// Run `probe`, reporting whether it decided a string by a keyword no checker covers.
    /// The flag is left as it was.
    pub(crate) fn probe_unchecked<T>(&self, probe: impl FnOnce() -> T) -> (T, bool) {
        let before = self.unchecked_reading.replace(false);
        let result = probe();
        let unchecked = self.unchecked_reading.replace(before);
        (result, unchecked)
    }

    /// Go on with `allowance`, handing back the one in force.
    pub(crate) fn replace_allowance(&self, allowance: Allowance) -> Allowance {
        Allowance {
            intersections_left: self
                .intersections_left
                .replace(allowance.intersections_left),
            variants_left: self.variants_left.replace(allowance.variants_left),
            outgrew_cases: self.outgrew_cases.replace(allowance.outgrew_cases),
            inexact_intersection: self
                .inexact_intersection
                .replace(allowance.inexact_intersection),
        }
    }

    /// Take one intersection from what this run may still spend, reporting whether it had any. Once
    /// it runs out every later intersection is refused too and the walk unwinds.
    pub(crate) fn take_intersection(&self) -> bool {
        let left = self.intersections_left.get();
        if left == 0 {
            return false;
        }
        self.intersections_left.set(left - 1);
        #[cfg(test)]
        self.intersections_taken
            .set(self.intersections_taken.get() + 1);
        true
    }

    /// Whether a product of unions with `width` branches fits in what this run may still spend. One
    /// that does not would exhaust the allowance partway through, so it spends what is left now and
    /// the run gives up exactly as it would had it taken the product's intersections one by one.
    pub(crate) fn take_product(&self, width: u64) -> bool {
        if width <= self.intersections_left.get() {
            return true;
        }
        self.intersections_left.set(0);
        false
    }

    /// Take `count` conditional-split variants from what this run may still spend, reporting
    /// whether it had them.
    pub(crate) fn take_variants(&self, count: u64) -> bool {
        let left = self.variants_left.get();
        if left < count {
            self.note_outgrew_cases();
            return false;
        }
        self.variants_left.set(left - count);
        true
    }

    /// Run `work` against at most `cap` intersections, reporting whether it ran out. What it spends
    /// counts against the run's budget, so a bounded side question cannot use up the main budget.
    pub(crate) fn capped<T>(&self, cap: u64, work: impl FnOnce() -> T) -> (T, bool) {
        let before = self.intersections_left.get();
        let allowance = before.min(cap);
        self.intersections_left.set(allowance);
        let result = work();
        let left = self.intersections_left.get();
        self.intersections_left.set(before - (allowance - left));
        (result, left == 0)
    }

    /// Run `work` without letting it change the run: the budgets it spends are given back and the
    /// inexactness it reaches is forgotten. A recording parse must spend exactly what the plain
    /// parse spends. What it remembers stays: a pair the probe could only approximate had less
    /// budget than any later computation of the same pair, so the run reads the same result.
    pub(crate) fn speculate<T>(&self, work: impl FnOnce() -> T) -> T {
        let budget = self.intersections_left.get();
        let variants = self.variants_left.get();
        let outgrew_cases = self.outgrew_cases.get();
        let (result, _) = self.probe(work);
        self.intersections_left.set(budget);
        self.variants_left.set(variants);
        self.outgrew_cases.set(outgrew_cases);
        result
    }

    #[cfg(test)]
    pub(crate) fn intersections_taken(&self) -> u64 {
        self.intersections_taken.get()
    }

    pub(crate) fn outgrew_distribution(&self) -> bool {
        self.intersections_left.get() == 0
    }

    pub(crate) fn note_outgrew_cases(&self) {
        self.outgrew_cases.set(true);
    }

    pub(crate) fn outgrew_cases(&self) -> bool {
        self.outgrew_cases.get()
    }

    /// Remember the subschema whose parse declined, unless one is already remembered: the walk is
    /// depth first and every caller passes a decline on, so the first is the one that caused it.
    pub(crate) fn note_declined(&self, address: usize) {
        if self.declined_at.get().is_none() {
            self.declined_at.set(Some(address));
        }
    }

    /// Forget the decline of an earlier parse attempt, whose nodes this one re-reads.
    pub(crate) fn forget_decline(&self) {
        self.declined_at.set(None);
    }

    pub(crate) fn declined_at(&self) -> Option<usize> {
        self.declined_at.get()
    }

    /// Start parsing a schema this run wrote itself, keeping what it declines on off the record:
    /// those nodes are not the document's, and the node standing in for them is the one being
    /// rewritten. Hands back the decline noted so far, for [`Self::leave_rewritten`].
    pub(crate) fn enter_rewritten(&self) -> Option<usize> {
        self.declined_at.replace(None)
    }

    /// The written schema is parsed: the decline noted before it stands again.
    pub(crate) fn leave_rewritten(&self, declined: Option<usize>) {
        self.declined_at.set(declined);
    }

    /// The pattern compiled under the configured engine, or `None` if the engine rejects it. Compiled
    /// once per run and cached, so parse-time validation and membership share the same matcher.
    pub(crate) fn compile_regex(&self, pattern: &Arc<str>) -> Option<Arc<CompiledMatcher>> {
        if let Some(cached) = self.regex_cache.borrow().get(pattern) {
            return cached.clone();
        }
        // Reached once per pattern per run, so the shared map is locked that often rather than
        // once per use. The document fixes the engine, so its text alone names the matcher.
        let shared = self.shared_regexes.as_ref();
        let held = shared.and_then(|shared| {
            let shared = shared.lock().ok()?;
            shared.get(pattern).cloned()
        });
        let compiled = if let Some(compiled) = held {
            compiled
        } else {
            // Compiled outside the lock: holding it across a translation would serialize every
            // other run over the document, and a panic there would poison the cache.
            let compiled = compile(self.pattern_options, pattern).map(Arc::new);
            if let Some(mut shared) = shared.and_then(|shared| shared.lock().ok()) {
                shared.insert(Arc::clone(pattern), compiled.clone());
            }
            compiled
        };
        self.regex_cache
            .borrow_mut()
            .insert(Arc::clone(pattern), compiled.clone());
        compiled
    }

    /// Whether every string holds a match of `pattern`.
    pub(crate) fn pattern_matches_every_string(&self, pattern: &str) -> bool {
        pattern.is_empty()
            || in_regex_syntax(self.pattern_options, pattern)
                .is_some_and(|translated| jsonschema_regex::matches_every_string(&translated))
    }

    /// How long a string matching `pattern` is, or `None` where no lengths are derived. Derived
    /// once per run and cached.
    pub(crate) fn pattern_lengths(&self, pattern: &Arc<str>) -> Option<SearchLengths> {
        if let Some(cached) = self.pattern_lengths.borrow().get(pattern) {
            return *cached;
        }
        let lengths = search_lengths(self.pattern_options, pattern);
        self.pattern_lengths
            .borrow_mut()
            .insert(Arc::clone(pattern), lengths);
        lengths
    }

    /// Whether every string `narrow` finds a match in, `wide` finds one in too. `false` where
    /// undecided. Decided once per run and cached.
    pub(crate) fn pattern_within(&self, narrow: &Arc<str>, wide: &Arc<str>) -> bool {
        let key = PatternPair {
            narrow: Arc::clone(narrow),
            wide: Arc::clone(wide),
        };
        if let Some(cached) = self.pattern_inclusions.borrow().get(&key) {
            return *cached;
        }
        let within = self.search_pattern_string(&[narrow], &[wide]) == StringSearch::NoString;
        self.pattern_inclusions.borrow_mut().insert(key, within);
        within
    }

    /// A shortest string every pattern of `matching` finds a match in and no pattern of `failing`
    /// does, read in the syntax this run's engine reads. Searched for once per run and cached.
    pub(crate) fn pattern_string(
        &self,
        matching: &[&Arc<str>],
        failing: &[&Arc<str>],
    ) -> StringSearch {
        let key = PatternSets {
            matching: matching.iter().copied().cloned().collect(),
            failing: failing.iter().copied().cloned().collect(),
        };
        if let Some(cached) = self.pattern_strings.borrow().get(&key) {
            return cached.clone();
        }
        let found = self.search_pattern_string(matching, failing);
        self.pattern_strings.borrow_mut().insert(key, found.clone());
        found
    }

    fn search_pattern_string(&self, matching: &[&Arc<str>], failing: &[&Arc<str>]) -> StringSearch {
        let translate = |patterns: &[&Arc<str>]| {
            patterns
                .iter()
                .map(|pattern| in_regex_syntax(self.pattern_options, pattern).map(Cow::into_owned))
                .collect::<Option<Vec<String>>>()
        };
        let (Some(matching), Some(failing)) = (translate(matching), translate(failing)) else {
            return StringSearch::Undecided;
        };
        let matching: Vec<&str> = matching.iter().map(String::as_str).collect();
        let failing: Vec<&str> = failing.iter().map(String::as_str).collect();
        jsonschema_regex::string_matching(&matching, &failing)
    }

    /// The keywords of `schema` no checker covers, walking the node the first time it is asked
    /// about.
    pub(crate) fn uncheckable_keywords(
        &self,
        schema: &Schema,
        walk: impl FnOnce() -> BTreeSet<Arc<str>>,
    ) -> Arc<BTreeSet<Arc<str>>> {
        if let Some(cached) = self.uncheckable_keywords.borrow().get(schema) {
            return Arc::clone(cached);
        }
        let found = Arc::new(walk());
        let mut cache = self.uncheckable_keywords.borrow_mut();
        if cache.len() < UNCHECKABLE_CACHE_CAPACITY {
            cache.insert(schema.clone(), Arc::clone(&found));
        }
        found
    }

    /// The intersection of these two, from an earlier computation of the same pair. One the form
    /// could only approximate is recorded again here: a walk reading it is as approximate as the
    /// one that first took it.
    pub(crate) fn recall_intersection(&self, left: &Schema, right: &Schema) -> Option<Schema> {
        let remembered = self.intersections.borrow_mut().recall(left, right)?;
        if remembered.inexact {
            self.record_inexact_intersection();
        }
        if remembered.unchecked {
            self.record_unchecked_reading();
        }
        Some(remembered.result)
    }

    /// Whether `schema` accepts `value`, from `check` or from an earlier check of an equal value.
    pub(crate) fn checking_value(
        &self,
        schema: &Schema,
        value: &CheckedValue<'_>,
        uncheckable: UncheckableKeyword,
        form: NumberForm,
        check: impl FnOnce() -> Verdict,
    ) -> Verdict {
        let asked = ValueCheck::of(schema, value, uncheckable, form);
        let past = self.value_checks.borrow_mut().recall(&asked, value);
        let repeated = match past {
            PastCheck::Decided { verdict, unchecked } => {
                if unchecked {
                    self.record_unchecked_reading();
                }
                return verdict;
            }
            PastCheck::Repeated => true,
            PastCheck::New => false,
        };
        let ((verdict, inexact), unchecked) = self.probe_unchecked(|| self.probe(check));
        if unchecked {
            self.record_unchecked_reading();
        }
        // An approximated verdict depends on what the run could still spend, or on the
        // intersections it was computing.
        if inexact {
            self.record_inexact_intersection();
        } else if repeated && !self.outgrew_distribution() {
            self.value_checks
                .borrow_mut()
                .remember(asked, value, verdict, unchecked);
        }
        verdict
    }

    /// Run `compute`, which takes the intersection of this pair. `None` where that intersection is
    /// being computed already: starting it again would never end.
    pub(crate) fn computing_intersection<T>(
        &self,
        left: &Schema,
        right: &Schema,
        compute: impl FnOnce() -> T,
    ) -> Option<T> {
        let pair = SchemaPair::of(left.clone(), right.clone());
        if !self.unfinished.borrow_mut().insert(pair.clone()) {
            return None;
        }
        let computed = compute();
        self.unfinished.borrow_mut().remove(&pair);
        Some(computed)
    }

    /// Run `work`, which reads some schemas differently than the intersections being computed do,
    /// so asking for one of those again inside it is a new question.
    fn with_no_unfinished<T>(&self, work: impl FnOnce() -> T) -> T {
        let outside = self.unfinished.take();
        let result = work();
        self.unfinished.replace(outside);
        result
    }

    /// Remember this pair's intersection, whether taking it approximated, and whether it rests on
    /// a keyword no checker covers.
    pub(crate) fn remember_intersection(
        &self,
        left: Schema,
        right: Schema,
        result: &Schema,
        inexact: bool,
        unchecked: bool,
    ) {
        self.intersections.borrow_mut().remember(
            left,
            right,
            Intersection {
                result: result.clone(),
                inexact,
                unchecked,
            },
        );
    }
}

/// Two patterns asked about: whether every string `narrow` finds a match in, `wide` does too.
#[derive(PartialEq, Eq, Hash)]
struct PatternPair {
    narrow: Arc<str>,
    wide: Arc<str>,
}

/// The patterns a string is to match and those it is not to.
#[derive(PartialEq, Eq, Hash)]
struct PatternSets {
    matching: Vec<Arc<str>>,
    failing: Vec<Arc<str>>,
}

/// An assumption in force. Dropping it releases the assumption and what was remembered under it, on
/// every way out of the proof.
struct Held<'a> {
    ctx: &'a CanonicalizationContext,
    /// Assumptions in force before this one.
    depth: usize,
    /// What the run remembered before this assumption, which holds without it.
    outside: Intersections,
    /// The values checked before this assumption, whose verdicts hold without it.
    outside_checks: ValueChecks,
    /// The intersections being computed when this assumption started, which hold without it.
    unfinished: AHashSet<SchemaPair>,
    /// The `oneOf` unions the run remembered before this assumption.
    outside_unions: AHashMap<Schema, Option<Schema>>,
    /// The nested proofs started before this assumption.
    attempted: Vec<TargetPair>,
}

impl Drop for Held<'_> {
    fn drop(&mut self) {
        let mut assumed = self.ctx.assumed.borrow_mut();
        debug_assert_eq!(
            assumed.len(),
            self.depth + 1,
            "an assumption is released after every one made inside its proof"
        );
        assumed.truncate(self.depth);
        *self.ctx.intersections.borrow_mut() = mem::take(&mut self.outside);
        *self.ctx.value_checks.borrow_mut() = mem::take(&mut self.outside_checks);
        *self.ctx.unfinished.borrow_mut() = mem::take(&mut self.unfinished);
        *self.ctx.one_of_unions.borrow_mut() = mem::take(&mut self.outside_unions);
        *self.ctx.attempted.borrow_mut() = mem::take(&mut self.attempted);
    }
}

fn compile(options: PatternEngineOptions, pattern: &str) -> Option<CompiledMatcher> {
    let syntax = options.syntax();
    let translated = match syntax {
        PatternSyntax::Ecma262 => options.translate(pattern).ok()?,
        PatternSyntax::Engine => Cow::Borrowed(pattern),
    };
    match options {
        PatternEngineOptions::Regex {
            size_limit,
            dfa_size_limit,
            ..
        } => crate::regex::build_standard_regex(
            pattern,
            &translated,
            size_limit,
            dfa_size_limit,
            syntax,
        )
        .ok()
        .map(CompiledMatcher::Regex),
        PatternEngineOptions::FancyRegex {
            backtrack_limit,
            size_limit,
            dfa_size_limit,
            ..
        } => crate::regex::build_fancy_regex(
            pattern,
            &translated,
            backtrack_limit,
            size_limit,
            dfa_size_limit,
            syntax,
        )
        .ok()
        .map(CompiledMatcher::FancyRegex),
    }
}

/// The pattern in the `regex` syntax, or `None` where it has no such form.
fn in_regex_syntax(options: PatternEngineOptions, pattern: &str) -> Option<Cow<'_, str>> {
    match (options.syntax(), options) {
        (PatternSyntax::Ecma262, _) => options.translate(pattern).ok(),
        (PatternSyntax::Engine, PatternEngineOptions::Regex { .. }) => Some(Cow::Borrowed(pattern)),
        // fancy-regex parses a syntax of its own.
        (PatternSyntax::Engine, PatternEngineOptions::FancyRegex { .. }) => None,
    }
}

fn search_lengths(options: PatternEngineOptions, pattern: &str) -> Option<SearchLengths> {
    SearchLengths::from_translated(&in_regex_syntax(options, pattern)?)
}

#[cfg(test)]
mod tests {
    use serde_json::{json, Value};
    use test_case::test_case;

    use super::*;
    use crate::canonical::parse;

    fn guarded(schema: &Value) -> Vec<String> {
        let registry = referencing::Registry::new()
            .add(
                "json-schema:///",
                Draft::Draft202012.create_resource_ref(schema),
            )
            .expect("the fixture is a resource")
            .draft(Draft::Draft202012)
            .prepare()
            .expect("the registry prepares");
        let resolver = registry
            .resolver(referencing::uri::from_str("json-schema:///").expect("a valid base URI"));
        let ctx = CanonicalizationContext::new(
            Draft::Draft202012,
            PatternEngineOptions::default(),
            false,
        );
        let parsed = parse::parse(schema, &ctx, &resolver, None)
            .expect("the fixture parses")
            .0
            .expect("the fixture is modeled");
        let mut names: Vec<String> = emptiness::guarded_targets(&parsed.definitions)
            .iter()
            .map(ToString::to_string)
            .collect();
        names.sort();
        names
    }

    #[test_case(
        &json!({"$ref": "#/$defs/t", "$defs": {"t": {"type": "object", "properties": {
            "next": {"$ref": "#/$defs/t"},
            "root": {"$ref": "#"}
        }}}}),
        &["#/$defs/t"];
        "the root named under a property"
    )]
    #[test_case(
        &json!({"$ref": "#/$defs/t", "$defs": {"t": {"anyOf": [
            {"$ref": "#"},
            {"type": "object", "properties": {"next": {"$ref": "#/$defs/t"}}}
        ]}}}),
        &[];
        "the root named in place"
    )]
    fn a_target_naming_the_root_in_place_is_not_guarded(schema: &Value, expected: &[&str]) {
        assert_eq!(guarded(schema), expected);
    }
}
