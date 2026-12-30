use crate::{
    compiler::{Context, DeferredAbsoluteLocation},
    evaluation::{Annotations, ChildList, EvaluationNode, InstancePosition},
    keywords::{items::ArrayShapeKeywords, BoxedValidator, BuiltinKeyword, Keyword},
    paths::{LazyLocation, Location, RefTracker},
    types::{JsonType, JsonTypeSet},
    validator::{EvaluationResult, MemoKey, MemoScope, Validate, ValidationContext},
    Array, Json, Node, SerdeJson, ValidationError,
};
use referencing::Uri;
use std::{
    fmt, iter,
    ops::Range,
    sync::{
        atomic::{AtomicU8, Ordering},
        Arc, OnceLock, Weak,
    },
};

struct SchemaNodeInner<F: Json> {
    /// The types this node accepts when it only checks `type`, itself or through `$ref`s to owned
    /// targets, so a parent can decide it without entering it.
    accepted_types: Option<JsonTypeSet>,
    validators: NodeValidators<F>,
    /// What this node's absolute locations resolve against; `None` without a base URI.
    absolute_base: Option<DeferredAbsoluteLocation>,
    schema_location: OnceLock<SchemaLocation>,
    /// The [`KeptResults`] of this node. Set once the whole schema is compiled.
    kept_results: AtomicU8,
}

#[cfg(all(target_arch = "x86_64", target_pointer_width = "64"))]
const _: () = assert!(std::mem::size_of::<SchemaNodeInner<SerdeJson>>() == 120);

/// How the results of a node are kept.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub(crate) enum KeptResults {
    None,
    /// For the run, by [`SchemaNode::is_valid_while_marking`] alone.
    ForMarking,
    /// For the run: one validation can reach the target more than once on one instance.
    ForRun,
    /// The target is on a [`Positive`](jsonschema_graph::SameInstanceCycle::Positive) cycle, so
    /// results also depend on the targets the cycle guard holds.
    PositiveCycle,
    /// The same on an [`Inverting`](jsonschema_graph::SameInstanceCycle::Inverting) cycle.
    InvertingCycle,
    /// The same in a schema with such a cycle and `unevaluatedProperties` or `unevaluatedItems`,
    /// whose errors do not always follow from `is_valid`.
    EvaluatingCycle,
}

/// The `schemaLocation` an evaluation reports for a subschema, and its absolute location.
struct SchemaLocation {
    formatted: Arc<str>,
    absolute: Option<Arc<Uri<String>>>,
}

impl SchemaLocation {
    fn new(location: &Location, absolute: Option<&Arc<Uri<String>>>) -> Self {
        SchemaLocation {
            formatted: crate::evaluation::format_keyword_location(location, absolute),
            absolute: absolute.cloned(),
        }
    }
}

/// The absolute location of `location`, built on first use: most are never read.
///
/// Only errors and `evaluate` reach it, so it stays out of the loops it is called from.
#[cold]
#[inline(never)]
fn absolute_location<'a>(
    base: Option<&DeferredAbsoluteLocation>,
    resolved: &'a OnceLock<Arc<Uri<String>>>,
    location: &Location,
) -> Option<&'a Arc<Uri<String>>> {
    let base = base?;
    Some(resolved.get_or_init(|| base.resolve(location)))
}

/// Numbers need their value checked: `integer` looks at the fraction, and a backend may report a
/// non-finite number as `number` while rejecting it. Sets with either never get a type shortcut.
fn type_shortcut(types: JsonTypeSet) -> Option<JsonTypeSet> {
    (!types.contains(JsonType::Number) && !types.contains(JsonType::Integer)).then_some(types)
}

impl<F: Json> fmt::Debug for SchemaNodeInner<F> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SchemaNodeInner")
            .field("validators", &self.validators)
            .finish_non_exhaustive()
    }
}

/// A node in the schema tree, returned by `compiler::compile`
pub(crate) struct SchemaNode<F: Json = SerdeJson> {
    inner: Arc<SchemaNodeInner<F>>,
    location: Location,
}

#[cfg(all(target_arch = "x86_64", target_pointer_width = "64"))]
const _: () = assert!(std::mem::size_of::<SchemaNode>() == 24);

impl<F: Json> Clone for SchemaNode<F> {
    fn clone(&self) -> Self {
        SchemaNode {
            inner: Arc::clone(&self.inner),
            location: self.location.clone(),
        }
    }
}

impl<F: Json> fmt::Debug for SchemaNode<F> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SchemaNode")
            .field("inner", &self.inner)
            .field("location", &self.location)
            .finish_non_exhaustive()
    }
}

/// A `$ref` target filled in once compiled, so recursive references can point at a node still
/// being built.
pub(crate) struct PendingSchemaNode<F: Json = SerdeJson> {
    cell: Arc<OnceLock<PendingTarget<F>>>,
}

impl<F: Json> Clone for PendingSchemaNode<F> {
    fn clone(&self) -> Self {
        PendingSchemaNode {
            cell: Arc::clone(&self.cell),
        }
    }
}

enum PendingTarget<F: Json> {
    /// Owns a target no `$ref` cycle passes through.
    Strong(SchemaNode<F>),
    /// A target a `$ref` cycle may pass through; owning it could close an `Arc` cycle.
    Weak(WeakTarget<F>),
}

struct WeakTarget<F: Json> {
    inner: Weak<SchemaNodeInner<F>>,
    location: Location,
}

enum NodeValidators<F: Json> {
    /// A `true` schema (no validator) or a `false` one (its `FalseValidator`).
    Boolean {
        validator: Option<BoxedValidator<F>>,
    },
    /// The result of compiling a schema which is composed of keywords (almost all schemas)
    Keyword(KeywordValidators<F>),
}

#[cfg(all(target_arch = "x86_64", target_pointer_width = "64"))]
const _: () = assert!(std::mem::size_of::<NodeValidators<SerdeJson>>() == 64);

impl<F: Json> NodeValidators<F> {
    #[allow(clippy::inline_always)]
    #[inline(always)]
    fn is_valid(&self, instance: &F::Node<'_>, ctx: &mut ValidationContext) -> bool {
        match self {
            NodeValidators::Keyword(kvs) => match &kvs.validators {
                KeywordList::One(entry) => entry.validator.is_valid(instance, ctx),
                KeywordList::Many(entries) => {
                    for entry in entries {
                        if !entry.validator.is_valid(instance, ctx) {
                            return false;
                        }
                    }
                    true
                }
            },
            NodeValidators::Boolean { validator: Some(_) } => false,
            NodeValidators::Boolean { validator: None } => true,
        }
    }
}

impl<F: Json> fmt::Debug for NodeValidators<F> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Boolean { .. } => f.debug_struct("Boolean").finish(),
            Self::Keyword(_) => f.debug_tuple("Keyword").finish(),
        }
    }
}

struct KeywordValidators<F: Json> {
    /// Keywords no vocabulary recognizes, reported as the node's annotation.
    unmatched_keywords: Option<Annotations>,
    validators: KeywordList<F>,
    /// Per-validator data only error and evaluation paths read, kept apart so `is_valid` walks
    /// densely packed validators.
    metadata: Vec<KeywordMetadata>,
    unlisted: Option<Box<UnlistedKeywords<F>>>,
}

/// Keywords without an entry in `validators`, which `evaluate` reports with their own units.
struct UnlistedKeywords<F: Json> {
    array_shape_units: Option<ArrayShapeUnits>,
    /// In priority order.
    evaluate_only: Vec<EvaluateOnlyKeyword<F>>,
}

/// A keyword that accepts every instance, so only `evaluate` runs it.
struct EvaluateOnlyKeyword<F: Json> {
    /// How many of the node's validators run before it.
    position: usize,
    entry: KeywordValidator<F>,
    metadata: KeywordMetadata,
}

/// Keywords a fused validator checks on its own. `evaluate` reports them as their own units, so
/// the output lists the same units as without the fusion.
struct ArrayShapeUnits {
    keywords: Arc<ArrayShapeKeywords>,
    /// How many of the node's validators run before `minItems` and `maxItems`; `type` runs first.
    counts_at: usize,
}

/// Validators in priority order. A lone validator is stored inline, sparing `is_valid` a hop to the heap.
enum KeywordList<F: Json> {
    One(KeywordValidator<F>),
    Many(Box<[KeywordValidator<F>]>),
}

impl<F: Json> KeywordList<F> {
    fn as_slice(&self) -> &[KeywordValidator<F>] {
        match self {
            KeywordList::One(entry) => std::slice::from_ref(entry),
            KeywordList::Many(entries) => entries,
        }
    }
}

struct KeywordValidator<F: Json> {
    validator: BoxedValidator<F>,
    /// Asserts on the instance itself, so `is_valid` may run ahead of `validate`.
    is_leaf: bool,
    /// Reports the output units of the sibling keywords it checks, with its own.
    reports_units: bool,
}

#[cfg(all(target_arch = "x86_64", target_pointer_width = "64"))]
const _: () = assert!(std::mem::size_of::<KeywordValidator<SerdeJson>>() == 24);

