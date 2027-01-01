use crate::{
    content_encoding::{ContentEncodingCheckType, ContentEncodingConverterType},
    content_media_type::ContentMediaTypeCheckType,
    evaluation::Annotations,
    hash::{AHashMap, AHashSet, ProcessState},
    keywords::{
        self,
        custom::{CustomKeyword, KeywordFactory},
        format::CustomFormat,
        not::NegatedSchema,
        unevaluated::ReferenceTarget,
        unevaluated_items::{ItemsValidators, PendingItemsValidators},
        unevaluated_properties::{PendingPropertyValidators, PropertyValidators},
        BoxedValidator, BuiltinKeyword, CompiledKeyword, Keyword, NoValidator,
    },
    memo::{Incoming, LocationBelowNode, Recording, RecordingMark},
    node::{CompiledValidator, PendingSchemaNode, SchemaNode},
    options::{PatternCache, PatternEngineOptions, PatternSyntax, ValidationOptions},
    paths::{KeywordLocation, Location, LocationSegment},
    regex::{Compiled, LazyRegex, PatternOptimization, SequenceMatcher},
    types::{JsonType, JsonTypeSet},
    Json, LazyInstance, SerdeJson, ValidationError, Validator, ValidatorMap,
};
use jsonschema_graph::{Keyword as EdgeKeyword, MemoNode};
use referencing::{
    uri, write_escaped_str, Draft, DynamicBindings, DynamicScopes, OpenApi, Registry,
    RegistryBuilder, Resolved, Resolver, ResourceRef, Target, Uri, Vocabulary, VocabularySet,
};
use serde_json::{Map, Value};
use std::{
    borrow::Cow,
    cell::{Cell, RefCell},
    collections::{hash_map::Entry, VecDeque},
    iter,
    rc::Rc,
    sync::{Arc, LazyLock, OnceLock},
};

pub(crate) const DEFAULT_SCHEME: &str = "json-schema";
pub(crate) const DEFAULT_BASE_URI: &str = "json-schema:///";

/// `base` with `pointer` as its fragment.
pub(crate) fn resolve_absolute_location(
    base: &Uri<String>,
    pointer: &str,
    buffer: &mut uri::EncodedBuffer,
) -> Uri<String> {
    buffer.clear();
    buffer.encode_str::<uri::Path>(pointer);
    let resolved = base.with_fragment(Some(buffer.as_estr()));
    buffer.clear();
    resolved
}

/// [`Context::absolute_location`] for a location resolved after compilation.
#[derive(Clone)]
pub(crate) struct DeferredAbsoluteLocation {
    base: Arc<Uri<String>>,
    resource_start: usize,
}

impl DeferredAbsoluteLocation {
    pub(crate) fn resolve(&self, location: &Location) -> Arc<Uri<String>> {
        Arc::new(resolve_absolute_location(
            &self.base,
            &location.as_str()[self.resource_start..],
            &mut uri::EncodedBuffer::new(),
        ))
    }
}

pub(crate) const fn formats_are_assertions_by_default(draft: Draft) -> bool {
    matches!(draft, Draft::Draft4 | Draft::Draft6 | Draft::Draft7)
}

type SharedCache<K, V> = RefCell<AHashMap<K, V>>;
type SharedSet<T> = RefCell<AHashSet<T>>;

pub(crate) trait CompilationOptions<F: Json> {
    fn validate_formats(&self) -> Option<bool>;
    fn declares_vocabulary(&self, uri: &str) -> bool;
    fn are_unknown_formats_ignored(&self) -> bool;
    fn get_content_media_type_check(&self, media_type: &str) -> Option<ContentMediaTypeCheckType>;
    fn content_encoding_check(&self, content_encoding: &str) -> Option<ContentEncodingCheckType>;
    fn get_content_encoding_convert(
        &self,
        content_encoding: &str,
    ) -> Option<ContentEncodingConverterType>;
    fn get_keyword_factory(&self, name: &str) -> Option<&Arc<dyn KeywordFactory<F>>>;
    fn get_format(&self, format: &str) -> Option<(&String, &CustomFormat)>;
    fn pattern_options(&self) -> PatternEngineOptions;
    fn pattern_cache(&self) -> Option<&PatternCache>;
    fn email_options(&self) -> Option<&email_address::Options>;
}

impl<R, F: Json> CompilationOptions<F> for ValidationOptions<'_, R, F> {
    fn validate_formats(&self) -> Option<bool> {
        ValidationOptions::validate_formats(self)
    }

    fn declares_vocabulary(&self, uri: &str) -> bool {
        ValidationOptions::declares_vocabulary(self, uri)
    }

    fn are_unknown_formats_ignored(&self) -> bool {
        ValidationOptions::are_unknown_formats_ignored(self)
    }

    fn get_content_media_type_check(&self, media_type: &str) -> Option<ContentMediaTypeCheckType> {
        ValidationOptions::get_content_media_type_check(self, media_type)
    }

    fn content_encoding_check(&self, content_encoding: &str) -> Option<ContentEncodingCheckType> {
        ValidationOptions::content_encoding_check(self, content_encoding)
    }

    fn get_content_encoding_convert(
        &self,
        content_encoding: &str,
    ) -> Option<ContentEncodingConverterType> {
        ValidationOptions::get_content_encoding_convert(self, content_encoding)
    }

    fn get_keyword_factory(&self, name: &str) -> Option<&Arc<dyn KeywordFactory<F>>> {
        ValidationOptions::get_keyword_factory(self, name)
    }

    fn get_format(&self, format: &str) -> Option<(&String, &CustomFormat)> {
        ValidationOptions::get_format(self, format)
    }

    fn pattern_options(&self) -> PatternEngineOptions {
        ValidationOptions::compiler_pattern_options(self)
    }

    fn pattern_cache(&self) -> Option<&PatternCache> {
        ValidationOptions::compiler_pattern_cache(self)
    }

    fn email_options(&self) -> Option<&email_address::Options> {
        ValidationOptions::compiler_email_options(self)
    }
}

#[derive(PartialEq, Eq, Clone, Debug)]
pub(crate) struct LocationCacheKey {
    pub(crate) base_uri: Arc<Uri<String>>,
    location: Arc<str>,
    bindings: DynamicBindings,
}

/// Named anchors can share a base URI and output location without naming the same schema.
/// The node cache lives only for one root compilation: input/registry values stay borrowed
/// and immovable until that cache is dropped. This pointer is never persisted or dereferenced.
#[derive(PartialEq, Eq, Clone, Debug)]
pub(crate) struct NodeCacheKey {
    location: LocationCacheKey,
    schema_ptr: usize,
}

/// Hashes everything equality compares. One subschema compiles at every location and under all
/// dynamic bindings that reach it, and keys hashed by its address alone would share one bucket,
/// making each lookup linear in those compilations.
impl std::hash::Hash for NodeCacheKey {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        self.schema_ptr.hash(state);
        self.location.base_uri.hash(state);
        self.location.location.hash(state);
        self.location.bindings.hash(state);
    }
}

#[derive(Hash, PartialEq, Eq, Clone, Copy, Debug)]
struct PropertyValidatorsPendingKey {
    schema_ptr: usize,
}

impl PropertyValidatorsPendingKey {
    fn new(schema: &Map<String, Value>) -> Self {
        Self {
            schema_ptr: std::ptr::from_ref(schema) as usize,
        }
    }
}

#[derive(Hash, PartialEq, Eq, Clone, Copy, Debug)]
struct ItemsValidatorsPendingKey {
    schema_ptr: usize,
}

impl ItemsValidatorsPendingKey {
    fn new(schema: &Map<String, Value>) -> Self {
        Self {
            schema_ptr: std::ptr::from_ref(schema) as usize,
        }
    }
}

/// A `$ref` target or subschema compiled for `unevaluatedProperties` or `unevaluatedItems`. Its
/// validators depend only on the schema and how references inside it resolve, so everything that
/// applies it shares them.
#[derive(Hash, PartialEq, Eq, Clone)]
struct EvaluatedTargetKey {
    schema_ptr: usize,
    base_uri: BaseUriKey,
    bindings: DynamicBindings,
}

/// Validators compiled for an [`EvaluatedTargetKey`].
struct EvaluatedTarget<T> {
    validators: T,
    round: usize,
    /// Whether they reach no node still compiling and no deferred target.
    is_final: bool,
}

/// Identifies a `$ref` target: its address and its JSON Pointer from the root of the document the
/// reference names, or of the resource holding the anchor it names. A pointer from an outer
/// document into an embedded resource is another identity than the resource's own URI, as the
/// locations of errors below them differ. Like [`NodeCacheKey`], the address is never dereferenced.
#[derive(PartialEq, Eq, Clone, Debug)]
pub(crate) struct TargetIdentity {
    schema_ptr: usize,
    location: Location,
}

impl TargetIdentity {
    pub(crate) fn new(schema: &Value, location: Location) -> Self {
        TargetIdentity {
            schema_ptr: std::ptr::from_ref(schema) as usize,
            location,
        }
    }
}

/// The schema address almost always tells identities apart on its own; equality compares the rest.
impl std::hash::Hash for TargetIdentity {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        self.schema_ptr.hash(state);
    }
}

#[derive(Hash, PartialEq, Eq, Clone, Debug)]
pub(crate) struct TargetCacheKey {
    identity: TargetIdentity,
    bindings: DynamicBindings,
}

/// A `$ref`'s resolved URI and the location its target starts at.
type RefTarget = (Arc<Uri<String>>, Location);

/// What a `$ref` resolves to from one base URI.
struct RefTargetEntry<'a> {
    target: RefTarget,
    /// Filled by the first `$ref` that looks the reference up.
    lookup: Option<Target<'a>>,
}

/// Base URIs are interned, so identity keys them without hashing the whole URI. Holding the `Arc`
/// keeps the address from being reused.
#[derive(Clone)]
struct BaseUriKey(Arc<Uri<String>>);

impl PartialEq for BaseUriKey {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

impl Eq for BaseUriKey {}

impl std::hash::Hash for BaseUriKey {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        std::ptr::addr_of!(*self.0).hash(state);
    }
}

/// Nested `$ref` targets compiled on the call stack before the next goes to the worklist; each
/// takes a few KiB of stack.
const MAX_NESTED_REF_COMPILATIONS: usize = 8;

/// Nested `unevaluatedProperties` or `unevaluatedItems` `$ref` targets compiled on the call stack
/// before the next goes to the worklist; each takes a few KiB of stack.
const MAX_NESTED_EVALUATED_TARGETS: usize = 8;

/// The round of a deferred target until it compiles, later than any started one.
const NOT_STARTED: usize = usize::MAX;

/// Compiles the validators of an `unevaluatedProperties` or `unevaluatedItems` `$ref` target into
/// its cell.
pub(crate) type FillEvaluatedTarget<'a, F, V> = fn(
    &Context<'a, F>,
    &'a Map<String, Value>,
    &Arc<OnceLock<V>>,
) -> Result<(), ValidationError<'static>>;

/// An `unevaluatedProperties` or `unevaluatedItems` `$ref` target left for the worklist of the
/// keyword compiling it.
struct DeferredEvaluatedTarget<'a, F: Json, K, V> {
    context: ContextParts<'a, F>,
    schema: &'a Map<String, Value>,
    validators: Arc<OnceLock<V>>,
    fill: FillEvaluatedTarget<'a, F, V>,
    key: EvaluatedTargetKey,
    /// Targets compiling when this one was deferred, still compiling for the references it holds,
    /// so those references stay weak as on the call stack.
    in_progress: AHashMap<K, Arc<OnceLock<V>>>,
}

/// A `Context` without the shared state, which holds deferred targets and so cannot be held by
/// them.
struct ContextParts<'a, F: Json> {
    config: &'a dyn CompilationOptions<F>,
    resolver: Resolver<'a>,
    vocabularies: VocabularySet,
    location: Location,
    resource_start: usize,
    draft: Draft,
}

/// A `$ref` target left for the worklist.
struct DeferredTarget<'a, F: Json> {
    contents: &'a Value,
    resolver: Resolver<'a>,
    draft: Draft,
    resource_base: Location,
    resource_start: usize,
    identity: TargetIdentity,
    key: TargetCacheKey,
    placeholder: PendingSchemaNode<F>,
    recorded: MemoNode,
    /// Placeholders in progress when this target was deferred, restored while it compiles so cycles
    /// through them close as on the call stack.
    in_progress: AHashMap<TargetIdentity, InProgressTarget<F>>,
}

/// The placeholder of a `$ref` target being compiled; `shadowed` holds the same target compiling
/// further out, where `$dynamicRef` binds differently.
struct InProgressTarget<F: Json> {
    bindings: DynamicBindings,
    placeholder: PendingSchemaNode<F>,
    recorded: MemoNode,
    shadowed: Option<Box<InProgressTarget<F>>>,
}

impl<F: Json> Clone for InProgressTarget<F> {
    fn clone(&self) -> Self {
        InProgressTarget {
            bindings: self.bindings,
            placeholder: self.placeholder.clone(),
            recorded: self.recorded,
            shadowed: self.shadowed.clone(),
        }
    }
}

/// A cached node, the round that compiled it, and whether it is final.
///
/// Round 0 is the schema, each later round one deferred target. A final node reaches only
/// compiled nodes and no deferred target: no `$ref` cycle passes through it, and owning it keeps
/// no later round alive, so any round may own it. A node that is not final is owned only by its own
/// round and the rounds before it, as a deferred target is, so `Arc` edges form no cycle.
struct CachedNode<F: Json> {
    node: SchemaNode<F>,
    round: usize,
    is_final: bool,
    /// The node in the [`Recording`].
    recorded: MemoNode,
}

impl<F: Json> Clone for CachedNode<F> {
    fn clone(&self) -> Self {
        CachedNode {
            node: self.node.clone(),
            round: self.round,
            is_final: self.is_final,
            recorded: self.recorded,
        }
    }
}

