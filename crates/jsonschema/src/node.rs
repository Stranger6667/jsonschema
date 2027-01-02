use crate::{
    compiler::{Context, DeferredAbsoluteLocation},
    cycle_results::{Cycle, CycleTarget, Outcome},
    evaluation::{Annotations, ChildList, EvaluationNode, InstancePosition},
    keywords::{
        helpers::AcceptingKeyword, items::ArrayShapeKeywords, BoxedValidator, BuiltinKeyword,
        Keyword,
    },
    paths::{LazyLocation, Location, RefTracker},
    types::{JsonType, JsonTypeSet},
    validator::{AssumedKey, EvaluationResult, MemoKey, MemoScope, Validate, ValidationContext},
    Array, Json, Node, NodeIdentity, SerdeJson, ValidationError,
};
use referencing::Uri;
use std::{
    fmt,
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
    /// The cycle this node is on if its results depend on one, but not on the rest of the schema.
    /// Set with `kept_results`.
    cycle: OnceLock<Arc<Cycle>>,
}

#[cfg(all(target_arch = "x86_64", target_pointer_width = "64"))]
const _: () = assert!(std::mem::size_of::<SchemaNodeInner<SerdeJson>>() == 136);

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

impl EvaluationResult {
    /// The output unit of the subschema at `schema_location` that gave this result.
    #[inline]
    fn into_node(
        self,
        evaluation_path: Location,
        schema_location: &SchemaLocation,
        instance_location: InstancePosition,
    ) -> EvaluationNode {
        let absolute = schema_location.absolute.clone();
        let formatted = Arc::clone(&schema_location.formatted);
        match self {
            EvaluationResult::Valid {
                annotations,
                children,
            } => EvaluationNode::valid(
                evaluation_path,
                absolute,
                formatted,
                instance_location,
                annotations,
                children,
            ),
            EvaluationResult::Invalid {
                errors,
                children,
                annotations,
            } => EvaluationNode::invalid(
                evaluation_path,
                absolute,
                formatted,
                instance_location,
                annotations,
                errors,
                children,
            ),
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
    accepting: AcceptingKeyword<F>,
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

/// A validator to put in a node, under the keyword it was compiled for.
pub(crate) struct CompiledValidator<F: Json> {
    keyword: Keyword,
    validator: BoxedValidator<F>,
    reports_units: bool,
}

impl<F: Json> CompiledValidator<F> {
    pub(crate) fn new(keyword: Keyword, validator: BoxedValidator<F>) -> Self {
        CompiledValidator {
            keyword,
            validator,
            reports_units: false,
        }
    }

    /// `validator` reports the units of the sibling keywords it checks, with its own.
    pub(crate) fn combined(keyword: Keyword, validator: BoxedValidator<F>) -> Self {
        CompiledValidator {
            keyword,
            validator,
            reports_units: true,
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

    fn schema_location(
        &self,
        base: Option<&DeferredAbsoluteLocation>,
        node: &Location,
    ) -> &SchemaLocation {
        self.schema_location.get_or_init(|| {
            SchemaLocation::new(self.location(node), self.absolute_location(base, node))
        })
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
        mut evaluate_only: Vec<(Keyword, AcceptingKeyword<F>)>,
        validators: &[CompiledValidator<F>],
    ) -> Option<Box<Self>> {
        if array_shape_keywords.is_none() && evaluate_only.is_empty() {
            return None;
        }
        let position = |keyword: &Keyword| {
            let priority = crate::keywords::keyword_priority(keyword);
            validators.partition_point(|entry| {
                crate::keywords::keyword_priority(&entry.keyword) < priority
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
                .map(|(keyword, accepting)| EvaluateOnlyKeyword {
                    position: position(&keyword),
                    accepting,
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

    fn upgrade(&self) -> Arc<SchemaNodeInner<F>> {
        self.inner.upgrade().expect("pending schema target dropped")
    }

    fn materialize(&self) -> SchemaNode<F> {
        SchemaNode {
            inner: self.upgrade(),
            location: self.location.clone(),
        }
    }

    /// Runs `run` with the target on the cycle guard; `None` if validation came back to the
    /// target on the instance.
    #[allow(clippy::inline_always)]
    #[inline(always)]
    fn guarded<R>(
        &self,
        instance: &F::Node<'_>,
        ctx: &mut ValidationContext,
        run: impl FnOnce(&mut ValidationContext) -> R,
    ) -> Option<R> {
        let node_id = self.node_id();
        let identity = instance.identity();
        if ctx.enter::<F>(node_id, identity) {
            ctx.record_cut::<F>(node_id, instance);
            return None;
        }
        let result = run(ctx);
        ctx.exit::<F>(node_id, identity);
        Some(result)
    }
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

    /// Whether `instance` is a container that contains itself or is in such a value.
    #[inline]
    fn is_in_itself(instance: &F::Node<'_>, ctx: &ValidationContext) -> bool {
        !ctx.is_on_tree::<F>() && instance.container_identity().is_some()
    }

    /// `is_valid` of a `$ref` target. `guarded` tells whether its guard entry is on top.
    ///
    /// With [`Self::start_report`], the only way from a reference to the keywords of its
    /// target: the results the target keeps decide whether they run.
    #[allow(clippy::inline_always)]
    #[inline(always)]
    fn is_valid_as_target(
        &self,
        guarded: bool,
        instance: &F::Node<'_>,
        ctx: &mut ValidationContext,
    ) -> bool {
        if !ctx.is_on_tree::<F>() {
            return self.is_valid_in_itself(guarded, instance, ctx);
        }
        self.is_valid_on_tree(guarded, instance, ctx)
    }

    /// [`Self::is_valid_as_target`] where the instance contains itself or is in such a value.
    #[inline(never)]
    fn is_valid_in_itself(
        &self,
        guarded: bool,
        instance: &F::Node<'_>,
        ctx: &mut ValidationContext,
    ) -> bool {
        // Nothing comes back to a scalar through its members
        let Some(identity) = instance.container_identity() else {
            return self.is_valid_on_tree(guarded, instance, ctx);
        };
        let key = self.assumed_key(identity, ctx);
        if let Some(kept) = ctx.assumed_result(key) {
            return kept;
        }
        let visit = ctx.start_assumed();
        let result = self.validators.is_valid(instance, ctx);
        ctx.end_assumed(visit, Some(key), guarded, result);
        result
    }

    fn assumed_key(&self, identity: NodeIdentity, ctx: &mut ValidationContext) -> AssumedKey {
        AssumedKey {
            node_id: self.address(),
            instance: identity,
            entered: if self.kept_results() == KeptResults::EvaluatingCycle {
                ctx.entered_targets(self.cycle.get(), identity)
            } else {
                0
            },
        }
    }

    #[allow(clippy::inline_always)]
    #[inline(always)]
    fn is_valid_on_tree(
        &self,
        guarded: bool,
        instance: &F::Node<'_>,
        ctx: &mut ValidationContext,
    ) -> bool {
        if self.runs_unkept(guarded, instance, ctx) {
            return self.validators.is_valid(instance, ctx);
        }
        if self.is_on_cycle() {
            self.is_valid_through_walk(guarded, instance, ctx)
        } else if self.keeps_for_run(guarded, instance) {
            self.is_valid_for_run(instance, ctx)
        } else {
            self.is_valid_kept_under(MemoKey::container::<F>(instance), instance, ctx)
        }
    }

    /// Whether a target on no cycle keeps its result through [`MemoScope`].
    /// Under the cycle guard only scalars need that, and every target keeps results for containers.
    #[allow(clippy::inline_always)]
    #[inline(always)]
    fn keeps_for_run(&self, guarded: bool, instance: &F::Node<'_>) -> bool {
        self.kept_results() == KeptResults::ForRun
            && (!guarded || instance.container_identity().is_none())
    }

    /// Whether a `$ref` target runs without looking for a kept result or keeping its own.
    #[allow(clippy::inline_always)]
    #[inline(always)]
    fn runs_unkept(
        &self,
        guarded: bool,
        instance: &F::Node<'_>,
        ctx: &mut ValidationContext,
    ) -> bool {
        match self.kept_results() {
            KeptResults::None | KeptResults::ForMarking => !guarded,
            KeptResults::ForRun => false,
            _ => ctx.is_short_revisit(instance.identity()),
        }
    }

    /// Starts the errors path of a `$ref` target on no cycle, which goes to [`Self::end_report`].
    /// `None` if the target is known to report nothing.
    #[allow(clippy::inline_always)]
    #[inline(always)]
    fn start_report(
        &self,
        guarded: bool,
        instance: &F::Node<'_>,
        ctx: &mut ValidationContext,
    ) -> Option<Report> {
        if self.keeps_for_run(guarded, instance) {
            self.start_report_for_run(instance, ctx)
        } else {
            self.start_report_under(MemoScope::container::<F>(instance), ctx)
        }
    }

    /// `nothing` tells whether the target reported nothing.
    #[allow(clippy::inline_always)]
    #[inline(always)]
    fn end_report(
        &self,
        report: Report,
        nothing: bool,
        instance: &F::Node<'_>,
        ctx: &mut ValidationContext,
    ) {
        if let Some(key) = report.scope.key.filter(|_| nothing) {
            ctx.record_nothing_reported(self.address(), key, report.visits);
        }
        ctx.end_memo_scope::<F>(report.scope, instance);
    }

    /// Whether a parent that checks the target's keywords along with its own skips no kept result.
    fn is_mergeable(&self) -> bool {
        matches!(
            self.kept_results(),
            KeptResults::None | KeptResults::ForMarking
        )
    }

    /// `is_valid` through the results kept for the run. The target is on no cycle that stays on
    /// one instance, so its results do not depend on where it is entered from.
    #[inline(never)]
    fn is_valid_for_run(&self, instance: &F::Node<'_>, ctx: &mut ValidationContext) -> bool {
        let container = MemoKey::container::<F>(instance);
        if container.is_some() {
            self.is_valid_kept_under(container, instance, ctx)
        } else {
            self.scalar_is_valid_for_run(instance, ctx)
        }
    }

    #[inline(never)]
    fn scalar_is_valid_for_run(&self, instance: &F::Node<'_>, ctx: &mut ValidationContext) -> bool {
        let scope = ctx.start_scalar_scope::<F>(instance);
        let result = self.is_valid_kept_under(scope.key, instance, ctx);
        ctx.end_memo_scope::<F>(scope, instance);
        result
    }

    #[allow(clippy::inline_always)]
    #[inline(always)]
    fn is_valid_kept_under(
        &self,
        key: Option<MemoKey>,
        instance: &F::Node<'_>,
        ctx: &mut ValidationContext,
    ) -> bool {
        if let Some(cached) = ctx.get_cached_result(self.address(), key) {
            return cached;
        }
        let visit = ctx.start_ref_visit();
        let result = self.validators.is_valid(instance, ctx);
        ctx.cache_result(self.address(), key, result, visit);
        result
    }

    /// [`Self::start_report`] through the results kept for the run.
    #[inline(never)]
    fn start_report_for_run(
        &self,
        instance: &F::Node<'_>,
        ctx: &mut ValidationContext,
    ) -> Option<Report> {
        let scope = MemoScope::container::<F>(instance);
        if scope.key.is_some() {
            self.start_report_under(scope, ctx)
        } else {
            self.start_scalar_report_for_run(instance, ctx)
        }
    }

    #[inline(never)]
    fn start_scalar_report_for_run(
        &self,
        instance: &F::Node<'_>,
        ctx: &mut ValidationContext,
    ) -> Option<Report> {
        let scope = ctx.start_scalar_scope::<F>(instance);
        let report = self.start_report_under(scope, ctx);
        if report.is_none() {
            ctx.end_memo_scope::<F>(scope, instance);
        }
        report
    }

    #[allow(clippy::inline_always)]
    #[inline(always)]
    fn start_report_under(&self, scope: MemoScope, ctx: &mut ValidationContext) -> Option<Report> {
        if scope
            .key
            .is_some_and(|key| ctx.reports_nothing(self.address(), key))
        {
            return None;
        }
        Some(Report {
            scope,
            visits: ctx.count_ref_visit(),
        })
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
            ctx.revisit_cycle::<F>(instance);
            return self.kept_is_valid(guarded, instance, ctx);
        };
        let visit = ctx.start_ref_visit();
        let key = Self::walk_key(instance, ctx);
        let node_id = self.unentered_key(guarded);
        let (result, computed) = if let Some(cached) = ctx.get_cached_result(node_id, key) {
            (cached, false)
        } else if ctx.resume_scalar_walk::<F>(instance) {
            (self.kept_is_valid(guarded, instance, ctx), true)
        } else {
            (self.validators.is_valid(instance, ctx), true)
        };
        ctx.end_cycle_walk(interrupted);
        ctx.cache_result(node_id, key.filter(|_| computed), result, visit);
        result
    }

    fn cycle_target(&self, guarded: bool) -> CycleTarget<'_> {
        CycleTarget {
            node_id: self.address(),
            cycle: self.cycle.get(),
            inverting: self.kept_results() != KeptResults::PositiveCycle,
            guarded,
        }
    }

    /// `is_valid` through the results the instance's walk keeps.
    fn kept_is_valid(
        &self,
        guarded: bool,
        instance: &F::Node<'_>,
        ctx: &mut ValidationContext,
    ) -> bool {
        if let Some(kept) = ctx.kept_cycle_result(self.cycle_target(guarded), Outcome::IsValid) {
            return kept;
        }
        let result = self.validators.is_valid(instance, ctx);
        ctx.keep_cycle_result(result);
        result
    }

    /// The key of the results of a walk of `instance`, if they are kept for the run.
    fn walk_key(instance: &F::Node<'_>, ctx: &ValidationContext) -> Option<MemoKey> {
        MemoKey::container::<F>(instance).filter(|_| {
            !instance
                .identity()
                .is_some_and(|identity| ctx.is_marking(identity))
        })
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
        if !ctx.is_on_tree::<F>() {
            if let Some(identity) = instance.container_identity() {
                return self.report_in_itself(guarded, identity, ctx, report);
            }
        }
        let Some(identity) = instance.identity() else {
            return report(ctx).0;
        };
        let visits = ctx.count_ref_visit();
        let started = ctx.start_cycle_walk(identity);
        let keeps_results = if started.is_some() {
            ctx.resume_scalar_walk::<F>(instance)
        } else {
            ctx.revisit_cycle::<F>(instance);
            true
        };
        if keeps_results {
            let result = self.report_through_walk(guarded, instance, ctx, report);
            if let Some(interrupted) = started {
                ctx.end_cycle_walk(interrupted);
            }
            return result;
        }
        let key = Self::walk_key(instance, ctx);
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
        if let Some(interrupted) = started {
            ctx.end_cycle_walk(interrupted);
        }
        result
    }

    /// Runs `report`, the errors path of a target on a container that contains itself or is in
    /// such a value, unless the target is known to accept it.
    fn report_in_itself<T: Default>(
        &self,
        guarded: bool,
        identity: NodeIdentity,
        ctx: &mut ValidationContext,
        report: impl FnOnce(&mut ValidationContext) -> (T, bool),
    ) -> T {
        let key = self.assumed_key(identity, ctx);
        let kept = ctx.assumed_result(key);
        if kept == Some(true) {
            return T::default();
        }
        let visit = ctx.start_assumed();
        let (result, nothing) = report(ctx);
        // Below a target that is reporting, one that rejects can report nothing
        ctx.end_assumed(visit, kept.is_none().then_some(key), guarded, nothing);
        result
    }

    /// Runs `report` unless the results the instance's walk keeps tell that it reports nothing.
    fn report_through_walk<T: Default>(
        &self,
        guarded: bool,
        instance: &F::Node<'_>,
        ctx: &mut ValidationContext,
        report: impl FnOnce(&mut ValidationContext) -> (T, bool),
    ) -> T {
        if self.kept_results() != KeptResults::EvaluatingCycle {
            if self.kept_is_valid(guarded, instance, ctx) {
                return T::default();
            }
            return report(ctx).0;
        }
        let target = self.cycle_target(guarded);
        if ctx
            .kept_cycle_result(target, Outcome::ReportsNothing)
            .is_some()
        {
            return T::default();
        }
        let (result, nothing) = report(ctx);
        ctx.keep_cycle_result(nothing);
        result
    }
}

/// The errors path of a `$ref` target on no cycle, from [`SchemaNodeInner::start_report`] to
/// [`SchemaNodeInner::end_report`].
#[derive(Clone, Copy)]
struct Report {
    scope: MemoScope,
    visits: u32,
}

/// `validate` of a `$ref` target.
#[allow(clippy::inline_always)]
#[inline(always)]
fn validate_target<'i, F: Json>(
    node: &SchemaNode<F>,
    guarded: bool,
    instance: &F::Node<'i>,
    location: &LazyLocation,
    tracker: Option<&RefTracker>,
    ctx: &mut ValidationContext,
) -> Result<(), ValidationError<'i>> {
    let in_itself = SchemaNodeInner::<F>::is_in_itself(instance, ctx);
    if !in_itself && node.inner.runs_unkept(guarded, instance, ctx) {
        return node.validate(instance, location, tracker, ctx);
    }
    if in_itself || node.inner.is_on_cycle() {
        return validate_on_cycle(node, guarded, instance, location, tracker, ctx);
    }
    let Some(report) = node.inner.start_report(guarded, instance, ctx) else {
        return Ok(());
    };
    let result = node.validate(instance, location, tracker, ctx);
    node.inner.end_report(report, result.is_ok(), instance, ctx);
    result
}

/// `collect_errors` of a `$ref` target.
#[allow(clippy::inline_always)]
#[inline(always)]
fn collect_target_errors<'i, F: Json>(
    node: &SchemaNode<F>,
    guarded: bool,
    instance: &F::Node<'i>,
    location: &LazyLocation,
    tracker: Option<&RefTracker>,
    ctx: &mut ValidationContext,
    errors: &mut Vec<ValidationError<'i>>,
) {
    let in_itself = SchemaNodeInner::<F>::is_in_itself(instance, ctx);
    if !in_itself && node.inner.runs_unkept(guarded, instance, ctx) {
        return node.collect_errors(instance, location, tracker, ctx, errors);
    }
    if in_itself || node.inner.is_on_cycle() {
        return collect_errors_on_cycle(node, guarded, instance, location, tracker, ctx, errors);
    }
    let Some(report) = node.inner.start_report(guarded, instance, ctx) else {
        return;
    };
    let reported = errors.len();
    node.collect_errors(instance, location, tracker, ctx, errors);
    let nothing = errors.len() == reported;
    node.inner.end_report(report, nothing, instance, ctx);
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
    node.inner.report_on_cycle(guarded, instance, ctx, |ctx| {
        let reported = errors.len();
        node.collect_errors(instance, location, tracker, ctx, errors);
        ((), errors.len() == reported)
    });
}

/// What a `$ref` validates through: its target node, or a node pointing at it.
pub(crate) trait ReferenceTarget<F: Json>: Validate<F> {
    /// The target if a parent may check its keywords itself, along with its own.
    fn mergeable_node(&self) -> Option<&SchemaNode<F>>;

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
    fn mergeable_node(&self) -> Option<&SchemaNode<F>> {
        self.inner.is_mergeable().then_some(self)
    }

    #[allow(clippy::inline_always)]
    #[inline(always)]
    fn is_valid_by_reference(&self, instance: &F::Node<'_>, ctx: &mut ValidationContext) -> bool {
        self.inner.is_valid_as_target(false, instance, ctx)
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
        validate_target(self, false, instance, location, tracker, ctx)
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
        collect_target_errors(self, false, instance, location, tracker, ctx, errors);
    }
}

impl<F: Json> ReferenceTarget<F> for PendingSchemaNode<F> {
    fn mergeable_node(&self) -> Option<&SchemaNode<F>> {
        match self.target() {
            PendingTarget::Strong(node) => node.mergeable_node(),
            // A cycle: its members recurse into the same branches.
            PendingTarget::Weak(_) => None,
        }
    }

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
    fn is_valid(&self, instance: &F::Node<'_>, ctx: &mut ValidationContext) -> bool {
        let target = match self.target() {
            PendingTarget::Strong(node) => return node.is_valid_by_reference(instance, ctx),
            PendingTarget::Weak(target) => target,
        };
        // The cycle guard comes first: while this node sits on the stack the cycle answer is the
        // one the other modes reach, and a cached value would override it here alone.
        target
            .guarded(instance, ctx, |ctx| {
                // Only the validators run; the location and absolute path stay unshared.
                target.upgrade().is_valid_as_target(true, instance, ctx)
            })
            .unwrap_or(true)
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
        target
            .guarded(instance, ctx, |ctx| {
                let node = target.materialize();
                validate_target(&node, true, instance, location, tracker, ctx)
            })
            .unwrap_or(Ok(()))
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
        target.guarded(instance, ctx, |ctx| {
            let node = target.materialize();
            collect_target_errors(&node, true, instance, location, tracker, ctx, errors);
        });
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
        target
            .guarded(instance, ctx, |ctx| {
                let node = target.materialize();
                if !ctx.is_on_tree::<F>() {
                    let visit = ctx.start_assumed();
                    let result = node.evaluate_with_location(
                        instance,
                        location,
                        instance_location,
                        tracker,
                        ctx,
                    );
                    let accepts = matches!(result, EvaluationResult::Valid { .. });
                    ctx.end_assumed(visit, None, true, accepts);
                    return result;
                }
                // `is_valid` in it depends on the entry this target now has
                let interrupted = instance
                    .identity()
                    .filter(|_| node.inner.is_on_cycle())
                    .and_then(|identity| ctx.start_cycle_walk(identity));
                let result = node.evaluate_with_location(
                    instance,
                    location,
                    instance_location,
                    tracker,
                    ctx,
                );
                if let Some(interrupted) = interrupted {
                    ctx.end_cycle_walk(interrupted);
                }
                result
            })
            .unwrap_or_else(EvaluationResult::valid_empty)
    }
}

impl<F: Json> SchemaNode<F> {
    /// The node's address: the key its kept results are stored under.
    #[inline]
    pub(crate) fn node_id(&self) -> usize {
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

    /// This node's results depend on the targets on `cycle` that validation is on.
    pub(crate) fn set_cycle(&self, cycle: Arc<Cycle>) {
        self.inner.cycle.get_or_init(|| cycle);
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
            KeptResults::ForMarking | KeptResults::ForRun if ctx.is_on_tree::<F>() => {
                self.inner.is_valid_for_run(instance, ctx)
            }
            _ => self.inner.is_valid_as_target(false, instance, ctx),
        }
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
                cycle: OnceLock::new(),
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
        evaluate_only: Vec<(Keyword, AcceptingKeyword<F>)>,
        unmatched_keywords: Option<Annotations>,
    ) -> SchemaNode<F>
    where
        V: AsMut<[CompiledValidator<F>]> + IntoIterator<Item = CompiledValidator<F>>,
    {
        let sorted = validators.as_mut();
        // Sort validators by priority (lower = execute first).
        // This enables "fail fast" by running cheap validators (type, const)
        // before expensive ones (allOf, $ref).
        sorted.sort_by_key(|entry| crate::keywords::keyword_priority(&entry.keyword));
        let unlisted = UnlistedKeywords::new(array_shape_keywords, evaluate_only, sorted);
        let count = sorted.len();

        let mut metadata = Vec::with_capacity(count);
        let mut entries = validators.into_iter().map(|compiled| {
            let CompiledValidator {
                keyword,
                validator,
                reports_units,
            } = compiled;
            // Only `required` may lean on a sibling keyword; asking every validator costs a call each.
            let is_leaf = crate::keywords::keyword_is_leaf(&keyword)
                && (!matches!(
                    keyword,
                    crate::keywords::Keyword::Builtin(crate::keywords::BuiltinKeyword::Required)
                ) || validator.is_valid_alone());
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
                cycle: OnceLock::new(),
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
            Self::push_subschemas(
                instance,
                location,
                instance_loc,
                tracker,
                parts(start..keyword.position),
                &mut children,
                ctx,
            );
            let result = keyword
                .accepting
                .evaluate(instance, location, instance_loc, tracker, ctx);
            let unit = result.into_node(
                crate::paths::evaluation_path(
                    tracker,
                    keyword.metadata.location(&self.location),
                    ctx,
                ),
                keyword
                    .metadata
                    .schema_location(absolute_base, &self.location),
                instance_loc,
            );
            children.push(ctx.arena(), unit);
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
            let eval_path = crate::paths::evaluation_path(tracker, parts.location, ctx);
            let child_node = child_result.into_node(eval_path, schema_location, instance_loc);
            invalid |= !child_node.valid;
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