struct KeywordMetadata {
    keyword: Keyword,
    /// The node's location joined with `keyword`; only errors and evaluation read it.
    location: OnceLock<Location>,
    /// Read by errors; evaluation reads `schema_location`.
    absolute_location: OnceLock<Arc<Uri<String>>>,
    schema_location: OnceLock<SchemaLocation>,
}

/// What evaluating one subschema of a node reads.
struct EntryParts<'a, F: Json> {
    location: &'a Location,
    absolute_base: Option<&'a DeferredAbsoluteLocation>,
    absolute_location: &'a OnceLock<Arc<Uri<String>>>,
    schema_location: &'a OnceLock<SchemaLocation>,
    validator: &'a BoxedValidator<F>,
    reports_units: bool,
}

impl<F: Json> EntryParts<'_, F> {
    /// Rendered once per subschema: a by-reference validator reports its target's location, which
    /// is fixed too.
    #[inline]
    fn schema_location(&self) -> &SchemaLocation {
        self.schema_location.get_or_init(|| {
            if let Some((location, absolute)) = self.validator.canonical_location() {
                SchemaLocation::new(location, absolute)
            } else {
                SchemaLocation::new(
                    self.location,
                    absolute_location(self.absolute_base, self.absolute_location, self.location),
                )
            }
        })
    }
}

impl KeywordMetadata {
    fn new(keyword: Keyword) -> Self {
        KeywordMetadata {
            keyword,
            location: OnceLock::new(),
            absolute_location: OnceLock::new(),
            schema_location: OnceLock::new(),
        }
    }

    fn location(&self, node: &Location) -> &Location {
        self.location.get_or_init(|| node.join(&self.keyword))
    }

    #[inline]
    fn absolute_location(
        &self,
        base: Option<&DeferredAbsoluteLocation>,
        node: &Location,
    ) -> Option<&Arc<Uri<String>>> {
        let base = base?;
        Some(
            self.absolute_location
                .get_or_init(|| base.resolve(self.location(node))),
        )
    }

    fn parts<'a, F: Json>(
        &'a self,
        node: &'a Location,
        entry: &'a KeywordValidator<F>,
        absolute_base: Option<&'a DeferredAbsoluteLocation>,
    ) -> EntryParts<'a, F> {
        EntryParts {
            location: self.location(node),
            absolute_base,
            absolute_location: &self.absolute_location,
            schema_location: &self.schema_location,
            validator: &entry.validator,
            reports_units: entry.reports_units,
        }
    }
}

impl<F: Json> UnlistedKeywords<F> {
    /// Places the keywords among the sorted `validators`; `None` without any.
    fn new(
        array_shape_keywords: Option<Arc<ArrayShapeKeywords>>,
        mut evaluate_only: Vec<(Keyword, BoxedValidator<F>)>,
        validators: &[(Keyword, BoxedValidator<F>)],
    ) -> Option<Box<Self>> {
        if array_shape_keywords.is_none() && evaluate_only.is_empty() {
            return None;
        }
        let position = |keyword: &Keyword| {
            let priority = crate::keywords::keyword_priority(keyword);
            validators.partition_point(|(keyword, _)| {
                crate::keywords::keyword_priority(keyword) < priority
            })
        };
        evaluate_only.sort_by_key(|(keyword, _)| crate::keywords::keyword_priority(keyword));
        Some(Box::new(UnlistedKeywords {
            array_shape_units: array_shape_keywords.map(|keywords| ArrayShapeUnits {
                keywords,
                // Nothing sorts between `minItems` and `maxItems`, and nothing before `type`.
                counts_at: position(&BuiltinKeyword::MinItems.into()),
            }),
            evaluate_only: evaluate_only
                .into_iter()
                .map(|(keyword, validator)| EvaluateOnlyKeyword {
                    position: position(&keyword),
                    entry: KeywordValidator {
                        validator,
                        is_leaf: false,
                        reports_units: false,
                    },
                    metadata: KeywordMetadata::new(keyword),
                })
                .collect(),
        }))
    }
}

impl<F: Json> PendingSchemaNode<F> {
    pub(crate) fn new() -> Self {
        PendingSchemaNode {
            cell: Arc::new(OnceLock::new()),
        }
    }

    /// A node pointing at `node`, which a `$ref` cycle may pass through.
    pub(crate) fn pointing_at(node: &SchemaNode<F>) -> Self {
        let pending = Self::new();
        pending.initialize(node);
        pending
    }

    /// Point at `node`, which a `$ref` cycle may pass through.
    pub(crate) fn initialize(&self, node: &SchemaNode<F>) {
        self.set(PendingTarget::Weak(WeakTarget {
            inner: Arc::downgrade(&node.inner),
            location: node.location.clone(),
        }));
    }

    /// Point at `node` and own it; no `$ref` cycle passes through it.
    pub(crate) fn initialize_owned(&self, node: SchemaNode<F>) {
        self.set(PendingTarget::Strong(node));
    }

    fn set(&self, target: PendingTarget<F>) {
        assert!(
            self.cell.set(target).is_ok(),
            "pending node initialized twice"
        );
    }

    fn target(&self) -> &PendingTarget<F> {
        self.cell
            .get()
            .expect("pending node accessed before initialization")
    }
}

impl<F: Json> WeakTarget<F> {
    /// The target's address: every guarded `$ref` to one node shares its cycle guard.
    #[inline]
    fn node_id(&self) -> usize {
        Weak::as_ptr(&self.inner) as usize
    }

    fn materialize(&self) -> SchemaNode<F> {
        let inner = self.inner.upgrade().expect("pending schema target dropped");
        SchemaNode {
            inner,
            location: self.location.clone(),
        }
    }
}

/// `is_valid` of a memoized node, through the results kept for the run. A memoized node is on no
/// cycle that stays on one instance, so where no value contains itself, its results do not depend
/// on where it is entered from.
#[inline(never)]
fn memoized_is_valid<F: Json>(
    node: &SchemaNodeInner<F>,
    instance: &F::Node<'_>,
    ctx: &mut ValidationContext,
) -> bool {
    let node_id = node.address();
    let scope = ctx.start_memo_scope::<F>(instance);
    let result = if let Some(cached) = ctx.get_cached_result(node_id, scope.key) {
        cached
    } else {
        let visit = ctx.start_ref_visit();
        let computed = node.validators.is_valid(instance, ctx);
        ctx.cache_result(node_id, scope.key, computed, visit);
        computed
    };
    ctx.end_memo_scope(scope);
    result
}

#[inline(never)]
fn memoized_validate<'i, F: Json>(
    node: &SchemaNode<F>,
    instance: &F::Node<'i>,
    location: &LazyLocation,
    tracker: Option<&RefTracker>,
    ctx: &mut ValidationContext,
) -> Result<(), ValidationError<'i>> {
    let node_id = node.node_id();
    let scope = ctx.start_memo_scope::<F>(instance);
    let result = match scope.key.filter(|_| F::ACYCLIC) {
        Some(key) if ctx.reports_nothing(node_id, key) => Ok(()),
        Some(key) => {
            let visits = ctx.count_ref_visit();
            let result = node.validate(instance, location, tracker, ctx);
            if result.is_ok() {
                ctx.record_nothing_reported(node_id, key, visits);
            }
            result
        }
        None => node.validate(instance, location, tracker, ctx),
    };
    ctx.end_memo_scope(scope);
    result
}

#[inline(never)]
fn memoized_collect_errors<'i, F: Json>(
    node: &SchemaNode<F>,
    instance: &F::Node<'i>,
    location: &LazyLocation,
    tracker: Option<&RefTracker>,
    ctx: &mut ValidationContext,
    errors: &mut Vec<ValidationError<'i>>,
) {
    let node_id = node.node_id();
    let scope = ctx.start_memo_scope::<F>(instance);
    match scope.key.filter(|_| F::ACYCLIC) {
        Some(key) if ctx.reports_nothing(node_id, key) => {}
        Some(key) => {
            let visits = ctx.count_ref_visit();
            let reported = errors.len();
            node.collect_errors(instance, location, tracker, ctx, errors);
            if errors.len() == reported {
                ctx.record_nothing_reported(node_id, key, visits);
            }
        }
        None => node.collect_errors(instance, location, tracker, ctx, errors),
    }
    ctx.end_memo_scope(scope);
}

impl<F: Json> SchemaNodeInner<F> {
    #[inline]
    fn kept_results(&self) -> KeptResults {
        match self.kept_results.load(Ordering::Relaxed) {
            kept if kept == KeptResults::None as u8 => KeptResults::None,
            kept if kept == KeptResults::ForRun as u8 => KeptResults::ForRun,
            kept if kept == KeptResults::ForMarking as u8 => KeptResults::ForMarking,
            kept if kept == KeptResults::PositiveCycle as u8 => KeptResults::PositiveCycle,
            kept if kept == KeptResults::InvertingCycle as u8 => KeptResults::InvertingCycle,
            _ => KeptResults::EvaluatingCycle,
        }
    }

    #[inline]
    fn is_on_cycle(&self) -> bool {
        self.kept_results.load(Ordering::Relaxed) >= KeptResults::PositiveCycle as u8
    }

    fn address(&self) -> usize {
        std::ptr::from_ref(self) as usize
    }