/// A reference target found by `lookup_cached_target`.
pub(crate) enum CachedTarget<F: Json> {
    Node(TargetNode<F>),
    /// A deferred target, not compiled yet.
    Placeholder(PendingSchemaNode<F>),
}

/// A node found for a `$ref` target and whether its referrer may own it.
pub(crate) enum TargetNode<F: Json> {
    /// Compiled in this round or a later one, or final.
    Owned(SchemaNode<F>),
    /// A node from an earlier round that is not final; the tree owns it.
    Shared(SchemaNode<F>),
}

impl<F: Json> TargetNode<F> {
    /// The node, however it was found.
    pub(crate) fn into_node(self) -> SchemaNode<F> {
        match self {
            TargetNode::Owned(node) | TargetNode::Shared(node) => node,
        }
    }
}

/// Shared caches reused across every `Context` derived from a schema root.
struct SharedContextState<'a, F: Json = SerdeJson> {
    dynamic_scopes: DynamicScopes<'a>,
    seen: SharedSet<TargetIdentity>,
    location_nodes: SharedCache<NodeCacheKey, CachedNode<F>>,
    target_nodes: SharedCache<TargetCacheKey, CachedNode<F>>,
    target_placeholders: SharedCache<TargetIdentity, InProgressTarget<F>>,
    /// Deferred targets whose round has not started.
    deferred_placeholders: SharedCache<TargetCacheKey, (PendingSchemaNode<F>, MemoNode)>,
    pending_property_validators_by_schema:
        SharedCache<PropertyValidatorsPendingKey, PendingPropertyValidators<F>>,
    pending_items_validators_by_schema:
        SharedCache<ItemsValidatorsPendingKey, PendingItemsValidators<F>>,
    property_validators_by_target:
        SharedCache<EvaluatedTargetKey, EvaluatedTarget<PendingPropertyValidators<F>>>,
    items_validators_by_target:
        SharedCache<EvaluatedTargetKey, EvaluatedTarget<PendingItemsValidators<F>>>,
    pattern_cache: SharedCache<Arc<str>, PatternCacheEntry>,
    ref_targets: SharedCache<BaseUriKey, AHashMap<Box<str>, RefTargetEntry<'a>>>,
    /// Locations of anchor-bearing schemas, keyed by their resource root's address and then
    /// by their own. Roots stay borrowed until this cache is dropped.
    anchor_locations: SharedCache<usize, AHashMap<usize, Location>>,
    uri_buffer: RefCell<uri::EncodedBuffer>,
    /// `$ref` targets compiling on the call stack.
    nested_ref_compilations: Cell<usize>,
    /// `unevaluatedProperties` and `unevaluatedItems` `$ref` targets compiling on the call stack.
    nested_evaluated_targets: Cell<usize>,
    /// Whether a keyword up the call stack is compiling the deferred targets.
    compiles_deferred_property_targets: Cell<bool>,
    compiles_deferred_items_targets: Cell<bool>,
    deferred_property_targets: RefCell<
        Vec<DeferredEvaluatedTarget<'a, F, PropertyValidatorsPendingKey, PropertyValidators<F>>>,
    >,
    deferred_items_targets:
        RefCell<Vec<DeferredEvaluatedTarget<'a, F, ItemsValidatorsPendingKey, ItemsValidators<F>>>>,
    /// Deferred targets, in the order found.
    deferred_targets: RefCell<VecDeque<DeferredTarget<'a, F>>>,
    /// The round compiling now.
    round: Cell<usize>,
    /// How many rounds started after the first.
    started_rounds: Cell<usize>,
    /// The node compiling now reaches a node not yet compiled or a deferred target.
    reaches_uncompiled: Cell<bool>,
    /// A compiled node was reached again, through the target or the location cache. Without
    /// that, no validation reaches one node twice on one instance.
    revisits: Cell<bool>,
    recording: RefCell<Recording>,
    /// Nodes a later compilation at the same location replaced in `location_nodes`; `$ref`s may
    /// still apply them.
    replaced_nodes: RefCell<Vec<CachedNode<F>>>,
    /// What the schema compiling now cached, while several schemas compile against this state.
    cached_by_schema: RefCell<Option<Vec<CachedKey>>>,
}

/// Remove what `cache` holds under `key` if it was cached in `round` or later.
fn remove_cached_since<K: Eq + std::hash::Hash, V>(
    cache: &mut AHashMap<K, V>,
    key: K,
    round: usize,
    cached_in: impl Fn(&V) -> usize,
) {
    if let Entry::Occupied(entry) = cache.entry(key) {
        if cached_in(entry.get()) >= round {
            entry.remove();
        }
    }
}

/// A cache entry of [`SharedContextState`].
enum CachedKey {
    Location(NodeCacheKey),
    Target(TargetCacheKey),
    PropertyValidators(EvaluatedTargetKey),
    ItemsValidators(EvaluatedTargetKey),
}

/// Where the shared state stood when one of several schemas compiling against it started.
struct SchemaStart {
    round: usize,
    replaced_nodes: usize,
    recording: RecordingMark,
}

#[derive(Debug, Clone)]
struct PatternCacheEntry {
    translated: Arc<str>,
    fancy: Option<Arc<Compiled<fancy_regex::Regex>>>,
    standard: Option<Arc<Compiled<regex::Regex>>>,
    /// Holds `None` once the pattern is known not to be a sequence.
    sequence: std::cell::OnceCell<Option<Arc<SequenceMatcher<LazyRegex>>>>,
}

impl<F: Json> SharedContextState<'_, F> {
    /// `capacity` pre-sizes the per-location node cache to avoid rehashing during a build.
    fn new(capacity: usize) -> Self {
        Self {
            dynamic_scopes: DynamicScopes::new(),
            seen: RefCell::new(AHashSet::default()),
            location_nodes: RefCell::new(AHashMap::with_capacity_and_hasher(
                capacity,
                ProcessState::default(),
            )),
            target_nodes: RefCell::new(AHashMap::default()),
            target_placeholders: RefCell::new(AHashMap::default()),
            deferred_placeholders: RefCell::new(AHashMap::default()),
            pending_property_validators_by_schema: RefCell::new(AHashMap::default()),
            pending_items_validators_by_schema: RefCell::new(AHashMap::default()),
            property_validators_by_target: RefCell::new(AHashMap::default()),
            items_validators_by_target: RefCell::new(AHashMap::default()),
            pattern_cache: RefCell::new(AHashMap::default()),
            ref_targets: RefCell::new(AHashMap::default()),
            anchor_locations: RefCell::new(AHashMap::default()),
            uri_buffer: RefCell::new(uri::EncodedBuffer::new()),
            nested_ref_compilations: Cell::new(0),
            nested_evaluated_targets: Cell::new(0),
            compiles_deferred_property_targets: Cell::new(false),
            compiles_deferred_items_targets: Cell::new(false),
            deferred_property_targets: RefCell::new(Vec::new()),
            deferred_items_targets: RefCell::new(Vec::new()),
            deferred_targets: RefCell::new(VecDeque::new()),
            round: Cell::new(0),
            started_rounds: Cell::new(0),
            reaches_uncompiled: Cell::new(false),
            revisits: Cell::new(false),
            recording: RefCell::new(Recording::with_capacity(capacity)),
            replaced_nodes: RefCell::new(Vec::new()),
            cached_by_schema: RefCell::new(None),
        }
    }

    #[inline]
    fn record_cached(&self, key: impl FnOnce() -> CachedKey) {
        if let Some(cached) = self.cached_by_schema.borrow_mut().as_mut() {
            cached.push(key());
        }
    }
}

/// Per-location view used while compiling schemas into validators.
pub(crate) struct Context<'a, F: Json = SerdeJson> {
    config: &'a dyn CompilationOptions<F>,
    resolver: Resolver<'a>,
    vocabularies: VocabularySet,
    location: Location,
    /// Length of the `location` prefix outside the resource the base URI names.
    ///
    /// Absolute locations count their JSON Pointer from that resource's root, which a
    /// subschema declaring its own `$id` moves below the document root.
    resource_start: usize,
    pub(crate) draft: Draft,
    /// Where `location` sits below the recorded subschema it was derived from.
    below_node: LocationBelowNode,
    /// The outermost `not` this subschema is written in.
    negated: Option<NegatedSchema>,
    shared: Rc<SharedContextState<'a, F>>,
}

impl<F: Json> Clone for Context<'_, F> {
    fn clone(&self) -> Self {
        Context {
            config: self.config,
            resolver: self.resolver.clone(),
            vocabularies: self.vocabularies.clone(),
            location: self.location.clone(),
            resource_start: self.resource_start,
            draft: self.draft,
            below_node: self.below_node,
            negated: self.negated.clone(),
            shared: Rc::clone(&self.shared),
        }
    }
}

impl<'a, F: Json> Context<'a, F> {
    pub(crate) fn new(
        config: &'a dyn CompilationOptions<F>,
        resolver: Resolver<'a>,
        vocabularies: VocabularySet,
        draft: Draft,
        location: Location,
        capacity: usize,
    ) -> Self {
        Context {
            config,
            resolver,
            resource_start: 0,
            location,
            vocabularies,
            draft,
            below_node: LocationBelowNode::UNKNOWN,
            negated: None,
            shared: Rc::new(SharedContextState::new(capacity)),
        }
    }
    pub(crate) fn draft(&self) -> Draft {
        self.draft
    }

    /// Keep the results of the compiled subschemas one validation can reach more than once on one
    /// instance.
    fn memoize_revisited_nodes(&self) {
        if !self.shared.revisits.get() && !self.shared.recording.borrow().may_nest_unevaluated() {
            return;
        }
        let nodes = self.shared.location_nodes.borrow();
        let replaced = self.shared.replaced_nodes.borrow();
        let compiled = nodes
            .values()
            .chain(replaced.iter())
            .map(|cached| (cached.recorded, &cached.node));
        self.shared.recording.borrow_mut().memoize(compiled);
    }

    /// Record the edge from the subschema compiling now to the `keyword` target `recorded`.
    pub(crate) fn record_reference(&self, keyword: EdgeKeyword, recorded: MemoNode) {
        self.shared
            .recording
            .borrow_mut()
            .reference(recorded, keyword);
    }

    /// An `unevaluatedProperties` or `unevaluatedItems` keyword compiled.
    pub(crate) fn record_unevaluated(&self) {
        self.shared.recording.borrow_mut().mark_unevaluated();
    }