    /// The key of the target's results where the cycle guard holds nothing for the instance but
    /// the target's own entry, if it is `guarded`. On an inverting cycle that entry makes a
    /// difference. Addresses are aligned, so no other target has the key.
    fn unentered_key(&self, guarded: bool) -> usize {
        if guarded || self.kept_results() == KeptResults::PositiveCycle {
            self.address() | 1
        } else {
            self.address() | 2
        }
    }

    /// `is_valid` of a target on a cycle that stays on one instance. `guarded` tells whether its
    /// guard entry is on top.
    #[inline]
    fn is_valid_on_cycle(
        &self,
        guarded: bool,
        instance: &F::Node<'_>,
        ctx: &mut ValidationContext,
    ) -> bool {
        if ctx.is_short_revisit(instance.identity()) {
            return self.validators.is_valid(instance, ctx);
        }
        self.is_valid_through_walk(guarded, instance, ctx)
    }

    #[inline(never)]
    fn is_valid_through_walk(
        &self,
        guarded: bool,
        instance: &F::Node<'_>,
        ctx: &mut ValidationContext,
    ) -> bool {
        let Some(identity) = instance.identity() else {
            return self.validators.is_valid(instance, ctx);
        };
        let Some(interrupted) = ctx.start_cycle_walk(identity) else {
            ctx.count_ref_visit();
            ctx.revisit_cycle();
            return self.kept_is_valid(guarded, instance, ctx);
        };
        let visit = ctx.start_ref_visit();
        let container = instance.container_identity();
        let key = container
            .filter(|_| !ctx.is_marking(identity))
            .map(MemoKey::Container);
        let node_id = self.unentered_key(guarded);
        let (result, computed) = if let Some(cached) = ctx.get_cached_result(node_id, key) {
            (cached, false)
        } else {
            (self.validators.is_valid(instance, ctx), true)
        };
        ctx.end_cycle_walk::<F>(interrupted, container);
        ctx.cache_result(node_id, key.filter(|_| computed), result, visit);
        result
    }

    /// `is_valid` through the results the instance's walk keeps.
    fn kept_is_valid(
        &self,
        guarded: bool,
        instance: &F::Node<'_>,
        ctx: &mut ValidationContext,
    ) -> bool {
        let inverting = self.kept_results() != KeptResults::PositiveCycle;
        match ctx.kept_cycle_result(self.address(), guarded, inverting) {
            Ok(result) => result,
            Err(target) => {
                let result = self.validators.is_valid(instance, ctx);
                ctx.keep_cycle_result(&target, result);
                result
            }
        }
    }

    /// Runs `report` unless the results the instance's walk keeps tell that it reports nothing.
    fn report_through_walk<T: Default>(
        &self,
        guarded: bool,
        instance: &F::Node<'_>,
        ctx: &mut ValidationContext,
        report: impl FnOnce(&mut ValidationContext) -> (T, bool),
    ) -> (T, bool) {
        if self.kept_results() != KeptResults::EvaluatingCycle {
            if self.kept_is_valid(guarded, instance, ctx) {
                return (T::default(), true);
            }
            return report(ctx);
        }
        match ctx.kept_cycle_report(self.address(), guarded) {
            Ok(()) => (T::default(), true),
            Err(target) => {
                let (result, nothing) = report(ctx);
                ctx.keep_cycle_result(&target, nothing);
                (result, nothing)
            }
        }
    }

    /// Runs `report`, the errors path of a target on a cycle that stays on one instance, unless
    /// it is known to report nothing. `report` tells whether it reported nothing.
    fn report_on_cycle<T: Default>(
        &self,
        guarded: bool,
        instance: &F::Node<'_>,
        ctx: &mut ValidationContext,
        report: impl FnOnce(&mut ValidationContext) -> (T, bool),
    ) -> T {
        let Some(identity) = instance.identity() else {
            return report(ctx).0;
        };
        let visits = ctx.count_ref_visit();
        let Some(interrupted) = ctx.start_cycle_walk(identity) else {
            ctx.revisit_cycle();
            return self.report_through_walk(guarded, instance, ctx, report).0;
        };
        let container = instance.container_identity();
        let key = container
            .filter(|_| !ctx.is_marking(identity))
            .map(MemoKey::Container);
        let node_id = self.unentered_key(guarded);
        let result = if key.is_some_and(|key| ctx.reports_nothing(node_id, key)) {
            T::default()
        } else {
            let (result, nothing) = report(ctx);
            if let Some(key) = key.filter(|_| nothing) {
                ctx.record_nothing_reported(node_id, key, visits);
            }
            result
        };
        ctx.end_cycle_walk::<F>(interrupted, container);
        result
    }
}

#[inline(never)]
fn validate_on_cycle<'i, F: Json>(
    node: &SchemaNode<F>,
    guarded: bool,
    instance: &F::Node<'i>,
    location: &LazyLocation,
    tracker: Option<&RefTracker>,
    ctx: &mut ValidationContext,
) -> Result<(), ValidationError<'i>> {
    if ctx.is_short_revisit(instance.identity()) {
        return node.validate(instance, location, tracker, ctx);
    }
    node.inner
        .report_on_cycle(guarded, instance, ctx, |ctx| {
            let error = node.validate(instance, location, tracker, ctx).err();
            let nothing = error.is_none();
            (error, nothing)
        })
        .map_or(Ok(()), Err)
}

#[inline(never)]
fn collect_errors_on_cycle<'i, F: Json>(
    node: &SchemaNode<F>,
    guarded: bool,
    instance: &F::Node<'i>,
    location: &LazyLocation,
    tracker: Option<&RefTracker>,
    ctx: &mut ValidationContext,
    errors: &mut Vec<ValidationError<'i>>,
) {
    if ctx.is_short_revisit(instance.identity()) {
        return node.collect_errors(instance, location, tracker, ctx, errors);
    }
    node.inner.report_on_cycle(guarded, instance, ctx, |ctx| {
        let reported = errors.len();
        node.collect_errors(instance, location, tracker, ctx, errors);
        ((), errors.len() == reported)
    });
}

/// What a `$ref` validates through: its target node, or a node pointing at it.
pub(crate) trait ReferenceTarget<F: Json>: Validate<F> {
    fn is_valid_by_reference(&self, instance: &F::Node<'_>, ctx: &mut ValidationContext) -> bool;

    fn validate_by_reference<'i>(
        &self,
        instance: &F::Node<'i>,
        location: &LazyLocation,
        tracker: Option<&RefTracker>,
        ctx: &mut ValidationContext,
    ) -> Result<(), ValidationError<'i>>;

    fn collect_errors_by_reference<'i>(
        &self,
        instance: &F::Node<'i>,
        location: &LazyLocation,
        tracker: Option<&RefTracker>,
        ctx: &mut ValidationContext,
        errors: &mut Vec<ValidationError<'i>>,
    );
}

impl<F: Json> ReferenceTarget<F> for SchemaNode<F> {
    #[allow(clippy::inline_always)]
    #[inline(always)]
    fn is_valid_by_reference(&self, instance: &F::Node<'_>, ctx: &mut ValidationContext) -> bool {
        match self.inner.kept_results() {
            KeptResults::None | KeptResults::ForMarking => self.is_valid(instance, ctx),
            KeptResults::ForRun => memoized_is_valid(&self.inner, instance, ctx),
            _ => self.inner.is_valid_on_cycle(false, instance, ctx),
        }
    }

    #[allow(clippy::inline_always)]
    #[inline(always)]
    fn validate_by_reference<'i>(
        &self,
        instance: &F::Node<'i>,
        location: &LazyLocation,
        tracker: Option<&RefTracker>,
        ctx: &mut ValidationContext,
    ) -> Result<(), ValidationError<'i>> {
        match self.inner.kept_results() {
            KeptResults::None | KeptResults::ForMarking => {
                self.validate(instance, location, tracker, ctx)
            }
            KeptResults::ForRun => memoized_validate(self, instance, location, tracker, ctx),
            _ => validate_on_cycle(self, false, instance, location, tracker, ctx),
        }
    }

    #[allow(clippy::inline_always)]
    #[inline(always)]
    fn collect_errors_by_reference<'i>(
        &self,
        instance: &F::Node<'i>,
        location: &LazyLocation,
        tracker: Option<&RefTracker>,
        ctx: &mut ValidationContext,
        errors: &mut Vec<ValidationError<'i>>,
    ) {
        match self.inner.kept_results() {
            KeptResults::None | KeptResults::ForMarking => {
                self.collect_errors(instance, location, tracker, ctx, errors);
            }
            KeptResults::ForRun => {
                memoized_collect_errors(self, instance, location, tracker, ctx, errors);
            }
            _ => {
                collect_errors_on_cycle(self, false, instance, location, tracker, ctx, errors);
            }
        }
    }
}

impl<F: Json> ReferenceTarget<F> for PendingSchemaNode<F> {
    #[inline]
    fn is_valid_by_reference(&self, instance: &F::Node<'_>, ctx: &mut ValidationContext) -> bool {
        self.is_valid(instance, ctx)
    }

    #[inline]
    fn validate_by_reference<'i>(
        &self,
        instance: &F::Node<'i>,
        location: &LazyLocation,
        tracker: Option<&RefTracker>,
        ctx: &mut ValidationContext,
    ) -> Result<(), ValidationError<'i>> {
        self.validate(instance, location, tracker, ctx)
    }

    #[inline]
    fn collect_errors_by_reference<'i>(
        &self,
        instance: &F::Node<'i>,
        location: &LazyLocation,
        tracker: Option<&RefTracker>,
        ctx: &mut ValidationContext,
        errors: &mut Vec<ValidationError<'i>>,
    ) {
        self.collect_errors(instance, location, tracker, ctx, errors);
    }
}

/// A `Strong` target validates as a direct child. Every `$ref` cycle passes a `Weak` target,
/// whose guard stops re-entry.
impl<F: Json> Validate<F> for PendingSchemaNode<F> {
    fn collect_object_part<'a>(
        &'a self,
        part: &mut crate::keywords::all_of::ObjectPart<'a, F>,
    ) -> bool {
        match self.target() {
            PendingTarget::Strong(node) => node.collect_object_part(part),
            // A cycle: its members recurse into the same branches.
            PendingTarget::Weak(_) => false,
        }
    }

    fn is_valid(&self, instance: &F::Node<'_>, ctx: &mut ValidationContext) -> bool {
        let target = match self.target() {
            PendingTarget::Strong(node) => return node.is_valid_by_reference(instance, ctx),
            PendingTarget::Weak(target) => target,
        };
        let node_id = target.node_id();
        let identity = instance.identity();
        // The cycle guard comes first: while this node sits on the stack the cycle answer is the
        // one the other modes reach, and a cached value would override it here alone.
        if ctx.enter::<F>(node_id, identity) {
            ctx.record_cut(node_id, identity);
            return true; // Cycle detected
        }
        // Only the validators run; the location and absolute path stay unshared.
        let inner = target
            .inner
            .upgrade()
            .expect("pending schema target dropped");
        let result = match inner.kept_results() {
            KeptResults::ForRun if instance.container_identity().is_none() => {
                memoized_is_valid(&inner, instance, ctx)
            }
            KeptResults::None | KeptResults::ForMarking | KeptResults::ForRun => {
                let scope = MemoScope::container::<F>(instance);
                if let Some(cached) = ctx.get_cached_result(node_id, scope.key) {
                    cached
                } else {
                    let visit = ctx.start_ref_visit();
                    let computed = inner.validators.is_valid(instance, ctx);
                    ctx.cache_result(node_id, scope.key, computed, visit);
                    computed
                }
            }
            _ => inner.is_valid_on_cycle(true, instance, ctx),
        };
        ctx.exit::<F>(node_id, identity);
        result
    }

    fn validate<'i>(
        &self,
        instance: &F::Node<'i>,
        location: &LazyLocation,
        tracker: Option<&RefTracker>,
        ctx: &mut ValidationContext,
    ) -> Result<(), ValidationError<'i>> {
        let target = match self.target() {
            PendingTarget::Strong(node) => {
                return node.validate_by_reference(instance, location, tracker, ctx)
            }
            PendingTarget::Weak(target) => target,
        };
        let node_id = target.node_id();
        let identity = instance.identity();
        if ctx.enter::<F>(node_id, identity) {
            ctx.record_cut(node_id, identity);
            return Ok(());
        }
        let node = target.materialize();
        match node.inner.kept_results() {
            KeptResults::ForRun if instance.container_identity().is_none() => {
                let result = memoized_validate(&node, instance, location, tracker, ctx);
                ctx.exit::<F>(node_id, identity);
                return result;
            }
            KeptResults::None | KeptResults::ForMarking | KeptResults::ForRun => {}
            _ => {
                let result = validate_on_cycle(&node, true, instance, location, tracker, ctx);
                ctx.exit::<F>(node_id, identity);
                return result;
            }
        }
        let scope = MemoScope::container::<F>(instance);
        let result = match scope.key.filter(|_| F::ACYCLIC) {
            Some(key) => {
                if ctx.reports_nothing(node_id, key) {
                    Ok(())
                } else {
                    let visits = ctx.count_ref_visit();
                    let result = node.validate(instance, location, tracker, ctx);
                    if result.is_ok() {
                        ctx.record_nothing_reported(node_id, key, visits);
                    }
                    result
                }
            }
            None => node.validate(instance, location, tracker, ctx),
        };
        ctx.end_memo_scope(scope);
        ctx.exit::<F>(node_id, identity);
        result
    }

    fn collect_errors<'i>(
        &self,
        instance: &F::Node<'i>,
        location: &LazyLocation,
        tracker: Option<&RefTracker>,
        ctx: &mut ValidationContext,
        errors: &mut Vec<ValidationError<'i>>,
    ) {
        let target = match self.target() {
            PendingTarget::Strong(node) => {
                return node.collect_errors_by_reference(instance, location, tracker, ctx, errors)
            }
            PendingTarget::Weak(target) => target,
        };
        let node_id = target.node_id();
        let identity = instance.identity();
        if ctx.enter::<F>(node_id, identity) {
            ctx.record_cut(node_id, identity);
            return;
        }
        let node = target.materialize();
        match node.inner.kept_results() {
            KeptResults::ForRun if instance.container_identity().is_none() => {
                memoized_collect_errors(&node, instance, location, tracker, ctx, errors);
                ctx.exit::<F>(node_id, identity);
                return;
            }
            KeptResults::None | KeptResults::ForMarking | KeptResults::ForRun => {}
            _ => {
                collect_errors_on_cycle(&node, true, instance, location, tracker, ctx, errors);
                ctx.exit::<F>(node_id, identity);
                return;
            }
        }
        let scope = MemoScope::container::<F>(instance);
        match scope.key.filter(|_| F::ACYCLIC) {
            Some(key) => {
                if !ctx.reports_nothing(node_id, key) {
                    let visits = ctx.count_ref_visit();
                    let reported = errors.len();
                    node.collect_errors(instance, location, tracker, ctx, errors);
                    if errors.len() == reported {
                        ctx.record_nothing_reported(node_id, key, visits);
                    }
                }
            }
            None => node.collect_errors(instance, location, tracker, ctx, errors),
        }
        ctx.end_memo_scope(scope);
        ctx.exit::<F>(node_id, identity);
    }

    fn evaluate_with_location(
        &self,
        instance: &F::Node<'_>,
        location: &LazyLocation,
        instance_location: InstancePosition,
        tracker: Option<&RefTracker>,
        ctx: &mut ValidationContext,
    ) -> EvaluationResult {
        let target = match self.target() {
            PendingTarget::Strong(node) => {
                return node.evaluate_with_location(
                    instance,
                    location,
                    instance_location,
                    tracker,
                    ctx,
                )
            }
            PendingTarget::Weak(target) => target,
        };
        let identity = instance.identity();
        if ctx.enter::<F>(target.node_id(), identity) {
            return EvaluationResult::valid_empty();
        }
        let node = target.materialize();
        // `is_valid` in it depends on the entry this target now has
        let interrupted = identity
            .filter(|_| node.inner.is_on_cycle())
            .and_then(|identity| ctx.start_cycle_walk(identity));
        let result =
            node.evaluate_with_location(instance, location, instance_location, tracker, ctx);
        if let Some(interrupted) = interrupted {
            ctx.end_cycle_walk::<F>(interrupted, instance.container_identity());
        }
        ctx.exit::<F>(target.node_id(), identity);
        result
    }
}

impl<F: Json> SchemaNode<F> {
    /// The node's address: the key its kept results are stored under.
    #[inline]
    fn node_id(&self) -> usize {
        Arc::as_ptr(&self.inner) as usize
    }

    /// Whether the schema has a cycle that stays on one instance and can lead through this node.
    pub(crate) fn is_on_cycle(&self) -> bool {
        self.inner.is_on_cycle()
    }

    /// Keep this node's results in each validation run as `kept` says.
    pub(crate) fn keep_results(&self, kept: KeptResults) {
        self.inner.kept_results.store(kept as u8, Ordering::Relaxed);
    }

    /// Whether validation may come back to a node on the same instance while an
    /// `unevaluatedProperties` or `unevaluatedItems` checks what this one evaluates.
    #[inline]
    pub(crate) fn is_reached_from_cycle(&self) -> bool {
        self.inner.kept_results() == KeptResults::EvaluatingCycle
    }

    /// `is_valid` of a subschema that `unevaluatedProperties` or `unevaluatedItems` checks to see
    /// what it evaluates.
    ///
    /// The keyword applying the subschema validates it too, so where such schemas nest, each one
    /// would validate everything below it twice.
    #[inline]
    pub(crate) fn is_valid_while_marking(
        &self,
        instance: &F::Node<'_>,
        ctx: &mut ValidationContext,
    ) -> bool {
        match self.inner.kept_results() {
            KeptResults::None => self.is_valid(instance, ctx),
            KeptResults::ForMarking | KeptResults::ForRun if F::ACYCLIC => {
                memoized_is_valid(&self.inner, instance, ctx)
            }
            KeptResults::ForMarking | KeptResults::ForRun => {
                self.is_valid_while_marking_cyclic(instance, ctx)
            }
            _ if F::ACYCLIC => self.inner.is_valid_on_cycle(false, instance, ctx),
            // The guard also cuts these short where no value contains itself.
            _ => self.is_valid(instance, ctx),
        }
    }