    pub(crate) fn resolver(&self) -> &Resolver<'a> {
        &self.resolver
    }
    pub(crate) fn config(&self) -> &dyn CompilationOptions<F> {
        self.config
    }

    /// Create a context for `resource`, a subschema evaluation descends into.
    pub(crate) fn in_subresource(
        &self,
        resource: ResourceRef<'_>,
    ) -> Result<Context<'a, F>, ValidationError<'static>> {
        self.context_for_resource(resource, Resolver::descend_into)
    }
    /// Create a context for the root schema, which no resource encloses.
    fn at_root(
        &self,
        resource: ResourceRef<'_>,
    ) -> Result<Context<'a, F>, ValidationError<'static>> {
        self.context_for_resource(resource, Resolver::in_subresource)
    }
    /// A context for `resource`, with the resolver `resolve` gives for it.
    ///
    /// Returns an error if its meta-schema requires a vocabulary neither built in nor declared
    /// with `with_vocabulary`.
    #[inline]
    fn context_for_resource<R>(
        &self,
        resource: ResourceRef<'_>,
        resolve: R,
    ) -> Result<Context<'a, F>, ValidationError<'static>>
    where
        R: FnOnce(&Resolver<'a>, ResourceRef<'_>) -> Result<Resolver<'a>, referencing::Error>,
    {
        let resolver = resolve(&self.resolver, resource)?;
        let draft = resource.draft();
        // A `$schema` below the root names its own vocabularies, even in the same draft: a custom
        // meta-schema around it may turn some off.
        let contents = resource.contents();
        let shares_vocabularies = draft == self.draft
            && match contents.get("$schema").and_then(Value::as_str) {
                None => true,
                Some(uri) => {
                    draft.declares(&self.vocabularies) && Draft::from_schema_uri(uri) == draft
                }
            };
        let vocabularies = if shares_vocabularies {
            self.vocabularies.clone()
        } else {
            let vocabularies = resolver.find_vocabularies(draft, contents);
            ensure_vocabularies_supported(self.config, &vocabularies)?;
            vocabularies
        };
        let resource_start = if resource.id().is_some() {
            self.location.as_str().len()
        } else {
            self.resource_start
        };
        Ok(Context {
            config: self.config,
            resolver,
            vocabularies,
            draft,
            resource_start,
            location: self.location.clone(),
            below_node: self.below_node,
            negated: self.negated.clone(),
            shared: Rc::clone(&self.shared),
        })
    }
    /// This context as entered by a `$ref` to its own resource, which joins the dynamic scope.
    fn in_dynamic_scope(mut self) -> Context<'a, F> {
        self.resolver = self.resolver.in_dynamic_scope();
        self
    }
    pub(crate) fn as_resource_ref<'r>(&self, contents: &'r Value) -> ResourceRef<'r> {
        self.resolver
            .detect_draft(self.draft, contents)
            .create_resource_ref(contents)
    }

    #[inline]
    pub(crate) fn new_at_location<'s>(&self, chunk: impl Into<LocationSegment<'s>>) -> Self {
        let location = self.location.join(chunk);
        Context {
            config: self.config,
            resolver: self.resolver.clone(),
            vocabularies: self.vocabularies.clone(),
            resource_start: self.resource_start,
            below_node: self.below_node.with_segment(location.as_str()),
            negated: self.negated.clone(),
            location,
            draft: self.draft,
            shared: Rc::clone(&self.shared),
        }
    }
    /// The copy of `schema`, a `not` at this location, shared with every `not` written in it.
    pub(crate) fn negated_schema(&self, schema: &Value) -> NegatedSchema {
        self.negated
            .clone()
            .unwrap_or_else(|| NegatedSchema::new(schema, &self.location))
    }
    #[must_use]
    pub(crate) fn inside_negated(mut self, negated: NegatedSchema) -> Self {
        self.negated = Some(negated);
        self
    }
    pub(crate) fn lookup(&self, reference: &str) -> Result<Resolved<'a>, referencing::Error> {
        self.resolver.lookup(reference)
    }

    pub(crate) fn lookup_dynamic_ref(
        &self,
        reference: &str,
    ) -> Result<Resolved<'a>, referencing::Error> {
        self.resolver.lookup_dynamic_ref(reference)
    }

    pub(crate) fn location_cache_key(&self) -> LocationCacheKey {
        LocationCacheKey {
            base_uri: self.resolver.base_uri(),
            location: self.location.as_arc(),
            bindings: self.bindings(),
        }
    }

    fn target_cache_key(&self, identity: TargetIdentity) -> TargetCacheKey {
        TargetCacheKey {
            identity,
            bindings: self.bindings(),
        }
    }

    /// The part of the dynamic scope that a compiled subschema depends on.
    fn bindings(&self) -> DynamicBindings {
        self.shared.dynamic_scopes.bindings(&self.resolver)
    }

    #[inline]
    pub(crate) fn base_uri(&self) -> Option<Arc<Uri<String>>> {
        let base_uri = self.resolver.base_uri();
        if base_uri.scheme().as_str() == DEFAULT_SCHEME {
            None
        } else {
            Some(base_uri)
        }
    }

    pub(crate) fn absolute_location(&self, location: &Location) -> Option<Arc<Uri<String>>> {
        let base = self.base_uri()?;
        let mut buffer = self.shared.uri_buffer.borrow_mut();
        Some(Arc::new(resolve_absolute_location(
            &base,
            &location.as_str()[self.resource_start..],
            &mut buffer,
        )))
    }

    /// What [`Self::absolute_location`] resolves against, for resolving it later.
    pub(crate) fn deferred_absolute_location(&self) -> Option<DeferredAbsoluteLocation> {
        Some(DeferredAbsoluteLocation {
            base: self.base_uri()?,
            resource_start: self.resource_start,
        })
    }

    fn translated_pattern(&self, pattern: &str) -> Result<Arc<str>, ()> {
        if let Some(entry) = self.shared.pattern_cache.borrow().get(pattern) {
            return Ok(Arc::clone(&entry.translated));
        }
        let translated = match self.config.pattern_options().syntax() {
            PatternSyntax::Ecma262 => Arc::from(self.config.pattern_options().translate(pattern)?),
            PatternSyntax::Engine => Arc::from(pattern),
        };
        self.shared.pattern_cache.borrow_mut().insert(
            Arc::from(pattern),
            PatternCacheEntry {
                translated: Arc::clone(&translated),
                fancy: None,
                standard: None,
                sequence: std::cell::OnceCell::new(),
            },
        );
        Ok(translated)
    }

    pub(crate) fn is_known_keyword(&self, keyword: &str) -> bool {
        self.draft.is_known_keyword(keyword)
    }
    pub(crate) fn supports_adjacent_validation(&self) -> bool {
        !matches!(self.draft, Draft::Draft4 | Draft::Draft6 | Draft::Draft7)
    }
    pub(crate) fn validates_formats_by_default(&self) -> bool {
        self.config.validate_formats().unwrap_or_else(|| {
            self.asserts_formats_by_dialect() || formats_are_assertions_by_default(self.draft)
        })
    }
    pub(crate) fn are_unknown_formats_ignored(&self) -> bool {
        !self.asserts_formats_by_dialect() && self.config.are_unknown_formats_ignored()
    }
    /// The meta-schema requires `format` to be an assertion.
    pub(crate) fn asserts_formats_by_dialect(&self) -> bool {
        // Not `has_vocabulary`: that reports every vocabulary as present below Draft 2019-09.
        // Draft 2019-09 writes the requirement as its Format vocabulary declared `true`.
        self.vocabularies.contains(&Vocabulary::FormatAssertion)
            || self.vocabularies.contains(&Vocabulary::Format)
    }
    /// Enter a referenced resource, which may follow a meta-schema of its own.
    ///
    /// # Errors
    ///
    /// Returns an error if that meta-schema requires a vocabulary neither built in nor declared
    /// with `with_vocabulary`.
    pub(crate) fn with_resolver_and_draft(
        &self,
        resolver: Resolver<'a>,
        draft: Draft,
        vocabularies: VocabularySet,
        resource_base: Location,
    ) -> Result<Context<'a, F>, ValidationError<'static>> {
        ensure_vocabularies_supported(self.config, &vocabularies)?;
        Ok(Context {
            config: self.config,
            resolver,
            draft,
            vocabularies,
            location: resource_base,
            resource_start: 0,
            below_node: LocationBelowNode::UNKNOWN,
            negated: None,
            shared: Rc::clone(&self.shared),
        })
    }
    /// Count absolute locations from `start` bytes into `location`, where a `$id` subschema begins.
    #[must_use]
    pub(crate) fn with_resource_start(mut self, start: usize) -> Self {
        self.resource_start = start;
        self
    }
    pub(crate) fn get_content_media_type_check(
        &self,
        media_type: &str,
    ) -> Option<ContentMediaTypeCheckType> {
        self.config.get_content_media_type_check(media_type)
    }
    pub(crate) fn get_content_encoding_check(
        &self,
        content_encoding: &str,
    ) -> Option<ContentEncodingCheckType> {
        self.config.content_encoding_check(content_encoding)
    }

    pub(crate) fn get_content_encoding_convert(
        &self,
        content_encoding: &str,
    ) -> Option<ContentEncodingConverterType> {
        self.config.get_content_encoding_convert(content_encoding)
    }
    pub(crate) fn get_keyword_factory(&self, name: &str) -> Option<&Arc<dyn KeywordFactory<F>>> {
        self.config.get_keyword_factory(name)
    }
    /// Whether a custom keyword takes over this keyword.
    pub(crate) fn is_keyword_overridden(&self, name: &str) -> bool {
        self.get_keyword_factory(name).is_some()
    }
    /// The value of `keyword` in `schema`, unless a custom keyword takes it over.
    pub(crate) fn built_in_keyword<'s>(
        &self,
        schema: &'s Map<String, Value>,
        keyword: &str,
    ) -> Option<&'s Value> {
        schema
            .get(keyword)
            .filter(|_| !self.is_keyword_overridden(keyword))
    }
    pub(crate) fn get_format(&self, format: &str) -> Option<(&String, &CustomFormat)> {
        self.config.get_format(format)
    }
    pub(crate) fn mark_seen(&self, identity: &TargetIdentity) {
        self.shared.seen.borrow_mut().insert(identity.clone());
    }

    pub(crate) fn lookup_recursive_reference(&self) -> Result<Resolved<'a>, referencing::Error> {
        self.resolver.lookup_recursive_ref()
    }
    pub(crate) fn resolve_reference_uri(
        &self,
        reference: &str,
    ) -> Result<Arc<Uri<String>>, referencing::Error> {
        self.resolver
            .resolve_uri(&self.resolver.base_uri().borrow(), reference)
    }

    /// Location of `target` within the resource rooted at `root`, if `target` declares an anchor.
    pub(crate) fn anchor_location(&self, root: &Value, target: &Value) -> Option<Location> {
        self.shared
            .anchor_locations
            .borrow_mut()
            .entry(std::ptr::from_ref(root) as usize)
            .or_insert_with(|| {
                let mut index = AHashMap::default();
                index_anchors(root, &mut Vec::new(), &mut index);
                index
            })
            .get(&(std::ptr::from_ref(target) as usize))
            .cloned()
    }

    /// The resolved URI of `reference` and the location its target starts at.
    ///
    /// Schemas reuse a handful of targets across many `$ref` sites, so this is derived once per
    /// base URI and reference rather than per site. `target_base` runs only on a miss.
    pub(crate) fn ref_target(
        &self,
        reference: &str,
        target_base: impl FnOnce(&Uri<String>) -> Location,
    ) -> Result<RefTarget, referencing::Error> {
        let base_uri = BaseUriKey(self.resolver.base_uri());
        if let Some(entry) = self
            .shared
            .ref_targets
            .borrow()
            .get(&base_uri)
            .and_then(|by_reference| by_reference.get(reference))
        {
            return Ok(entry.target.clone());
        }
        let alias = self.resolve_reference_uri(reference)?;
        let target = (Arc::clone(&alias), target_base(&alias));
        self.shared
            .ref_targets
            .borrow_mut()
            .entry(base_uri)
            .or_default()
            .insert(
                reference.into(),
                RefTargetEntry {
                    target: target.clone(),
                    lookup: None,
                },
            );
        Ok(target)
    }

    /// [`Context::ref_target`] together with what `reference` resolves to, as `$dynamicRef` when
    /// `dynamic`.
    pub(crate) fn resolve_ref_target(
        &self,
        reference: &str,
        dynamic: bool,
        target_base: impl FnOnce(&Uri<String>) -> Location,
    ) -> Result<(RefTarget, Resolved<'a>), referencing::Error> {
        let enter = |lookup: &referencing::Target<'a>| {
            if dynamic {
                self.resolver.enter_dynamic_ref(lookup)
            } else {
                Ok(self.resolver.enter(lookup))
            }
        };
        let base_uri = BaseUriKey(self.resolver.base_uri());
        if let Some(entry) = self
            .shared
            .ref_targets
            .borrow()
            .get(&base_uri)
            .and_then(|by_reference| by_reference.get(reference))
        {
            if let Some(lookup) = &entry.lookup {
                return Ok((entry.target.clone(), enter(lookup)?));
            }
        }
        let target = self.ref_target(reference, target_base)?;
        let lookup = self.resolver.lookup_target(reference)?;
        let resolved = enter(&lookup)?;
        if let Some(entry) = self
            .shared
            .ref_targets
            .borrow_mut()
            .get_mut(&base_uri)
            .and_then(|by_reference| by_reference.get_mut(reference))
        {
            entry.lookup = Some(lookup);
        }
        Ok((target, resolved))
    }

    /// Record that the node compiling now reaches a node that is not final.
    fn record_reaches_uncompiled(&self) {
        self.shared.reaches_uncompiled.set(true);
    }

    /// Start tracking what a new node reaches; returns the state to pass to `finish_node`.
    fn start_node(&self) -> bool {
        self.shared.reaches_uncompiled.replace(false)
    }

    /// Whether the node started with `outer` is final; the enclosing node reaches what it does.
    fn finish_node(&self, outer: bool) -> bool {
        let reaches_uncompiled = self.shared.reaches_uncompiled.get();
        self.shared
            .reaches_uncompiled
            .set(outer || reaches_uncompiled);
        !reaches_uncompiled
    }

    /// Whether the node compiling now may own what `round` compiled.
    fn may_own(&self, round: usize, is_final: bool) -> bool {
        is_final || round >= self.shared.round.get()
    }

    /// Start the next round, returning the one it interrupts.
    fn start_round(&self) -> usize {
        let started = &self.shared.started_rounds;
        started.set(started.get() + 1);
        self.shared.round.replace(started.get())
    }

    /// Record the edge to `cached` the caller is about to add.
    fn reuse(&self, cached: CachedNode<F>) -> TargetNode<F> {
        if !cached.is_final {
            self.record_reaches_uncompiled();
        }
        if self.may_own(cached.round, cached.is_final) {
            TargetNode::Owned(cached.node)
        } else {
            TargetNode::Shared(cached.node)
        }
    }

    fn cached_location_node(&self, key: &NodeCacheKey) -> Option<CachedNode<F>> {
        self.shared.location_nodes.borrow().get(key).cloned()
    }

    fn cache_location_node(&self, key: NodeCacheKey, node: CachedNode<F>) {
        self.shared
            .record_cached(|| CachedKey::Location(key.clone()));
        match self.shared.location_nodes.borrow_mut().entry(key) {
            Entry::Occupied(mut entry) => {
                let replaced = entry.insert(node);
                self.shared.replaced_nodes.borrow_mut().push(replaced);
            }
            Entry::Vacant(entry) => {
                entry.insert(node);
            }
        }
    }

    fn cached_target_node(&self, key: &TargetCacheKey) -> Option<CachedNode<F>> {
        self.shared.target_nodes.borrow().get(key).cloned()
    }

    fn cache_target_node(&self, key: TargetCacheKey, node: CachedNode<F>) {
        self.shared.record_cached(|| CachedKey::Target(key.clone()));
        self.shared.target_nodes.borrow_mut().insert(key, node);
    }

    /// Start compiling one of several schemas that share the nodes compiled so far. It compiles
    /// in a round of its own, as a deferred `$ref` target does.
    fn start_schema(&self) -> SchemaStart {
        self.start_round();
        let round = self.shared.round.get();
        self.shared.reaches_uncompiled.set(false);
        *self.shared.cached_by_schema.borrow_mut() = Some(Vec::new());
        SchemaStart {
            round,
            replaced_nodes: self.shared.replaced_nodes.borrow().len(),
            recording: self.shared.recording.borrow().mark(),
        }
    }

    /// Drop what a schema that failed to compile left in the shared state, where nodes may wait
    /// on targets that never compiled.
    fn discard_schema(&self, start: &SchemaStart) {
        let shared = &self.shared;
        let cached = shared.cached_by_schema.take().unwrap_or_default();
        {
            let mut location_nodes = shared.location_nodes.borrow_mut();
            let mut target_nodes = shared.target_nodes.borrow_mut();
            let mut property_validators = shared.property_validators_by_target.borrow_mut();
            let mut items_validators = shared.items_validators_by_target.borrow_mut();
            for key in cached {
                match key {
                    CachedKey::Location(key) => {
                        remove_cached_since(&mut location_nodes, key, start.round, |node| {
                            node.round
                        });
                    }
                    CachedKey::Target(key) => {
                        remove_cached_since(&mut target_nodes, key, start.round, |node| node.round);
                    }
                    CachedKey::PropertyValidators(key) => {
                        remove_cached_since(&mut property_validators, key, start.round, |target| {
                            target.round
                        });
                    }
                    CachedKey::ItemsValidators(key) => {
                        remove_cached_since(&mut items_validators, key, start.round, |target| {
                            target.round
                        });
                    }
                }
            }
        }
        {
            let mut replaced = shared.replaced_nodes.borrow_mut();
            let mut index = 0;
            replaced.retain(|node| {
                let kept = index < start.replaced_nodes || node.round < start.round;
                index += 1;
                kept
            });
        }
        shared.target_placeholders.borrow_mut().clear();
        shared.deferred_placeholders.borrow_mut().clear();
        shared.deferred_targets.borrow_mut().clear();
        shared.deferred_property_targets.borrow_mut().clear();
        shared.deferred_items_targets.borrow_mut().clear();
        shared
            .pending_property_validators_by_schema
            .borrow_mut()
            .clear();
        shared
            .pending_items_validators_by_schema
            .borrow_mut()
            .clear();
        shared.nested_ref_compilations.set(0);
        shared.nested_evaluated_targets.set(0);
        shared.recording.borrow_mut().truncate(&start.recording);
    }

    fn property_schema_key(schema: &Map<String, Value>) -> PropertyValidatorsPendingKey {
        PropertyValidatorsPendingKey::new(schema)
    }

    /// The validators of the `$ref` target `schema`, from `fill` on first use.
    pub(crate) fn property_validators_for_target(
        &self,
        schema: &'a Map<String, Value>,
        fill: FillEvaluatedTarget<'a, F, PropertyValidators<F>>,
    ) -> Result<ReferenceTarget<PropertyValidators<F>>, ValidationError<'static>> {
        // A target compiling now is a reference cycle
        if let Some(pending) = self.get_pending_property_validators_for_schema(schema) {
            return Ok(ReferenceTarget::Cycle(Arc::downgrade(&pending)));
        }
        self.evaluated_target(
            &self.shared.property_validators_by_target,
            &self.shared.pending_property_validators_by_schema,
            &self.shared.deferred_property_targets,
            CachedKey::PropertyValidators,
            schema,
            fill,
        )
    }

    /// The validators of the `$ref` target `schema`, from `fill` on first use.
    pub(crate) fn items_validators_for_target(
        &self,
        schema: &'a Map<String, Value>,
        fill: FillEvaluatedTarget<'a, F, ItemsValidators<F>>,
    ) -> Result<ReferenceTarget<ItemsValidators<F>>, ValidationError<'static>> {
        // A target compiling now is a reference cycle
        if let Some(pending) = self.get_pending_items_validators_for_schema(schema) {
            return Ok(ReferenceTarget::Cycle(Arc::downgrade(&pending)));
        }
        self.evaluated_target(
            &self.shared.items_validators_by_target,
            &self.shared.pending_items_validators_by_schema,
            &self.shared.deferred_items_targets,
            CachedKey::ItemsValidators,
            schema,
            fill,
        )
    }

    /// The validators of `schema`, a subschema with its own `unevaluatedProperties` that a schema
    /// applies in place, from `compile` on first use.
    pub(crate) fn property_validators_for_subschema<E>(
        &self,
        schema: &Map<String, Value>,
        compile: impl FnOnce() -> Result<PendingPropertyValidators<F>, E>,
    ) -> Result<PendingPropertyValidators<F>, E> {
        self.evaluated_subschema(
            &self.shared.property_validators_by_target,
            CachedKey::PropertyValidators,
            schema,
            compile,
        )
    }

    /// The validators of `schema`, a subschema with its own `unevaluatedItems` that a schema
    /// applies in place, from `compile` on first use.
    pub(crate) fn items_validators_for_subschema<E>(
        &self,
        schema: &Map<String, Value>,
        compile: impl FnOnce() -> Result<PendingItemsValidators<F>, E>,
    ) -> Result<PendingItemsValidators<F>, E> {
        self.evaluated_subschema(
            &self.shared.items_validators_by_target,
            CachedKey::ItemsValidators,
            schema,
            compile,
        )
    }

    /// Reuse what `cache` holds for `schema`, or keep what `compile` returns. Only final
    /// validators are reused: what a schema on a reference cycle evaluates depends on where
    /// validation entered the cycle.
    fn evaluated_subschema<V, E>(
        &self,
        cache: &SharedCache<EvaluatedTargetKey, EvaluatedTarget<Arc<OnceLock<V>>>>,
        cached: fn(EvaluatedTargetKey) -> CachedKey,
        schema: &Map<String, Value>,
        compile: impl FnOnce() -> Result<Arc<OnceLock<V>>, E>,
    ) -> Result<Arc<OnceLock<V>>, E> {
        let key = self.evaluated_target_key(schema);
        if let Some(target) = cache.borrow().get(&key).filter(|target| target.is_final) {
            return Ok(Arc::clone(&target.validators));
        }
        let outer = self.start_node();
        let compiled = compile();
        let is_final = self.finish_node(outer);
        let validators = compiled?;
        if is_final {
            self.shared.record_cached(|| cached(key.clone()));
            cache.borrow_mut().insert(
                key,
                EvaluatedTarget {
                    validators: Arc::clone(&validators),
                    round: self.shared.round.get(),
                    is_final,
                },
            );
        }
        Ok(validators)
    }

    fn evaluated_target_key(&self, schema: &Map<String, Value>) -> EvaluatedTargetKey {
        EvaluatedTargetKey {
            schema_ptr: std::ptr::from_ref(schema) as usize,
            base_uri: BaseUriKey(self.resolver.base_uri()),
            bindings: self.bindings(),
        }
    }

    /// Reuse what `cache` holds for `schema`, or compile it with `fill` and keep it. Past
    /// `MAX_NESTED_EVALUATED_TARGETS` targets on the call stack, `schema` goes to `deferred` instead.
    fn evaluated_target<K: Clone, V>(
        &self,
        cache: &SharedCache<EvaluatedTargetKey, EvaluatedTarget<Arc<OnceLock<V>>>>,
        pending: &SharedCache<K, Arc<OnceLock<V>>>,
        deferred: &RefCell<Vec<DeferredEvaluatedTarget<'a, F, K, V>>>,
        cached: fn(EvaluatedTargetKey) -> CachedKey,
        schema: &'a Map<String, Value>,
        fill: FillEvaluatedTarget<'a, F, V>,
    ) -> Result<ReferenceTarget<V>, ValidationError<'static>> {
        let key = self.evaluated_target_key(schema);
        if let Some(target) = cache.borrow().get(&key) {
            // The node compiling now reaches what the target reaches
            if !target.is_final {
                self.record_reaches_uncompiled();
            }
            return Ok(if self.may_own(target.round, target.is_final) {
                ReferenceTarget::Owned(Arc::clone(&target.validators))
            } else {
                ReferenceTarget::Shared(Arc::downgrade(&target.validators))
            });
        }
        let validators = Arc::new(OnceLock::new());
        self.shared.record_cached(|| cached(key.clone()));
        if self.shared.nested_evaluated_targets.get() >= MAX_NESTED_EVALUATED_TARGETS {
            self.record_reaches_uncompiled();
            cache.borrow_mut().insert(
                key.clone(),
                EvaluatedTarget {
                    validators: Arc::clone(&validators),
                    round: NOT_STARTED,
                    is_final: false,
                },
            );
            deferred.borrow_mut().push(DeferredEvaluatedTarget {
                context: self.parts(),
                schema,
                validators: Arc::clone(&validators),
                fill,
                key,
                in_progress: pending.borrow().clone(),
            });
            return Ok(ReferenceTarget::Owned(validators));
        }
        let outer = self.start_node();
        let filled = self.fill_evaluated_target(fill, schema, &validators);
        let is_final = self.finish_node(outer);
        filled?;
        cache.borrow_mut().insert(
            key,
            EvaluatedTarget {
                validators: Arc::clone(&validators),
                round: self.shared.round.get(),
                is_final,
            },
        );
        Ok(ReferenceTarget::Owned(validators))
    }

    fn fill_evaluated_target<V>(
        &self,
        fill: FillEvaluatedTarget<'a, F, V>,
        schema: &'a Map<String, Value>,
        validators: &Arc<OnceLock<V>>,
    ) -> Result<(), ValidationError<'static>> {
        let nested = &self.shared.nested_evaluated_targets;
        nested.set(nested.get() + 1);
        let filled = fill(self, schema, validators);
        nested.set(nested.get() - 1);
        filled
    }

    /// How many `unevaluatedProperties` targets wait for the worklist; a keyword compiles the ones
    /// past this count with `compile_deferred_property_targets`.
    pub(crate) fn deferred_property_targets(&self) -> usize {
        self.shared.deferred_property_targets.borrow().len()
    }

    /// How many `unevaluatedItems` targets wait for the worklist; a keyword compiles the ones past
    /// this count with `compile_deferred_items_targets`.
    pub(crate) fn deferred_items_targets(&self) -> usize {
        self.shared.deferred_items_targets.borrow().len()
    }

    /// Compile the `unevaluatedProperties` targets deferred past the first `start`.
    pub(crate) fn compile_deferred_property_targets(
        &self,
        start: usize,
    ) -> Result<(), ValidationError<'static>> {
        self.compile_deferred_evaluated_targets(
            &self.shared.property_validators_by_target,
            &self.shared.pending_property_validators_by_schema,
            &self.shared.deferred_property_targets,
            &self.shared.compiles_deferred_property_targets,
            start,
        )
    }

    /// Compile the `unevaluatedItems` targets deferred past the first `start`.
    pub(crate) fn compile_deferred_items_targets(
        &self,
        start: usize,
    ) -> Result<(), ValidationError<'static>> {
        self.compile_deferred_evaluated_targets(
            &self.shared.items_validators_by_target,
            &self.shared.pending_items_validators_by_schema,
            &self.shared.deferred_items_targets,
            &self.shared.compiles_deferred_items_targets,
            start,
        )
    }

    /// Drain `deferred` down to `start` targets in a loop at this frame, so long `$ref` chains do
    /// not deepen the stack. Targets found while a loop runs are left to it.
    fn compile_deferred_evaluated_targets<K, V>(
        &self,
        cache: &SharedCache<EvaluatedTargetKey, EvaluatedTarget<Arc<OnceLock<V>>>>,
        pending: &SharedCache<K, Arc<OnceLock<V>>>,
        deferred: &RefCell<Vec<DeferredEvaluatedTarget<'a, F, K, V>>>,
        compiles_deferred: &Cell<bool>,
        start: usize,
    ) -> Result<(), ValidationError<'static>> {
        if compiles_deferred.replace(true) {
            return Ok(());
        }
        let mut result = Ok(());
        while result.is_ok() {
            let target = {
                let mut deferred = deferred.borrow_mut();
                if deferred.len() <= start {
                    break;
                }
                deferred
                    .pop()
                    .expect("the worklist holds more than `start` targets")
            };
            let context = self.attach(target.context);
            let compiling = pending.replace(target.in_progress);
            let interrupted = self.start_round();
            if let Some(entry) = cache.borrow_mut().get_mut(&target.key) {
                entry.round = self.shared.round.get();
            }
            let outer = self.start_node();
            let filled =
                context.fill_evaluated_target(target.fill, target.schema, &target.validators);
            let is_final = self.finish_node(outer);
            *pending.borrow_mut() = compiling;
            self.shared.round.set(interrupted);
            if let Some(entry) = cache.borrow_mut().get_mut(&target.key) {
                entry.is_final = is_final;
            }
            result = filled;
        }
        compiles_deferred.set(false);
        result
    }

    fn parts(&self) -> ContextParts<'a, F> {
        ContextParts {
            config: self.config,
            resolver: self.resolver.clone(),
            vocabularies: self.vocabularies.clone(),
            location: self.location.clone(),
            resource_start: self.resource_start,
            draft: self.draft,
        }
    }

    fn attach(&self, parts: ContextParts<'a, F>) -> Context<'a, F> {
        Context {
            config: parts.config,
            resolver: parts.resolver,
            vocabularies: parts.vocabularies,
            location: parts.location,
            resource_start: parts.resource_start,
            draft: parts.draft,
            below_node: LocationBelowNode::UNKNOWN,
            negated: None,
            shared: Rc::clone(&self.shared),
        }
    }

    fn get_pending_property_validators_for_schema(
        &self,
        schema: &Map<String, Value>,
    ) -> Option<PendingPropertyValidators<F>> {
        let key = Self::property_schema_key(schema);
        let pending = self
            .shared
            .pending_property_validators_by_schema
            .borrow()
            .get(&key)
            .cloned();
        self.reach_pending(pending)
    }

    /// Register `pending` as the node compiled for `schema`, returning the node it shadows.
    ///
    /// The same schema may start compiling again while it is still pending (a reference cycle
    /// through a full subschema compilation), so entries nest and must be restored in order.
    pub(crate) fn cache_pending_property_validators_for_schema(
        &self,
        schema: &Map<String, Value>,
        pending: PendingPropertyValidators<F>,
    ) -> Option<PendingPropertyValidators<F>> {
        let key = Self::property_schema_key(schema);
        self.shared
            .pending_property_validators_by_schema
            .borrow_mut()
            .insert(key, pending)
    }

    /// Finish compiling `schema`, putting back the node returned when it was cached.
    pub(crate) fn restore_pending_property_validators_for_schema(
        &self,
        schema: &Map<String, Value>,
        shadowed: Option<PendingPropertyValidators<F>>,
    ) {
        let key = Self::property_schema_key(schema);
        let mut pending = self
            .shared
            .pending_property_validators_by_schema
            .borrow_mut();
        match shadowed {
            Some(shadowed) => pending.insert(key, shadowed),
            None => pending.remove(&key),
        };
    }

    fn items_schema_key(schema: &Map<String, Value>) -> ItemsValidatorsPendingKey {
        ItemsValidatorsPendingKey::new(schema)
    }

    fn get_pending_items_validators_for_schema(
        &self,
        schema: &Map<String, Value>,
    ) -> Option<PendingItemsValidators<F>> {
        let key = Self::items_schema_key(schema);
        let pending = self
            .shared
            .pending_items_validators_by_schema
            .borrow()
            .get(&key)
            .cloned();
        self.reach_pending(pending)
    }

    /// Register `pending` as the node compiled for `schema`, returning the node it shadows.
    ///
    /// The same schema may start compiling again while it is still pending (a reference cycle
    /// through a full subschema compilation), so entries nest and must be restored in order.
    pub(crate) fn cache_pending_items_validators_for_schema(
        &self,
        schema: &Map<String, Value>,
        pending: PendingItemsValidators<F>,
    ) -> Option<PendingItemsValidators<F>> {
        let key = Self::items_schema_key(schema);
        self.shared
            .pending_items_validators_by_schema
            .borrow_mut()
            .insert(key, pending)
    }

    /// Finish compiling `schema`, putting back the node returned when it was cached.
    pub(crate) fn restore_pending_items_validators_for_schema(
        &self,
        schema: &Map<String, Value>,
        shadowed: Option<PendingItemsValidators<F>>,
    ) {
        let key = Self::items_schema_key(schema);
        let mut pending = self.shared.pending_items_validators_by_schema.borrow_mut();
        match shadowed {
            Some(shadowed) => pending.insert(key, shadowed),
            None => pending.remove(&key),
        };
    }

    /// Validators found here are still compiling.
    fn reach_pending<T>(&self, pending: Option<T>) -> Option<T> {
        if pending.is_some() {
            self.record_reaches_uncompiled();
        }
        pending
    }

    /// The placeholder of `identity` compiling under `bindings`.
    ///
    /// A target compiled under other bindings is another node, so such a `$ref` cycle closes only
    /// once the bindings repeat.
    fn in_progress_placeholder(
        &self,
        identity: &TargetIdentity,
        bindings: DynamicBindings,
    ) -> Option<(PendingSchemaNode<F>, MemoNode)> {
        let placeholders = self.shared.target_placeholders.borrow();
        let mut in_progress = placeholders.get(identity);
        while let Some(compiling) = in_progress {
            if compiling.bindings == bindings {
                return Some((compiling.placeholder.clone(), compiling.recorded));
            }
            in_progress = compiling.shadowed.as_deref();
        }
        None
    }

    /// Register `placeholder` for `identity` compiling under this context's dynamic bindings.
    fn set_target_placeholder(
        &self,
        identity: &TargetIdentity,
        placeholder: PendingSchemaNode<F>,
        recorded: MemoNode,
    ) {
        let compiling = InProgressTarget {
            bindings: self.bindings(),
            placeholder,
            recorded,
            shadowed: None,
        };
        match self
            .shared
            .target_placeholders
            .borrow_mut()
            .entry(identity.clone())
        {
            Entry::Occupied(mut entry) => {
                let shadowed = std::mem::replace(entry.get_mut(), compiling);
                entry.get_mut().shadowed = Some(Box::new(shadowed));
            }
            Entry::Vacant(entry) => {
                entry.insert(compiling);
            }
        }
    }

    /// Make `placeholder` the target of `$ref`s naming the root by `identity` in this context's
    /// dynamic scope while the root compiles. Kept apart from the helpers every `$ref` target
    /// compiles through, which stay inlined there.
    fn start_root(
        &self,
        identity: &TargetIdentity,
        placeholder: PendingSchemaNode<F>,
        recorded: MemoNode,
    ) {
        self.shared.seen.borrow_mut().insert(identity.clone());
        self.shared.target_placeholders.borrow_mut().insert(
            identity.clone(),
            InProgressTarget {
                bindings: self.bindings(),
                placeholder,
                recorded,
                shadowed: None,
            },
        );
    }

    /// Make the compiled root `node` the target of `$ref`s naming it by `identity` in this
    /// context's dynamic scope.
    fn finish_root(
        &self,
        identity: TargetIdentity,
        node: &SchemaNode<F>,
        is_final: bool,
        recorded: MemoNode,
    ) {
        self.shared
            .target_placeholders
            .borrow_mut()
            .remove(&identity);
        self.cache_target_node(
            self.target_cache_key(identity),
            CachedNode {
                node: node.clone(),
                round: self.shared.round.get(),
                is_final,
                recorded,
            },
        );
    }

    /// Drop the innermost placeholder of `identity`, restoring the one it shadows.
    fn remove_target_placeholder(&self, identity: &TargetIdentity) {
        let mut placeholders = self.shared.target_placeholders.borrow_mut();
        if let Some(InProgressTarget {
            shadowed: Some(shadowed),
            ..
        }) = placeholders.remove(identity)
        {
            placeholders.insert(identity.clone(), *shadowed);
        }
    }

    /// `Some` when patterns are ECMA 262, which every engine-free matcher reads them as.
    pub(crate) fn ecma_262(&self) -> Option<()> {
        (self.config.pattern_options().syntax() == PatternSyntax::Ecma262).then_some(())
    }

    /// The [`PatternOptimization`] that decides `pattern` without a regex, if any.
    pub(crate) fn analyze_pattern(&self, pattern: &str) -> Option<PatternOptimization> {
        self.ecma_262()?;
        crate::regex::analyze_pattern(pattern)
    }

    /// Get a cached compiled regex, or compile and cache it if not present.
    pub(crate) fn get_or_compile_regex(
        &self,
        pattern: &str,
    ) -> Result<Arc<Compiled<fancy_regex::Regex>>, ()> {
        let translated = self.translated_pattern(pattern)?;
        {
            let cache = self.shared.pattern_cache.borrow();
            if let Some(entry) = cache.get(pattern) {
                if let Some(regex) = &entry.fancy {
                    return Ok(Arc::clone(regex));
                }
            }
        }

        let options = self.config.pattern_options();
        let shared = self.config.pattern_cache();
        let regex = if let Some(cached) = shared.and_then(|cache| cache.fancy(options, pattern)) {
            cached?
        } else {
            let (backtrack_limit, size_limit, dfa_size_limit) = match options {
                PatternEngineOptions::FancyRegex {
                    backtrack_limit,
                    size_limit,
                    dfa_size_limit,
                    ..
                } => (backtrack_limit, size_limit, dfa_size_limit),
                PatternEngineOptions::Regex { .. } => (None, None, None),
            };
            let compiled = crate::regex::build_fancy_regex(
                pattern,
                translated.as_ref(),
                backtrack_limit,
                size_limit,
                dfa_size_limit,
                options.syntax(),
            )
            .map(Arc::new);
            if let Some(cache) = shared {
                cache.insert_fancy(options, pattern, compiled.clone());
            }
            compiled?
        };

        if let Some(entry) = self.shared.pattern_cache.borrow_mut().get_mut(pattern) {
            entry.fancy = Some(Arc::clone(&regex));
        }

        Ok(regex)
    }

    /// The pattern as a [`SequenceMatcher`] with a lazily built fallback, if it is a sequence.
    pub(crate) fn get_or_compile_sequence(
        &self,
        pattern: &str,
    ) -> Option<Arc<SequenceMatcher<LazyRegex>>> {
        self.ecma_262()?;
        let translated = self.translated_pattern(pattern).ok()?;
        let cache = self.shared.pattern_cache.borrow();
        let entry = cache.get(pattern)?;
        entry
            .sequence
            .get_or_init(|| {
                let shared = self.config.pattern_cache();
                if let Some(cached) = shared.and_then(|cache| cache.sequence(pattern)) {
                    return cached.ok();
                }
                let compiled = jsonschema_regex::Sequence::compile(&translated).map(|sequence| {
                    Arc::new(SequenceMatcher {
                        sequence: Arc::new(sequence),
                        fallback: LazyRegex::new(translated),
                    })
                });
                if let Some(cache) = shared {
                    cache.insert_sequence(pattern, compiled.clone().ok_or(()));
                }
                compiled
            })
            .clone()
    }

    /// The pattern's sequence when it is one and no engine limits are configured: with limits,
    /// the engine must still see every pattern at build time.
    pub(crate) fn sequence_without_limits(
        &self,
        pattern: &str,
    ) -> Option<Arc<SequenceMatcher<LazyRegex>>> {
        if self.config.pattern_options().has_limits() {
            return None;
        }
        self.get_or_compile_sequence(pattern)
    }

    /// Get a cached compiled standard regex, or compile and cache it if not present.
    pub(crate) fn get_or_compile_standard_regex(
        &self,
        pattern: &str,
    ) -> Result<Arc<Compiled<regex::Regex>>, ()> {
        let translated = self.translated_pattern(pattern)?;
        {
            let cache = self.shared.pattern_cache.borrow();
            if let Some(entry) = cache.get(pattern) {
                if let Some(regex) = &entry.standard {
                    return Ok(Arc::clone(regex));
                }
            }
        }

        let options = self.config.pattern_options();
        let shared = self.config.pattern_cache();
        let regex = if let Some(cached) = shared.and_then(|cache| cache.standard(options, pattern))
        {
            cached?
        } else {
            let (size_limit, dfa_size_limit) = match options {
                PatternEngineOptions::Regex {
                    size_limit,
                    dfa_size_limit,
                    ..
                } => (size_limit, dfa_size_limit),
                PatternEngineOptions::FancyRegex { .. } => (None, None),
            };
            let compiled = crate::regex::build_standard_regex(
                pattern,
                translated.as_ref(),
                size_limit,
                dfa_size_limit,
                options.syntax(),
            )
            .map(Arc::new);
            if let Some(cache) = shared {
                cache.insert_standard(options, pattern, compiled.clone());
            }
            compiled?
        };

        if let Some(entry) = self.shared.pattern_cache.borrow_mut().get_mut(pattern) {
            entry.standard = Some(Arc::clone(&regex));
        }

        Ok(regex)
    }

    /// The target `identity` names among the nodes compiled or deferred so far.
    pub(crate) fn lookup_cached_target(
        &self,
        identity: &TargetIdentity,
        target: &Resolver<'a>,
    ) -> Option<(CachedTarget<F>, MemoNode)> {
        if self.shared.seen.borrow().contains(identity) {
            let bindings = self.shared.dynamic_scopes.bindings(target);
            let key = TargetCacheKey {
                identity: identity.clone(),
                bindings,
            };
            if let Some(node) = self.cached_target_node(&key) {
                self.shared.revisits.set(true);
                let recorded = node.recorded;
                return Some((CachedTarget::Node(self.reuse(node)), recorded));
            }
            if let Some((node, recorded)) = self.in_progress_placeholder(identity, bindings) {
                self.shared.revisits.set(true);
                self.record_reaches_uncompiled();
                return Some((CachedTarget::Placeholder(node), recorded));
            }
        }
        None
    }

    /// Whether the target `identity` names goes to the worklist: the call stack holds too many
    /// `$ref` targets, or the target is deferred already.
    pub(crate) fn defers_ref_target(
        &self,
        resolved: &Resolved<'a>,
        identity: &TargetIdentity,
    ) -> bool {
        if self.shared.nested_ref_compilations.get() >= MAX_NESTED_REF_COMPILATIONS {
            return true;
        }
        let deferred = self.shared.deferred_placeholders.borrow();
        !deferred.is_empty() && deferred.contains_key(&self.deferred_key(resolved, identity))
    }

    fn deferred_key(&self, resolved: &Resolved<'a>, identity: &TargetIdentity) -> TargetCacheKey {
        TargetCacheKey {
            identity: identity.clone(),
            bindings: self.shared.dynamic_scopes.bindings(resolved.resolver()),
        }
    }

    /// Run `compile` for a `$ref` target on the call stack.
    pub(crate) fn compile_ref_target<T>(&self, compile: impl FnOnce() -> T) -> T {
        let nested = &self.shared.nested_ref_compilations;
        nested.set(nested.get() + 1);
        let result = compile();
        nested.set(nested.get() - 1);
        result
    }

    /// Defer the target `identity` names; later `$ref`s to it get the returned placeholder.
    pub(crate) fn defer_ref_target(
        &self,
        resolved: Resolved<'a>,
        resource_base: Location,
        resource_start: usize,
        identity: TargetIdentity,
        keyword: EdgeKeyword,
    ) -> PendingSchemaNode<F> {
        self.record_reaches_uncompiled();
        let key = self.deferred_key(&resolved, &identity);
        let existing = self
            .shared
            .deferred_placeholders
            .borrow()
            .get(&key)
            .cloned();
        if let Some((placeholder, recorded)) = existing {
            self.shared.revisits.set(true);
            self.record_reference(keyword, recorded);
            return placeholder;
        }
        let (contents, resolver, draft) = resolved.into_inner();
        let placeholder = PendingSchemaNode::new();
        let recorded = self.shared.recording.borrow_mut().new_node();
        self.record_reference(keyword, recorded);
        self.shared
            .deferred_placeholders
            .borrow_mut()
            .insert(key.clone(), (placeholder.clone(), recorded));
        let in_progress = self.shared.target_placeholders.borrow().clone();
        self.shared
            .deferred_targets
            .borrow_mut()
            .push_back(DeferredTarget {
                contents,
                resolver,
                draft,
                resource_base,
                resource_start,
                identity,
                key,
                placeholder: placeholder.clone(),
                recorded,
                in_progress,
            });
        placeholder
    }

    /// Start the next deferred target's round and drop its placeholder, so only earlier rounds
    /// own it.
    fn next_deferred_target(&self) -> Option<DeferredTarget<'a, F>> {
        let target = self.shared.deferred_targets.borrow_mut().pop_front()?;
        self.shared
            .deferred_placeholders
            .borrow_mut()
            .remove(&target.key);
        self.start_round();
        Some(target)
    }

    fn replace_target_placeholders(
        &self,
        placeholders: AHashMap<TargetIdentity, InProgressTarget<F>>,
    ) {
        *self.shared.target_placeholders.borrow_mut() = placeholders;
    }

    pub(crate) fn location(&self) -> &Location {
        &self.location
    }

    /// The location of `keyword` in the schema compiling now.
    pub(crate) fn keyword_location(&self, keyword: BuiltinKeyword) -> KeywordLocation {
        KeywordLocation::new(self.location.clone(), keyword)
    }

    pub(crate) fn has_vocabulary(&self, vocabulary: &Vocabulary) -> bool {
        if self.draft() < Draft::Draft201909 || vocabulary == &Vocabulary::Core {
            true
        } else {
            self.vocabularies.contains(vocabulary)
        }
    }
}