    /// [`Self::is_valid_while_marking`] where a value can contain itself: once one was reached
    /// inside itself, results depend on where it was entered from.
    #[inline(never)]
    fn is_valid_while_marking_cyclic(
        &self,
        instance: &F::Node<'_>,
        ctx: &mut ValidationContext,
    ) -> bool {
        if ctx.was_cut_short() {
            return self.is_valid(instance, ctx);
        }
        let node_id = self.node_id();
        let scope = ctx.start_memo_scope::<F>(instance);
        let result = if let Some(cached) = ctx.get_cached_result(node_id, scope.key) {
            cached
        } else {
            let visit = ctx.start_ref_visit();
            let computed = self.is_valid(instance, ctx);
            let key = scope.key.filter(|_| !ctx.was_cut_short());
            ctx.cache_result(node_id, key, computed, visit);
            computed
        };
        ctx.end_memo_scope(scope);
        result
    }

    /// The validator of `keyword` in this node.
    pub(crate) fn keyword_validator(&self, keyword: BuiltinKeyword) -> Option<&BoxedValidator<F>> {
        let NodeValidators::Keyword(keyword_validators) = &self.inner.validators else {
            return None;
        };
        keyword_validators
            .validators
            .as_slice()
            .iter()
            .zip(&keyword_validators.metadata)
            .find(|(_, metadata)| metadata.keyword.as_str() == keyword.as_str())
            .map(|(entry, _)| &entry.validator)
    }

    /// The instance types this node accepts, from its `type` or through a `$ref` it holds alone.
    pub(crate) fn accepted_instance_types(&self) -> JsonTypeSet {
        let mut node = self;
        // A `$ref` owns only a target compiled before it, so the chain ends
        loop {
            match &node.inner.validators {
                NodeValidators::Boolean { validator: Some(_) } => return JsonTypeSet::empty(),
                NodeValidators::Keyword(KeywordValidators {
                    validators: KeywordList::One(entry),
                    ..
                }) => {
                    if let Some(target) = entry.validator.owned_ref_target() {
                        node = target;
                        continue;
                    }
                }
                _ => {}
            }
            break;
        }
        node.keyword_validator(BuiltinKeyword::Type)
            .and_then(|validator| validator.accepted_types())
            .unwrap_or(JsonTypeSet::all())
    }

    pub(crate) fn from_boolean(
        ctx: &Context<'_, F>,
        validator: Option<BoxedValidator<F>>,
    ) -> SchemaNode<F> {
        SchemaNode {
            inner: Arc::new(SchemaNodeInner {
                accepted_types: None,
                validators: NodeValidators::Boolean { validator },
                absolute_base: ctx.deferred_absolute_location(),
                schema_location: OnceLock::new(),
                kept_results: AtomicU8::new(KeptResults::None as u8),
            }),
            location: ctx.location().clone(),
        }
    }

    /// `array_shape_keywords` holds the keywords a fused validator in `validators` checks on its
    /// own, and `evaluate_only` those that accept every instance.
    pub(crate) fn from_keywords<V>(
        ctx: &Context<'_, F>,
        mut validators: V,
        array_shape_keywords: Option<Arc<ArrayShapeKeywords>>,
        evaluate_only: Vec<(Keyword, BoxedValidator<F>)>,
        unmatched_keywords: Option<Annotations>,
    ) -> SchemaNode<F>
    where
        V: AsMut<[(Keyword, BoxedValidator<F>)]>
            + IntoIterator<Item = (Keyword, BoxedValidator<F>)>,
    {
        let sorted = validators.as_mut();
        // Sort validators by priority (lower = execute first).
        // This enables "fail fast" by running cheap validators (type, const)
        // before expensive ones (allOf, $ref).
        sorted.sort_by_key(|(keyword, _)| crate::keywords::keyword_priority(keyword));
        let unlisted = UnlistedKeywords::new(array_shape_keywords, evaluate_only, sorted);
        let count = sorted.len();

        let mut metadata = Vec::with_capacity(count);
        let mut entries = validators.into_iter().map(|(keyword, validator)| {
            // Only `required` may lean on a sibling keyword; asking every validator costs a call each.
            let is_leaf = crate::keywords::keyword_is_leaf(&keyword)
                && (!matches!(
                    keyword,
                    crate::keywords::Keyword::Builtin(crate::keywords::BuiltinKeyword::Required)
                ) || validator.is_valid_alone());
            // Only these keywords check sibling keywords; asking every validator costs a call each.
            let reports_units = matches!(
                keyword,
                crate::keywords::Keyword::Builtin(
                    crate::keywords::BuiltinKeyword::MinLength
                        | crate::keywords::BuiltinKeyword::Properties
                        | crate::keywords::BuiltinKeyword::AdditionalProperties
                        | crate::keywords::BuiltinKeyword::If
                        | crate::keywords::BuiltinKeyword::ContentMediaType
                )
            ) && validator.reports_units();
            metadata.push(KeywordMetadata::new(keyword));
            KeywordValidator {
                validator,
                is_leaf,
                reports_units,
            }
        });
        let validators = if count == 1 {
            KeywordList::One(entries.next().expect("one validator"))
        } else {
            KeywordList::Many(entries.collect())
        };
        let accepted_types = match &validators {
            KeywordList::One(only) => match only.validator.owned_ref_target() {
                Some(target) => target.inner.accepted_types,
                None => only.validator.accepted_types().and_then(type_shortcut),
            },
            KeywordList::Many(_) => None,
        };
        SchemaNode {
            inner: Arc::new(SchemaNodeInner {
                accepted_types,
                validators: NodeValidators::Keyword(KeywordValidators {
                    unmatched_keywords,
                    validators,
                    metadata,
                    unlisted,
                }),
                absolute_base: ctx.deferred_absolute_location(),
                schema_location: OnceLock::new(),
                kept_results: AtomicU8::new(KeptResults::None as u8),
            }),
            location: ctx.location().clone(),
        }
    }

    pub(crate) fn validators(&self) -> impl ExactSizeIterator<Item = &BoxedValidator<F>> {
        match &self.inner.validators {
            NodeValidators::Boolean { validator } => {
                if let Some(v) = validator {
                    NodeValidatorsIter::BooleanValidators(std::iter::once(v))
                } else {
                    NodeValidatorsIter::NoValidator
                }
            }
            NodeValidators::Keyword(kvals) => {
                NodeValidatorsIter::KeywordValidators(kvals.validators.as_slice().iter())
            }
        }
    }

    pub(crate) fn evaluate_instance(
        &self,
        instance: &F::Node<'_>,
        location: &LazyLocation,
        tracker: Option<&RefTracker>,
        ctx: &mut ValidationContext,
    ) -> EvaluationNode {
        let instance_location = ctx.instance_position(location);
        self.evaluate_instance_at(instance, location, instance_location, tracker, ctx)
    }

    /// [`Self::evaluate_instance`] for a position one segment below the one being evaluated.
    ///
    /// Renders from the location already on the context instead of walking the chain again.
    pub(crate) fn evaluate_instance_below(
        &self,
        instance: &F::Node<'_>,
        location: &LazyLocation,
        tracker: Option<&RefTracker>,
        ctx: &mut ValidationContext,
    ) -> EvaluationNode {
        let instance_location = ctx.instance_position_below(location);
        debug_assert_eq!(
            ctx.arena().render(instance_location),
            Location::from(location)
        );
        self.evaluate_instance_at(instance, location, instance_location, tracker, ctx)
    }

    /// [`Self::evaluate_instance`] for a caller that already rendered this instance position.
    pub(crate) fn evaluate_instance_at(
        &self,
        instance: &F::Node<'_>,
        location: &LazyLocation,
        instance_location: InstancePosition,
        tracker: Option<&RefTracker>,
        ctx: &mut ValidationContext,
    ) -> EvaluationNode {
        let keyword_location = crate::paths::evaluation_path(tracker, &self.location, ctx);
        let SchemaLocation {
            formatted: schema_location,
            absolute,
        } = self.schema_location();

        let previous = ctx.enter_instance_location(instance_location);
        let result = self.evaluate_at(instance, location, instance_location, tracker, ctx);
        ctx.leave_instance_location(previous);

        match result {
            EvaluationResult::Valid {
                annotations,
                children,
            } => EvaluationNode::valid(
                keyword_location,
                absolute.clone(),
                Arc::clone(schema_location),
                instance_location,
                annotations,
                children,
            ),
            EvaluationResult::Invalid {
                errors,
                children,
                annotations,
            } => EvaluationNode::invalid(
                keyword_location,
                absolute.clone(),
                Arc::clone(schema_location),
                instance_location,
                annotations,
                errors,
                children,
            ),
        }
    }

    /// Evaluates `subschemas`, each carrying its own location.
    fn evaluate_subschemas<'a, 'i, I>(
        instance: &F::Node<'i>,
        location: &LazyLocation,
        instance_loc: InstancePosition,
        tracker: Option<&RefTracker>,
        subschemas: I,
        annotations: Option<Annotations>,
        ctx: &mut ValidationContext,
    ) -> EvaluationResult
    where
        I: Iterator<Item = EntryParts<'a, F>> + 'a,
    {
        let mut children = ChildList::default();
        let invalid = Self::push_subschemas(
            instance,
            location,
            instance_loc,
            tracker,
            subschemas,
            &mut children,
            ctx,
        );
        Self::keyword_result(children, invalid, annotations)
    }

    /// Evaluates the node's keywords, reporting `unlisted` beside them in priority order.
    ///
    /// Kept out of line so the common path in `evaluate_at` compiles as without it.
    #[allow(clippy::too_many_arguments)]
    #[inline(never)]
    fn evaluate_with_unlisted(
        &self,
        instance: &F::Node<'_>,
        location: &LazyLocation,
        instance_loc: InstancePosition,
        tracker: Option<&RefTracker>,
        keywords: &KeywordValidators<F>,
        unlisted: &UnlistedKeywords<F>,
        ctx: &mut ValidationContext,
    ) -> EvaluationResult {
        let absolute_base = self.inner.absolute_base.as_ref();
        let validators = keywords.validators.as_slice();
        let parts = |range: Range<usize>| {
            keywords.metadata[range.clone()]
                .iter()
                .zip(&validators[range])
                .map(|(m, v)| m.parts(&self.location, v, absolute_base))
        };
        let mut children = ChildList::default();
        let mut start = 0;
        if let Some(array_shape_units) = &unlisted.array_shape_units {
            let count = instance.as_array().map(|array| array.len() as u64);
            let node = array_shape_units.keywords.evaluate_type::<F>(
                instance,
                count.is_some(),
                instance_loc,
                tracker,
                ctx,
            );
            children.push(ctx.arena(), node);
            Self::push_subschemas(
                instance,
                location,
                instance_loc,
                tracker,
                parts(0..array_shape_units.counts_at),
                &mut children,
                ctx,
            );
            array_shape_units.keywords.evaluate_counts::<F>(
                instance,
                count,
                instance_loc,
                tracker,
                ctx,
                &mut children,
            );
            start = array_shape_units.counts_at;
        }
        // Each sorts after `maxItems`
        for keyword in &unlisted.evaluate_only {
            let unit = keyword
                .metadata
                .parts(&self.location, &keyword.entry, absolute_base);
            Self::push_subschemas(
                instance,
                location,
                instance_loc,
                tracker,
                parts(start..keyword.position).chain(iter::once(unit)),
                &mut children,
                ctx,
            );
            start = keyword.position;
        }
        Self::push_subschemas(
            instance,
            location,
            instance_loc,
            tracker,
            parts(start..validators.len()),
            &mut children,
            ctx,
        );
        let invalid = !children.all_valid();
        Self::keyword_result(children, invalid, keywords.unmatched_keywords.clone())
    }

    fn keyword_result(
        children: ChildList,
        invalid: bool,
        annotations: Option<Annotations>,
    ) -> EvaluationResult {
        if invalid {
            EvaluationResult::Invalid {
                errors: Vec::new(),
                children,
                annotations,
            }
        } else {
            EvaluationResult::Valid {
                annotations,
                children,
            }
        }
    }

    /// Pushes the output unit of each subschema onto `children`; returns whether any failed.
    #[allow(clippy::inline_always)]
    #[inline(always)]
    fn push_subschemas<'a, 'i, I>(
        instance: &F::Node<'i>,
        location: &LazyLocation,
        instance_loc: InstancePosition,
        tracker: Option<&RefTracker>,
        subschemas: I,
        children: &mut ChildList,
        ctx: &mut ValidationContext,
    ) -> bool
    where
        I: Iterator<Item = EntryParts<'a, F>> + 'a,
    {
        let mut invalid = false;

        for parts in subschemas {
            if parts.reports_units {
                invalid |= parts.validator.evaluate_units(
                    instance,
                    location,
                    instance_loc,
                    tracker,
                    ctx,
                    children,
                );
                continue;
            }
            let child_result = parts.validator.evaluate_with_location(
                instance,
                location,
                instance_loc,
                tracker,
                ctx,
            );

            let schema_location = parts.schema_location();
            let absolute_location = schema_location.absolute.clone();
            let formatted_schema_location = Arc::clone(&schema_location.formatted);

            let eval_path = crate::paths::evaluation_path(tracker, parts.location, ctx);

            let child_node = match child_result {
                EvaluationResult::Valid {
                    annotations,
                    children,
                } => EvaluationNode::valid(
                    eval_path,
                    absolute_location,
                    formatted_schema_location,
                    instance_loc,
                    annotations,
                    children,
                ),
                EvaluationResult::Invalid {
                    errors,
                    children,
                    annotations,
                } => {
                    invalid = true;
                    EvaluationNode::invalid(
                        eval_path,
                        absolute_location,
                        formatted_schema_location,
                        instance_loc,
                        annotations,
                        errors,
                        children,
                    )
                }
            };
            children.push(ctx.arena(), child_node);
        }
        invalid
    }

    pub(crate) fn location(&self) -> &Location {
        &self.location
    }

    /// Whether both nodes hold the same compiled validators, so they accept the same instances.
    pub(crate) fn has_same_validators(&self, other: &SchemaNode<F>) -> bool {
        Arc::ptr_eq(&self.inner, &other.inner)
    }

    /// The `schemaLocation` an evaluation reports for this subschema.
    pub(crate) fn formatted_location(&self) -> Arc<str> {
        Arc::clone(&self.schema_location().formatted)
    }

    #[inline]
    fn schema_location(&self) -> &SchemaLocation {
        self.inner.schema_location.get_or_init(|| {
            let absolute = self
                .inner
                .absolute_base
                .as_ref()
                .map(|base| base.resolve(&self.location));
            SchemaLocation::new(&self.location, absolute.as_ref())
        })
    }

    #[inline]
    fn absolute_path(&self) -> Option<&Arc<Uri<String>>> {
        self.schema_location().absolute.as_ref()
    }
}

/// `uri` is resolved only when the keyword reported errors.
fn stamp_absolute_location<'a>(
    errors: &mut [ValidationError<'_>],
    uri: impl FnOnce() -> Option<&'a Arc<Uri<String>>>,
) {
    if errors.is_empty() {
        return;
    }
    let uri = uri();
    for error in errors {
        error.set_absolute_keyword_location(uri);
    }
}

impl<F: Json> SchemaNode<F> {
    /// The types this node accepts when it checks nothing but `type`, for loops that decide many
    /// values by type alone.
    #[inline]
    pub(crate) fn shortcut_types(&self) -> Option<JsonTypeSet> {
        self.inner.accepted_types
    }

    /// The node's only validator, for loops that run the node on many values.
    #[inline]
    pub(crate) fn single_validator(&self) -> Option<&dyn Validate<F>> {
        match &self.inner.validators {
            NodeValidators::Keyword(KeywordValidators {
                validators: KeywordList::One(entry),
                ..
            }) => Some(&*entry.validator),
            _ => None,
        }
    }

    #[cold]
    #[inline(never)]
    pub(crate) fn false_schema_error<'i>(
        &self,
        instance: &F::Node<'i>,
        location: &LazyLocation,
        tracker: Option<&RefTracker>,
    ) -> ValidationError<'i> {
        ValidationError::false_schema(
            self.location.clone(),
            crate::paths::capture_evaluation_path(tracker, &self.location),
            location.into(),
            instance.lazy_value(),
        )
        .with_absolute_keyword_location(self.absolute_path().cloned())
    }
}

impl<F: Json> SchemaNode<F> {
    /// `is_valid` for a child a parent iterates over: shortcut nodes are decided without entering
    /// them. `is_valid` itself stays as is, since every call site inlines it.
    #[inline]
    pub(crate) fn is_valid_child(
        &self,
        instance: &F::Node<'_>,
        ctx: &mut ValidationContext,
    ) -> bool {
        match self.inner.accepted_types {
            Some(types) => types.contains(instance.json_type()),
            None => self.inner.validators.is_valid(instance, ctx),
        }
    }
}

impl<F: Json> Validate<F> for SchemaNode<F> {
    fn as_owned_node(&self) -> Option<&SchemaNode<F>> {
        Some(self)
    }