pub(crate) fn build_registry<'a, F: Json>(
    config: &'a ValidationOptions<'a, Arc<dyn referencing::Retrieve>, F>,
    draft: Draft,
    resource: ResourceRef<'a>,
) -> Result<(referencing::Registry<'a>, referencing::Uri<String>), referencing::Error> {
    let base_uri = resolve_base_uri(config.base_uri.as_ref(), root_id(resource))?;
    let registry = referencing::Registry::new()
        .retriever(config.retriever.clone())
        .draft(draft)
        .retrieve_known_draft_meta_schemas(config.draft.is_none())
        .add(base_uri.as_str(), resource)?
        .skip_ignored_conditionals()
        .prepare()?;
    Ok((registry, base_uri))
}

/// Compile `schema` into a validator over representation `F`, honoring `config`.
pub(crate) fn build_validator<F: Json>(
    config: &ValidationOptions<'_, Arc<dyn referencing::Retrieve>, F>,
    schema: &Value,
) -> Result<Validator<F>, ValidationError<'static>> {
    let draft = config.draft_for(schema)?;
    let resource = draft.create_resource_ref(schema);

    let scan = SchemaScan::of(schema);
    let check = if config.validate_schema {
        validate_before_registry(draft, schema, scan, config.validate_formats())?
    } else {
        MetaSchemaCheck::Done
    };

    let base_uri = resolve_base_uri(config.base_uri.as_ref(), root_id(resource))?;
    let builder = match config.registry {
        Some(registry) => registry.add(base_uri.as_str(), resource)?,
        None => referencing::Registry::new().add(base_uri.as_str(), resource)?,
    };
    let registry = builder
        .retriever(config.retriever.clone())
        .draft(draft)
        .retrieve_known_draft_meta_schemas(config.draft.is_none())
        .skip_ignored_conditionals()
        .prepare()?;
    build_validator_with_registry(config, schema, scan, draft, check, &base_uri, &registry)
}