    fn collect_object_part<'a>(
        &'a self,
        part: &mut crate::keywords::all_of::ObjectPart<'a, F>,
    ) -> bool {
        self.validators()
            .all(|validator| validator.collect_object_part(part))
    }

    #[inline]
    fn is_valid(&self, instance: &F::Node<'_>, ctx: &mut ValidationContext) -> bool {
        self.inner.validators.is_valid(instance, ctx)
    }

    #[allow(clippy::inline_always)]
    #[inline(always)]
    fn validate<'i>(
        &self,
        instance: &F::Node<'i>,
        location: &LazyLocation,
        tracker: Option<&RefTracker>,
        ctx: &mut ValidationContext,
    ) -> Result<(), ValidationError<'i>> {
        match &self.inner.validators {
            NodeValidators::Keyword(
                kvs @ KeywordValidators {
                    validators: KeywordList::One(entry),
                    ..
                },
            ) => {
                // A passing keyword costs its `is_valid`; only a failing one builds an error.
                if entry.is_leaf && entry.validator.is_valid(instance, ctx) {
                    return Ok(());
                }
                return entry
                    .validator
                    .validate(instance, location, tracker, ctx)
                    .map_err(|e| {
                        e.with_absolute_keyword_location(
                            kvs.metadata[0]
                                .absolute_location(
                                    self.inner.absolute_base.as_ref(),
                                    &self.location,
                                )
                                .cloned(),
                        )
                    });
            }
            NodeValidators::Keyword(kvs) => {
                for (entry, metadata) in kvs.validators.as_slice().iter().zip(&kvs.metadata) {
                    if entry.is_leaf && entry.validator.is_valid(instance, ctx) {
                        continue;
                    }
                    entry
                        .validator
                        .validate(instance, location, tracker, ctx)
                        .map_err(|e| {
                            e.with_absolute_keyword_location(
                                metadata
                                    .absolute_location(
                                        self.inner.absolute_base.as_ref(),
                                        &self.location,
                                    )
                                    .cloned(),
                            )
                        })?;
                }
            }
            NodeValidators::Boolean { validator: Some(_) } => {
                return Err(self.false_schema_error(instance, location, tracker));
            }
            NodeValidators::Boolean { validator: None } => return Ok(()),
        }
        Ok(())
    }

    #[allow(clippy::inline_always)]
    #[inline(always)]
    fn collect_errors<'i>(
        &self,
        instance: &F::Node<'i>,
        location: &LazyLocation,
        tracker: Option<&RefTracker>,
        ctx: &mut ValidationContext,
        errors: &mut Vec<ValidationError<'i>>,
    ) {
        if let Some(types) = self.inner.accepted_types {
            if types.contains(instance.json_type()) {
                return;
            }
        }
        match &self.inner.validators {
            NodeValidators::Keyword(kvs) => {
                for (entry, metadata) in kvs.validators.as_slice().iter().zip(&kvs.metadata) {
                    if entry.is_leaf && entry.validator.is_valid(instance, ctx) {
                        continue;
                    }
                    let start = errors.len();
                    entry
                        .validator
                        .collect_errors(instance, location, tracker, ctx, errors);
                    stamp_absolute_location(&mut errors[start..], || {
                        metadata
                            .absolute_location(self.inner.absolute_base.as_ref(), &self.location)
                    });
                }
            }
            NodeValidators::Boolean {
                validator: Some(v), ..
            } => {
                let start = errors.len();
                v.collect_errors(instance, location, tracker, ctx, errors);
                stamp_absolute_location(&mut errors[start..], || self.absolute_path());
            }
            NodeValidators::Boolean {
                validator: None, ..
            } => {}
        }
    }

    fn evaluate_with_location(
        &self,
        instance: &F::Node<'_>,
        location: &LazyLocation,
        instance_location: InstancePosition,
        tracker: Option<&RefTracker>,
        ctx: &mut ValidationContext,
    ) -> EvaluationResult {
        self.evaluate_at(instance, location, instance_location, tracker, ctx)
    }
}

impl<F: Json> SchemaNode<F> {
    /// `evaluate` with the instance location already built.
    fn evaluate_at(
        &self,
        instance: &F::Node<'_>,
        location: &LazyLocation,
        instance_loc: InstancePosition,
        tracker: Option<&RefTracker>,
        ctx: &mut ValidationContext,
    ) -> EvaluationResult {
        match &self.inner.validators {
            NodeValidators::Boolean { validator } => {
                if let Some(validator) = validator {
                    validator.evaluate(instance, location, tracker, ctx)
                } else {
                    EvaluationResult::Valid {
                        annotations: None,
                        children: ChildList::default(),
                    }
                }
            }
            NodeValidators::Keyword(kvals) => {
                if let Some(unlisted) = &kvals.unlisted {
                    return self.evaluate_with_unlisted(
                        instance,
                        location,
                        instance_loc,
                        tracker,
                        kvals,
                        unlisted,
                        ctx,
                    );
                }
                let absolute_base = self.inner.absolute_base.as_ref();
                Self::evaluate_subschemas(
                    instance,
                    location,
                    instance_loc,
                    tracker,
                    kvals
                        .metadata
                        .iter()
                        .zip(kvals.validators.as_slice())
                        .map(|(m, v)| m.parts(&self.location, v, absolute_base)),
                    kvals.unmatched_keywords.clone(),
                    ctx,
                )
            }
        }
    }
}

enum NodeValidatorsIter<'a, F: Json> {
    NoValidator,
    BooleanValidators(std::iter::Once<&'a BoxedValidator<F>>),
    KeywordValidators(std::slice::Iter<'a, KeywordValidator<F>>),
}

impl<'a, F: Json> Iterator for NodeValidatorsIter<'a, F> {
    type Item = &'a BoxedValidator<F>;

    fn next(&mut self) -> Option<Self::Item> {
        match self {
            Self::NoValidator => None,
            Self::BooleanValidators(i) => i.next(),
            Self::KeywordValidators(v) => v.next().map(|entry| &entry.validator),
        }
    }

    fn all<T>(&mut self, mut f: T) -> bool
    where
        Self: Sized,
        T: FnMut(Self::Item) -> bool,
    {
        match self {
            Self::NoValidator => true,
            Self::BooleanValidators(i) => i.all(f),
            Self::KeywordValidators(v) => v.all(|entry| f(&entry.validator)),
        }
    }
}

impl<F: Json> ExactSizeIterator for NodeValidatorsIter<'_, F> {
    fn len(&self) -> usize {
        match self {
            Self::NoValidator => 0,
            Self::BooleanValidators(..) => 1,
            Self::KeywordValidators(v) => v.len(),
        }
    }
}

#[cfg(test)]
mod tests {
    use serde_json::{json, Value};
    use test_case::test_case;

    // Applicators over subschemas that only check `type`
    #[test_case(&json!({"allOf": [{"type": "string"}, {"type": ["string", "null"]}]}), &json!("a"), true; "allOf both")]
    #[test_case(&json!({"allOf": [{"type": "string"}, {"type": ["string", "null"]}]}), &json!(null), false; "allOf one")]
    #[test_case(&json!({"anyOf": [{"type": "string"}, {"type": "array"}]}), &json!([]), true; "anyOf second")]
    #[test_case(&json!({"anyOf": [{"type": "string"}, {"type": "array"}]}), &json!(1), false; "anyOf none")]
    #[test_case(&json!({"oneOf": [{"type": "integer"}, {"type": "number"}]}), &json!(1), false; "oneOf both numeric")]
    #[test_case(&json!({"oneOf": [{"type": "integer"}, {"type": "number"}]}), &json!(1.5), true; "oneOf number only")]
    #[test_case(&json!({"oneOf": [{"type": "string"}, {"type": "null"}]}), &json!(true), false; "oneOf none")]
    #[test_case(&json!({"items": {"type": "string"}}), &json!(["a", "b"]), true; "items all")]
    #[test_case(&json!({"items": {"type": "string"}}), &json!(["a", 1]), false; "items one wrong")]
    #[test_case(&json!({"prefixItems": [{"type": "null"}, {"type": "boolean"}]}), &json!([null, true, 3]), true; "prefixItems")]
    #[test_case(&json!({"prefixItems": [{"type": "null"}, {"type": "boolean"}]}), &json!([null, 1]), false; "prefixItems wrong")]
    #[test_case(&json!({"$schema": "http://json-schema.org/draft-07/schema#", "items": [{"type": "null"}], "additionalItems": {"type": "string"}}), &json!([null, "a"]), true; "additionalItems")]
    #[test_case(&json!({"$schema": "http://json-schema.org/draft-07/schema#", "items": [{"type": "null"}], "additionalItems": {"type": "string"}}), &json!([null, 2]), false; "additionalItems wrong")]
    #[test_case(&json!({"contains": {"type": "object"}}), &json!([1, {}]), true; "contains")]
    #[test_case(&json!({"contains": {"type": "object"}}), &json!([1, 2]), false; "contains none")]
    #[test_case(&json!({"propertyNames": {"type": "string"}}), &json!({"a": 1}), true; "propertyNames")]
    #[test_case(&json!({"dependentSchemas": {"a": {"type": "object"}}}), &json!({"a": 1}), true; "dependentSchemas")]
    #[test_case(&json!({"not": {"type": "null"}}), &json!(null), false; "not")]
    #[test_case(&json!({"not": {"type": "null"}}), &json!(1), true; "not other")]
    #[test_case(&json!({"if": {"type": "string"}, "then": {"type": "string"}, "else": {"type": "integer"}}), &json!(1.0), true; "if else integer value")]
    #[test_case(&json!({"if": {"type": "string"}, "then": {"type": "string"}, "else": {"type": "integer"}}), &json!(1.5), false; "if else fraction")]
    #[test_case(&json!({"$defs": {"s": {"type": "string"}}, "$ref": "#/$defs/s"}), &json!("a"), true; "ref")]
    #[test_case(&json!({"$defs": {"s": {"type": "string"}}, "$ref": "#/$defs/s"}), &json!(1), false; "ref wrong")]
    fn child_loops_match_is_valid(schema: &Value, instance: &Value, expected: bool) {
        let validator = crate::validator_for(schema).expect("schema compiles");
        assert_eq!(validator.is_valid(instance), expected);
        assert_eq!(validator.validate(instance).is_ok(), expected);
        assert_eq!(validator.evaluate(instance).flag().valid, expected);
    }

    // Typed subschemas with more keywords, as `anyOf` branches beside `{"type": "boolean"}`
    #[test_case(&json!({"type": "string", "minLength": 2}), &json!(null), false; "string min length, null")]
    #[test_case(&json!({"type": "string", "minLength": 2}), &json!(true), true; "string min length, true")]
    #[test_case(&json!({"type": "string", "minLength": 2}), &json!(1), false; "string min length, 1")]
    #[test_case(&json!({"type": "string", "minLength": 2}), &json!(1.0), false; "string min length, 1.0")]
    #[test_case(&json!({"type": "string", "minLength": 2}), &json!(1.5), false; "string min length, 1.5")]
    #[test_case(&json!({"type": "string", "minLength": 2}), &json!(-1), false; "string min length, negative")]
    #[test_case(&json!({"type": "string", "minLength": 2}), &json!("a"), false; "string min length, short string")]
    #[test_case(&json!({"type": "string", "minLength": 2}), &json!("ab"), true; "string min length, string")]
    #[test_case(&json!({"type": "string", "minLength": 2}), &json!([]), false; "string min length, empty array")]
    #[test_case(&json!({"type": "string", "minLength": 2}), &json!([1]), false; "string min length, array")]
    #[test_case(&json!({"type": "string", "minLength": 2}), &json!({}), false; "string min length, empty object")]
    #[test_case(&json!({"type": "string", "minLength": 2}), &json!({"a": 1}), false; "string min length, object")]
    #[test_case(&json!({"type": "object", "required": ["a"]}), &json!(null), false; "object required, null")]
    #[test_case(&json!({"type": "object", "required": ["a"]}), &json!(true), true; "object required, true")]
    #[test_case(&json!({"type": "object", "required": ["a"]}), &json!(1), false; "object required, 1")]
    #[test_case(&json!({"type": "object", "required": ["a"]}), &json!(1.0), false; "object required, 1.0")]
    #[test_case(&json!({"type": "object", "required": ["a"]}), &json!(1.5), false; "object required, 1.5")]
    #[test_case(&json!({"type": "object", "required": ["a"]}), &json!(-1), false; "object required, negative")]
    #[test_case(&json!({"type": "object", "required": ["a"]}), &json!("a"), false; "object required, short string")]
    #[test_case(&json!({"type": "object", "required": ["a"]}), &json!("ab"), false; "object required, string")]
    #[test_case(&json!({"type": "object", "required": ["a"]}), &json!([]), false; "object required, empty array")]
    #[test_case(&json!({"type": "object", "required": ["a"]}), &json!([1]), false; "object required, array")]
    #[test_case(&json!({"type": "object", "required": ["a"]}), &json!({}), false; "object required, empty object")]
    #[test_case(&json!({"type": "object", "required": ["a"]}), &json!({"a": 1}), true; "object required, object")]
    #[test_case(&json!({"type": ["array", "null"], "minItems": 1}), &json!(null), true; "array or null min items, null")]
    #[test_case(&json!({"type": ["array", "null"], "minItems": 1}), &json!(true), true; "array or null min items, true")]
    #[test_case(&json!({"type": ["array", "null"], "minItems": 1}), &json!(1), false; "array or null min items, 1")]
    #[test_case(&json!({"type": ["array", "null"], "minItems": 1}), &json!(1.0), false; "array or null min items, 1.0")]
    #[test_case(&json!({"type": ["array", "null"], "minItems": 1}), &json!(1.5), false; "array or null min items, 1.5")]
    #[test_case(&json!({"type": ["array", "null"], "minItems": 1}), &json!(-1), false; "array or null min items, negative")]
    #[test_case(&json!({"type": ["array", "null"], "minItems": 1}), &json!("a"), false; "array or null min items, short string")]
    #[test_case(&json!({"type": ["array", "null"], "minItems": 1}), &json!("ab"), false; "array or null min items, string")]
    #[test_case(&json!({"type": ["array", "null"], "minItems": 1}), &json!([]), false; "array or null min items, empty array")]
    #[test_case(&json!({"type": ["array", "null"], "minItems": 1}), &json!([1]), true; "array or null min items, array")]
    #[test_case(&json!({"type": ["array", "null"], "minItems": 1}), &json!({}), false; "array or null min items, empty object")]
    #[test_case(&json!({"type": ["array", "null"], "minItems": 1}), &json!({"a": 1}), false; "array or null min items, object")]
    #[test_case(&json!({"type": "integer", "minimum": 0}), &json!(null), false; "integer minimum, null")]
    #[test_case(&json!({"type": "integer", "minimum": 0}), &json!(true), true; "integer minimum, true")]
    #[test_case(&json!({"type": "integer", "minimum": 0}), &json!(1), true; "integer minimum, 1")]
    #[test_case(&json!({"type": "integer", "minimum": 0}), &json!(1.0), true; "integer minimum, 1.0")]
    #[test_case(&json!({"type": "integer", "minimum": 0}), &json!(1.5), false; "integer minimum, 1.5")]
    #[test_case(&json!({"type": "integer", "minimum": 0}), &json!(-1), false; "integer minimum, negative")]
    #[test_case(&json!({"type": "integer", "minimum": 0}), &json!("a"), false; "integer minimum, short string")]
    #[test_case(&json!({"type": "integer", "minimum": 0}), &json!("ab"), false; "integer minimum, string")]
    #[test_case(&json!({"type": "integer", "minimum": 0}), &json!([]), false; "integer minimum, empty array")]
    #[test_case(&json!({"type": "integer", "minimum": 0}), &json!([1]), false; "integer minimum, array")]
    #[test_case(&json!({"type": "integer", "minimum": 0}), &json!({}), false; "integer minimum, empty object")]
    #[test_case(&json!({"type": "integer", "minimum": 0}), &json!({"a": 1}), false; "integer minimum, object")]
    fn typed_child_rejects_other_kinds(child: &Value, instance: &Value, expected: bool) {
        let schema = json!({"anyOf": [child, {"type": "boolean"}]});
        let validator = crate::validator_for(&schema).expect("schema compiles");
        assert_eq!(validator.is_valid(instance), expected);
        assert_eq!(validator.validate(instance).is_ok(), expected);
        assert_eq!(validator.evaluate(instance).flag().valid, expected);
    }

    fn chain(hops: usize, end: &Value, draft: &str) -> Value {
        let mut defs = serde_json::Map::new();
        for hop in 0..hops {
            defs.insert(
                format!("d{hop}"),
                json!({"$ref": format!("#/$defs/d{}", hop + 1)}),
            );
        }
        defs.insert(format!("d{hops}"), end.clone());
        json!({"$schema": draft, "$defs": defs, "properties": {"a": {"$ref": "#/$defs/d0"}}})
    }

    const DRAFT7: &str = "http://json-schema.org/draft-07/schema#";
    const DRAFT2020: &str = "https://json-schema.org/draft/2020-12/schema";

    // Members reached through chains of `$ref`-only subschemas
    #[test_case(1, &json!({"type": "string"}), &json!("x"), true; "one hop to a type")]
    #[test_case(1, &json!({"type": "string"}), &json!(1), false; "one hop to a type, wrong")]
    #[test_case(2, &json!({"type": "string"}), &json!("x"), true; "two hops to a type")]
    #[test_case(2, &json!({"type": "string"}), &json!(1), false; "two hops to a type, wrong")]
    #[test_case(3, &json!({"minLength": 2}), &json!("ab"), true; "three hops to a keyword")]
    #[test_case(3, &json!({"minLength": 2}), &json!("a"), false; "three hops to a keyword, wrong")]
    #[test_case(2, &json!(false), &json!(1), false; "two hops to false")]
    #[test_case(2, &json!(true), &json!(1), true; "two hops to true")]
    fn ref_chains_match_is_valid(hops: usize, end: &Value, value: &Value, expected: bool) {
        for draft in [DRAFT7, DRAFT2020] {
            let schema = chain(hops, end, draft);
            let instance = json!({"a": value});
            let validator = crate::validator_for(&schema).expect("schema compiles");
            assert_eq!(validator.is_valid(&instance), expected, "{draft}");
            assert_eq!(validator.validate(&instance).is_ok(), expected, "{draft}");
            assert_eq!(
                validator.evaluate(&instance).flag().valid,
                expected,
                "{draft}"
            );
        }
    }

    #[test_case(&json!({"n": {"n": {"n": {"v": 1}}}}), true; "deep valid")]
    #[test_case(&json!({"n": {"n": {"n": {"v": "x"}}}}), false; "deep invalid")]
    fn ref_cycle_matches_is_valid(instance: &Value, expected: bool) {
        let schema = json!({
            "$defs": {
                "node": {"properties": {"n": {"$ref": "#/$defs/next"}, "v": {"type": "integer"}}},
                "next": {"$ref": "#/$defs/node"}
            },
            "$ref": "#/$defs/node"
        });
        let validator = crate::validator_for(&schema).expect("schema compiles");
        assert_eq!(validator.is_valid(instance), expected);
        assert_eq!(validator.validate(instance).is_ok(), expected);
        assert_eq!(validator.evaluate(instance).flag().valid, expected);
    }
}