#[cfg(feature = "resolve-async")]
pub(crate) async fn build_registry_async<'a, F: Json>(
    config: &'a ValidationOptions<'a, Arc<dyn referencing::AsyncRetrieve>, F>,
    draft: Draft,
    resource: ResourceRef<'a>,
) -> Result<(referencing::Registry<'a>, referencing::Uri<String>), referencing::Error> {
    let base_uri = resolve_base_uri(config.base_uri.as_ref(), root_id(resource))?;
    let registry = referencing::Registry::new()
        .async_retriever(config.retriever.clone())
        .draft(draft)
        .retrieve_known_draft_meta_schemas(config.draft.is_none())
        .add(base_uri.as_str(), resource)?
        .skip_ignored_conditionals()
        .async_prepare()
        .await?;
    Ok((registry, base_uri))
}

#[cfg(feature = "resolve-async")]
pub(crate) async fn build_validator_async<F: Json>(
    config: &ValidationOptions<'_, Arc<dyn referencing::AsyncRetrieve>, F>,
    schema: &Value,
) -> Result<Validator<F>, ValidationError<'static>> {
    let draft = config.draft_for(schema).await?;
    let resource_ref = draft.create_resource_ref(schema);

    let scan = SchemaScan::of(schema);
    let check = if config.validate_schema {
        validate_before_registry(draft, schema, scan, config.validate_formats())?
    } else {
        MetaSchemaCheck::Done
    };

    let base_uri = resolve_base_uri(config.base_uri.as_ref(), root_id(resource_ref))?;
    let builder = match config.registry {
        Some(registry) => registry.add(base_uri.as_str(), resource_ref)?,
        None => referencing::Registry::new().add(base_uri.as_str(), resource_ref)?,
    };
    let registry = builder
        .async_retriever(config.retriever.clone())
        .draft(draft)
        .retrieve_known_draft_meta_schemas(config.draft.is_none())
        .skip_ignored_conditionals()
        .async_prepare()
        .await?;
    build_validator_with_registry(config, schema, scan, draft, check, &base_uri, &registry)
}

/// What one walk over a schema document finds, `enum` and `const` values included.
#[derive(Clone, Copy, Default)]
pub(crate) struct SchemaScan {
    /// At least the number of subschemas that are objects, used to pre-size build caches.
    objects: usize,
    /// Whether `$schema` appears anywhere below the root. A document without it has one dialect
    /// and never needs the schema-aware traversal, which costs several times more.
    pub(crate) has_nested_schema_keyword: bool,
    /// Whether one of them does not name the meta-schema of a draft.
    pub(crate) has_nested_custom_schema_keyword: bool,
}

impl SchemaScan {
    pub(crate) fn of(schema: &Value) -> Self {
        let mut scan = Self::default();
        if let Value::Object(map) = schema {
            scan.objects = 1;
            for child in map.values() {
                scan.visit(child);
            }
        }
        scan
    }

    fn visit(&mut self, value: &Value) {
        match value {
            Value::Object(map) => {
                self.objects += 1;
                for (key, child) in map {
                    if key == "$schema" {
                        self.has_nested_schema_keyword = true;
                        self.has_nested_custom_schema_keyword |= child
                            .as_str()
                            .is_some_and(|uri| Draft::from_schema_uri(uri) == Draft::Unknown);
                    }
                    self.visit(child);
                }
            }
            Value::Array(items) => {
                for item in items {
                    self.visit(item);
                }
            }
            _ => {}
        }
    }
}

/// Refuses a meta-schema that requires a vocabulary neither built in nor declared with
/// `with_vocabulary`.
fn ensure_vocabularies_supported<F: Json>(
    config: &dyn CompilationOptions<F>,
    vocabularies: &VocabularySet,
) -> Result<(), ValidationError<'static>> {
    for uri in vocabularies.custom() {
        if !config.declares_vocabulary(uri) {
            return Err(ValidationError::compile_error(
                Location::new(),
                Location::new(),
                Location::new(),
                LazyInstance::Ready(Cow::Owned(Value::Null)),
                format!("Unknown vocabulary: '{uri}' is required by the meta-schema. Adjust configuration to declare support for it"),
            ));
        }
    }
    Ok(())
}

fn build_validator_with_registry<R, F: Json>(
    config: &ValidationOptions<'_, R, F>,
    schema: &Value,
    scan: SchemaScan,
    draft: Draft,
    check: MetaSchemaCheck,
    base_uri: &Uri<String>,
    registry: &Registry<'_>,
) -> Result<Validator<F>, ValidationError<'static>> {
    let base_uri = normalize_base_uri(registry, base_uri);
    let draft = root_draft(draft, registry, &base_uri)?;
    if check == MetaSchemaCheck::NeedsRegistry {
        validate_schema(draft, schema, config.validate_formats(), registry)?;
    }
    let resource = draft.create_resource_ref(schema);
    let vocabularies = registry.find_vocabularies(draft, schema);
    ensure_vocabularies_supported(config, &vocabularies)?;
    let resolver = registry.resolver(base_uri);
    let ctx: Context<'_, F> = Context::new(
        config,
        resolver,
        vocabularies,
        draft,
        Location::new(),
        scan.objects,
    );
    compile_validator(&ctx, resource, draft)
}

/// Compile `resource`, then the `$ref` targets it deferred.
///
/// Deferred targets compile in a loop at this frame, so long `$ref` chains do not deepen the stack.
fn compile_validator<F: Json>(
    ctx: &Context<'_, F>,
    resource: ResourceRef<'_>,
    draft: Draft,
) -> Result<Validator<F>, ValidationError<'static>> {
    let root = compile_root(ctx, resource).map_err(ValidationError::into_build_error)?;
    let targets = compile_deferred_targets(ctx)?;
    ctx.memoize_revisited_nodes();
    Ok(Validator {
        root,
        targets,
        map_nodes: None,
        draft,
    })
}

/// Drain the worklist and return the targets it compiled.
///
/// Out of line to keep its frame off the stack while the schema compiles.
#[inline(never)]
fn compile_deferred_targets<F: Json>(
    ctx: &Context<'_, F>,
) -> Result<Vec<SchemaNode<F>>, ValidationError<'static>> {
    let mut targets = Vec::new();
    while let Some(target) = ctx.next_deferred_target() {
        ctx.replace_target_placeholders(target.in_progress);
        let vocabularies = target
            .resolver
            .find_vocabularies(target.draft, target.contents);
        let resource = target.draft.create_resource_ref(target.contents);
        let target_ctx = ctx
            .with_resolver_and_draft(
                target.resolver,
                resource.draft(),
                vocabularies,
                target.resource_base,
            )
            .map_err(ValidationError::into_build_error)?
            .with_resource_start(target.resource_start);
        match compile_with_identity(
            target_ctx,
            resource,
            &target.identity,
            Incoming::Recorded(target.recorded),
        )
        .map_err(ValidationError::into_build_error)?
        {
            TargetNode::Owned(node) => {
                target.placeholder.initialize_owned(node.clone());
                targets.push(node);
            }
            TargetNode::Shared(node) => target.placeholder.initialize(&node),
        }
        ctx.replace_target_placeholders(AHashMap::default());
    }
    Ok(targets)
}

pub(crate) fn normalize_base_uri(registry: &Registry<'_>, base_uri: &Uri<String>) -> Uri<String> {
    if registry.contains_resource(base_uri.as_str()) {
        return base_uri.clone();
    }

    if base_uri
        .fragment()
        .is_some_and(|fragment| fragment.as_str().is_empty())
    {
        let mut normalized = base_uri.clone();
        normalized.set_fragment(None);
        if registry.contains_resource(normalized.as_str()) {
            return normalized;
        }
    }

    panic!("generated registry is missing root URI '{base_uri}'");
}

/// The identifier of the root schema, `None` until the draft that decides its keyword is known.
pub(crate) fn root_id(resource: ResourceRef<'_>) -> Option<&str> {
    resource.id().filter(|_| resource.draft() != Draft::Unknown)
}

/// The draft of the root schema at `base_uri`. `registry` decides it when a custom meta-schema
/// leaves `draft` unknown.
pub(crate) fn root_draft(
    draft: Draft,
    registry: &Registry<'_>,
    base_uri: &Uri<String>,
) -> Result<Draft, referencing::Error> {
    if draft != Draft::Unknown {
        return Ok(draft);
    }
    let (_, _, draft) = registry.resolver(base_uri.clone()).lookup("")?.into_inner();
    Ok(draft)
}

/// Parsed once: a document naming no base and carrying no `$id` takes this, and re-parsing the
/// same constant is work every document would otherwise repeat.
static DEFAULT_BASE: LazyLock<Uri<String>> =
    LazyLock::new(|| uri::from_str(DEFAULT_BASE_URI).expect("the default base URI is valid"));

/// The URI to register a root schema under. Its `$id` is resolved against this URI later, so a
/// relative one is not part of it.
pub(crate) fn resolve_base_uri(
    base_uri: Option<&String>,
    schema_id: Option<&str>,
) -> Result<Uri<String>, referencing::Error> {
    match (base_uri, schema_id) {
        (Some(base_uri), _) => {
            let mut base_uri = uri::from_str(base_uri)?;
            // References resolve against a base URI without its fragment
            base_uri.set_fragment(None);
            Ok(base_uri)
        }
        (None, Some(schema_id)) if !uri::is_relative(schema_id) => uri::from_str(schema_id),
        (None, _) => Ok(DEFAULT_BASE.clone()),
    }
}

/// Whether a schema is checked against its meta-schema.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum MetaSchemaCheck {
    Done,
    /// The schema or one of its subschemas names a custom meta-schema, and the registry knows the
    /// draft it builds on.
    NeedsRegistry,
}

/// [`validate_schema`] for a schema that no registry holds yet.
pub(crate) fn validate_before_registry(
    draft: Draft,
    schema: &Value,
    scan: SchemaScan,
    validate_formats: Option<bool>,
) -> Result<MetaSchemaCheck, ValidationError<'static>> {
    if draft == Draft::Unknown {
        return Ok(MetaSchemaCheck::NeedsRegistry);
    }
    validate_dialects(draft, schema, scan, validate_formats, None)
}

/// Check `schema` against the meta-schema of `draft`, whose `format`s are left unchecked when
/// `validate_formats` is `Some(false)`.
pub(crate) fn validate_schema(
    draft: Draft,
    schema: &Value,
    validate_formats: Option<bool>,
    registry: &Registry<'_>,
) -> Result<(), ValidationError<'static>> {
    validate_dialects(
        draft,
        schema,
        SchemaScan::of(schema),
        validate_formats,
        Some(registry),
    )
    .map(drop)
}

fn validate_dialects(
    draft: Draft,
    schema: &Value,
    scan: SchemaScan,
    validate_formats: Option<bool>,
    registry: Option<&Registry<'_>>,
) -> Result<MetaSchemaCheck, ValidationError<'static>> {
    // Boolean schemas skip meta-validation, though the Draft 4 meta-schema rejects them
    if schema.is_boolean() {
        return Ok(MetaSchemaCheck::Done);
    }

    if let Some(obj) = schema.as_object() {
        if obj.is_empty() {
            return Ok(MetaSchemaCheck::Done);
        }
    }

    let nested = NestedDialects::of(draft, schema, scan, registry);
    if registry.is_none() && nested.names_custom_meta_schema {
        return Ok(MetaSchemaCheck::NeedsRegistry);
    }
    let validator = if validate_formats == Some(false) {
        crate::meta::validator_for_draft_without_formats(draft)
    } else {
        crate::meta::validator_for_draft(draft)
    };
    let Some(split) = nested.split(schema) else {
        validator
            .validate(schema)
            .map_err(ValidationError::to_owned)?;
        return Ok(MetaSchemaCheck::Done);
    };
    validator
        .validate(&split.enclosing)
        .map_err(ValidationError::to_owned)?;
    for nested in split.nested {
        let check = validate_dialects(
            nested.draft,
            nested.contents,
            SchemaScan::of(nested.contents),
            validate_formats,
            registry,
        )
        .map_err(|error| error.with_instance_path_prefix(&nested.location))?;
        if check == MetaSchemaCheck::NeedsRegistry {
            return Ok(check);
        }
    }
    Ok(MetaSchemaCheck::Done)
}

/// A schema and its subschemas whose `$schema` names another draft, each to be validated against
/// its own meta-schema.
pub(crate) struct SplitSchema<'a> {
    /// The schema with `{}`, which every draft accepts, in place of those subschemas.
    pub(crate) enclosing: Value,
    pub(crate) nested: Vec<NestedSchema<'a>>,
}

pub(crate) struct NestedSchema<'a> {
    pub(crate) location: Location,
    pub(crate) draft: Draft,
    pub(crate) contents: &'a Value,
}

/// Splits `schema`, or `None` if all of it is validated against the meta-schema of `draft`.
/// `registry` finds the drafts that custom meta-schemas build on.
pub(crate) fn split_by_draft<'a>(
    draft: Draft,
    schema: &'a Value,
    registry: Option<&Registry<'_>>,
) -> Option<SplitSchema<'a>> {
    NestedDialects::of(draft, schema, SchemaScan::of(schema), registry).split(schema)
}

/// The subschemas whose `$schema` names a draft other than that of the schema around them.
#[derive(Default)]
struct NestedDialects<'a> {
    subschemas: Vec<(&'a Value, Draft)>,
    /// Whether a subschema names a meta-schema that leads to no known draft.
    names_custom_meta_schema: bool,
}

impl<'a> NestedDialects<'a> {
    /// `registry` finds the drafts that custom meta-schemas build on.
    fn of(
        draft: Draft,
        schema: &'a Value,
        scan: SchemaScan,
        registry: Option<&Registry<'_>>,
    ) -> Self {
        let mut nested = Self::default();
        if scan.has_nested_schema_keyword {
            nested.collect(draft, draft, schema, registry);
        }
        nested
    }

    /// `meta_draft` is the draft whose meta-schema the enclosing schema is validated against.
    fn collect(
        &mut self,
        draft: Draft,
        meta_draft: Draft,
        schema: &'a Value,
        registry: Option<&Registry<'_>>,
    ) {
        for subschema in draft.subresources_of(schema) {
            let own = match registry {
                Some(registry) => registry.detect_draft(draft, subschema),
                None => draft.detect(subschema),
            };
            if own != meta_draft && own != Draft::Unknown {
                self.subschemas.push((subschema, own));
            } else {
                self.names_custom_meta_schema |= own == Draft::Unknown;
                self.collect(own, meta_draft, subschema, registry);
            }
        }
    }

    fn split(&self, schema: &'a Value) -> Option<SplitSchema<'a>> {
        if self.subschemas.is_empty() {
            return None;
        }
        let mut nested = Vec::with_capacity(self.subschemas.len());
        let enclosing =
            without_nested_dialects(schema, &self.subschemas, &Location::new(), &mut nested);
        Some(SplitSchema { enclosing, nested })
    }
}

/// Copy of `value` with every `nested` subschema replaced by `{}`, which every draft accepts.
/// The replaced subschemas are recorded with their location.
fn without_nested_dialects<'a>(
    value: &'a Value,
    nested: &[(&'a Value, Draft)],
    location: &Location,
    replaced: &mut Vec<NestedSchema<'a>>,
) -> Value {
    if let Some((_, draft)) = nested
        .iter()
        .find(|(subschema, _)| std::ptr::eq(*subschema, value))
    {
        replaced.push(NestedSchema {
            location: location.clone(),
            draft: *draft,
            contents: value,
        });
        return Value::Object(Map::new());
    }
    match value {
        Value::Object(map) => Value::Object(
            map.iter()
                .map(|(key, child)| {
                    let child =
                        without_nested_dialects(child, nested, &location.join(key), replaced);
                    (key.clone(), child)
                })
                .collect(),
        ),
        Value::Array(items) => Value::Array(
            items
                .iter()
                .enumerate()
                .map(|(idx, child)| {
                    without_nested_dialects(child, nested, &location.join(idx), replaced)
                })
                .collect(),
        ),
        _ => value.clone(),
    }
}

/// Keywords that can name the schema holding them, across all drafts.
const ANCHOR_KEYWORDS: [&str; 4] = ["$anchor", "$dynamicAnchor", "$id", "id"];

fn index_anchors<'v>(
    value: &'v Value,
    path: &mut Vec<LocationSegment<'v>>,
    index: &mut AHashMap<usize, Location>,
) {
    match value {
        Value::Object(map) => {
            if ANCHOR_KEYWORDS
                .iter()
                .any(|keyword| map.contains_key(*keyword))
            {
                let location = path.iter().fold(Location::new(), |location, segment| {
                    location.join(segment.clone())
                });
                index.insert(std::ptr::from_ref(value) as usize, location);
            }
            for (key, child) in map {
                path.push(key.into());
                index_anchors(child, path, index);
                path.pop();
            }
        }
        Value::Array(items) => {
            for (idx, child) in items.iter().enumerate() {
                path.push(idx.into());
                index_anchors(child, path, index);
                path.pop();
            }
        }
        _ => {}
    }
}

/// Compile `resource` into a tree of nodes.
pub(crate) fn compile<'a, F: Json>(
    ctx: &Context<F>,
    resource: ResourceRef<'a>,
) -> Result<SchemaNode<F>, ValidationError<'a>> {
    let mut ctx = ctx.in_subresource(resource)?;
    compile_with_internal(&mut ctx, resource, None, Incoming::Written).map(TargetNode::into_node)
}

/// Compile an `if` subschema without `then` and `else`.
///
/// Without `unevaluatedProperties` and `unevaluatedItems` only `evaluate` applies it, so it has no
/// say in which `$ref` targets keep their results.
pub(crate) fn compile_lone_condition<'a, F: Json>(
    ctx: &Context<F>,
    resource: ResourceRef<'a>,
) -> Result<SchemaNode<F>, ValidationError<'a>> {
    let mut ctx = ctx.in_subresource(resource)?;
    let recorded = ctx.shared.recording.borrow_mut().lone_condition();
    compile_with_internal(&mut ctx, resource, None, Incoming::Recorded(recorded))
        .map(TargetNode::into_node)
}

/// Compile the root as the target of a `$ref` naming it by `#`, so such a reference in it closes a
/// cycle on the root itself.
///
/// The root compiles in its starting dynamic scope and is cached as the target under the scope a
/// `$ref` to it enters.
fn compile_root<'a, F: Json>(
    ctx: &Context<F>,
    resource: ResourceRef<'a>,
) -> Result<SchemaNode<F>, ValidationError<'a>> {
    let mut ctx = ctx.at_root(resource)?;
    let referenced = ctx.clone().in_dynamic_scope();
    let identity = TargetIdentity::new(resource.contents(), Location::new());
    let placeholder = PendingSchemaNode::new();
    let recorded = ctx.shared.recording.borrow_mut().new_node();
    referenced.start_root(&identity, placeholder.clone(), recorded);
    let outer = ctx.start_node();
    let node =
        compile_with_internal(&mut ctx, resource, None, Incoming::Recorded(recorded))?.into_node();
    let is_final = ctx.finish_node(outer);
    placeholder.initialize(&node);
    referenced.finish_root(identity, &node, is_final, recorded);
    Ok(node)
}

/// Compile the `$ref` target `identity` names, or reuse the compiled one.
pub(crate) fn compile_with_identity<'a, F: Json>(
    mut ctx: Context<F>,
    resource: ResourceRef<'a>,
    identity: &TargetIdentity,
    incoming: Incoming,
) -> Result<TargetNode<F>, ValidationError<'a>> {
    compile_with_internal(&mut ctx, resource, Some(identity), incoming)
}

/// The cached node for `resource`, or the key to cache a new one under.
///
/// `$ref` targets already compiled under their identity are found before compilation reaches here.
fn find_compiled<F: Json>(
    ctx: &Context<F>,
    resource: ResourceRef<'_>,
    is_ref_target: bool,
) -> Result<(TargetNode<F>, MemoNode), NodeCacheKey> {
    let key = NodeCacheKey {
        location: ctx.location_cache_key(),
        schema_ptr: std::ptr::from_ref(resource.contents()) as usize,
    };
    if let Some(existing) = ctx.cached_location_node(&key) {
        // Outside a `$ref`, a node this round may not own compiles again instead of being shared.
        if is_ref_target || ctx.may_own(existing.round, existing.is_final) {
            ctx.shared.revisits.set(true);
            let recorded = existing.recorded;
            return Ok((ctx.reuse(existing), recorded));
        }
    }
    Err(key)
}

/// The placeholder `$ref` cycles to `identity` use until its node compiles.
fn start_compiling<F: Json>(
    ctx: &Context<F>,
    identity: &TargetIdentity,
    recorded: MemoNode,
) -> PendingSchemaNode<F> {
    let placeholder = PendingSchemaNode::new();
    ctx.set_target_placeholder(identity, placeholder.clone(), recorded);
    placeholder
}

/// Point the placeholder at the compiled `node` and cache it.
fn finish_compiling<F: Json>(
    ctx: &Context<F>,
    key: NodeCacheKey,
    target: Option<(&TargetIdentity, PendingSchemaNode<F>)>,
    node: &SchemaNode<F>,
    is_final: bool,
    recorded: MemoNode,
) {
    let cached = CachedNode {
        node: node.clone(),
        round: ctx.shared.round.get(),
        is_final,
        recorded,
    };
    if let Some((identity, placeholder)) = target {
        placeholder.initialize(node);
        ctx.remove_target_placeholder(identity);
        ctx.cache_target_node(ctx.target_cache_key(identity.clone()), cached.clone());
    }
    ctx.cache_location_node(key, cached);
}

/// Lookups and bookkeeping live in separate functions to keep each nested frame small.
fn compile_with_internal<'a, F: Json>(
    ctx: &mut Context<F>,
    resource: ResourceRef<'a>,
    identity: Option<&TargetIdentity>,
    incoming: Incoming,
) -> Result<TargetNode<F>, ValidationError<'a>> {
    let key = match find_compiled(ctx, resource, identity.is_some()) {
        Ok((existing, recorded)) => {
            ctx.shared.recording.borrow_mut().edge(
                recorded,
                incoming,
                ctx.location.as_str(),
                &ctx.below_node,
            );
            return Ok(existing);
        }
        Err(key) => key,
    };
    let recorded = {
        let mut recording = ctx.shared.recording.borrow_mut();
        let recorded = match incoming {
            Incoming::Recorded(node) => node,
            Incoming::Written | Incoming::Reference(_) => {
                let node = recording.new_node();
                recording.edge(node, incoming, ctx.location.as_str(), &ctx.below_node);
                node
            }
        };
        recording.enter(recorded);
        recorded
    };
    ctx.below_node = LocationBelowNode::at(recorded, ctx.location.as_str());
    let outer = ctx.start_node();
    let target = identity.map(|identity| (identity, start_compiling(ctx, identity, recorded)));
    let node = compile_without_cache(ctx, resource);
    let is_final = ctx.finish_node(outer);
    ctx.shared.recording.borrow_mut().leave();
    let node = node?;
    finish_compiling(ctx, key, target, &node, is_final, recorded);
    Ok(TargetNode::Owned(node))
}

fn compile_without_cache<'a, F: Json>(
    ctx: &Context<F>,
    resource: ResourceRef<'a>,
) -> Result<SchemaNode<F>, ValidationError<'a>> {
    match resource.contents() {
        Value::Bool(value) => match value {
            true => Ok(SchemaNode::from_boolean(ctx, None)),
            false => Ok(SchemaNode::from_boolean(
                ctx,
                Some(
                    keywords::boolean::FalseValidator::compile(ctx.location().clone())
                        .expect("Should always compile"),
                ),
            )),
        },
        Value::Object(schema) => {
            if !ctx.supports_adjacent_validation() {
                // Drafts 4-7 ignore every `$ref` sibling, annotations included
                if let Some(reference) = schema.get("$ref") {
                    return if let CompiledKeyword::Check(validator) =
                        keywords::ref_::compile_ref(ctx, schema, reference)?
                    {
                        Ok(SchemaNode::from_keywords(
                            ctx,
                            [CompiledValidator::new(
                                BuiltinKeyword::Ref.into(),
                                validator,
                            )],
                            None,
                            Vec::new(),
                            None,
                        ))
                    } else {
                        // `$ref: ""` names the enclosing resource and compiles to `true` to stop
                        // the recursion
                        Ok(SchemaNode::from_boolean(ctx, None))
                    };
                }
            }

            let mut validators = Vec::with_capacity(schema.len());
            let mut evaluate_only = Vec::new();
            let mut annotations = Map::new();
            let array_shape = keywords::items::array_shape_fusion(ctx, schema);
            let mut array_shape_keywords = None;
            for (keyword, value) in schema {
                let reason = if array_shape
                    && matches!(keyword.as_str(), "type" | "minItems" | "maxItems")
                {
                    NoValidator::CheckedBySibling
                } else if array_shape && keyword == "items" {
                    let (validator, keywords) =
                        keywords::items::ArrayShapeValidator::compile(ctx, schema, value)
                            .map_err(ValidationError::to_owned)?;
                    validators.push(CompiledValidator::new(
                        BuiltinKeyword::Items.into(),
                        validator,
                    ));
                    array_shape_keywords = Some(keywords);
                    continue;
                } else if let Some(factory) = ctx.get_keyword_factory(keyword) {
                    let path = ctx.location().join(keyword);
                    let validator = CustomKeyword::new(
                        factory.init(schema, value, path.clone(), keyword)?,
                        path,
                        keyword.clone(),
                    );
                    let validator: BoxedValidator<F> = Box::new(validator);
                    validators.push(CompiledValidator::new(Keyword::custom(keyword), validator));
                    continue;
                } else if let Some((name, compile)) = keywords::get_for_draft(ctx, schema, keyword)
                {
                    match compile(ctx, schema, value).map_err(ValidationError::to_owned)? {
                        CompiledKeyword::Check(validator) => {
                            validators.push(CompiledValidator::new(name, validator));
                            continue;
                        }
                        CompiledKeyword::Combined(validator) => {
                            validators.push(CompiledValidator::combined(name, validator));
                            continue;
                        }
                        CompiledKeyword::EvaluateOnly(accepting) => {
                            evaluate_only.push((name, accepting));
                            continue;
                        }
                        CompiledKeyword::None(reason) => reason,
                    }
                } else {
                    keywords::without_compile_function(ctx, keyword)
                };
                match reason {
                    NoValidator::Annotation => {
                        annotations.insert(keyword.clone(), value.clone());
                    }
                    NoValidator::CheckedBySibling | NoValidator::Ignored => {}
                }
            }
            let annotations = if annotations.is_empty() {
                None
            } else {
                Some(Annotations::new(Value::Object(annotations)))
            };
            Ok(SchemaNode::from_keywords(
                ctx,
                validators,
                array_shape_keywords,
                evaluate_only,
                annotations,
            ))
        }
        _ => {
            let location = ctx.location().clone();
            Err(ValidationError::multiple_type_error(
                location.clone(),
                location,
                Location::new(),
                LazyInstance::Ready(Cow::Borrowed(resource.contents())),
                JsonTypeSet::from(JsonType::Boolean).insert(JsonType::Object),
            ))
        }
    }
}

/// Iteratively traverse a schema document and compile a [`Validator`] for every
/// reachable subschema, keyed by URI-fragment JSON pointer.
///
/// Each subschema is compiled with its own fresh [`Context`] so that caches from
/// sibling compilations do not interfere, and below the root as a `$ref` from the root to its
/// pointer compiles it. Subschemas below the root that fail to compile (e.g. unresolvable `$ref`)
/// are skipped.
fn collect_validators<'a, F: Json>(
    config: &'a dyn CompilationOptions<F>,
    resolver: &Resolver<'a>,
    vocabularies: &VocabularySet,
    document: ResourceRef<'a>,
) -> Result<AHashMap<String, Validator<F>>, ValidationError<'static>> {
    let schema = document.contents();
    let mut validators: AHashMap<String, Validator<F>> = AHashMap::default();
    // Every subschema compiles against one state, so each `$ref` target compiles once
    let ctx: Context<'_, F> = Context::new(
        config,
        resolver.clone(),
        vocabularies.clone(),
        document.draft(),
        Location::new(),
        SchemaScan::of(schema).objects,
    );
    let mut nodes = Vec::new();
    // Where the nodes of each compiled subschema start in `nodes`
    let mut starts = Vec::new();
    let mut stack: Vec<(&'a Value, String)> = vec![(schema, "#".to_string())];
    while let Some((current, pointer)) = stack.pop() {
        if matches!(current, Value::Object(_) | Value::Bool(_)) {
            let start = ctx.start_schema();
            let compiled = match &pointer[1..] {
                "" => compile_schema(&ctx, |ctx| {
                    compile_root(ctx, document)
                        .map(|root| (root, document.draft()))
                        .map_err(ValidationError::into_build_error)
                }),
                location => compile_schema(&ctx, |ctx| {
                    let at_root = ctx.at_root(document)?;
                    keywords::ref_::compile_pointer_target(&at_root, schema, location)
                }),
            };
            match compiled {
                Ok(((root, draft), targets)) => {
                    starts.push(nodes.len());
                    nodes.push(root.clone());
                    nodes.extend(targets.iter().cloned());
                    validators.insert(
                        pointer.clone(),
                        Validator {
                            root,
                            targets,
                            map_nodes: None,
                            draft,
                        },
                    );
                }
                Err(error) if pointer == "#" => return Err(error),
                Err(_) => ctx.discard_schema(&start),
            }
        }
        match current {
            Value::Object(obj) => {
                for (key, value) in obj {
                    let mut escaped = String::new();
                    write_escaped_str(&mut escaped, key);
                    stack.push((value, format!("{pointer}/{escaped}")));
                }
            }
            Value::Array(arr) => {
                for (idx, item) in arr.iter().enumerate() {
                    stack.push((item, format!("{pointer}/{idx}")));
                }
            }
            _ => {}
        }
    }
    ctx.memoize_revisited_nodes();
    // A subschema owns nodes compiled before it, so the latest compiled is released first
    let mut ordered = Vec::with_capacity(nodes.len());
    let mut end = nodes.len();
    for start in starts.into_iter().rev() {
        ordered.extend(nodes.drain(start..end));
        end = start;
    }
    let nodes: Arc<[SchemaNode<F>]> = ordered.into();
    for validator in validators.values_mut() {
        validator.map_nodes = Some(Arc::clone(&nodes));
    }
    Ok(validators)
}

/// Compile a schema with `root`, then the `$ref` targets it deferred.
fn compile_schema<'a, F: Json, T>(
    ctx: &Context<'a, F>,
    root: impl FnOnce(&Context<'a, F>) -> Result<T, ValidationError<'static>>,
) -> Result<(T, Vec<SchemaNode<F>>), ValidationError<'static>> {
    let root = root(ctx)?;
    let targets = compile_deferred_targets(ctx)?;
    Ok((root, targets))
}

/// Compile the subschema at the escaped JSON Pointer `pointer` in `document`, whose root `at_root`
/// is at, then the `$ref` targets it deferred.
fn compile_entry<F: Json>(
    ctx: &Context<'_, F>,
    at_root: &Context<'_, F>,
    document: &Value,
    pointer: &str,
) -> Result<Validator<F>, ValidationError<'static>> {
    let (root, draft) = keywords::ref_::compile_pointer_target(at_root, document, pointer)?;
    let targets = compile_deferred_targets(ctx)?;
    ctx.memoize_revisited_nodes();
    Ok(Validator {
        root,
        targets,
        map_nodes: None,
        draft,
    })
}

/// The `$ref` that names the JSON Pointer `pointer` of the resource at `uri`, which is resolved
/// against the base URI of `config`.
fn reference_at<R, F: Json>(
    config: &ValidationOptions<'_, R, F>,
    uri: &str,
    pointer: &str,
) -> Result<Uri<String>, ValidationError<'static>> {
    let base = resolve_base_uri(config.base_uri.as_ref(), None)?;
    let resource = uri::resolve_against(&base.borrow(), uri)?;
    if resource.fragment().is_some() {
        return Err(ValidationError::compile_error(
            Location::new(),
            Location::new(),
            Location::new(),
            LazyInstance::Ready(Cow::Owned(Value::String(uri.to_string()))),
            format!("URI '{uri}' has a fragment. Pass the location within the resource as the JSON Pointer"),
        ));
    }
    Ok(uri::resolve_against(
        &resource.borrow(),
        &uri::pointer_reference(pointer),
    )?)
}

/// A builder of the registry a validator for `reference` is compiled against.
fn registry_builder_at<'a, R, F: Json>(
    config: &ValidationOptions<'a, R, F>,
    reference: Uri<String>,
) -> Result<RegistryBuilder<'a>, referencing::Error> {
    let builder = match config.registry {
        Some(registry) => registry.extend(iter::empty::<(&str, &Value)>())?,
        None => Registry::new(),
    };
    let builder = match config.draft {
        Some(draft) => builder.draft(draft),
        None => builder,
    };
    Ok(builder
        .retrieve_known_draft_meta_schemas(config.draft.is_none())
        .skip_ignored_conditionals()
        .reference(reference))
}

/// Compile the schema at the JSON Pointer `pointer` of the resource at `uri`, which `config`'s
/// registry holds or its retriever returns.
pub(crate) fn build_validator_at<F: Json>(
    config: &ValidationOptions<'_, Arc<dyn referencing::Retrieve>, F>,
    uri: &str,
    pointer: &str,
) -> Result<Validator<F>, ValidationError<'static>> {
    let reference = reference_at(config, uri, pointer)?;
    let registry = registry_builder_at(config, reference.clone())?
        .retriever(config.retriever.clone())
        .prepare()?;
    build_validator_at_with_registry(config, reference, pointer, &registry)
}

#[cfg(feature = "resolve-async")]
pub(crate) async fn build_validator_at_async<F: Json>(
    config: &ValidationOptions<'_, Arc<dyn referencing::AsyncRetrieve>, F>,
    uri: &str,
    pointer: &str,
) -> Result<Validator<F>, ValidationError<'static>> {
    let reference = reference_at(config, uri, pointer)?;
    let registry = registry_builder_at(config, reference.clone())?
        .async_retriever(config.retriever.clone())
        .async_prepare()
        .await?;
    build_validator_at_with_registry(config, reference, pointer, &registry)
}

fn build_validator_at_with_registry<R, F: Json>(
    config: &ValidationOptions<'_, R, F>,
    mut uri: Uri<String>,
    pointer: &str,
    registry: &Registry<'_>,
) -> Result<Validator<F>, ValidationError<'static>> {
    uri.set_fragment(None);
    let named_by_id = registry.is_named_by_id(&uri);
    let resolver = registry.resolver(uri);
    let (document, _, document_draft) = resolver.lookup("")?.into_inner();
    if referencing::pointer(document, pointer).is_none() {
        return Err(referencing::Error::PointerToNowhere {
            pointer: pointer.to_string(),
        }
        .into());
    }
    if resolver.is_openapi_document(document)
        && !OpenApi::document(document).has_schema_object_at(pointer)
    {
        return Err(referencing::Error::OutsideSchemaObjects {
            pointer: pointer.to_string(),
        }
        .into());
    }
    let (target, target_resolver, draft) = resolver
        .lookup(&uri::pointer_reference(pointer))?
        .into_inner();
    if config.validate_schema {
        validate_schema(draft, target, config.validate_formats(), registry)?;
    }
    let vocabularies = target_resolver.find_vocabularies(draft, target);
    ensure_vocabularies_supported(config, &vocabularies)?;
    let ctx: Context<'_, F> = Context::new(
        config,
        resolver,
        vocabularies,
        document_draft,
        Location::new(),
        SchemaScan::of(target).objects,
    );
    if named_by_id {
        // The base URI already includes the `$id`
        compile_entry(&ctx, &ctx, document, pointer)
    } else {
        let at_root = ctx.at_root(document_draft.create_resource_ref(document))?;
        compile_entry(&ctx, &at_root, document, pointer)
    }
}

fn build_validator_map_with_registry<R, F: Json>(
    config: &ValidationOptions<'_, R, F>,
    schema: &Value,
    draft: Draft,
    check: MetaSchemaCheck,
    base_uri: &Uri<String>,
    registry: &Registry<'_>,
) -> Result<ValidatorMap<F>, ValidationError<'static>> {
    let base_uri = normalize_base_uri(registry, base_uri);
    let draft = root_draft(draft, registry, &base_uri)?;
    if check == MetaSchemaCheck::NeedsRegistry {
        validate_schema(draft, schema, config.validate_formats(), registry)?;
    }
    let resource = draft.create_resource_ref(schema);
    let vocabularies = registry.find_vocabularies(draft, schema);
    ensure_vocabularies_supported(config, &vocabularies)?;
    let resolver = registry.resolver(base_uri);
    let validators = collect_validators::<F>(config, &resolver, &vocabularies, resource)?;
    Ok(ValidatorMap { validators })
}

/// Compile every reachable subschema into a validator over representation `F`, honoring `config`.
pub(crate) fn build_validator_map<F: Json>(
    config: &ValidationOptions<'_, Arc<dyn referencing::Retrieve>, F>,
    schema: &Value,
) -> Result<ValidatorMap<F>, ValidationError<'static>> {
    let draft = config.draft_for(schema)?;
    let resource = draft.create_resource_ref(schema);
    let check = validate_before_registry(
        draft,
        schema,
        SchemaScan::of(schema),
        config.validate_formats(),
    )?;

    if let Some(registry) = config.registry {
        let base_uri = resolve_base_uri(config.base_uri.as_ref(), root_id(resource))?;
        let registry = registry
            .add(base_uri.as_str(), resource)?
            .retriever(config.retriever.clone())
            .draft(draft)
            .retrieve_known_draft_meta_schemas(config.draft.is_none())
            .skip_ignored_conditionals()
            .prepare()?;
        return build_validator_map_with_registry(
            config, schema, draft, check, &base_uri, &registry,
        );
    }

    let (registry, base_uri) = build_registry(config, draft, resource)?;
    build_validator_map_with_registry(config, schema, draft, check, &base_uri, &registry)
}

#[cfg(feature = "resolve-async")]
pub(crate) async fn build_validator_map_async<F: Json>(
    config: &ValidationOptions<'_, Arc<dyn referencing::AsyncRetrieve>, F>,
    schema: &Value,
) -> Result<ValidatorMap<F>, ValidationError<'static>> {
    let draft = config.draft_for(schema).await?;
    let resource = draft.create_resource_ref(schema);

    let check = validate_before_registry(
        draft,
        schema,
        SchemaScan::of(schema),
        config.validate_formats(),
    )?;

    if let Some(registry) = config.registry {
        let base_uri = resolve_base_uri(config.base_uri.as_ref(), root_id(resource))?;
        let registry = registry
            .add(base_uri.as_str(), resource)?
            .async_retriever(config.retriever.clone())
            .draft(draft)
            .retrieve_known_draft_meta_schemas(config.draft.is_none())
            .skip_ignored_conditionals()
            .async_prepare()
            .await?;
        return build_validator_map_with_registry(
            config, schema, draft, check, &base_uri, &registry,
        );
    }

    let (registry, base_uri) = build_registry_async(config, draft, resource).await?;
    build_validator_map_with_registry(config, schema, draft, check, &base_uri, &registry)
}
