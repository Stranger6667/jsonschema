//! BFS pipeline that processes pending resources into the prepared index.
//!
//! [`StoredResource`] holds a borrowed, owned or shared ([`Arc<Value>`]) document.

use std::{
    borrow::Cow,
    collections::{BTreeSet, VecDeque},
    num::NonZeroUsize,
    sync::Arc,
};

use ahash::{AHashMap, AHashSet};
use fluent_uri::Uri;
use jsonschema_value::{types::JsonType, HoldsValues, Json, Node, NodeIdentity, Object, SerdeJson};
use percent_encoding::percent_decode_str;
use serde_json::Value;

use crate::{
    cache::UriCache,
    meta::{bundled_meta_schema_draft, metas_for_draft, META_SCHEMAS_ALL},
    node::{
        element, identity, member, string_member, value_identity, DocumentNode, NodeOf, ObjectOf,
    },
    path::JsonPointerSegment,
    pointer::{parse_index, pointer, pointer_node, ParsedPointer, ParsedPointerSegment},
    resource::unescape_segment,
    spec::{
        self,
        openapi::{self, Untracked},
        Children, ObjectAnalysis,
    },
    uri, Draft, Error, JsonPointerNode, Registry, Retrieve,
};

use super::{
    index::{Index, IndexedResource},
    input::PendingResource,
};

enum StoredValue<N> {
    Borrowed(N),
    Owned(Value),
    Shared(Arc<Value>),
}

/// A schema document stored in the registry: borrowed from the caller, owned, or shared.
pub(super) struct StoredResource<N> {
    value: StoredValue<N>,
    draft: Draft,
    /// An Open API document, whose root is not a schema.
    openapi: bool,
}

impl<N> StoredResource<N> {
    /// The identity of the document root, read in `J`.
    pub(super) fn identity<'a, J: HoldsValues + Json<Node<'a> = N>>(&self) -> Option<NodeIdentity>
    where
        N: 'a,
    {
        match &self.value {
            StoredValue::Borrowed(node) => identity::<J>(node),
            StoredValue::Owned(value) => value_identity(value),
            StoredValue::Shared(value) => value_identity(value),
        }
    }

    #[inline]
    pub(super) fn owned(value: Value, draft: Draft) -> Self {
        Self {
            value: StoredValue::Owned(value),
            draft,
            openapi: false,
        }
    }

    #[inline]
    pub(super) fn borrowed(value: N, draft: Draft) -> Self {
        Self {
            value: StoredValue::Borrowed(value),
            draft,
            openapi: false,
        }
    }

    #[inline]
    pub(super) fn shared(value: Arc<Value>, draft: Draft) -> Self {
        Self {
            value: StoredValue::Shared(value),
            draft,
            openapi: false,
        }
    }

    /// The document, when the registry holds it as a value.
    #[inline]
    pub(super) fn into_openapi(mut self) -> Self {
        self.openapi = true;
        self
    }

    #[inline]
    pub(super) fn is_openapi(&self) -> bool {
        self.openapi
    }

    /// The document, when the registry holds it as a value.
    #[inline]
    pub(super) fn value(&self) -> Option<&Value> {
        match &self.value {
            StoredValue::Borrowed(_) => None,
            StoredValue::Owned(value) => Some(value),
            StoredValue::Shared(value) => Some(value),
        }
    }

    #[inline]
    pub(super) fn borrowed_node(&self) -> Option<&N> {
        match &self.value {
            StoredValue::Borrowed(value) => Some(value),
            StoredValue::Owned(_) | StoredValue::Shared(_) => None,
        }
    }

    #[inline]
    pub(super) fn draft(&self) -> Draft {
        self.draft
    }
}

impl<N: DocumentNode> StoredResource<N> {
    /// The document root.
    #[inline]
    pub(super) fn root<'r>(&'r self) -> NodeOf<'r, N::Json>
    where
        N: 'r,
    {
        match &self.value {
            StoredValue::Borrowed(node) => node.read(),
            StoredValue::Owned(value) => N::Json::value_node(value),
            StoredValue::Shared(value) => N::Json::value_node(value),
        }
    }
}

pub(super) type ResourceStore<N> = AHashMap<Arc<Uri<String>>, Arc<StoredResource<N>>>;
pub(super) type KnownResources = AHashSet<Uri<String>>;
type VisitedLocalRefs<'a> = AHashSet<(NonZeroUsize, Cow<'a, str>)>;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum ReferenceKind {
    DollarRef,
    DollarSchema,
}

/// What a task crawls.
enum CrawlTarget<N> {
    /// A JSON Pointer relative to the document root (`""` means root).
    Pointer(String),
    /// A Schema Object of a borrowed Open API document.
    Borrowed(N),
}

/// An entry in the processing queue.
///
/// Local `$ref`s are always resolved against the document root.
struct CrawlTask<N> {
    base_uri: Arc<Uri<String>>,
    document_root_uri: Arc<Uri<String>>,
    target: CrawlTarget<N>,
    draft: Draft,
}

/// A deferred local `$ref` target.
struct PendingLocalRef {
    document_root_uri: Arc<Uri<String>>,
    pointer: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
struct VisitedSchemaContext {
    schema: NodeIdentity,
    base_ptr: NonZeroUsize,
    draft: Draft,
}

struct DeferredTarget<'a, J: Json> {
    base: Arc<Uri<String>>,
    draft: Draft,
    contents: NodeOf<'a, J>,
}

/// Lifetime-free traversal state passed to external-resource collection helpers.
struct CrawlState {
    external: AHashSet<(String, Uri<String>, ReferenceKind)>,
    /// References into documents that need no retrieval, whose targets are already deferred.
    known_targets: AHashSet<Uri<String>>,
    /// Drafts whose bundled meta-schemas a reference names.
    referenced_meta_schema_drafts: BTreeSet<Draft>,
    /// Schema/base/draft contexts already walked by `record_refs_recursive`, or by the crawl of a
    /// Schema Object of an Open API document.
    visited_schemas: AHashSet<VisitedSchemaContext>,
    deferred_refs: Vec<PendingLocalRef>,
    /// Whether a resource whose draft is known has its `$schema` retrieved.
    retrieve_known_draft_meta_schemas: bool,
    skip_ignored_conditionals: bool,
    /// How many ignored `then` or `else` enclose the schema being crawled.
    ignored_depth: u32,
    /// Created when the crawl skips the first `then` or `else`.
    ignored: Option<Box<IgnoredBranches>>,
    /// Reference targets that may lie in an ignored `then` or `else`, not yet looked up.
    targets: Vec<Arc<Uri<String>>>,
}

#[derive(Default)]
struct IgnoredBranches {
    /// The owning document of each schema indexed without scanning its references.
    owners: AHashMap<NodeIdentity, Arc<Uri<String>>>,
    /// Reference targets already looked up.
    looked_up_targets: AHashSet<Arc<Uri<String>>>,
}

impl CrawlState {
    /// Queue `references` to be resolved as `$ref`s of added resources are.
    fn record_references(&mut self, references: Vec<Uri<String>>) {
        for reference in references {
            self.external
                .insert((reference.to_string(), reference, ReferenceKind::DollarRef));
        }
    }

    fn record_ignored(&mut self, schema: NodeIdentity, document_root_uri: &Arc<Uri<String>>) {
        self.ignored
            .get_or_insert_with(Box::default)
            .owners
            .insert(schema, Arc::clone(document_root_uri));
    }
}

impl CrawlState {
    fn new(retrieve_known_draft_meta_schemas: bool, skip_ignored_conditionals: bool) -> Self {
        Self {
            external: AHashSet::new(),
            known_targets: AHashSet::new(),
            referenced_meta_schema_drafts: BTreeSet::new(),
            visited_schemas: AHashSet::new(),
            deferred_refs: Vec::new(),
            retrieve_known_draft_meta_schemas,
            skip_ignored_conditionals,
            ignored_depth: 0,
            ignored: None,
            targets: Vec::new(),
        }
    }
}

struct BuildState<'a, N> {
    queue: VecDeque<CrawlTask<N>>,
    custom_metaschemas: Vec<String>,
    index: Index<N>,
    crawl: CrawlState,
    /// The registry being extended, which holds documents this build does not.
    baseline: Option<&'a Registry<'a>>,
}

impl<'a, N> BuildState<'a, N> {
    fn has_pending_work(&self) -> bool {
        !(self.queue.is_empty()
            && self.crawl.external.is_empty()
            && self.crawl.deferred_refs.is_empty())
    }

    fn new(
        baseline: Option<&'a Registry<'a>>,
        retrieve_known_draft_meta_schemas: bool,
        skip_ignored_conditionals: bool,
    ) -> Self {
        Self {
            queue: VecDeque::new(),
            custom_metaschemas: Vec::new(),
            index: Index::default(),
            crawl: CrawlState::new(retrieve_known_draft_meta_schemas, skip_ignored_conditionals),
            baseline,
        }
    }
}

/// Result of resolving a `$id` against the current base URI.
struct ResolvedId {
    base: Arc<Uri<String>>,
    /// True when the resolved URI differs from the input base URI.
    uri_changed: bool,
}

pub(super) fn index_resources<'a, J: HoldsValues>(
    pairs: impl IntoIterator<Item = (Uri<String>, PendingResource<'a>)>,
    nodes: impl IntoIterator<Item = (Uri<String>, NodeOf<'a, J>)>,
    references: Vec<Uri<String>>,
    baseline: Option<&'a Registry<'a>>,
    retriever: &dyn Retrieve,
    documents: &mut ResourceStore<NodeOf<'a, J>>,
    known_resources: &mut KnownResources,
    resolution_cache: &mut UriCache,
    draft_override: Option<Draft>,
    retrieve_known_draft_meta_schemas: bool,
    skip_ignored_conditionals: bool,
) -> Result<(Vec<String>, Index<NodeOf<'a, J>>), Error>
where
    NodeOf<'a, J>: DocumentNode<Json = J>,
{
    let mut state = BuildState::new(
        baseline,
        retrieve_known_draft_meta_schemas,
        skip_ignored_conditionals,
    );
    enqueue_resources::<J>(
        pairs,
        nodes,
        documents,
        known_resources,
        &mut state,
        draft_override,
    )?;
    state.crawl.record_references(references);
    fetch_and_index::<J>(
        &mut state,
        documents,
        known_resources,
        resolution_cache,
        draft_override.unwrap_or_default(),
        retriever,
    )?;
    reject_replaced_openapi_documents::<J>(&state.index, documents)?;
    Ok((state.custom_metaschemas, state.index))
}

#[cfg(feature = "retrieve-async")]
pub(super) async fn index_resources_async<'a>(
    pairs: impl IntoIterator<Item = (Uri<String>, PendingResource<'a>)>,
    references: Vec<Uri<String>>,
    baseline: Option<&'a Registry<'a>>,
    retriever: &dyn crate::AsyncRetrieve,
    documents: &mut ResourceStore<&'a Value>,
    known_resources: &mut KnownResources,
    resolution_cache: &mut UriCache,
    draft_override: Option<Draft>,
    retrieve_known_draft_meta_schemas: bool,
    skip_ignored_conditionals: bool,
) -> Result<(Vec<String>, Index<&'a Value>), Error> {
    let mut state = BuildState::new(
        baseline,
        retrieve_known_draft_meta_schemas,
        skip_ignored_conditionals,
    );
    enqueue_resources::<SerdeJson>(
        pairs,
        [],
        documents,
        known_resources,
        &mut state,
        draft_override,
    )?;
    state.crawl.record_references(references);
    fetch_and_index_async(
        &mut state,
        documents,
        known_resources,
        resolution_cache,
        draft_override.unwrap_or_default(),
        retriever,
    )
    .await?;
    reject_replaced_openapi_documents::<SerdeJson>(&state.index, documents)?;
    Ok((state.custom_metaschemas, state.index))
}

/// Build prepared local index data for all documents already in `documents`.
pub(super) fn build_index_from_stored<'a>(
    documents: &ResourceStore<&'a Value>,
    resolution_cache: &mut UriCache,
) -> Result<Index<&'a Value>, Error> {
    let mut state = BuildState::new(None, true, false);
    let mut known_resources = KnownResources::default();

    for (doc_uri, document) in documents {
        known_resources.insert((**doc_uri).clone());
        state
            .index
            .register_document::<SerdeJson>(doc_uri, document);
    }

    for (doc_uri, document) in documents {
        let document_root = *document
            .borrowed_node()
            .expect("build_index_from_stored is only called with borrowed documents");
        let mut visited_local_refs = VisitedLocalRefs::new();
        crawl_borrowed_at::<SerdeJson>(
            Arc::clone(doc_uri),
            doc_uri,
            document_root,
            true,
            document.draft(),
            &mut state,
            &mut known_resources,
            resolution_cache,
            &mut visited_local_refs,
        )?;
    }
    Ok(state.index)
}

pub(super) fn validate_custom_metaschemas(
    custom_metaschemas: &[String],
    known_resources: &KnownResources,
) -> Result<(), Error> {
    for schema_uri in custom_metaschemas {
        match uri::from_str(schema_uri) {
            Ok(mut meta_uri) => {
                meta_uri.set_fragment(None);
                if !known_resources.contains(&meta_uri) {
                    return Err(Error::unknown_specification(schema_uri));
                }
            }
            Err(_) => {
                return Err(Error::unknown_specification(schema_uri));
            }
        }
    }
    Ok(())
}

/// Crawl and retrieve until no external reference is pending, then inject referenced
/// meta-schemas and crawl them.
fn fetch_and_index<'a, J: HoldsValues>(
    state: &mut BuildState<'a, NodeOf<'a, J>>,
    documents: &mut ResourceStore<NodeOf<'a, J>>,
    known_resources: &mut KnownResources,
    resolution_cache: &mut UriCache,
    default_draft: Draft,
    retriever: &dyn Retrieve,
) -> Result<(), Error>
where
    NodeOf<'a, J>: DocumentNode<Json = J>,
{
    while state.has_pending_work() {
        flush_pending::<J>(state, documents, known_resources, resolution_cache)?;
        fetch_external_resources::<J>(state, documents, known_resources, default_draft, retriever)?;
    }

    finalize_index::<J>(state, documents, known_resources, resolution_cache)
}

/// Async [`fetch_and_index`]; each round retrieves its external resources with one `join_all`.
#[cfg(feature = "retrieve-async")]
async fn fetch_and_index_async<'a>(
    state: &mut BuildState<'a, &'a Value>,
    documents: &mut ResourceStore<&'a Value>,
    known_resources: &mut KnownResources,
    resolution_cache: &mut UriCache,
    default_draft: Draft,
    retriever: &dyn crate::AsyncRetrieve,
) -> Result<(), Error> {
    while state.has_pending_work() {
        flush_pending::<SerdeJson>(state, documents, known_resources, resolution_cache)?;
        fetch_external_resources_async(state, documents, known_resources, default_draft, retriever)
            .await?;
    }

    finalize_index::<SerdeJson>(state, documents, known_resources, resolution_cache)
}

/// Convert resources into stored documents, register them with the
/// index, and enqueue them as the starting set for BFS traversal.
///
/// `draft` replaces detection for `Value`, `&Value` and `Arc<Value>` inputs; a `Resource` keeps
/// its own draft. In an Open API document it applies to Schema Objects that declare none.
/// Resources are added to `known_resources` here so the retriever does not re-fetch them
/// during the BFS loop.
fn enqueue_resources<'a, J: HoldsValues>(
    pairs: impl IntoIterator<Item = (Uri<String>, PendingResource<'a>)>,
    nodes: impl IntoIterator<Item = (Uri<String>, NodeOf<'a, J>)>,
    documents: &mut ResourceStore<NodeOf<'a, J>>,
    known_resources: &mut KnownResources,
    state: &mut BuildState<'a, NodeOf<'a, J>>,
    draft: Option<Draft>,
) -> Result<(), Error> {
    let detect =
        |node: &NodeOf<'a, J>| draft.unwrap_or_else(|| Draft::default().detect_node::<J>(node));
    let openapi_draft =
        |document: &Value| draft.unwrap_or_else(|| openapi::default_draft(document));
    let pairs = pairs.into_iter().map(|(uri, resource)| {
        let mut openapi = None;
        let document = match resource {
            PendingResource::Value(value) => {
                let draft = draft.unwrap_or_else(|| Draft::default().detect(&value));
                StoredResource::owned(value, draft)
            }
            PendingResource::ValueRef(value) => {
                let node = J::value_node(value);
                StoredResource::borrowed(node.clone(), detect(&node))
            }
            PendingResource::SharedValue(value) => {
                let draft = draft.unwrap_or_else(|| Draft::default().detect(&value));
                StoredResource::shared(value, draft)
            }
            PendingResource::Resource(resource) => {
                let (draft, contents) = resource.into_inner();
                StoredResource::owned(contents, draft)
            }
            PendingResource::ResourceRef(contents, draft) => {
                StoredResource::borrowed(J::value_node(contents), draft)
            }
            PendingResource::OpenApi(document) => {
                let document = document.into_inner();
                openapi = Some(OpenApiInput::of(&document, None));
                let draft = openapi_draft(&document);
                StoredResource::owned(document, draft).into_openapi()
            }
            PendingResource::OpenApiRef(document) => {
                let document = document.into_inner();
                openapi = Some(OpenApiInput::of(document, Some(document)));
                StoredResource::borrowed(J::value_node(document), openapi_draft(document))
                    .into_openapi()
            }
            PendingResource::SharedOpenApi(document) => {
                let document = document.into_inner();
                openapi = Some(OpenApiInput::of(&document, None));
                let draft = openapi_draft(&document);
                StoredResource::shared(document, draft).into_openapi()
            }
        };
        (uri, document, openapi)
    });
    let nodes = nodes.into_iter().map(|(uri, node)| {
        let draft = detect(&node);
        (uri, StoredResource::borrowed(node, draft), None)
    });
    let mut added = Vec::new();
    // The error for the smallest URI is the one returned.
    let mut invalid: Option<(Arc<Uri<String>>, Error)> = None;
    let mut has_openapi = false;
    let mut has_self = false;
    for (uri, document, openapi) in pairs.collect::<Vec<_>>().into_iter().chain(nodes) {
        let key = Arc::new(uri);
        let draft = document.draft();
        let document = Arc::new(document);
        // The base URI of an Open API document.
        let (base_uri, borrowed) = if let Some(openapi) = openapi {
            has_openapi = true;
            match openapi
                .self_uri
                .as_deref()
                .map(|self_uri| uri::resolve_against(&key.borrow(), self_uri))
            {
                Some(Ok(base_uri)) if base_uri != *key => {
                    has_self = true;
                    (Some(Arc::new(base_uri)), openapi.borrowed)
                }
                Some(Ok(_)) | None => (Some(Arc::clone(&key)), openapi.borrowed),
                Some(Err(error)) => {
                    if invalid.as_ref().is_none_or(|(uri, _)| key < *uri) {
                        invalid = Some((key, error));
                    }
                    continue;
                }
            }
        } else {
            (None, None)
        };
        added.push(Added {
            key,
            draft,
            document,
            base_uri,
            borrowed,
        });
    }
    if let Some((_, error)) = invalid {
        return Err(error);
    }
    if has_self {
        settle_self_uris::<J>(&mut added)?;
    }
    if has_openapi {
        // Schema Objects of two documents may declare one `$id`, so they are indexed in the order
        // of their URIs.
        added.sort_unstable_by(|left, right| left.key.cmp(&right.key));
    }
    for Added {
        key,
        draft,
        document,
        base_uri,
        borrowed,
    } in added
    {
        documents.insert(Arc::clone(&key), Arc::clone(&document));
        known_resources.insert((*key).clone());

        if let Some(base_uri) = base_uri {
            // The document is not a schema: only its Schema Objects are crawled.
            state
                .index
                .register_openapi_document::<J>(&key, &document, &base_uri);
            if base_uri != key {
                known_resources.insert((*base_uri).clone());
                state
                    .index
                    .register_openapi_document::<J>(&base_uri, &document, &base_uri);
                documents.insert(Arc::clone(&base_uri), Arc::clone(&document));
            }
            if let Some(document_root) = borrowed {
                for schema in openapi::schema_objects::<Untracked>(document_root) {
                    state.queue.push_back(CrawlTask {
                        base_uri: Arc::clone(&base_uri),
                        document_root_uri: Arc::clone(&key),
                        draft: openapi::schema_draft::<SerdeJson>(draft, &schema.contents),
                        target: CrawlTarget::Borrowed(J::value_node(schema.contents)),
                    });
                }
            } else if let Some(document_root) = document.value() {
                for schema in openapi::schema_objects::<String>(document_root) {
                    state.queue.push_back(CrawlTask {
                        base_uri: Arc::clone(&base_uri),
                        document_root_uri: Arc::clone(&key),
                        draft: openapi::schema_draft::<SerdeJson>(draft, &schema.contents),
                        target: CrawlTarget::Pointer(schema.location),
                    });
                }
            }
            continue;
        }
        state.index.register_document::<J>(&key, &document);

        // Draft::Unknown means the resource declared a custom $schema; collect its URI
        // for post-build validation that a matching meta-schema was registered.
        if draft == Draft::Unknown {
            let meta = match document.value() {
                Some(value) => string_member::<SerdeJson>(&value, "$schema").map(Cow::into_owned),
                None => document
                    .borrowed_node()
                    .and_then(|node| string_member::<J>(node, "$schema"))
                    .map(Cow::into_owned),
            };
            if let Some(meta) = meta {
                state.custom_metaschemas.push(meta);
            }
        }

        state.queue.push_back(CrawlTask {
            base_uri: Arc::clone(&key),
            document_root_uri: key,
            target: CrawlTarget::Pointer(String::new()),
            draft,
        });
    }
    Ok(())
}

/// What an Open API document gives before it is stored.
struct OpenApiInput<'a> {
    /// Its `$self`.
    self_uri: Option<String>,
    /// The document, when borrowed from the caller.
    borrowed: Option<&'a Value>,
}

impl<'a> OpenApiInput<'a> {
    fn of(document: &Value, borrowed: Option<&'a Value>) -> Self {
        Self {
            self_uri: openapi::self_uri(document).map(str::to_owned),
            borrowed,
        }
    }
}

/// A resource added to the registry, before it is indexed.
struct Added<'a, N> {
    key: Arc<Uri<String>>,
    draft: Draft,
    document: Arc<StoredResource<N>>,
    /// The base URI of an Open API document, `None` for any other resource.
    base_uri: Option<Arc<Uri<String>>>,
    /// An Open API document borrowed from the caller.
    borrowed: Option<&'a Value>,
}

/// Give each Open API document added under several URIs one base URI at each, or an error when
/// its `$self` names a different resource. Resources are added in no particular order, so two of
/// them under one URI are not a choice between them.
///
/// One document may be added under several URIs: it is the same document by address. Added under
/// the URI its `$self` gives it too, it is based there, as a relative `$self` resolved once more
/// would name yet another URI.
fn settle_self_uris<'a, J: HoldsValues>(
    added: &mut [Added<'a, NodeOf<'a, J>>],
) -> Result<(), Error> {
    // Each `$self` with the document it names, by address.
    let self_named: AHashSet<_> = added
        .iter()
        .filter_map(|resource| {
            let base_uri = resource.base_uri.as_ref()?;
            (*base_uri != resource.key)
                .then(|| (Arc::clone(base_uri), resource.document.identity::<J>()))
        })
        .collect();
    for resource in added.iter_mut() {
        let named = (Arc::clone(&resource.key), resource.document.identity::<J>());
        if self_named.contains(&named) {
            resource.base_uri = Some(named.0);
        }
    }
    // The Open API document each URI names, by address, `None` for any other resource.
    let mut named: AHashMap<_, _> = added
        .iter()
        .map(|resource| {
            (
                &resource.key,
                resource
                    .base_uri
                    .is_some()
                    .then(|| resource.document.identity::<J>()),
            )
        })
        .collect();
    let mut duplicate: Option<&Arc<Uri<String>>> = None;
    for resource in added.iter() {
        let Some(base_uri) = resource
            .base_uri
            .as_ref()
            .filter(|base_uri| **base_uri != resource.key)
        else {
            continue;
        };
        let address = resource.document.identity::<J>();
        match named.get(base_uri) {
            Some(Some(other)) if *other == address => {}
            Some(_) => {
                if duplicate.is_none_or(|uri| base_uri < uri) {
                    duplicate = Some(base_uri);
                }
            }
            None => {
                named.insert(base_uri, Some(address));
            }
        }
    }
    match duplicate {
        Some(uri) => Err(Error::duplicate_uri(uri.as_str())),
        None => Ok(()),
    }
}

/// An error when an `$id` took the URI of an Open API document, which is crawled after every
/// document is registered.
fn reject_replaced_openapi_documents<'a, J: HoldsValues>(
    index: &Index<NodeOf<'a, J>>,
    documents: &ResourceStore<NodeOf<'a, J>>,
) -> Result<(), Error> {
    if index.openapi_documents.is_empty() {
        return Ok(());
    }
    let replaced = documents
        .iter()
        .filter(|(uri, document)| {
            let root = document.identity::<J>();
            document.is_openapi()
                && !index
                    .resources
                    .get(*uri)
                    .is_some_and(|resource| match resource {
                        IndexedResource::Borrowed { contents, .. } => {
                            identity::<J>(contents) == root
                        }
                        IndexedResource::Owned {
                            document: indexed,
                            pointer,
                            ..
                        } => pointer.segments.is_empty() && indexed.identity::<J>() == root,
                    })
        })
        .map(|(uri, _)| uri.as_str())
        .min();
    match replaced {
        Some(uri) => Err(Error::duplicate_uri(uri)),
        None => Ok(()),
    }
}

/// Local references seen in the Schema Objects of one Open API document, which share a base URI
/// and reference the same targets.
struct OpenApiLocalRefs<'a> {
    document_root_uri: Arc<Uri<String>>,
    visited: VisitedLocalRefs<'a>,
}

fn drain_queue<'a, J: HoldsValues>(
    state: &mut BuildState<'a, NodeOf<'a, J>>,
    documents: &ResourceStore<NodeOf<'a, J>>,
    known_resources: &mut KnownResources,
    resolution_cache: &mut UriCache,
) -> Result<(), Error> {
    let mut openapi_local_refs: Option<OpenApiLocalRefs<'_>> = None;
    while let Some(CrawlTask {
        base_uri: base,
        document_root_uri: root_uri,
        target,
        draft,
    }) = state.queue.pop_front()
    {
        let Some(document) = documents.get(&root_uri) else {
            continue;
        };
        let mut task_visited_local_refs;
        let visited_local_refs = if document.is_openapi() {
            let local_refs = openapi_local_refs.get_or_insert_with(|| OpenApiLocalRefs {
                document_root_uri: Arc::clone(&root_uri),
                visited: VisitedLocalRefs::new(),
            });
            // The key of a visited reference does not name its document.
            if local_refs.document_root_uri != root_uri {
                local_refs.document_root_uri = Arc::clone(&root_uri);
                local_refs.visited.clear();
            }
            &mut local_refs.visited
        } else {
            task_visited_local_refs = VisitedLocalRefs::new();
            &mut task_visited_local_refs
        };
        let pointer_path = match target {
            CrawlTarget::Pointer(pointer_path) => pointer_path,
            CrawlTarget::Borrowed(subschema) => {
                mark_schema_object_visited::<J>(
                    &base,
                    &subschema,
                    draft,
                    &mut state.crawl,
                    resolution_cache,
                )?;
                crawl_borrowed_at::<J>(
                    base,
                    &root_uri,
                    subschema,
                    false,
                    draft,
                    state,
                    known_resources,
                    resolution_cache,
                    visited_local_refs,
                )?;
                continue;
            }
        };
        if let Some(document_root) = document.borrowed_node() {
            let Some(subschema) = pointer_node::<J>(document_root.clone(), &pointer_path) else {
                continue;
            };
            crawl_borrowed_at::<J>(
                base,
                &root_uri,
                subschema,
                pointer_path.is_empty(),
                draft,
                state,
                known_resources,
                resolution_cache,
                visited_local_refs,
            )?;
            continue;
        }
        crawl_owned_at(
            base,
            &root_uri,
            document,
            &pointer_path,
            draft,
            state,
            known_resources,
            resolution_cache,
            visited_local_refs,
        )?;
    }
    Ok(())
}

fn flush_pending<'a, J: HoldsValues>(
    state: &mut BuildState<'a, NodeOf<'a, J>>,
    documents: &ResourceStore<NodeOf<'a, J>>,
    known_resources: &mut KnownResources,
    resolution_cache: &mut UriCache,
) -> Result<(), Error>
where
    NodeOf<'a, J>: DocumentNode<Json = J>,
{
    let mut visited_local_refs = VisitedLocalRefs::new();
    let baseline = state.baseline;
    drain_queue::<J>(state, documents, known_resources, resolution_cache)?;
    loop {
        process_deferred_refs::<J>(
            state,
            documents,
            baseline,
            resolution_cache,
            &mut visited_local_refs,
        )?;
        if !activate_referenced_branches::<J>(state, resolution_cache)? {
            break;
        }
    }
    Ok(())
}

/// Scan explicitly referenced schemas that the root crawl only indexed.
fn activate_referenced_branches<'a, J: HoldsValues>(
    state: &mut BuildState<'a, NodeOf<'a, J>>,
    resolution_cache: &mut UriCache,
) -> Result<bool, Error>
where
    NodeOf<'a, J>: DocumentNode<Json = J>,
{
    if state.crawl.targets.is_empty() {
        return Ok(false);
    }
    let Some(mut ignored) = state.crawl.ignored.take() else {
        return Ok(false);
    };
    let pending = std::mem::take(&mut state.crawl.targets);
    let registry: Registry<'_, NodeOf<'a, J>> = Registry {
        baseline: None,
        resolution_cache: UriCache::new().into_shared(),
        known_resources: KnownResources::new(),
        has_openapi_documents: !state.index.openapi_documents.is_empty(),
        index: std::mem::take(&mut state.index),
    };
    let mut unresolved = Vec::new();
    let result = (|| {
        let mut activated = false;
        let mut visited = VisitedLocalRefs::new();
        for target in pending {
            if ignored.looked_up_targets.contains(&target) {
                continue;
            }
            let mut base = (*target).clone();
            base.set_fragment(None);
            let resolver = registry.resolver(base);
            let Ok(resolved) = resolver.lookup(target.as_str()) else {
                // An external document may still be waiting to be retrieved and indexed.
                unresolved.push(target);
                continue;
            };
            ignored.looked_up_targets.insert(target);
            let (contents, resolver, draft) = resolved.into_inner();
            let Some(schema) = identity::<J>(&contents) else {
                continue;
            };
            let Some(doc_key) = ignored.owners.get(&schema).cloned() else {
                continue;
            };
            let base = resolver.base_uri();
            let base = resolution_cache.resolve_against(&base.borrow(), base.as_str())?;
            if state
                .crawl
                .visited_schemas
                .contains(&visited_schema_context(&base, draft, schema))
            {
                continue;
            }
            // The root crawl scans schemas under a URN base, so their activation does too.
            record_refs_recursive::<J>(
                &base,
                &contents,
                &mut state.crawl,
                resolution_cache,
                draft,
                &doc_key,
                &mut visited,
                false,
            )?;
            activated = true;
        }
        Ok(activated)
    })();
    state.index = registry.index;
    state.crawl.ignored = Some(ignored);
    state.crawl.targets.append(&mut unresolved);
    result
}

/// Process deferred local-ref targets collected during the main traversal.
///
/// Runs after `drain_queue`: targets the root crawl already walked (`is_crawled_path`, e.g.
/// `#/definitions/Foo`) are skipped, others (e.g. `#/components/schemas/Foo`) are walked here.
/// Targets found while walking are processed until none remain.
fn process_deferred_refs<'d, 'a: 'd, J: HoldsValues>(
    state: &mut BuildState<'a, NodeOf<'a, J>>,
    documents: &'d ResourceStore<NodeOf<'a, J>>,
    baseline: Option<&'a Registry<'a>>,
    resolution_cache: &mut UriCache,
    visited_local_refs: &mut VisitedLocalRefs<'d>,
) -> Result<(), Error>
where
    NodeOf<'a, J>: DocumentNode<Json = J>,
{
    while !state.crawl.deferred_refs.is_empty() {
        let batch = std::mem::take(&mut state.crawl.deferred_refs);
        for PendingLocalRef {
            document_root_uri: doc_key,
            pointer: pointer_path,
        } in batch
        {
            let baseline_base;
            let (root, document_draft, openapi_base) = if let Some(document) =
                documents.get(&doc_key)
            {
                (
                    document.root(),
                    document.draft(),
                    document
                        .is_openapi()
                        .then(|| state.index.openapi_bases.get(&doc_key).unwrap_or(&doc_key)),
                )
            } else if let Some(resource) =
                baseline.and_then(|baseline| baseline.resource_by_uri(&doc_key))
            {
                baseline_base = match baseline.and_then(|baseline| baseline.openapi_base(&doc_key))
                {
                    Some(base) => Some(resolution_cache.resolve_against(&doc_key.borrow(), base)?),
                    None => None,
                };
                let contents: &'d Value = resource.contents();
                let is_openapi =
                    baseline.is_some_and(|baseline| baseline.is_openapi_document(&contents));
                (
                    J::value_node(contents),
                    resource.draft(),
                    is_openapi.then(|| baseline_base.as_ref().unwrap_or(&doc_key)),
                )
            } else {
                continue;
            };
            // A target under subschema keywords only (e.g. `#/definitions/Foo`) was walked by
            // the crawl of the document root, which already recorded its references.
            if openapi_base.is_none() && is_crawled_path::<J>(&root, document_draft, &pointer_path)
            {
                continue;
            }
            let Some(DeferredTarget {
                base: effective_base_uri,
                draft,
                contents,
            }) = resolve_deferred_target::<J>(
                &doc_key,
                root,
                &pointer_path,
                document_draft,
                openapi_base,
                resolution_cache,
            )?
            else {
                continue;
            };
            record_refs_recursive::<J>(
                &effective_base_uri,
                &contents,
                &mut state.crawl,
                resolution_cache,
                draft,
                &doc_key,
                visited_local_refs,
                true,
            )?;
        }
    }
    Ok(())
}

/// Inject meta-schemas if referenced, then run a final queue pass to index them.
fn finalize_index<'a, J: HoldsValues>(
    state: &mut BuildState<'a, NodeOf<'a, J>>,
    documents: &mut ResourceStore<NodeOf<'a, J>>,
    known_resources: &mut KnownResources,
    resolution_cache: &mut UriCache,
) -> Result<(), Error>
where
    NodeOf<'a, J>: DocumentNode<Json = J>,
{
    inject_metaschemas::<J>(documents, known_resources, state)?;

    if !state.queue.is_empty() {
        let mut visited_local_refs = VisitedLocalRefs::new();
        let baseline = state.baseline;
        drain_queue::<J>(state, documents, known_resources, resolution_cache)?;
        process_deferred_refs::<J>(
            state,
            documents,
            baseline,
            resolution_cache,
            &mut visited_local_refs,
        )?;
    }

    Ok(())
}

/// Fetch all pending external resources synchronously and enqueue the results.
fn fetch_external_resources<'a, J: HoldsValues>(
    state: &mut BuildState<'a, NodeOf<'a, J>>,
    documents: &mut ResourceStore<NodeOf<'a, J>>,
    known_resources: &mut KnownResources,
    default_draft: Draft,
    retriever: &dyn Retrieve,
) -> Result<(), Error> {
    let external = std::mem::take(&mut state.crawl.external);
    for (original, uri, kind) in external {
        let mut fragmentless = uri.clone();
        fragmentless.set_fragment(None);
        if !known_resources.contains(&fragmentless) {
            let retrieved = match retriever.retrieve(&fragmentless) {
                Ok(retrieved) => retrieved,
                Err(error) => {
                    handle_retrieve_error(&uri, &original, &fragmentless, error, kind)?;
                    continue;
                }
            };
            let (key, draft) = store_retrieved::<J>(
                retrieved,
                fragmentless,
                default_draft,
                documents,
                known_resources,
                &mut state.index,
                &mut state.custom_metaschemas,
            );
            enqueue_fragment_entry(&uri, &key, default_draft, documents, &mut state.queue);
            state.queue.push_back(CrawlTask {
                base_uri: Arc::clone(&key),
                document_root_uri: key,
                target: CrawlTarget::Pointer(String::new()),
                draft,
            });
        } else if kind == ReferenceKind::DollarRef {
            defer_known_target(uri, fragmentless, documents, &mut state.crawl);
        }
    }
    Ok(())
}

/// Defer the walk of the JSON Pointer target of `uri`, a reference into a document that needs no
/// retrieval: a target no keyword leads to was not walked with its document.
fn defer_known_target<N>(
    uri: Uri<String>,
    fragmentless: Uri<String>,
    documents: &ResourceStore<N>,
    crawl: &mut CrawlState,
) {
    let Some(fragment) = uri.fragment() else {
        return;
    };
    if !fragment.as_str().starts_with('/') {
        return;
    }
    let Ok(pointer) = percent_decode_str(fragment.as_str()).decode_utf8() else {
        return;
    };
    let pointer = pointer.into_owned();
    if !crawl.known_targets.insert(uri) {
        return;
    }
    let document_root_uri = match documents.get_key_value(&fragmentless) {
        Some((key, _)) => Arc::clone(key),
        None => Arc::new(fragmentless),
    };
    crawl.deferred_refs.push(PendingLocalRef {
        document_root_uri,
        pointer,
    });
}

/// Fetch all pending external resources concurrently and enqueue the results.
/// Groups requests by fragment-less URI and issues them in one `join_all` batch.
#[cfg(feature = "retrieve-async")]
async fn fetch_external_resources_async<'a>(
    state: &mut BuildState<'a, &'a Value>,
    documents: &mut ResourceStore<&'a Value>,
    known_resources: &mut KnownResources,
    default_draft: Draft,
    retriever: &dyn crate::AsyncRetrieve,
) -> Result<(), Error> {
    type ExternalRefsByBase = AHashMap<Uri<String>, Vec<(String, Uri<String>, ReferenceKind)>>;

    if state.crawl.external.is_empty() {
        return Ok(());
    }

    let mut grouped = ExternalRefsByBase::new();
    let external = std::mem::take(&mut state.crawl.external);
    for (original, uri, kind) in external {
        let mut fragmentless = uri.clone();
        fragmentless.set_fragment(None);
        if !known_resources.contains(&fragmentless) {
            grouped
                .entry(fragmentless)
                .or_default()
                .push((original, uri, kind));
        } else if kind == ReferenceKind::DollarRef {
            defer_known_target(uri, fragmentless, documents, &mut state.crawl);
        }
    }

    // Use grouped.keys() for futures (borrows) then grouped.into_iter() for results (consumes).
    // The map is not mutated between the two iterations, so zip order is stable.
    let results = futures::future::join_all(grouped.keys().map(|u| retriever.retrieve(u))).await;

    for ((fragmentless, refs), result) in grouped.into_iter().zip(results) {
        let retrieved = match result {
            Ok(retrieved) => retrieved,
            Err(error) => {
                if let Some((original, uri, kind)) = refs.into_iter().next() {
                    handle_retrieve_error(&uri, &original, &fragmentless, error, kind)?;
                }
                continue;
            }
        };
        let (key, draft) = store_retrieved::<SerdeJson>(
            retrieved,
            fragmentless,
            default_draft,
            documents,
            known_resources,
            &mut state.index,
            &mut state.custom_metaschemas,
        );
        for (_, uri, _) in &refs {
            enqueue_fragment_entry(uri, &key, default_draft, documents, &mut state.queue);
        }
        state.queue.push_back(CrawlTask {
            base_uri: Arc::clone(&key),
            document_root_uri: key,
            target: CrawlTarget::Pointer(String::new()),
            draft,
        });
    }
    Ok(())
}

// Recursion depth at which the crawl stops descending and defers the remaining subtree to a heap
// work-list. Real schemas nest far shallower, so the list stays empty and the crawl runs as plain
// recursion; only pathologically deep documents pay for the iterative fallback that avoids a
// stack overflow.
const RECURSION_DEPTH_CAP: usize = 128;

struct DeferredBorrowed<'v, J: Json> {
    in_ignored_branch: bool,
    base: Arc<Uri<String>>,
    subschema: NodeOf<'v, J>,
    draft: Draft,
}

// Traversal state shared across the borrowed crawl, bundled so the hot recursive call stays small.
struct BorrowedCrawl<'v, 'd, 'a, 'b, J: Json> {
    document_root_uri: &'a Arc<Uri<String>>,
    state: &'a mut BuildState<'b, NodeOf<'v, J>>,
    known_resources: &'a mut KnownResources,
    resolution_cache: &'a mut UriCache,
    visited_local_refs: &'a mut VisitedLocalRefs<'d>,
    deferred: Vec<DeferredBorrowed<'v, J>>,
}

fn crawl_borrowed_at<'r: 'd, 'd, J: HoldsValues>(
    current_base_uri: Arc<Uri<String>>,
    document_root_uri: &Arc<Uri<String>>,
    subschema: NodeOf<'r, J>,
    is_document_root: bool,
    draft: Draft,
    state: &mut BuildState<'_, NodeOf<'r, J>>,
    known_resources: &mut KnownResources,
    resolution_cache: &mut UriCache,
    visited: &mut VisitedLocalRefs<'d>,
) -> Result<(), Error> {
    let mut crawl = BorrowedCrawl {
        document_root_uri,
        state,
        known_resources,
        resolution_cache,
        visited_local_refs: visited,
        deferred: Vec::new(),
    };
    crawl_schema::<J>(
        &mut crawl,
        current_base_uri,
        subschema,
        draft,
        is_document_root,
        0,
    )?;
    while let Some(DeferredBorrowed {
        in_ignored_branch,
        base,
        subschema,
        draft,
    }) = crawl.deferred.pop()
    {
        crawl.state.crawl.ignored_depth = u32::from(in_ignored_branch);
        crawl_schema::<J>(&mut crawl, base, subschema, draft, false, 0)?;
        crawl.state.crawl.ignored_depth = 0;
    }
    Ok(())
}

// By value, as every entry point taking a node.
#[allow(clippy::needless_pass_by_value)]
fn crawl_schema<'v: 'd, 'd, J: HoldsValues>(
    crawl: &mut BorrowedCrawl<'v, 'd, '_, '_, J>,
    mut base: Arc<Uri<String>>,
    subschema: NodeOf<'v, J>,
    draft: Draft,
    is_document_root: bool,
    depth: usize,
) -> Result<(), Error> {
    let Some(object) = subschema.as_object() else {
        return Ok(());
    };
    let (draft, analysis) = analyze_child::<J>(draft, &object, depth != 0);
    if analysis.meta_schema.is_some() {
        index_nested_dialect::<J, _>(
            &subschema,
            draft,
            &analysis,
            is_document_root,
            &mut crawl.state.index,
        );
    }

    if let Some(id) = &analysis.id {
        let ResolvedId {
            base: new_base,
            uri_changed,
        } = resolve_subresource_id(&base, id, crawl.known_resources, crawl.resolution_cache)?;
        base = new_base;
        if !(is_document_root && base.as_ref() == crawl.document_root_uri.as_ref()) {
            crawl.state.index.register_borrowed_subresource::<J>(
                &base,
                draft,
                uri_changed,
                subschema.clone(),
            );
        }
    } else if analysis.has_anchor && !is_document_root {
        crawl.state.index.register_borrowed_subresource::<J>(
            &base,
            draft,
            false,
            subschema.clone(),
        );
    }

    if crawl.state.crawl.ignored_depth == 0 {
        if analysis.dollar_ref.is_some() || analysis.meta_schema.is_some() {
            record_refs(
                &base,
                analysis.dollar_ref,
                analysis.meta_schema,
                &mut crawl.state.crawl,
                crawl.resolution_cache,
                draft,
                crawl.document_root_uri,
                crawl.visited_local_refs,
            )?;
        }
    } else {
        if let Some(schema) = identity::<J>(&subschema) {
            crawl
                .state
                .crawl
                .record_ignored(schema, crawl.document_root_uri);
        }
        if analysis.has_anchor {
            record_dynamic_anchor_target::<J>(
                &mut crawl.state.crawl,
                crawl.resolution_cache,
                &base,
                &subschema,
                draft,
            );
        }
    }

    if crawl.state.crawl.skip_ignored_conditionals {
        draft.walk_children::<J>(&object, &mut |key, _sub, child, child_draft| {
            let ignored = spec::is_ignored_conditional_branch::<J>(&subschema, key);
            crawl.state.crawl.ignored_depth += u32::from(ignored);
            let result = if depth + 1 >= RECURSION_DEPTH_CAP {
                let draft = child_draft.detect_node::<J>(&child);
                crawl.deferred.push(DeferredBorrowed {
                    in_ignored_branch: crawl.state.crawl.ignored_depth > 0,
                    base: Arc::clone(&base),
                    subschema: child,
                    draft,
                });
                Ok(())
            } else {
                crawl_schema::<J>(
                    crawl,
                    Arc::clone(&base),
                    child,
                    child_draft,
                    false,
                    depth + 1,
                )
            };
            crawl.state.crawl.ignored_depth -= u32::from(ignored);
            result
        })
    } else {
        draft.walk_children::<J>(&object, &mut |_key, _sub, child, child_draft| {
            if depth + 1 >= RECURSION_DEPTH_CAP {
                let draft = child_draft.detect_node::<J>(&child);
                crawl.deferred.push(DeferredBorrowed {
                    in_ignored_branch: false,
                    base: Arc::clone(&base),
                    subschema: child,
                    draft,
                });
                Ok(())
            } else {
                crawl_schema::<J>(
                    crawl,
                    Arc::clone(&base),
                    child,
                    child_draft,
                    false,
                    depth + 1,
                )
            }
        })
    }
}

struct DeferredOwned<'doc> {
    in_ignored_branch: bool,
    base: Arc<Uri<String>>,
    subschema: &'doc Value,
    draft: Draft,
    pointer: ParsedPointer,
}

fn crawl_owned_at<'doc, N>(
    current_base_uri: Arc<Uri<String>>,
    document_root_uri: &Arc<Uri<String>>,
    document: &'doc Arc<StoredResource<N>>,
    pointer_path: &str,
    draft: Draft,
    state: &mut BuildState<'_, N>,
    known_resources: &mut KnownResources,
    resolution_cache: &mut UriCache,
    visited_local_refs: &mut VisitedLocalRefs<'doc>,
) -> Result<(), Error> {
    let document_root = document
        .value()
        .expect("a document the registry does not borrow is a value");
    let Some(subschema) = pointer(document_root, pointer_path) else {
        return Ok(());
    };
    if document.is_openapi() {
        mark_schema_object_visited::<SerdeJson>(
            &current_base_uri,
            &subschema,
            draft,
            &mut state.crawl,
            resolution_cache,
        )?;
    }
    let root_pointer = ParsedPointer::from_json_pointer(pointer_path).unwrap_or_default();
    let mut deferred = Vec::new();

    crawl_owned_schema(
        current_base_uri,
        subschema,
        draft,
        pointer_path.is_empty(),
        &root_pointer.segments,
        &JsonPointerNode::new(),
        0,
        &mut deferred,
        document_root_uri,
        document,
        state,
        known_resources,
        resolution_cache,
        visited_local_refs,
    )?;

    while let Some(DeferredOwned {
        in_ignored_branch,
        base,
        subschema,
        draft,
        pointer,
    }) = deferred.pop()
    {
        state.crawl.ignored_depth = u32::from(in_ignored_branch);
        crawl_owned_schema(
            base,
            subschema,
            draft,
            false,
            &pointer.segments,
            &JsonPointerNode::new(),
            0,
            &mut deferred,
            document_root_uri,
            document,
            state,
            known_resources,
            resolution_cache,
            visited_local_refs,
        )?;
        state.crawl.ignored_depth = 0;
    }
    Ok(())
}

// Absolute pointer of a node = the owned `prefix` (empty at a document root, the deferred
// subtree's root pointer otherwise) followed by `relative`, the bounded pointer walked since.
fn absolute_pointer(
    prefix: &[ParsedPointerSegment],
    relative: &JsonPointerNode<'_, '_>,
) -> ParsedPointer {
    let mut pointer = ParsedPointer::from_pointer_node(relative);
    if prefix.is_empty() {
        return pointer;
    }
    let mut segments = Vec::with_capacity(prefix.len() + pointer.segments.len());
    segments.extend(prefix.iter().cloned());
    segments.append(&mut pointer.segments);
    ParsedPointer { segments }
}

#[allow(clippy::too_many_arguments)]
fn crawl_owned_schema<'doc, N>(
    mut base: Arc<Uri<String>>,
    subschema: &'doc Value,
    draft: Draft,
    is_document_root: bool,
    base_pointer: &[ParsedPointerSegment],
    path: &JsonPointerNode<'_, '_>,
    depth: usize,
    deferred: &mut Vec<DeferredOwned<'doc>>,
    document_root_uri: &Arc<Uri<String>>,
    document: &Arc<StoredResource<N>>,
    state: &mut BuildState<'_, N>,
    known_resources: &mut KnownResources,
    resolution_cache: &mut UriCache,
    visited_local_refs: &mut VisitedLocalRefs<'doc>,
) -> Result<(), Error> {
    let Some(object) = subschema.as_object() else {
        return Ok(());
    };
    let (draft, analysis) = analyze_child::<SerdeJson>(draft, &object, depth != 0);
    if analysis.meta_schema.is_some() {
        index_nested_dialect::<SerdeJson, _>(
            &subschema,
            draft,
            &analysis,
            is_document_root,
            &mut state.index,
        );
    }

    if let Some(id) = &analysis.id {
        let ResolvedId {
            base: new_base,
            uri_changed,
        } = resolve_subresource_id(&base, id, known_resources, resolution_cache)?;
        base = new_base;
        if !(is_document_root && base.as_ref() == document_root_uri.as_ref())
            && (uri_changed || analysis.has_anchor)
        {
            let pointer = absolute_pointer(base_pointer, path);
            state.index.register_owned_subresource(
                &base,
                document,
                &pointer,
                draft,
                uri_changed,
                subschema,
            );
        }
    } else if analysis.has_anchor && !is_document_root {
        let pointer = absolute_pointer(base_pointer, path);
        state
            .index
            .register_owned_subresource(&base, document, &pointer, draft, false, subschema);
    }

    if state.crawl.ignored_depth == 0 {
        if analysis.dollar_ref.is_some() || analysis.meta_schema.is_some() {
            record_refs(
                &base,
                analysis.dollar_ref,
                analysis.meta_schema,
                &mut state.crawl,
                resolution_cache,
                draft,
                document_root_uri,
                visited_local_refs,
            )?;
        }
    } else {
        if let Some(schema) = value_identity(subschema) {
            state.crawl.record_ignored(schema, document_root_uri);
        }
        if analysis.has_anchor {
            record_dynamic_anchor_target::<SerdeJson>(
                &mut state.crawl,
                resolution_cache,
                &base,
                &subschema,
                draft,
            );
        }
    }

    if state.crawl.skip_ignored_conditionals {
        draft.walk_children::<SerdeJson>(&object, &mut |key, sub, child_value, child_draft| {
            let ignored = spec::is_ignored_conditional_branch::<SerdeJson>(&subschema, key);
            state.crawl.ignored_depth += u32::from(ignored);
            let result = with_owned_child_path(path, key, sub.as_ref(), |child_path| {
                if depth + 1 >= RECURSION_DEPTH_CAP {
                    deferred.push(DeferredOwned {
                        in_ignored_branch: state.crawl.ignored_depth > 0,
                        base: Arc::clone(&base),
                        subschema: child_value,
                        draft: child_draft.detect(child_value),
                        pointer: absolute_pointer(base_pointer, child_path),
                    });
                    Ok(())
                } else {
                    crawl_owned_schema(
                        Arc::clone(&base),
                        child_value,
                        child_draft,
                        false,
                        base_pointer,
                        child_path,
                        depth + 1,
                        deferred,
                        document_root_uri,
                        document,
                        state,
                        known_resources,
                        resolution_cache,
                        visited_local_refs,
                    )
                }
            });
            state.crawl.ignored_depth -= u32::from(ignored);
            result
        })
    } else {
        draft.walk_children::<SerdeJson>(&object, &mut |key, sub, child_value, child_draft| {
            with_owned_child_path(path, key, sub.as_ref(), |child_path| {
                if depth + 1 >= RECURSION_DEPTH_CAP {
                    deferred.push(DeferredOwned {
                        in_ignored_branch: false,
                        base: Arc::clone(&base),
                        subschema: child_value,
                        draft: child_draft.detect(child_value),
                        pointer: absolute_pointer(base_pointer, child_path),
                    });
                    Ok(())
                } else {
                    crawl_owned_schema(
                        Arc::clone(&base),
                        child_value,
                        child_draft,
                        false,
                        base_pointer,
                        child_path,
                        depth + 1,
                        deferred,
                        document_root_uri,
                        document,
                        state,
                        known_resources,
                        resolution_cache,
                        visited_local_refs,
                    )
                }
            })
        })
    }
}

/// Index the subschemas below `subschema`, which declares `$schema`, under that `$schema` when
/// their resource root does not decide their vocabularies: `subschema` has no id, or its
/// `$schema` names a custom meta-schema, whose vocabularies an embedded resource without a
/// `$schema` also takes. A subschema below with a `$schema` of its own starts its own scope.
#[cold]
fn index_nested_dialect<J: Json, N>(
    subschema: &NodeOf<'_, J>,
    draft: Draft,
    analysis: &ObjectAnalysis<'_>,
    is_document_root: bool,
    index: &mut Index<N>,
) {
    let Some(meta_schema) = &analysis.meta_schema else {
        return;
    };
    if (is_document_root || analysis.id.is_some())
        && Draft::from_schema_uri(meta_schema) != Draft::Unknown
    {
        return;
    }
    let dialect: Arc<str> = Arc::from(&**meta_schema);
    let mut pending = Vec::new();
    push_subresources::<J>(draft, subschema, &mut pending);
    while let Some(child) = pending.pop() {
        if member::<J>(&child, "$schema").is_some() {
            continue;
        }
        if let Some(schema) = identity::<J>(&child) {
            index.nested_dialects.insert(schema, Arc::clone(&dialect));
        }
        push_subresources::<J>(draft, &child, &mut pending);
    }
}

fn push_subresources<'a, J: Json>(
    draft: Draft,
    node: &NodeOf<'a, J>,
    out: &mut Vec<NodeOf<'a, J>>,
) {
    if let Some(object) = node.as_object() {
        let _ = draft.walk_children::<J>(&object, &mut |_, _, child, _| {
            out.push(child);
            Ok(())
        });
    }
}

// Children arrive with their parent's draft; a child's own `$schema` switches it. Entry nodes
// (depth 0) already carry the draft their caller settled on, which may be a forced override.
#[inline]
fn analyze_child<'a, J: Json>(
    draft: Draft,
    object: &ObjectOf<'a, J>,
    inherited: bool,
) -> (Draft, ObjectAnalysis<'a>) {
    let analysis = draft.analyze_object::<J>(object);
    if inherited {
        if let Some(meta_schema) = &analysis.meta_schema {
            let own = Draft::from_schema_uri(meta_schema);
            if own != draft {
                return (own, own.analyze_object::<J>(object));
            }
        }
    }
    (draft, analysis)
}

fn with_owned_child_path<R>(
    path: &JsonPointerNode<'_, '_>,
    key: &str,
    sub: Option<&JsonPointerSegment<'_>>,
    f: impl FnOnce(&JsonPointerNode<'_, '_>) -> R,
) -> R {
    let first = path.push(key);
    match sub {
        Some(JsonPointerSegment::Key(k)) => {
            let second = first.push(k.as_ref());
            f(&second)
        }
        Some(JsonPointerSegment::Index(i)) => {
            let second = first.push(*i);
            f(&second)
        }
        None => f(&first),
    }
}

fn record_refs<'doc>(
    base: &Arc<Uri<String>>,
    dollar_ref: Option<Cow<'doc, str>>,
    meta_schema: Option<Cow<'doc, str>>,
    crawl: &mut CrawlState,
    resolution_cache: &mut UriCache,
    draft: Draft,
    doc_key: &Arc<Uri<String>>,
    visited: &mut VisitedLocalRefs<'doc>,
) -> Result<(), Error> {
    let meta_schema =
        meta_schema.filter(|_| draft == Draft::Unknown || crawl.retrieve_known_draft_meta_schemas);
    for (reference, key) in [(dollar_ref, "$ref"), (meta_schema, "$schema")] {
        let Some(reference) = reference else {
            continue;
        };
        // A bundled meta-schema references only the meta-schemas of its own draft
        if base.as_str().starts_with("https://json-schema.org/draft/") {
            if let Some(draft) = bundled_meta_schema_draft(doc_key.as_str()) {
                crawl.referenced_meta_schema_drafts.insert(draft);
                continue;
            }
        }
        let is_local = reference.starts_with('#');
        if key == "$schema"
            && (reference.starts_with("https://json-schema.org/draft/")
                || reference.starts_with("http://json-schema.org/draft-"))
        {
            continue;
        }
        if is_local {
            if reference.len() > 1 && record_local_ref_visit(visited, base, reference.clone()) {
                if crawl.skip_ignored_conditionals {
                    record_local_target(crawl, resolution_cache, base, &reference);
                }
                if let Ok(pointer) =
                    percent_decode_str(reference.trim_start_matches('#')).decode_utf8()
                {
                    crawl.deferred_refs.push(PendingLocalRef {
                        document_root_uri: Arc::clone(doc_key),
                        pointer: pointer.into_owned(),
                    });
                }
            }
            continue;
        }
        // Bundled meta-schemas are injected after the crawl, whatever draft names them. An
        // absolute reference names one without resolution.
        if let Some(draft) = bundled_meta_schema_draft(&reference) {
            crawl.referenced_meta_schema_drafts.insert(draft);
            continue;
        }
        let resolved = resolution_cache.resolve_against(&base.borrow(), &reference)?;
        if let Some(draft) = bundled_meta_schema_draft(resolved.as_str()) {
            crawl.referenced_meta_schema_drafts.insert(draft);
            continue;
        }
        if crawl.skip_ignored_conditionals {
            crawl.targets.push(Arc::clone(&resolved));
        }
        let resolved = (*resolved).clone();

        let kind = if key == "$schema" {
            ReferenceKind::DollarSchema
        } else {
            ReferenceKind::DollarRef
        };
        crawl
            .external
            .insert((reference.into_owned(), resolved, kind));
    }
    Ok(())
}

/// Record a reference if it can reach an ignored `then` or `else`: anything but a JSON Pointer
/// that passes through neither keyword.
#[inline(never)]
fn record_local_target(
    crawl: &mut CrawlState,
    resolution_cache: &mut UriCache,
    base: &Arc<Uri<String>>,
    reference: &str,
) {
    let reachable = match reference.strip_prefix("#/") {
        Some(pointer) => {
            pointer.contains("then") || pointer.contains("else") || pointer.contains('%')
        }
        None => reference.len() > 1,
    };
    if reachable {
        if let Ok(uri) = resolution_cache.resolve_against(&base.borrow(), reference) {
            crawl.targets.push(uri);
        }
    }
}

/// Record a `$dynamicAnchor` in an ignored `then` or `else` as a reference target: dynamic
/// scope can reach it without a reference naming it.
#[cold]
fn record_dynamic_anchor_target<J: Json>(
    crawl: &mut CrawlState,
    resolution_cache: &mut UriCache,
    base: &Arc<Uri<String>>,
    schema: &NodeOf<'_, J>,
    draft: Draft,
) {
    if !matches!(draft, Draft::Draft202012 | Draft::Unknown) {
        return;
    }
    if let Some(anchor) = string_member::<J>(schema, "$dynamicAnchor") {
        if let Ok(uri) = resolution_cache.resolve_against(&base.borrow(), format!("#{anchor}")) {
            crawl.targets.push(uri);
        }
    }
}

fn record_refs_from_object<'doc, J: Json>(
    base: &Arc<Uri<String>>,
    contents: &NodeOf<'doc, J>,
    crawl: &mut CrawlState,
    resolution_cache: &mut UriCache,
    draft: Draft,
    doc_key: &Arc<Uri<String>>,
    visited: &mut VisitedLocalRefs<'doc>,
    skip_urn_bases: bool,
) -> Result<(), Error> {
    if skip_urn_bases && base.scheme().as_str() == "urn" {
        return Ok(());
    }
    if let Some(object) = contents.as_object() {
        let dollar_ref = object.member("$ref").and_then(|value| value.as_string());
        let meta_schema = object.member("$schema").and_then(|value| value.as_string());
        if dollar_ref.is_some() || meta_schema.is_some() {
            record_refs(
                base,
                dollar_ref,
                meta_schema,
                crawl,
                resolution_cache,
                draft,
                doc_key,
                visited,
            )?;
        }
    }
    Ok(())
}

struct DeferredRefs<'doc, J: Json> {
    base: Arc<Uri<String>>,
    contents: NodeOf<'doc, J>,
    draft: Draft,
}

fn record_refs_recursive<'doc, J: Json>(
    base: &Arc<Uri<String>>,
    contents: &NodeOf<'doc, J>,
    crawl: &mut CrawlState,
    resolution_cache: &mut UriCache,
    draft: Draft,
    doc_key: &Arc<Uri<String>>,
    visited_refs: &mut VisitedLocalRefs<'doc>,
    skip_urn_bases: bool,
) -> Result<(), Error> {
    let mut deferred = Vec::new();
    record_refs_in_schema::<J>(
        base,
        contents,
        crawl,
        resolution_cache,
        draft,
        doc_key,
        visited_refs,
        skip_urn_bases,
        0,
        &mut deferred,
    )?;
    while let Some(DeferredRefs {
        base,
        contents,
        draft,
    }) = deferred.pop()
    {
        record_refs_in_schema::<J>(
            &base,
            &contents,
            crawl,
            resolution_cache,
            draft,
            doc_key,
            visited_refs,
            skip_urn_bases,
            0,
            &mut deferred,
        )?;
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn record_refs_in_schema<'doc, J: Json>(
    base: &Arc<Uri<String>>,
    contents: &NodeOf<'doc, J>,
    crawl: &mut CrawlState,
    resolution_cache: &mut UriCache,
    draft: Draft,
    doc_key: &Arc<Uri<String>>,
    visited_refs: &mut VisitedLocalRefs<'doc>,
    skip_urn_bases: bool,
    depth: usize,
    deferred: &mut Vec<DeferredRefs<'doc, J>>,
) -> Result<(), Error> {
    // A scalar schema holds no references.
    let Some(schema) = identity::<J>(contents) else {
        return Ok(());
    };
    if !crawl
        .visited_schemas
        .insert(visited_schema_context(base, draft, schema))
    {
        return Ok(());
    }

    record_refs_from_object::<J>(
        base,
        contents,
        crawl,
        resolution_cache,
        draft,
        doc_key,
        visited_refs,
        skip_urn_bases,
    )?;

    let Some(object) = contents.as_object() else {
        return Ok(());
    };
    draft.walk_children::<J>(&object, &mut |key, _sub, child, child_draft| {
        if crawl.skip_ignored_conditionals
            && spec::is_ignored_conditional_branch::<J>(contents, key)
        {
            return Ok(());
        }
        let child_draft = child_draft.detect_node::<J>(&child);
        let child_base = match child_draft.id_of::<J>(&child) {
            Some(id) => resolve_id(base, &id, resolution_cache)?,
            None => Arc::clone(base),
        };
        if depth + 1 >= RECURSION_DEPTH_CAP {
            deferred.push(DeferredRefs {
                base: child_base,
                contents: child,
                draft: child_draft,
            });
            return Ok(());
        }
        record_refs_in_schema::<J>(
            &child_base,
            &child,
            crawl,
            resolution_cache,
            child_draft,
            doc_key,
            visited_refs,
            skip_urn_bases,
            depth + 1,
            deferred,
        )
    })
}

fn enqueue_fragment_entry<N>(
    uri: &Uri<String>,
    key: &Arc<Uri<String>>,
    default_draft: Draft,
    documents: &ResourceStore<N>,
    queue: &mut VecDeque<CrawlTask<N>>,
) {
    if let Some(fragment) = uri.fragment() {
        let Some(document) = documents.get(key).and_then(|document| document.value()) else {
            return;
        };
        let Ok(decoded) = percent_decode_str(fragment.as_str()).decode_utf8() else {
            return;
        };
        if let Some(resolved) = pointer(document, &decoded) {
            let fragment_draft = default_draft.detect(resolved);
            queue.push_back(CrawlTask {
                base_uri: Arc::clone(key),
                document_root_uri: Arc::clone(key),
                target: CrawlTarget::Pointer(decoded.into_owned()),
                draft: fragment_draft,
            });
        }
    }
}

fn inject_metaschemas<'a, J: HoldsValues>(
    documents: &mut ResourceStore<NodeOf<'a, J>>,
    known_resources: &mut KnownResources,
    state: &mut BuildState<'a, NodeOf<'a, J>>,
) -> Result<(), Error> {
    // A `$schema` naming one of the bundled vocabulary meta-schemas is never retrieved, so the
    // bundle has to supply it, whatever draft it belongs to.
    let names_bundled_meta_schema = state
        .custom_metaschemas
        .iter()
        .any(|uri| uri.starts_with("https://json-schema.org/draft/"));
    if names_bundled_meta_schema {
        return inject_bundled::<J>(
            META_SCHEMAS_ALL.as_slice(),
            documents,
            known_resources,
            state,
        );
    }
    for draft in std::mem::take(&mut state.crawl.referenced_meta_schema_drafts) {
        inject_bundled::<J>(metas_for_draft(draft), documents, known_resources, state)?;
    }
    Ok(())
}

fn inject_bundled<'a, J: HoldsValues>(
    schemas: &[(&str, &'static Value)],
    documents: &mut ResourceStore<NodeOf<'a, J>>,
    known_resources: &mut KnownResources,
    state: &mut BuildState<'a, NodeOf<'a, J>>,
) -> Result<(), Error> {
    for (uri, schema) in schemas {
        let key = Arc::new(uri::from_str(uri.trim_end_matches('#'))?);
        if documents.contains_key(&key) {
            continue;
        }
        let draft = Draft::default().detect(schema);
        documents.insert(
            Arc::clone(&key),
            Arc::new(StoredResource::borrowed(J::value_node(schema), draft)),
        );
        known_resources.insert((*key).clone());
        state.index.register_document::<J>(
            &key,
            documents
                .get(&key)
                .expect("meta-schema document was just inserted into the store"),
        );
        state.queue.push_back(CrawlTask {
            base_uri: Arc::clone(&key),
            document_root_uri: Arc::clone(&key),
            target: CrawlTarget::Pointer(String::new()),
            draft,
        });
    }
    Ok(())
}

fn store_retrieved<'a, J: HoldsValues>(
    retrieved: Value,
    fragmentless: Uri<String>,
    default_draft: Draft,
    documents: &mut ResourceStore<NodeOf<'a, J>>,
    known_resources: &mut KnownResources,
    index: &mut Index<NodeOf<'a, J>>,
    custom_metaschemas: &mut Vec<String>,
) -> (Arc<Uri<String>>, Draft) {
    let draft = default_draft.detect(&retrieved);
    let key = Arc::new(fragmentless);
    documents.insert(
        Arc::clone(&key),
        Arc::new(StoredResource::owned(retrieved, draft)),
    );

    known_resources.insert((*key).clone());
    index.register_document::<J>(
        &key,
        documents
            .get(&key)
            .expect("retrieved document was just inserted into the store"),
    );

    if draft == Draft::Unknown {
        let contents = documents
            .get(&key)
            .and_then(|document| document.value())
            .expect("a retrieved document is a value");
        if let Some(meta_schema) = string_member::<SerdeJson>(&contents, "$schema") {
            custom_metaschemas.push(meta_schema.into_owned());
        }
    }

    (key, draft)
}

fn record_local_ref_visit<'a>(
    visited_local_refs: &mut VisitedLocalRefs<'a>,
    base: &Arc<Uri<String>>,
    reference: Cow<'a, str>,
) -> bool {
    visited_local_refs.insert((base_uri_ptr(base), reference))
}

fn resolve_deferred_target<'a, J: Json>(
    document_root_uri: &Arc<Uri<String>>,
    document_root: NodeOf<'a, J>,
    pointer_path: &str,
    document_draft: Draft,
    openapi_base_uri: Option<&Arc<Uri<String>>>,
    resolution_cache: &mut UriCache,
) -> Result<Option<DeferredTarget<'a, J>>, Error> {
    let mut current = document_root;
    let mut current_draft = document_draft;
    let mut current_base = Arc::clone(document_root_uri);

    // An Open API document is not a schema, so it has a base URI and no `$id`.
    if let Some(base_uri) = openapi_base_uri {
        current_base = Arc::clone(base_uri);
    } else if let Some(id) = current_draft.id_of::<J>(&current) {
        current_base = resolve_id(&current_base, &id, resolution_cache)?;
    }

    let pointer = ParsedPointer::from_json_pointer(pointer_path);
    let Some(pointer) = pointer.as_ref() else {
        return Ok(Some(DeferredTarget {
            base: current_base,
            draft: current_draft,
            contents: current,
        }));
    };

    for segment in &pointer.segments {
        let Some(next) = segment.step::<J>(&current) else {
            return Ok(None);
        };
        current = next;
        current_draft = current_draft.detect_node::<J>(&current);
        if let Some(id) = current_draft.id_of::<J>(&current) {
            current_base = resolve_id(&current_base, &id, resolution_cache)?;
        }
    }

    Ok(Some(DeferredTarget {
        base: current_base,
        draft: current_draft,
        contents: current,
    }))
}

/// Whether `pointer_path` leads from the document root to a node the crawl of that root visits
/// with the base URI and draft `resolve_deferred_target` computes for it: every step enters a
/// subschema keyword of the enclosing schema the way `Draft::walk_children` does, and no
/// container of subschemas has a `$schema` or an id.
fn is_crawled_path<J: Json>(root: &NodeOf<'_, J>, root_draft: Draft, pointer_path: &str) -> bool {
    let Some(rest) = pointer_path.strip_prefix('/') else {
        return pointer_path.is_empty();
    };
    let mut current = root.clone();
    // Draft of the schema enclosing `current`.
    let mut draft = root_draft;
    let mut pending = Children::None;
    for token in rest.split('/').map(unescape_segment) {
        let index = parse_index(&token);
        let next = match (current.json_type(), index) {
            (JsonType::Object, None) => member::<J>(&current, &token),
            (JsonType::Array, Some(index)) => element::<J>(&current, index),
            _ => None,
        };
        let Some(next) = next else {
            return false;
        };
        let next_type = next.json_type();
        pending = match pending {
            Children::None => match draft.children(&token, next_type) {
                Children::Single => Children::None,
                Children::None => return false,
                many => many,
            },
            Children::Array if index.is_some() => Children::None,
            Children::Object => Children::None,
            Children::ObjectOfObjects if next_type == JsonType::Object => Children::None,
            _ => return false,
        };
        current = next;
        let own = draft.detect_node::<J>(&current);
        if pending == Children::None {
            draft = own;
        } else if own != draft || draft.id_of::<J>(&current).is_some() {
            return false;
        }
    }
    pending == Children::None
}

/// Mark a Schema Object of an Open API document as walked: its crawl records every reference
/// `record_refs_recursive` finds below it with the same base URI and draft.
fn mark_schema_object_visited<J: Json>(
    base: &Arc<Uri<String>>,
    schema: &NodeOf<'_, J>,
    draft: Draft,
    crawl: &mut CrawlState,
    resolution_cache: &mut UriCache,
) -> Result<(), Error> {
    let Some(identity) = identity::<J>(schema) else {
        return Ok(());
    };
    let context = match draft.id_of::<J>(schema) {
        Some(id) => {
            visited_schema_context(&resolve_id(base, &id, resolution_cache)?, draft, identity)
        }
        None => visited_schema_context(base, draft, identity),
    };
    crawl.visited_schemas.insert(context);
    Ok(())
}

fn visited_schema_context(
    base: &Arc<Uri<String>>,
    draft: Draft,
    schema: NodeIdentity,
) -> VisitedSchemaContext {
    VisitedSchemaContext {
        schema,
        base_ptr: base_uri_ptr(base),
        draft,
    }
}

fn base_uri_ptr(base: &Arc<Uri<String>>) -> NonZeroUsize {
    NonZeroUsize::new(Arc::as_ptr(base) as usize).expect("Arc pointer should never be null")
}

fn handle_retrieve_error(
    uri: &Uri<String>,
    // The original reference string is used in error messages for `json-schema://` URIs
    // where the resolved URI is not user-friendly (e.g. "./foo.json" vs "json-schema:///foo.json").
    original: &str,
    fragmentless: &Uri<String>,
    error: Box<dyn std::error::Error + Send + Sync>,
    kind: ReferenceKind,
) -> Result<(), Error> {
    match kind {
        ReferenceKind::DollarSchema => Ok(()),
        ReferenceKind::DollarRef => {
            if uri.scheme().as_str() == "json-schema" {
                Err(Error::unretrievable(
                    original,
                    "No base URI is available".into(),
                ))
            } else {
                Err(Error::unretrievable(fragmentless.as_str(), error))
            }
        }
    }
}

fn resolve_id(
    base: &Arc<Uri<String>>,
    id: &str,
    resolution_cache: &mut UriCache,
) -> Result<Arc<Uri<String>>, Error> {
    if id.starts_with('#') {
        return Ok(Arc::clone(base));
    }
    let normalized = id.strip_suffix('#').unwrap_or(id);
    resolution_cache.resolve_against(&base.borrow(), normalized)
}

fn resolve_subresource_id(
    current_base_uri: &Arc<Uri<String>>,
    id: &str,
    known_resources: &mut KnownResources,
    resolution_cache: &mut UriCache,
) -> Result<ResolvedId, Error> {
    let base = resolve_id(current_base_uri, id, resolution_cache)?;
    let uri_changed = base != *current_base_uri;
    known_resources.insert((*base).clone());
    Ok(ResolvedId { base, uri_changed })
}

#[cfg(test)]
mod tests {
    use std::{error::Error as _, sync::Arc};

    use ahash::AHashMap;
    use fluent_uri::Uri;
    use serde_json::{json, Map, Value};
    use test_case::test_case;

    use crate::{
        registry::SPECIFICATIONS, uri::from_str, Anchor, Draft, OpenApi, Registry, RegistryBuilder,
        Resource, Retrieve,
    };

    #[test]
    fn test_invalid_uri_on_registry_creation() {
        let schema = Draft::Draft202012.create_resource(json!({}));
        let result = Registry::new().add(":/example.com", schema);
        let error = result.expect_err("Should fail");

        assert_eq!(
            error.to_string(),
            "Invalid URI reference ':/example.com': unexpected character at index 0"
        );
        let source_error = error.source().expect("Should have a source");
        let inner_source = source_error.source().expect("Should have a source");
        assert_eq!(inner_source.to_string(), "unexpected character at index 0");
    }

    #[test]
    fn test_lookup_unresolvable_url() {
        let schema = Draft::Draft202012.create_resource(json!({
            "type": "object",
            "properties": {
                "foo": { "type": "string" }
            }
        }));
        let registry = Registry::new()
            .add("http://example.com/schema1", schema)
            .expect("Invalid resources")
            .prepare()
            .expect("Invalid resources");

        let resolver = registry.resolver(
            from_str("http://example.com/non_existent_schema").expect("Invalid base URI"),
        );

        let result = resolver.lookup("");

        assert_eq!(
            result.unwrap_err().to_string(),
            "Resource 'http://example.com/non_existent_schema' is not present in a registry and retrieving it failed: Retrieving external resources is not supported once the registry is populated"
        );
    }

    // Drafts 4-7 allow a fragment in `$id`, which makes the resource's base URI carry one.
    // RFC 3986 5.2.1 leaves the base URI's fragment undefined, so it must be dropped when
    // resolving a reference against it rather than rejected.
    #[test]
    fn test_lookup_relative_ref_against_base_with_fragment() {
        let root = json!({
            "$schema": "http://json-schema.org/draft-07/schema",
            "$id": "release-it#release-it",
            "properties": {"git": {"$ref": "./git.json"}}
        });
        let registry = Registry::new()
            .retriever(create_test_retriever(&[(
                "https://example.com/schema/git.json",
                json!({"$schema": "http://json-schema.org/draft-07/schema", "type": "object"}),
            )]))
            .add("https://example.com/schema/release-it.json", root)
            .expect("Invalid resources")
            .prepare()
            .expect("Invalid resources");

        let resolver = registry.resolver(
            from_str("https://example.com/schema/release-it#release-it").expect("Invalid base URI"),
        );

        let resolved = resolver.lookup("./git.json").expect("Should resolve");
        assert_eq!(
            resolved.contents(),
            &json!({"$schema": "http://json-schema.org/draft-07/schema", "type": "object"})
        );
    }

    #[test]
    fn test_registry_can_be_built_from_borrowed_resources() {
        let schema = json!({"type": "string"});
        let registry = Registry::new()
            .add("urn:root", &schema)
            .expect("Invalid resources")
            .prepare()
            .expect("Invalid resources");
        assert!(registry.contains_resource("urn:root"));
    }

    // Move each level in; `json!` interpolation re-serializes recursively and would overflow
    // during construction instead of in the code under test.
    fn nested_all_of(depth: usize) -> Value {
        let mut schema = json!({"type": "integer"});
        for _ in 0..depth {
            let mut map = serde_json::Map::new();
            map.insert("allOf".to_string(), Value::Array(vec![schema]));
            schema = Value::Object(map);
        }
        schema
    }

    // Preparing a deeply nested resource must not recurse per level. The value is leaked, not
    // dropped: `serde_json` drops `Value` recursively and would overflow the test-thread stack.
    // Ignored under Miri, which does not model real thread stacks and flags the deliberate leak.
    #[cfg_attr(miri, ignore)]
    #[test]
    fn deeply_nested_owned_resource_does_not_overflow() {
        let registry = Registry::new()
            .add("https://example.com/deep", nested_all_of(5000))
            .expect("valid resource")
            .prepare()
            .expect("prepare should not overflow");
        assert!(registry.contains_resource("https://example.com/deep"));
        std::mem::forget(registry);
    }

    #[cfg_attr(miri, ignore)]
    #[test]
    fn deeply_nested_borrowed_resource_does_not_overflow() {
        let schema = nested_all_of(5000);
        let registry = Registry::new()
            .add("https://example.com/deep", &schema)
            .expect("valid resource")
            .prepare()
            .expect("prepare should not overflow");
        assert!(registry.contains_resource("https://example.com/deep"));
        drop(registry);
        std::mem::forget(schema);
    }

    fn reference_to_nested_all_of_outside_subschema_keywords(depth: usize) -> Value {
        let mut document = json!({
            "$ref": "#/components/schemas/Deep",
            "components": {"schemas": {}}
        });
        document["components"]["schemas"]["Deep"] = nested_all_of(depth);
        document
    }

    #[cfg_attr(miri, ignore)]
    #[test]
    fn deeply_nested_owned_reference_target_does_not_overflow() {
        let registry = Registry::new()
            .add(
                "https://example.com/deep",
                reference_to_nested_all_of_outside_subschema_keywords(5000),
            )
            .expect("valid resource")
            .prepare()
            .expect("prepare should not overflow");
        assert!(registry.contains_resource("https://example.com/deep"));
        std::mem::forget(registry);
    }

    #[cfg_attr(miri, ignore)]
    #[test]
    fn deeply_nested_borrowed_reference_target_does_not_overflow() {
        let schema = reference_to_nested_all_of_outside_subschema_keywords(5000);
        let registry = Registry::new()
            .add("https://example.com/deep", &schema)
            .expect("valid resource")
            .prepare()
            .expect("prepare should not overflow");
        assert!(registry.contains_resource("https://example.com/deep"));
        drop(registry);
        std::mem::forget(schema);
    }

    #[test]
    fn test_prepare_builds_local_entries_for_borrowed_and_owned() {
        let root = json!({"$ref": "http://example.com/remote"});
        let remote = json!({"type": "string"});
        let registry = Registry::new()
            .retriever(create_test_retriever(&[(
                "http://example.com/remote",
                remote.clone(),
            )]))
            .add("http://example.com/root", &root)
            .expect("Invalid resources")
            .prepare()
            .expect("Invalid resources");

        let root_uri = from_str("http://example.com/root").expect("Invalid root URI");
        let remote_uri = from_str("http://example.com/remote").expect("Invalid remote URI");

        let root_resource = registry
            .resource_by_uri(&root_uri)
            .expect("Borrowed root should be available from prepared local entries");
        let remote_resource = registry
            .resource_by_uri(&remote_uri)
            .expect("Owned retrieved document should be available from prepared local entries");

        assert_eq!(root_resource.contents(), &root);
        assert_eq!(remote_resource.contents(), &remote);
    }

    #[test]
    fn test_prepare_collects_relative_refs_for_each_borrowed_alias() {
        let schema = json!({"$ref": "remote.json"});
        let registry = Registry::new()
            .retriever(create_test_retriever(&[
                ("http://a/remote.json", json!({"type": "string"})),
                ("http://b/remote.json", json!({"type": "integer"})),
            ]))
            .add("http://a/root.json", &schema)
            .expect("First alias should be accepted")
            .add("http://b/root.json", &schema)
            .expect("Second alias should be accepted")
            .prepare()
            .expect("Registry should prepare");

        assert!(registry.contains_resource("http://a/remote.json"));
        assert!(registry.contains_resource("http://b/remote.json"));

        let resolver = registry.resolver(from_str("http://b/root.json").expect("Invalid root URI"));
        assert_eq!(
            resolver
                .lookup("remote.json")
                .expect("Borrowed alias should resolve its own relative ref")
                .contents(),
            &json!({"type": "integer"})
        );
    }

    #[test]
    fn test_prepare_collects_deferred_relative_refs_for_each_borrowed_alias() {
        let schema = json!({
            "$defs": {
                "remote": { "$ref": "remote.json" }
            },
            "$ref": "#/$defs/remote"
        });
        let registry = Registry::new()
            .retriever(create_test_retriever(&[
                ("http://a/remote.json", json!({"type": "string"})),
                ("http://b/remote.json", json!({"type": "integer"})),
            ]))
            .add("http://a/root.json", &schema)
            .expect("First alias should be accepted")
            .add("http://b/root.json", &schema)
            .expect("Second alias should be accepted")
            .prepare()
            .expect("Registry should prepare");

        assert!(registry.contains_resource("http://a/remote.json"));
        assert!(registry.contains_resource("http://b/remote.json"));
    }

    #[test]
    fn test_prepare_collects_deferred_refs_using_inherited_base_uri() {
        let schema = json!({
            "$id": "http://localhost:1234/scope_change_defs2.json",
            "type": "object",
            "properties": {
                "list": {"$ref": "#/definitions/baz/definitions/bar"}
            },
            "definitions": {
                "baz": {
                    "$id": "baseUriChangeFolderInSubschema/",
                    "definitions": {
                        "bar": {
                            "type": "array",
                            "items": {"$ref": "folderInteger.json"}
                        }
                    }
                }
            }
        });

        let registry = Registry::new()
            .retriever(create_test_retriever(&[(
                "http://localhost:1234/baseUriChangeFolderInSubschema/folderInteger.json",
                json!({"type": "integer"}),
            )]))
            .add("http://localhost:1234/scope_change_defs2.json", &schema)
            .expect("Schema should be accepted")
            .prepare()
            .expect("Registry should prepare");

        assert!(registry.contains_resource(
            "http://localhost:1234/baseUriChangeFolderInSubschema/folderInteger.json"
        ));
        assert!(!registry.contains_resource("http://localhost:1234/folderInteger.json"));
    }

    // A local `$ref` target holding a remote `$ref`, at a path the crawl may or may not walk
    #[test_case(json!({"$ref": "#/allOf/x", "allOf": {"x": {"$ref": "remote.json"}}}); "object under an array keyword")]
    #[test_case(json!({"$ref": "#/not/properties/p", "not": {"properties": {"p": {"$ref": "remote.json"}}}}); "under a single subschema keyword")]
    #[test_case(json!({"$ref": "#/paths/~1x/200", "paths": {"/x": {"200": {"$ref": "remote.json"}}}}); "numeric object key")]
    #[test_case(json!({"$ref": "#/properties/200", "properties": {"200": {"$ref": "remote.json"}}}); "numeric property name")]
    #[test_case(json!({"$ref": "#/items/0", "items": [{"$ref": "remote.json"}]}); "array index under a non-array keyword")]
    #[test_case(json!({"$schema": "http://json-schema.org/draft-07/schema#", "allOf": [{"$ref": "#/dependencies/c"}], "dependencies": {"a": ["b"], "c": {"$ref": "remote.json"}}}); "dependencies beside a property list")]
    #[allow(clippy::needless_pass_by_value)]
    fn test_prepare_collects_refs_under_local_ref_targets(schema: Value) {
        let registry = Registry::new()
            .retriever(create_test_retriever(&[(
                "http://a/remote.json",
                json!({"type": "integer"}),
            )]))
            .add("http://a/root.json", &schema)
            .expect("Schema should be accepted")
            .prepare()
            .expect("Registry should prepare");

        assert!(registry.contains_resource("http://a/remote.json"));
    }

    // Objects with many members are read by name rather than member by member.
    #[test_case("https://json-schema.org/draft/2020-12/schema", "$defs", "$id", false, true; "2020-12")]
    #[test_case("http://json-schema.org/draft-07/schema#", "definitions", "$id", false, true; "draft 7")]
    #[test_case("http://json-schema.org/draft-07/schema#", "definitions", "$id", true, false; "draft 7 beside a reference")]
    #[test_case("http://json-schema.org/draft-04/schema#", "definitions", "id", false, true; "draft 4")]
    fn test_prepare_indexes_identifier_of_large_subresource(
        meta_schema: &str,
        container: &str,
        id_keyword: &str,
        beside_reference: bool,
        indexed: bool,
    ) {
        let mut embedded: Map<String, Value> = (0..24)
            .map(|index| (format!("x-{index}"), json!(index)))
            .collect();
        embedded.insert(id_keyword.into(), json!("http://example.com/embedded"));
        if beside_reference {
            embedded.insert("$ref".into(), json!(format!("#/{container}/other")));
        }
        let registry = Registry::new()
            .add(
                "http://example.com/root",
                json!({
                    "$schema": meta_schema,
                    container: {"embedded": embedded, "other": {}}
                }),
            )
            .expect("Invalid resources")
            .prepare()
            .expect("Invalid resources");
        assert_eq!(
            registry.contains_resource("http://example.com/embedded"),
            indexed
        );
    }

    #[test]
    fn test_prepare_populates_local_entries_for_subresources_and_anchors() {
        let registry = Registry::new()
            .add(
                "http://example.com/root",
                json!({
                    "$defs": {
                        "embedded": {
                            "$id": "http://example.com/embedded",
                            "$anchor": "node",
                            "type": "string"
                        }
                    }
                }),
            )
            .expect("Invalid resources")
            .prepare()
            .expect("Invalid resources");

        let embedded_uri = from_str("http://example.com/embedded").expect("Invalid embedded URI");
        let embedded_resource = registry
            .resource_by_uri(&embedded_uri)
            .expect("Embedded subresource should be available from prepared local entries");
        assert_eq!(
            embedded_resource.contents(),
            &json!({
                "$id": "http://example.com/embedded",
                "$anchor": "node",
                "type": "string"
            })
        );

        let embedded_anchor = registry
            .anchor(&embedded_uri, "node")
            .expect("Embedded anchor should be available from prepared local entries");
        match embedded_anchor {
            Anchor::Default { resource, .. } => assert_eq!(
                resource.contents(),
                &json!({
                    "$id": "http://example.com/embedded",
                    "$anchor": "node",
                    "type": "string"
                })
            ),
            Anchor::Dynamic { .. } => panic!("Expected a default anchor"),
        }
    }

    const OPENAPI_URI: &str = "https://example.com/openapi.json";

    fn target() -> Value {
        json!({"$anchor": "target", "type": "string"})
    }

    fn lookup_in_openapi(document: &Value, reference: &str) -> Result<Value, crate::Error> {
        let registry = Registry::new()
            .add(OPENAPI_URI, OpenApi::document(document))?
            .prepare()?;
        let resolver = registry.resolver(from_str(OPENAPI_URI)?);
        Ok(resolver.lookup(reference)?.contents().clone())
    }

    #[test_case(json!({"components": {"schemas": {"User": target()}}}); "component schema")]
    #[test_case(json!({"components": {"schemas": {"User": {"properties": {"name": target()}}}}}); "inside a component schema")]
    #[test_case(json!({"paths": {"/users/{id}": {"get": {"responses": {"200": {"content": {"application/json": {"schema": target()}}}}}}}}); "response media type")]
    #[test_case(json!({"paths": {"/users": {"post": {"requestBody": {"content": {"application/json": {"schema": target()}}}}}}}); "request media type")]
    #[test_case(json!({"paths": {"/users": {"get": {"responses": {"200": {"content": {"application/jsonl": {"itemSchema": target()}}}}}}}}); "media type item schema")]
    #[test_case(json!({"paths": {"/users": {"get": {"parameters": [{"name": "q", "in": "query", "schema": target()}]}}}}); "operation parameter")]
    #[test_case(json!({"paths": {"/users": {"parameters": [{"name": "q", "in": "query", "schema": target()}]}}}); "path item parameter")]
    #[test_case(json!({"paths": {"/users": {"get": {"parameters": [{"name": "q", "in": "query", "content": {"application/json": {"schema": target()}}}]}}}}); "parameter media type")]
    #[test_case(json!({"paths": {"/users": {"get": {"responses": {"200": {"headers": {"X-Total": {"schema": target()}}}}}}}}); "response header")]
    #[test_case(json!({"paths": {"/users": {"post": {"requestBody": {"content": {"multipart/form-data": {"encoding": {"file": {"headers": {"X-Kind": {"schema": target()}}}}}}}}}}}); "encoding header")]
    #[test_case(json!({"paths": {"/users": {"post": {"requestBody": {"content": {"multipart/mixed": {"prefixEncoding": [{"headers": {"X-Kind": {"schema": target()}}}]}}}}}}}); "prefix encoding header")]
    #[test_case(json!({"paths": {"/users": {"post": {"requestBody": {"content": {"multipart/mixed": {"itemEncoding": {"headers": {"X-Kind": {"schema": target()}}}}}}}}}}); "item encoding header")]
    #[test_case(json!({"paths": {"/users": {"post": {"requestBody": {"content": {"multipart/form-data": {"encoding": {"file": {"encoding": {"part": {"headers": {"X-Kind": {"schema": target()}}}}}}}}}}}}}); "nested encoding header")]
    #[test_case(json!({"paths": {"/users": {"post": {"callbacks": {"created": {"{$request.body#/url}": {"post": {"requestBody": {"content": {"application/json": {"schema": target()}}}}}}}}}}}); "callback")]
    #[test_case(json!({"webhooks": {"created": {"post": {"requestBody": {"content": {"application/json": {"schema": target()}}}}}}}); "webhook")]
    #[test_case(json!({"components": {"parameters": {"Query": {"name": "q", "in": "query", "schema": target()}}}}); "component parameter")]
    #[test_case(json!({"components": {"headers": {"Total": {"schema": target()}}}}); "component header")]
    #[test_case(json!({"components": {"requestBodies": {"User": {"content": {"application/json": {"schema": target()}}}}}}); "component request body")]
    #[test_case(json!({"components": {"responses": {"User": {"content": {"application/json": {"schema": target()}}}}}}); "component response")]
    #[test_case(json!({"components": {"mediaTypes": {"User": {"schema": target()}}}}); "component media type")]
    #[test_case(json!({"components": {"pathItems": {"Users": {"get": {"parameters": [{"name": "q", "in": "query", "schema": target()}]}}}}}); "component path item")]
    #[test_case(json!({"components": {"callbacks": {"created": {"{$request.body#/url}": {"post": {"requestBody": {"content": {"application/json": {"schema": target()}}}}}}}}}); "component callback")]
    #[test_case(json!({"paths": {"/users": {"query": {"parameters": [{"name": "q", "in": "query", "schema": target()}]}}}}); "query operation")]
    #[test_case(json!({"paths": {"/users": {"put": {"parameters": [{"name": "q", "in": "query", "schema": target()}]}}}}); "put operation")]
    #[test_case(json!({"paths": {"/users": {"delete": {"parameters": [{"name": "q", "in": "query", "schema": target()}]}}}}); "delete operation")]
    #[test_case(json!({"paths": {"/users": {"options": {"parameters": [{"name": "q", "in": "query", "schema": target()}]}}}}); "options operation")]
    #[test_case(json!({"paths": {"/users": {"head": {"parameters": [{"name": "q", "in": "query", "schema": target()}]}}}}); "head operation")]
    #[test_case(json!({"paths": {"/users": {"patch": {"parameters": [{"name": "q", "in": "query", "schema": target()}]}}}}); "patch operation")]
    #[test_case(json!({"paths": {"/users": {"trace": {"parameters": [{"name": "q", "in": "query", "schema": target()}]}}}}); "trace operation")]
    #[test_case(json!({"paths": {"/users": {"post": {"requestBody": {"content": {"multipart/form-data": {"encoding": {"file": {"prefixEncoding": [{"headers": {"X-Kind": {"schema": target()}}}]}}}}}}}}}); "prefix encoding header in an encoding")]
    #[test_case(json!({"paths": {"/users": {"post": {"requestBody": {"content": {"multipart/form-data": {"encoding": {"file": {"itemEncoding": {"headers": {"X-Kind": {"schema": target()}}}}}}}}}}}}); "item encoding header in an encoding")]
    #[test_case(json!({"components": {"schemas": {"x-user": target()}}}); "component schema named as an extension")]
    #[test_case(json!({"components": {"headers": {"x-total": {"schema": target()}}}}); "header named as an extension")]
    #[test_case(json!({"paths": {"/users": {"additionalOperations": {"COPY": {"parameters": [{"name": "q", "in": "query", "schema": target()}]}}}}}); "additional operation")]
    fn test_openapi_anchor_resolves_in_schema_object(mut document: Value) {
        document["openapi"] = json!("3.2.0");
        assert_eq!(
            lookup_in_openapi(&document, "#target").expect("Unresolved anchor"),
            target()
        );
    }

    #[test_case(json!({"components": {"schemas": {"User": {"example": target()}}}}); "schema example")]
    #[test_case(json!({"components": {"examples": {"User": {"value": target()}}}}); "component example")]
    #[test_case(json!({"paths": {"/users": {"get": {"responses": {"200": {"content": {"application/json": {"example": {"schema": target()}}}}}}}}}); "media type example")]
    #[test_case(json!({"paths": {"/users": {"get": {"parameters": [{"name": "q", "in": "query", "example": {"schema": target()}}]}}}}); "parameter example")]
    #[test_case(json!({"x-internal": {"schema": target()}}); "extension")]
    #[test_case(json!({"components": {"schemas": {"User": {"default": target()}}}}); "schema default")]
    #[test_case(json!({"components": {"schemas": {"User": {"enum": [target()]}}}}); "schema enum")]
    #[test_case(json!({"components": {"schemas": {"User": {"const": target()}}}}); "schema const")]
    #[test_case(json!({"components": {"schemas": {"User": {"examples": [target()]}}}}); "schema examples")]
    #[test_case(json!({"paths": {"/users": {"get": {"responses": {"200": {"content": {"application/json": {"examples": {"one": {"value": {"schema": target()}}}}}}}}}}}); "media type examples")]
    #[test_case(json!({"paths": {"/users": {"get": {"responses": {"200": {"links": {"next": {"parameters": {"schema": target()}}}}}}}}}); "link parameters")]
    #[test_case(json!({"paths": {"/users": {"x-internal": {"parameters": [{"schema": target()}]}}}}); "path item extension")]
    #[test_case(json!({"paths": {"x-internal": {"parameters": [{"schema": target()}]}}}); "paths extension")]
    #[test_case(json!({"paths": {"/users": {"get": {"responses": {"x-internal": {"content": {"application/json": {"schema": target()}}}}}}}}); "responses extension")]
    #[test_case(json!({"components": {"callbacks": {"created": {"x-internal": {"parameters": [{"schema": target()}]}}}}}); "callback extension")]
    #[test_case(json!({"components": {"schemas": {"User": {"x-internal": target()}}}}); "schema extension")]
    fn test_openapi_anchor_outside_schema_objects_is_unresolved(mut document: Value) {
        document["openapi"] = json!("3.2.0");
        assert!(matches!(
            lookup_in_openapi(&document, "#target"),
            Err(crate::Error::NoSuchAnchor { .. })
        ));
    }

    #[test_case("https://example.com/schemas/user", &json!({"$id": "https://example.com/schemas/user", "properties": {"name": {"$anchor": "name", "type": "string"}}}); "absolute id")]
    #[test_case("schemas/user", &json!({"$id": "https://example.com/schemas/user", "properties": {"name": {"$anchor": "name", "type": "string"}}}); "relative reference to id")]
    #[test_case("https://example.com/schemas/user#/properties/name", &json!({"$anchor": "name", "type": "string"}); "pointer inside id")]
    #[test_case("https://example.com/schemas/user#name", &json!({"$anchor": "name", "type": "string"}); "anchor inside id")]
    #[test_case("#/components/schemas/User/properties/name", &json!({"$anchor": "name", "type": "string"}); "pointer from document root")]
    fn test_openapi_schema_object_with_id(reference: &str, expected: &Value) {
        let document = json!({"openapi": "3.1.0", "components": {"schemas": {"User": {
            "$id": "https://example.com/schemas/user",
            "properties": {"name": {"$anchor": "name", "type": "string"}}
        }}}});
        assert_eq!(
            lookup_in_openapi(&document, reference).expect("Unresolved reference"),
            *expected
        );
    }

    #[test]
    fn test_openapi_anchor_belongs_to_schema_object_with_id() {
        let document = json!({"openapi": "3.1.0", "components": {"schemas": {"User": {
            "$id": "https://example.com/schemas/user",
            "$anchor": "target"
        }}}});
        assert!(matches!(
            lookup_in_openapi(&document, "#target"),
            Err(crate::Error::NoSuchAnchor { .. })
        ));
    }

    #[test]
    fn test_openapi_document_root_is_not_a_schema() {
        let document = json!({
            "openapi": "3.1.0",
            "$id": "https://example.com/root",
            "$anchor": "target",
            "$ref": "https://example.com/missing.json",
            "$schema": "https://example.com/dialect"
        });
        let registry = Registry::new()
            .add(OPENAPI_URI, OpenApi::document(&document))
            .expect("Invalid resources")
            .prepare()
            .expect("Invalid resources");
        let resolver = registry.resolver(from_str(OPENAPI_URI).expect("Invalid URI"));
        assert!(matches!(
            resolver.lookup("#target"),
            Err(crate::Error::NoSuchAnchor { .. })
        ));
        assert!(matches!(
            resolver.lookup("https://example.com/root"),
            Err(crate::Error::Unretrievable { .. })
        ));
    }

    #[test_case(json!({
        "x-shared": {"Name": {"$ref": "name.json"}},
        "components": {"schemas": {"User": {"$ref": "#/x-shared/Name"}}}
    }); "target outside schema objects")]
    #[test_case(json!({
        "$defs": {"Name": {"$ref": "name.json"}},
        "components": {"schemas": {"User": {"$ref": "#/$defs/Name"}}}
    }); "target under a schema keyword at the document root")]
    #[test_case(json!({
        "$id": "https://example.com/other/root",
        "components": {"schemas": {
            "User": {"$ref": "#/components/schemas/Name"},
            "Name": {"$ref": "name.json"}
        }}
    }); "document root with id")]
    fn test_openapi_external_reference_behind_local_reference_is_retrieved(mut document: Value) {
        document["openapi"] = json!("3.1.0");
        let retriever =
            create_test_retriever(&[("https://example.com/name.json", json!({"type": "string"}))]);
        let registry = Registry::new()
            .retriever(retriever)
            .add(
                "https://example.com/openapi.json",
                OpenApi::document(&document),
            )
            .expect("Invalid resources")
            .prepare()
            .expect("Invalid resources");
        assert!(registry.contains_resource("https://example.com/name.json"));
    }

    #[test]
    fn test_openapi_same_reference_in_schema_objects_with_different_ids() {
        let document = json!({"openapi": "3.1.0", "components": {"schemas": {
            "Pet": {
                "$id": "https://example.com/pet",
                "$ref": "#/then",
                "then": {"$ref": "pet-name.json"}
            },
            "User": {
                "$id": "https://example.com/user",
                "$ref": "#/then",
                "then": {"$ref": "user-name.json"}
            }
        }}});
        let retriever = create_test_retriever(&[
            (
                "https://example.com/pet-name.json",
                json!({"type": "string"}),
            ),
            (
                "https://example.com/user-name.json",
                json!({"type": "string"}),
            ),
        ]);
        let registry = Registry::new()
            .skip_ignored_conditionals()
            .retriever(retriever)
            .add(OPENAPI_URI, OpenApi::document(&document))
            .expect("Invalid resources")
            .prepare()
            .expect("Invalid resources");
        assert!(registry.contains_resource("https://example.com/pet-name.json"));
        assert!(registry.contains_resource("https://example.com/user-name.json"));
    }

    #[test]
    fn test_openapi_same_reference_under_one_id_in_two_documents() {
        let document = |name: &str| {
            json!({
                "openapi": "3.1.0",
                "x-shared": {"Name": {"$ref": name}},
                "components": {"schemas": {"User": {
                    "$id": "https://example.com/user",
                    "properties": {"name": {"$id": "name", "$ref": "#/x-shared/Name"}}
                }}}
            })
        };
        let first = document("first-name.json");
        let second = document("second-name.json");
        let retriever = create_test_retriever(&[
            (
                "https://example.com/first-name.json",
                json!({"type": "string"}),
            ),
            (
                "https://example.com/second-name.json",
                json!({"type": "string"}),
            ),
        ]);
        let registry = Registry::new()
            .retriever(retriever)
            .add("https://example.com/first.json", OpenApi::document(&first))
            .expect("Invalid resources")
            .add(
                "https://example.com/second.json",
                OpenApi::document(&second),
            )
            .expect("Invalid resources")
            .prepare()
            .expect("Invalid resources");
        assert!(registry.contains_resource("https://example.com/first-name.json"));
        assert!(registry.contains_resource("https://example.com/second-name.json"));
    }

    fn openapi_document_with_root_id(id: &str) -> Value {
        json!({"openapi": "3.1.0", "$id": id, "components": {"schemas": {"User": {
            "$id": "https://example.com/schemas/user",
            "$anchor": "target"
        }}}})
    }

    #[test_case("https://example.com/schemas/user", Registry::new().add(OPENAPI_URI, OpenApi::document(openapi_document_with_root_id("https://example.com/schemas/user"))); "id of a schema object, owned")]
    #[test_case("https://example.com/schemas/user", Registry::new().add(OPENAPI_URI, OpenApi::document(Arc::new(openapi_document_with_root_id("https://example.com/schemas/user")))); "id of a schema object, shared")]
    #[test_case("not a uri", Registry::new().add(OPENAPI_URI, OpenApi::document(openapi_document_with_root_id("not a uri"))); "invalid id, owned")]
    fn test_openapi_document_root_id_is_not_read_on_lookup(
        id: &str,
        builder: Result<RegistryBuilder<'static>, crate::Error>,
    ) {
        let registry = builder
            .expect("Invalid resources")
            .prepare()
            .expect("Invalid resources");
        let resolver = registry.resolver(from_str(OPENAPI_URI).expect("Invalid URI"));
        assert!(matches!(
            resolver.lookup("#target"),
            Err(crate::Error::NoSuchAnchor { .. })
        ));
        assert_eq!(
            resolver
                .lookup("#/components/schemas/User")
                .expect("Unresolved reference")
                .contents(),
            &openapi_document_with_root_id(id)["components"]["schemas"]["User"]
        );
    }

    #[test_case("https://example.com/schemas/user"; "id of a schema object")]
    #[test_case("not a uri"; "invalid id")]
    fn test_openapi_borrowed_document_root_id_is_not_read_on_lookup(id: &str) {
        let document = openapi_document_with_root_id(id);
        assert!(matches!(
            lookup_in_openapi(&document, "#target"),
            Err(crate::Error::NoSuchAnchor { .. })
        ));
        assert_eq!(
            lookup_in_openapi(&document, "#/components/schemas/User")
                .expect("Unresolved reference"),
            document["components"]["schemas"]["User"]
        );
    }

    const SELF_URI: &str = "https://example.com/api/openapi";

    fn openapi_document_with_self(self_uri: &Value) -> Value {
        json!({
            "openapi": "3.2.0",
            "$self": self_uri,
            "components": {"schemas": {
                "Owner": {
                    "$anchor": "owner",
                    "properties": {"pet": {"$ref": "#/components/schemas/Pet"}}
                },
                "Pet": {"type": "string"},
                "User": {"$id": "schemas/user", "type": "integer"}
            }}
        })
    }

    #[test_case(&json!("https://example.com/api/openapi"), "https://example.com/api/openapi#/components/schemas/Pet", "Pet"; "pointer by self")]
    #[test_case(&json!("https://example.com/api/openapi"), "https://example.com/api/openapi#owner", "Owner"; "anchor by self")]
    #[test_case(&json!("https://example.com/api/openapi"), "https://example.com/api/schemas/user", "User"; "relative id against self")]
    #[test_case(&json!("https://example.com/api/openapi"), "#/components/schemas/Pet", "Pet"; "pointer by the registered uri")]
    #[test_case(&json!("https://example.com/api/openapi"), "#owner", "Owner"; "anchor by the registered uri")]
    #[test_case(&json!("https://example.com/api/openapi#"), "https://example.com/api/openapi#owner", "Owner"; "self with an empty fragment")]
    #[test_case(&json!("/api/openapi"), "https://example.com/api/openapi#/components/schemas/Pet", "Pet"; "self as an absolute path")]
    #[test_case(&json!("/api/openapi"), "https://example.com/api/schemas/user", "User"; "relative id against self as an absolute path")]
    #[test_case(&json!("api/openapi"), "https://example.com/api/openapi#owner", "Owner"; "self as a relative path")]
    #[test_case(&json!(5), "https://example.com/schemas/user", "User"; "self that is not a string")]
    #[test_case(&json!(5), "#owner", "Owner"; "anchor beside a self that is not a string")]
    fn test_openapi_self_is_the_base_uri(self_uri: &Value, reference: &str, expected: &str) {
        let document = openapi_document_with_self(self_uri);
        assert_eq!(
            lookup_in_openapi(&document, reference).expect("Unresolved reference"),
            document["components"]["schemas"][expected]
        );
    }

    #[test]
    fn test_openapi_relative_id_is_not_resolved_against_the_registered_uri() {
        let document = openapi_document_with_self(&json!(SELF_URI));
        assert!(lookup_in_openapi(&document, "https://example.com/schemas/user").is_err());
    }

    #[test_case("#/components/schemas/Owner"; "by the registered uri")]
    #[test_case("https://example.com/api/openapi#/components/schemas/Owner"; "by self")]
    fn test_openapi_reference_in_schema_object_resolves_against_self(owner: &str) {
        let document = openapi_document_with_self(&json!(SELF_URI));
        let registry = Registry::new()
            .add(OPENAPI_URI, OpenApi::document(&document))
            .expect("Invalid resources")
            .prepare()
            .expect("Invalid resources");
        let resolver = registry.resolver(from_str(OPENAPI_URI).expect("Invalid URI"));
        let owner = resolver.lookup(owner).expect("Unresolved reference");
        assert_eq!(
            owner
                .resolver()
                .lookup("#/components/schemas/Pet")
                .expect("Unresolved reference")
                .contents(),
            &document["components"]["schemas"]["Pet"]
        );
    }

    #[test]
    fn test_openapi_reference_to_another_document_by_its_self() {
        let shared = json!({
            "openapi": "3.2.0",
            "$self": "https://example.com/api/shared",
            "components": {"schemas": {"Pet": {"type": "string"}}}
        });
        let document = json!({
            "openapi": "3.2.0",
            "$self": SELF_URI,
            "components": {"schemas": {"Owner": {
                "properties": {"pet": {"$ref": "shared#/components/schemas/Pet"}}
            }}}
        });
        let registry = Registry::new()
            .add(
                "https://cdn.example.com/shared.json",
                OpenApi::document(&shared),
            )
            .expect("Invalid resources")
            .add(OPENAPI_URI, OpenApi::document(&document))
            .expect("Invalid resources")
            .prepare()
            .expect("Invalid resources");
        let resolver = registry.resolver(from_str(OPENAPI_URI).expect("Invalid URI"));
        let owner = resolver
            .lookup("#/components/schemas/Owner")
            .expect("Unresolved reference");
        assert_eq!(
            owner
                .resolver()
                .lookup("shared#/components/schemas/Pet")
                .expect("Unresolved reference")
                .contents(),
            &shared["components"]["schemas"]["Pet"]
        );
    }

    fn plain_schema() -> Value {
        json!({"type": "string"})
    }

    fn openapi_document_without_self() -> Value {
        json!({"openapi": "3.2.0"})
    }

    fn another_openapi_document_with_self() -> Value {
        json!({"openapi": "3.2.0", "$self": SELF_URI})
    }

    #[test_case(SELF_URI, &plain_schema(), false; "a schema registered under it")]
    #[test_case(SELF_URI, &openapi_document_without_self(), true; "an Open API document registered under it")]
    #[test_case("https://example.com/other.json", &another_openapi_document_with_self(), true; "an Open API document with the same self")]
    fn test_openapi_self_names_another_resource(uri: &str, other: &Value, is_openapi: bool) {
        let document = openapi_document_with_self(&json!(SELF_URI));
        let builder = Registry::new()
            .add(OPENAPI_URI, OpenApi::document(&document))
            .expect("Invalid resources");
        let builder = if is_openapi {
            builder.add(uri, OpenApi::document(other))
        } else {
            builder.add(uri, other)
        }
        .expect("Invalid resources");
        let error = builder.prepare().expect_err("Two resources under one URI");
        assert_eq!(
            error.to_string(),
            "Two resources are registered under 'https://example.com/api/openapi'"
        );
    }

    const COPY_URI: &str = "https://example.com/copies/openapi.json";

    #[test_case(SELF_URI; "under its self too")]
    #[test_case(COPY_URI; "under two uris")]
    fn test_openapi_equal_copies_with_one_self(second: &str) {
        let document = openapi_document_with_self(&json!(SELF_URI));
        let error = Registry::new()
            .add(OPENAPI_URI, OpenApi::document(document.clone()))
            .expect("Invalid resources")
            .add(second, OpenApi::document(document))
            .expect("Invalid resources")
            .prepare()
            .expect_err("Two resources under one URI");
        assert_eq!(
            error.to_string(),
            "Two resources are registered under 'https://example.com/api/openapi'"
        );
    }

    #[test_case("https://example.com/openapi.json", "https://example.com/sub/openapi.json"; "first")]
    #[test_case("https://example.com/sub/openapi.json", "https://example.com/sub/openapi.json"; "second")]
    #[test_case("https://example.com/sub/sub/openapi.json", "https://example.com/sub/sub/openapi.json"; "third")]
    fn test_openapi_shared_document_under_uris_its_relative_self_names(
        base_uri: &str,
        expected: &str,
    ) {
        let document = Arc::new(openapi_document_with_self(&json!("sub/openapi.json")));
        let registry = Registry::new()
            .add(
                "https://example.com/openapi.json",
                OpenApi::document(Arc::clone(&document)),
            )
            .expect("Invalid resources")
            .add(
                "https://example.com/sub/openapi.json",
                OpenApi::document(Arc::clone(&document)),
            )
            .expect("Invalid resources")
            .add(
                "https://example.com/sub/sub/openapi.json",
                OpenApi::document(Arc::clone(&document)),
            )
            .expect("Invalid resources")
            .prepare()
            .expect("Invalid resources");
        let resolver = registry.resolver(from_str(base_uri).expect("Invalid URI"));
        let owner = resolver.lookup("#owner").expect("Unresolved reference");
        let pet = owner
            .resolver()
            .lookup("#/components/schemas/Pet")
            .expect("Unresolved reference");
        assert_eq!(pet.contents(), &document["components"]["schemas"]["Pet"]);
        assert_eq!(pet.resolver().base_uri().as_str(), expected);
    }

    #[test]
    fn test_openapi_document_under_its_relative_self_keeps_one_base() {
        let document = openapi_document_with_self(&json!("v2/openapi.json"));
        let registry = Registry::new()
            .add(
                "https://example.com/openapi.json",
                OpenApi::document(&document),
            )
            .expect("Invalid resources")
            .add(
                "https://example.com/v2/openapi.json",
                OpenApi::document(&document),
            )
            .expect("Invalid resources")
            .prepare()
            .expect("Invalid resources");
        let resolver =
            registry.resolver(from_str("https://example.com/openapi.json").expect("Invalid URI"));
        let owner = resolver.lookup("#owner").expect("Unresolved reference");
        let pet = owner
            .resolver()
            .lookup("#/components/schemas/Pet")
            .expect("Unresolved reference");
        assert_eq!(
            pet.resolver().base_uri().as_str(),
            "https://example.com/v2/openapi.json"
        );
    }

    #[test_case(None; "alone")]
    #[test_case(Some("https://example.com/v2/v2/openapi.json"); "next to a schema one level deeper")]
    fn test_openapi_document_under_its_relative_self_resolves_references_once(other: Option<&str>) {
        let document = json!({
            "openapi": "3.2.0",
            "$self": "v2/openapi.json",
            "components": {"schemas": {
                "Owner": {"$ref": "#/components/schemas/Pet"},
                "Pet": {"$ref": "name.json"}
            }}
        });
        let mut builder = Registry::new()
            .add(
                "https://example.com/openapi.json",
                OpenApi::document(&document),
            )
            .expect("Invalid resources")
            .add(
                "https://example.com/v2/openapi.json",
                OpenApi::document(&document),
            )
            .expect("Invalid resources")
            .add(
                "https://example.com/v2/name.json",
                json!({"type": "string"}),
            )
            .expect("Invalid resources");
        if let Some(other) = other {
            builder = builder
                .add(other, json!({"type": "null"}))
                .expect("Invalid resources");
        }
        let registry = builder.prepare().expect("Invalid resources");
        let resolver = registry
            .resolver(from_str("https://example.com/v2/openapi.json").expect("Invalid URI"));
        let pet = resolver
            .lookup("#/components/schemas/Pet")
            .expect("Unresolved reference");
        assert_eq!(
            pet.resolver()
                .lookup("name.json")
                .expect("Unresolved reference")
                .contents(),
            &json!({"type": "string"})
        );
    }

    #[test]
    fn test_openapi_self_of_two_documents_where_one_is_added_under_it() {
        let first = json!({"openapi": "3.2.0", "$self": "a/z.json", "info": {"title": "first"}});
        let second = json!({"openapi": "3.2.0", "$self": "a/z.json", "info": {"title": "second"}});
        let error = Registry::new()
            .add("https://example.com/x.json", OpenApi::document(&first))
            .expect("Invalid resources")
            .add("https://example.com/a/z.json", OpenApi::document(&first))
            .expect("Invalid resources")
            .add("https://example.com/y.json", OpenApi::document(&second))
            .expect("Invalid resources")
            .add("https://example.com/a/a/z.json", json!({"type": "string"}))
            .expect("Invalid resources")
            .prepare()
            .expect_err("Two resources under one URI");
        assert_eq!(
            error.to_string(),
            "Two resources are registered under 'https://example.com/a/z.json'"
        );
    }

    #[test]
    fn test_openapi_documents_that_declare_one_id() {
        let first = json!({"openapi": "3.1.0", "components": {"schemas": {"Shared": {
            "$id": "https://example.com/shared",
            "title": "first"
        }}}});
        let second = json!({"openapi": "3.1.0", "components": {"schemas": {"Shared": {
            "$id": "https://example.com/shared",
            "title": "second"
        }}}});
        let registry = Registry::new()
            .add("https://example.com/b.json", OpenApi::document(&second))
            .expect("Invalid resources")
            .add("https://example.com/a.json", OpenApi::document(&first))
            .expect("Invalid resources")
            .prepare()
            .expect("Invalid resources");
        let resolver =
            registry.resolver(from_str("https://example.com/a.json").expect("Invalid URI"));
        assert_eq!(
            resolver
                .lookup("https://example.com/shared")
                .expect("Unresolved reference")
                .contents()["title"],
            json!("second")
        );
    }

    #[test]
    fn test_openapi_error_names_the_first_invalid_self() {
        let first = json!({"openapi": "3.2.0", "$self": "http://[first"});
        let second = json!({"openapi": "3.2.0", "$self": "http://[second"});
        let error = Registry::new()
            .add("https://example.com/b.json", OpenApi::document(&second))
            .expect("Invalid resources")
            .add("https://example.com/a.json", OpenApi::document(&first))
            .expect("Invalid resources")
            .prepare()
            .expect_err("Invalid `$self`");
        assert!(error.to_string().contains("http://[first"), "{error}");
    }

    #[test_case(&json!({"$id": SELF_URI, "type": "string"}); "root")]
    #[test_case(&json!({"$defs": {"name": {"$id": SELF_URI, "type": "string"}}}); "subschema")]
    fn test_openapi_self_names_a_schema_by_its_id(schema: &Value) {
        let document = openapi_document_with_self(&json!(SELF_URI));
        let error = Registry::new()
            .add(OPENAPI_URI, OpenApi::document(&document))
            .expect("Invalid resources")
            .add("https://example.com/schema.json", schema)
            .expect("Invalid resources")
            .prepare()
            .expect_err("Two resources under one URI");
        assert_eq!(
            error.to_string(),
            "Two resources are registered under 'https://example.com/api/openapi'"
        );
    }

    #[test]
    fn test_openapi_documents_that_name_each_other() {
        let first = json!({"openapi": "3.2.0", "$self": "https://example.com/b.json"});
        let second = json!({"openapi": "3.2.0", "$self": "https://example.com/a.json"});
        let error = Registry::new()
            .add("https://example.com/a.json", OpenApi::document(&first))
            .expect("Invalid resources")
            .add("https://example.com/b.json", OpenApi::document(&second))
            .expect("Invalid resources")
            .prepare()
            .expect_err("Two resources under one URI");
        assert_eq!(
            error.to_string(),
            "Two resources are registered under 'https://example.com/a.json'"
        );
    }

    #[test_case(OPENAPI_URI; "from the registered uri")]
    #[test_case(SELF_URI; "from self")]
    fn test_openapi_document_registered_under_its_self_too(base_uri: &str) {
        let document = openapi_document_with_self(&json!(SELF_URI));
        let registry = Registry::new()
            .add(OPENAPI_URI, OpenApi::document(&document))
            .expect("Invalid resources")
            .add(SELF_URI, OpenApi::document(&document))
            .expect("Invalid resources")
            .prepare()
            .expect("Invalid resources");
        let resolver = registry.resolver(from_str(base_uri).expect("Invalid URI"));
        assert_eq!(
            resolver
                .lookup("#owner")
                .expect("Unresolved reference")
                .contents(),
            &document["components"]["schemas"]["Owner"]
        );
    }

    #[test_case("https://example.com/api/openapi#owner"; "by self")]
    #[test_case("#owner"; "by the registered uri")]
    fn test_openapi_owned_document_with_self(reference: &str) {
        let registry = Registry::new()
            .add(
                OPENAPI_URI,
                OpenApi::document(openapi_document_with_self(&json!("/api/openapi"))),
            )
            .expect("Invalid resources")
            .prepare()
            .expect("Invalid resources");
        let resolver = registry.resolver(from_str(OPENAPI_URI).expect("Invalid URI"));
        assert_eq!(
            resolver
                .lookup(reference)
                .expect("Unresolved reference")
                .contents(),
            &openapi_document_with_self(&json!(SELF_URI))["components"]["schemas"]["Owner"]
        );
    }

    #[test_case(json!("3.1.0"); "3.1")]
    #[test_case(json!("3.1.2"); "3.1 patch")]
    #[test_case(json!("3.0.4"); "3.0")]
    #[test_case(json!("2.9.0"); "older major")]
    #[test_case(json!("3"); "no minor")]
    #[test_case(json!("latest"); "not a version")]
    #[test_case(json!(3.2); "not a string")]
    #[test_case(Value::Null; "no version")]
    fn test_openapi_self_is_not_read_before_3_2(version: Value) {
        let mut document = openapi_document_with_self(&json!(SELF_URI));
        document["openapi"] = version;
        assert_eq!(
            lookup_in_openapi(&document, "https://example.com/schemas/user")
                .expect("Unresolved reference"),
            document["components"]["schemas"]["User"]
        );
        assert!(lookup_in_openapi(&document, "https://example.com/api/openapi#owner").is_err());
    }

    #[test_case("3.2.1"; "3.2 patch")]
    #[test_case("3.3.0"; "later minor")]
    #[test_case("3.10.0"; "two digit minor")]
    #[test_case("4.0.0"; "later major")]
    fn test_openapi_self_is_read_from_3_2(version: &str) {
        let mut document = openapi_document_with_self(&json!(SELF_URI));
        document["openapi"] = json!(version);
        assert_eq!(
            lookup_in_openapi(&document, "https://example.com/api/openapi#owner")
                .expect("Unresolved reference"),
            document["components"]["schemas"]["Owner"]
        );
    }

    #[test]
    fn test_openapi_self_that_is_not_a_uri_reference() {
        let document = openapi_document_with_self(&json!("https://exa mple.com/%"));
        let error = Registry::new()
            .add(OPENAPI_URI, OpenApi::document(&document))
            .and_then(RegistryBuilder::prepare)
            .expect_err("Invalid URI reference");
        assert!(matches!(error, crate::Error::InvalidUri(_)), "{error:?}");
    }

    fn openapi_document_with_id_in_schema_objects() -> Value {
        json!({
            "openapi": "3.1.0",
            "paths": {"/users/{id}": {"get": {"responses": {"200": {"content": {"application/json": {
                "schema": {
                    "$id": "https://example.com/schemas/response",
                    "$defs": {"name": {"type": "integer"}},
                    "properties": {"name": {"$ref": "#/$defs/name"}}
                }
            }}}}}}},
            "components": {"schemas": {
                "User": {
                    "$id": "https://example.com/schemas/user",
                    "$defs": {"name": {"type": "string"}},
                    "properties": {
                        "name": {"$ref": "#/$defs/name"},
                        "pet": {"$id": "pet", "$defs": {"name": {"type": "null"}}}
                    }
                },
                "Legacy": {
                    "$schema": "http://json-schema.org/draft-07/schema#",
                    "$id": "https://example.com/schemas/legacy",
                    "definitions": {"name": {"type": "boolean"}}
                }
            }}
        })
    }

    #[test_case("#/components/schemas/User", "#/$defs/name", &json!({"type": "string"}); "schema object")]
    #[test_case("#/components/schemas/User/properties/name", "#/$defs/name", &json!({"type": "string"}); "inside a schema object")]
    #[test_case("#/components/schemas/User/properties/pet", "#/$defs/name", &json!({"type": "null"}); "nested id")]
    #[test_case("#/components/schemas/User", "pet#/$defs/name", &json!({"type": "null"}); "relative reference")]
    #[test_case("#/components/schemas/Legacy", "#/definitions/name", &json!({"type": "boolean"}); "older draft")]
    #[test_case("#/paths/~1users~1{id}/get/responses/200/content/application~1json/schema", "#/$defs/name", &json!({"type": "integer"}); "escaped pointer")]
    #[test_case("#/paths/~1users~1%7Bid%7D/get/responses/200/content/application~1json/schema/properties/name", "#/$defs/name", &json!({"type": "integer"}); "percent-encoded pointer")]
    fn test_openapi_pointer_into_schema_object_with_id_uses_its_base(
        pointer: &str,
        reference: &str,
        expected: &Value,
    ) {
        let document = openapi_document_with_id_in_schema_objects();
        let registry = Registry::new()
            .add(OPENAPI_URI, OpenApi::document(&document))
            .expect("Invalid resources")
            .prepare()
            .expect("Invalid resources");
        let resolver = registry.resolver(from_str(OPENAPI_URI).expect("Invalid URI"));
        let schema = resolver.lookup(pointer).expect("Unresolved pointer");
        assert_eq!(
            schema
                .resolver()
                .lookup(reference)
                .expect("Unresolved reference")
                .contents(),
            expected
        );
    }

    #[test_case("0"; "plain")]
    #[test_case("00"; "leading zero")]
    #[test_case("+0"; "plus sign")]
    fn test_openapi_pointer_through_array_index_uses_the_base_of_the_schema_object(index: &str) {
        let document = json!({"openapi": "3.1.0", "paths": {"/users": {"parameters": [{
            "name": "id",
            "in": "query",
            "schema": {
                "$id": "https://example.com/schemas/id",
                "$defs": {"name": {"type": "integer"}}
            }
        }]}}});
        let registry = Registry::new()
            .add(OPENAPI_URI, OpenApi::document(&document))
            .expect("Invalid resources")
            .prepare()
            .expect("Invalid resources");
        let resolver = registry.resolver(from_str(OPENAPI_URI).expect("Invalid URI"));
        let schema = resolver
            .lookup(&format!("#/paths/~1users/parameters/{index}/schema"))
            .expect("Unresolved pointer");
        assert_eq!(
            schema
                .resolver()
                .lookup("#/$defs/name")
                .expect("Unresolved reference")
                .contents(),
            &json!({"type": "integer"})
        );
    }

    #[test]
    fn test_openapi_pointer_into_schema_object_of_owned_document() {
        let registry = Registry::new()
            .add(
                OPENAPI_URI,
                OpenApi::document(openapi_document_with_id_in_schema_objects()),
            )
            .expect("Invalid resources")
            .prepare()
            .expect("Invalid resources");
        let resolver = registry.resolver(from_str(OPENAPI_URI).expect("Invalid URI"));
        let schema = resolver
            .lookup("#/components/schemas/User/properties/name")
            .expect("Unresolved pointer");
        assert_eq!(
            schema
                .resolver()
                .lookup("#/$defs/name")
                .expect("Unresolved reference")
                .contents(),
            &json!({"type": "string"})
        );
    }

    #[test]
    fn test_openapi_pointer_into_schema_object_reports_its_draft() {
        let document = openapi_document_with_id_in_schema_objects();
        let registry = Registry::new()
            .add(OPENAPI_URI, OpenApi::document(&document))
            .expect("Invalid resources")
            .prepare()
            .expect("Invalid resources");
        let resolver = registry.resolver(from_str(OPENAPI_URI).expect("Invalid URI"));
        let (_, _, draft) = resolver
            .lookup("#/components/schemas/Legacy")
            .expect("Unresolved pointer")
            .into_inner();
        assert_eq!(draft, Draft::Draft7);
    }

    #[test_case("#/components/schemas", &json!({"User": {"type": "string"}}); "map of schema objects")]
    #[test_case("#/info/title", &json!("Users"); "outside schema objects")]
    #[test_case("#/components/schemas/User/type", &json!("string"); "keyword value")]
    fn test_openapi_pointer_to_what_is_not_a_schema(pointer: &str, expected: &Value) {
        let document = json!({
            "openapi": "3.1.0",
            "info": {"title": "Users"},
            "components": {"schemas": {"User": {"type": "string"}}}
        });
        assert_eq!(
            lookup_in_openapi(&document, pointer).expect("Unresolved pointer"),
            *expected
        );
    }

    #[test_case("#/components/schemas/Missing", "Pointer '/components/schemas/Missing' does not exist"; "missing schema object")]
    #[test_case("#/components/schemas/User/properties/missing", "Pointer '/components/schemas/User/properties/missing' does not exist"; "missing inside a schema object")]
    #[test_case("#/components/schemas/Either/anyOf/first", "Failed to parse array index 'first' in pointer '/components/schemas/Either/anyOf/first'"; "invalid array index inside a schema object")]
    fn test_openapi_pointer_error_names_the_whole_pointer(pointer: &str, expected: &str) {
        let document = json!({"openapi": "3.1.0", "components": {"schemas": {
            "User": {"properties": {"name": {"type": "string"}}},
            "Either": {"anyOf": [{"type": "string"}]}
        }}});
        let error = lookup_in_openapi(&document, pointer).expect_err("Unresolved pointer");
        assert_eq!(error.to_string(), expected);
    }

    #[test_case("#/components/schemas/User/properties/first%20name/type"; "space")]
    #[test_case("#/components/schemas/User/properties/100%25/type"; "percent sign")]
    #[test_case("#/components/schemas/User/properties/a%2520b/type"; "percent sign before two digits")]
    #[test_case("#/components/schemas/Us%65r/properties/first%20name/type"; "in the name of the schema object too")]
    fn test_openapi_pointer_with_percent_encoding_inside_schema_object(pointer: &str) {
        let document = json!({"openapi": "3.1.0", "components": {"schemas": {
            "User": {"properties": {
                "first name": {"type": "string"},
                "100%": {"type": "string"},
                "a%20b": {"type": "string"}
            }}
        }}});
        assert_eq!(
            lookup_in_openapi(&document, pointer).expect("Unresolved pointer"),
            json!("string")
        );
    }

    #[test]
    fn test_openapi_pointer_with_invalid_percent_encoding() {
        let document = openapi_document_with_id_in_schema_objects();
        assert!(matches!(
            lookup_in_openapi(&document, "#/components/schemas/%FF"),
            Err(crate::Error::InvalidPercentEncoding { .. })
        ));
    }

    #[test_case(&json!({"paths": 5, "components": {"schemas": {"User": {"$anchor": "target"}}}}); "number for path items")]
    #[test_case(&json!({"components": {"schemas": 5, "parameters": {"Id": {"schema": {"$anchor": "target"}}}}}); "number for a map of schema objects")]
    #[test_case(&json!({"components": {"parameters": {"Broken": 5, "Id": {"schema": {"$anchor": "target"}}}}}); "number for a parameter")]
    #[test_case(&json!({"components": {"parameters": {"Broken": {"schema": 5}, "Id": {"schema": {"$anchor": "target"}}}}}); "number for a schema object")]
    #[test_case(&json!({"paths": {"/users": {"parameters": [5, {"schema": {"$anchor": "target"}}]}}}); "number among parameters")]
    #[test_case(&json!({"paths": {"/users": {"parameters": {"schema": {}}, "get": {"parameters": [{"schema": {"$anchor": "target"}}]}}}}); "object for a list of parameters")]
    fn test_openapi_field_of_unexpected_type_is_skipped(document: &Value) {
        let mut document = document.clone();
        document["openapi"] = json!("3.1.0");
        assert_eq!(
            lookup_in_openapi(&document, "#target").expect("Unresolved anchor"),
            json!({"$anchor": "target"})
        );
    }

    #[test]
    fn test_openapi_duplicate_anchor_resolves_to_last_schema_object() {
        let document = json!({"openapi": "3.1.0", "components": {"schemas": {
            "First": {"$anchor": "target", "title": "first"},
            "Second": {"$anchor": "target", "title": "second"}
        }}});
        assert_eq!(
            lookup_in_openapi(&document, "#target").expect("Unresolved anchor"),
            json!({"$anchor": "target", "title": "second"})
        );
    }

    #[test]
    fn test_openapi_document_added_to_prepared_registry() {
        let prepared = Registry::new()
            .add("https://example.com/name.json", json!({"type": "string"}))
            .expect("Invalid resources")
            .prepare()
            .expect("Invalid resources");
        let document = json!({"openapi": "3.1.0", "components": {"schemas": {"User": {
            "$anchor": "target",
            "$ref": "https://example.com/name.json"
        }}}});
        let registry = prepared
            .add(OPENAPI_URI, OpenApi::document(&document))
            .expect("Invalid resources")
            .prepare()
            .expect("Invalid resources");
        let resolver = registry.resolver(from_str(OPENAPI_URI).expect("Invalid URI"));
        let found = resolver.lookup("#target").expect("Unresolved anchor");
        assert_eq!(
            found
                .resolver()
                .lookup("https://example.com/name.json")
                .expect("Unresolved reference")
                .contents(),
            &json!({"type": "string"})
        );
    }

    #[test]
    fn test_openapi_schema_object_with_own_dialect() {
        let schema = json!({"$schema": "https://example.com/dialect", "$anchor": "target"});
        let document =
            json!({"openapi": "3.1.0", "components": {"schemas": {"User": schema.clone()}}});
        assert_eq!(
            lookup_in_openapi(&document, "#target").expect("Unresolved anchor"),
            schema
        );
    }

    #[test_case(Draft::Draft202012, &json!({"$schema": "http://json-schema.org/draft-07/schema#", "$id": "#target"}); "declared draft wins")]
    #[test_case(Draft::Draft7, &json!({"$id": "#target"}); "builder draft applies to a schema that declares none")]
    fn test_openapi_schema_object_draft_with_builder_draft(draft: Draft, schema: &Value) {
        let document =
            json!({"openapi": "3.1.0", "components": {"schemas": {"User": schema.clone()}}});
        let registry = Registry::new()
            .draft(draft)
            .add(OPENAPI_URI, OpenApi::document(&document))
            .expect("Invalid resources")
            .prepare()
            .expect("Invalid resources");
        let resolver = registry.resolver(from_str(OPENAPI_URI).expect("Invalid URI"));
        assert_eq!(
            resolver
                .lookup("#target")
                .expect("Unresolved anchor")
                .contents(),
            schema
        );
    }

    #[test]
    fn test_openapi_relative_id_resolves_against_document_uri() {
        let document = json!({
            "openapi": "3.1.0",
            "components": {"schemas": {"User": {"$id": "schemas/user", "type": "object"}}}
        });
        assert_eq!(
            lookup_in_openapi(&document, "https://example.com/schemas/user")
                .expect("Unresolved reference"),
            json!({"$id": "schemas/user", "type": "object"})
        );
    }

    fn draft_of_target(document: &Value) -> Draft {
        let registry = Registry::new()
            .add(OPENAPI_URI, OpenApi::document(document))
            .expect("Invalid resources")
            .prepare()
            .expect("Invalid resources");
        let resolver = registry.resolver(from_str(OPENAPI_URI).expect("Invalid URI"));
        let (_, _, draft) = resolver
            .lookup("#target")
            .expect("Unresolved anchor")
            .into_inner();
        draft
    }

    #[test_case("https://spec.openapis.org/oas/3.1/dialect/base"; "3.1 base dialect")]
    #[test_case("https://spec.openapis.org/oas/3.1/dialect/2024-11-10"; "3.1 dated dialect")]
    #[test_case("https://example.com/dialect"; "dialect of its own")]
    #[test_case("https://json-schema.org/draft/2020-12/schema"; "2020-12")]
    fn test_openapi_schema_dialect_declared_by_document(dialect: &str) {
        let document = json!({
            "openapi": "3.1.0",
            "jsonSchemaDialect": dialect,
            "components": {"schemas": {"User": target()}}
        });
        assert_eq!(draft_of_target(&document), Draft::Draft202012);
    }

    #[test_case("https://spec.openapis.org/oas/3.1/dialect/base"; "3.1 base dialect")]
    #[test_case("https://spec.openapis.org/oas/3.1/dialect/2024-11-10"; "3.1 dated dialect")]
    #[test_case("https://example.com/dialect"; "dialect of its own")]
    #[test_case("https://json-schema.org/draft/2020-12/schema"; "2020-12")]
    fn test_openapi_schema_dialect_declared_by_schema_object(dialect: &str) {
        let mut schema = target();
        schema["$schema"] = json!(dialect);
        let document = json!({
            "openapi": "3.1.0",
            "components": {"schemas": {"User": schema}}
        });
        assert_eq!(draft_of_target(&document), Draft::Draft202012);
    }

    #[test]
    fn test_openapi_schema_object_in_older_draft() {
        let document = json!({
            "openapi": "3.1.0",
            "jsonSchemaDialect": "http://json-schema.org/draft-07/schema#",
            "components": {"schemas": {"User": {"$id": "#target", "type": "string"}}}
        });
        assert_eq!(
            lookup_in_openapi(&document, "#target").expect("Unresolved anchor"),
            json!({"$id": "#target", "type": "string"})
        );
    }

    fn openapi_document() -> Value {
        json!({"openapi": "3.1.0", "components": {"schemas": {"User": target()}}})
    }

    #[test_case(Registry::new().add(OPENAPI_URI, OpenApi::document(openapi_document())); "owned")]
    #[test_case(Registry::new().add(OPENAPI_URI, OpenApi::document(Arc::new(openapi_document()))); "shared")]
    fn test_openapi_document_not_borrowed(builder: Result<RegistryBuilder<'static>, crate::Error>) {
        let registry = builder
            .expect("Invalid resources")
            .prepare()
            .expect("Invalid resources");
        let resolver = registry.resolver(from_str(OPENAPI_URI).expect("Invalid URI"));
        assert_eq!(
            resolver
                .lookup("#target")
                .expect("Unresolved anchor")
                .contents(),
            &target()
        );
    }

    #[test]
    fn test_openapi_external_reference_in_schema_object_is_retrieved() {
        let document = json!({
            "openapi": "3.1.0",
            "components": {"schemas": {"User": {"$ref": "https://example.com/name.json"}}}
        });
        let retriever =
            create_test_retriever(&[("https://example.com/name.json", json!({"type": "string"}))]);
        let registry = Registry::new()
            .retriever(retriever)
            .add(OPENAPI_URI, OpenApi::document(&document))
            .expect("Invalid resources")
            .prepare()
            .expect("Invalid resources");
        assert!(registry.contains_resource("https://example.com/name.json"));
    }

    #[test]
    fn test_prepare_merges_anchor_entries_for_shared_effective_uri() {
        let registry = Registry::new()
            .add(
                "http://example.com/root",
                json!({
                    "$schema": "https://json-schema.org/draft/2020-12/schema",
                    "$defs": {
                        "first": {
                            "$anchor": "first",
                            "type": "string"
                        },
                        "second": {
                            "$anchor": "second",
                            "type": "integer"
                        }
                    }
                }),
            )
            .expect("Invalid resources")
            .prepare()
            .expect("Invalid resources");

        let resolver = registry.resolver(from_str("http://example.com/root").expect("Invalid URI"));

        assert_eq!(
            resolver
                .lookup("#first")
                .expect("First anchor should resolve")
                .contents(),
            &json!({
                "$anchor": "first",
                "type": "string"
            })
        );
        assert_eq!(
            resolver
                .lookup("#second")
                .expect("Second anchor should resolve")
                .contents(),
            &json!({
                "$anchor": "second",
                "type": "integer"
            })
        );
    }

    #[test]
    fn test_relative_uri_without_base() {
        let schema = Draft::Draft202012.create_resource(json!({"$ref": "./virtualNetwork.json"}));
        let error = Registry::new()
            .add("json-schema:///", schema)
            .expect("Root resource should be accepted")
            .prepare()
            .expect_err("Should fail");
        assert_eq!(error.to_string(), "Resource './virtualNetwork.json' is not present in a registry and retrieving it failed: No base URI is available");
    }

    #[test]
    fn test_prepare_requires_registered_custom_meta_schema() {
        let base_registry = Registry::new()
            .add(
                "http://example.com/root",
                Resource::from_contents(json!({"type": "object"})),
            )
            .expect("Base registry should be created")
            .prepare()
            .expect("Base registry should be created");

        let custom_schema = Resource::from_contents(json!({
            "$id": "http://example.com/custom",
            "$schema": "http://example.com/meta/custom",
            "type": "string"
        }));

        let error = base_registry
            .add("http://example.com/custom", custom_schema)
            .expect("Schema should be accepted")
            .prepare()
            .expect_err("Extending registry must fail when the custom $schema is not registered");

        let error_msg = error.to_string();
        assert_eq!(
            error_msg,
            "Unknown meta-schema: 'http://example.com/meta/custom'. Custom meta-schemas must be registered in the registry before use"
        );
    }

    #[test_case("https://json-schema.org/draft/2020-12/meta/format-assertion")]
    #[test_case("https://json-schema.org/draft/2019-09/meta/format")]
    fn test_prepare_accepts_bundled_meta_schema(meta_schema: &str) {
        let registry = Registry::new()
            .add(
                "http://example.com/root",
                Resource::from_contents(json!({"$schema": meta_schema, "format": "ipv4"})),
            )
            .expect("Schema should be accepted")
            .prepare()
            .expect("Bundled meta-schemas need no registration");

        let meta_uri = from_str(meta_schema).expect("Valid URI");
        assert!(registry.resource_by_uri(&meta_uri).is_some());
    }

    #[test]
    fn test_prepare_accepts_registered_custom_meta_schema_fragment() {
        let meta_schema = Resource::from_contents(json!({
            "$id": "http://example.com/meta/custom#",
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "type": "object"
        }));

        let registry = Registry::new()
            .add("http://example.com/meta/custom#", meta_schema)
            .expect("Meta-schema should be registered successfully")
            .prepare()
            .expect("Meta-schema should be registered successfully");

        let schema = Resource::from_contents(json!({
            "$id": "http://example.com/schemas/my-schema",
            "$schema": "http://example.com/meta/custom#",
            "type": "string"
        }));

        registry
            .add("http://example.com/schemas/my-schema", schema)
            .expect("Schema should be accepted")
            .prepare()
            .expect("Schema should accept registered meta-schema URI with trailing '#'");
    }

    #[test]
    fn test_chained_custom_meta_schemas() {
        // Meta-schema B (uses standard Draft 2020-12)
        let meta_schema_b = json!({
            "$id": "json-schema:///meta/level-b",
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "$vocabulary": {
                "https://json-schema.org/draft/2020-12/vocab/core": true,
                "https://json-schema.org/draft/2020-12/vocab/validation": true,
            },
            "type": "object",
            "properties": {
                "customProperty": {"type": "string"}
            }
        });

        // Meta-schema A (uses Meta-schema B)
        let meta_schema_a = json!({
            "$id": "json-schema:///meta/level-a",
            "$schema": "json-schema:///meta/level-b",
            "customProperty": "level-a-meta",
            "type": "object"
        });

        // Schema (uses Meta-schema A)
        let schema = json!({
            "$id": "json-schema:///schemas/my-schema",
            "$schema": "json-schema:///meta/level-a",
            "customProperty": "my-schema",
            "type": "string"
        });

        // All resources are provided upfront, so no external retrieval should occur
        Registry::new()
            .add(
                "json-schema:///meta/level-b",
                Resource::from_contents(meta_schema_b),
            )
            .expect("Meta-schema should be accepted")
            .add(
                "json-schema:///meta/level-a",
                Resource::from_contents(meta_schema_a),
            )
            .expect("Meta-schema should be accepted")
            .add(
                "json-schema:///schemas/my-schema",
                Resource::from_contents(schema),
            )
            .expect("Schema should be accepted")
            .prepare()
            .expect("Chained custom meta-schemas should be accepted when all are registered");
    }

    struct TestRetriever {
        schemas: AHashMap<String, Value>,
    }

    impl TestRetriever {
        fn new(schemas: AHashMap<String, Value>) -> Self {
            TestRetriever { schemas }
        }
    }

    impl Retrieve for TestRetriever {
        fn retrieve(
            &self,
            uri: &Uri<String>,
        ) -> Result<Value, Box<dyn std::error::Error + Send + Sync>> {
            if let Some(value) = self.schemas.get(uri.as_str()) {
                Ok(value.clone())
            } else {
                Err(format!("Failed to find {uri}").into())
            }
        }
    }

    fn create_test_retriever(schemas: &[(&str, Value)]) -> TestRetriever {
        TestRetriever::new(
            schemas
                .iter()
                .map(|&(k, ref v)| (k.to_string(), v.clone()))
                .collect(),
        )
    }

    #[test]
    fn test_registry_builder_uses_custom_draft() {
        let registry = Registry::new()
            .draft(Draft::Draft4)
            .add("urn:test", json!({}))
            .expect("Resource should be accepted")
            .prepare()
            .expect("Registry should prepare");

        let uri = from_str("urn:test").expect("Invalid test URI");
        assert_eq!(
            registry.resource_by_uri(&uri).unwrap().draft(),
            Draft::Draft4
        );
    }

    #[test]
    fn test_registry_builder_uses_custom_retriever() {
        let registry = Registry::new()
            .retriever(create_test_retriever(&[(
                "http://example.com/remote",
                json!({"type": "string"}),
            )]))
            .add(
                "http://example.com/root",
                json!({"$ref": "http://example.com/remote"}),
            )
            .expect("Resource should be accepted")
            .prepare()
            .expect("Registry should prepare");

        assert!(registry.contains_resource("http://example.com/remote"));
    }

    #[test]
    fn test_default_retriever_with_remote_refs() {
        let result = Registry::new()
            .add(
                "http://example.com/schema1",
                Resource::from_contents(json!({"$ref": "http://example.com/schema2"})),
            )
            .expect("Resource should be accepted")
            .prepare();
        let error = result.expect_err("Should fail");
        assert_eq!(error.to_string(), "Resource 'http://example.com/schema2' is not present in a registry and retrieving it failed: Default retriever does not fetch resources");
        assert!(error.source().is_some());
    }

    #[test]
    fn test_prepared_registry_can_be_extended_via_add() {
        let original = Registry::new()
            .add("urn:one", json!({"type": "string"}))
            .expect("Resource should be accepted")
            .prepare()
            .expect("Registry should prepare");

        let registry = original
            .add("urn:two", json!({"type": "integer"}))
            .expect("Resource should be accepted")
            .prepare()
            .expect("Registry should prepare");

        assert!(original.contains_resource("urn:one"));
        assert!(!original.contains_resource("urn:two"));
        assert!(registry.contains_resource("urn:one"));
        assert!(registry.contains_resource("urn:two"));
    }

    #[test_case("#name"; "anchor")]
    #[test_case("#node"; "dynamic anchor")]
    fn test_resource_added_over_a_prepared_one_replaces_its_anchors(reference: &str) {
        let original = Registry::new()
            .add(
                "https://example.com/schema.json",
                json!({"$defs": {
                    "name": {"$anchor": "name", "type": "string"},
                    "node": {"$dynamicAnchor": "node", "type": "object"}
                }}),
            )
            .expect("Resource should be accepted")
            .prepare()
            .expect("Registry should prepare");
        let registry = original
            .add(
                "https://example.com/schema.json",
                json!({"type": "integer"}),
            )
            .expect("Resource should be accepted")
            .prepare()
            .expect("Registry should prepare");
        let resolver =
            registry.resolver(from_str("https://example.com/schema.json").expect("Invalid URI"));
        let error = resolver.lookup(reference).expect_err("No such anchor");
        assert_eq!(
            error.to_string(),
            format!("Anchor '{}' does not exist", &reference[1..])
        );
    }

    #[test]
    fn test_prepared_registry_can_be_extended_via_extend() {
        let original = Registry::new()
            .add("urn:one", json!({"type": "string"}))
            .expect("Resource should be accepted")
            .prepare()
            .expect("Registry should prepare");

        let registry = original
            .extend([
                ("urn:two", json!({"type": "integer"})),
                ("urn:three", json!({"type": "boolean"})),
            ])
            .expect("Resources should be accepted")
            .prepare()
            .expect("Registry should prepare");

        assert!(original.contains_resource("urn:one"));
        assert!(!original.contains_resource("urn:two"));
        assert!(!original.contains_resource("urn:three"));
        assert!(registry.contains_resource("urn:one"));
        assert!(registry.contains_resource("urn:two"));
        assert!(registry.contains_resource("urn:three"));
    }

    #[test]
    fn test_registry_builder_accepts_borrowed_values() {
        let schema = json!({"type": "string"});
        let registry = Registry::new()
            .add("urn:test", &schema)
            .expect("Resource should be accepted")
            .prepare()
            .expect("Registry should prepare");

        assert!(registry.contains_resource("urn:test"));
    }

    #[test]
    fn test_registry_builder_accepts_arc_values() {
        let schema = Arc::new(json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "$id": "https://example.com/root",
            "$defs": { "item": { "type": "string" } },
            "items": { "$ref": "#/$defs/item" }
        }));
        let registry = Registry::new()
            .add("https://example.com/root", Arc::clone(&schema))
            .expect("Resource should be accepted")
            .prepare()
            .expect("Registry should prepare");

        assert!(registry.contains_resource("https://example.com/root"));
        let uri = from_str("https://example.com/root").expect("Invalid test URI");
        let resource = registry.resource_by_uri(&uri).unwrap();
        // Draft detected from the shared contents, which flowed through the crawl.
        assert_eq!(resource.draft(), Draft::Draft202012);
        assert!(resource.contents().get("$defs").is_some());
        // Adding the Arc must not consume or clone the contents; the caller keeps it.
        assert_eq!(schema["$id"], json!("https://example.com/root"));
    }

    #[test]
    fn test_registry_builder_accepts_borrowed_resources() {
        let schema = Draft::Draft4.create_resource(json!({"type": "string"}));
        let registry = Registry::new()
            .add("urn:test", &schema)
            .expect("Resource should be accepted")
            .prepare()
            .expect("Registry should prepare");

        let uri = from_str("urn:test").expect("Invalid test URI");
        assert_eq!(
            registry.resource_by_uri(&uri).unwrap().draft(),
            Draft::Draft4
        );
    }

    #[test]
    fn test_registry_with_duplicate_input_uris() {
        let registry = Registry::new()
            .add(
                "http://example.com/schema",
                json!({
                    "type": "object",
                    "properties": {
                        "foo": { "type": "string" }
                    }
                }),
            )
            .expect("First resource should be accepted")
            .add(
                "http://example.com/schema",
                json!({
                    "type": "object",
                    "properties": {
                        "bar": { "type": "number" }
                    }
                }),
            )
            .expect("Second resource should overwrite the first")
            .prepare()
            .expect("Registry should prepare");

        let uri = from_str("http://example.com/schema").expect("Invalid schema URI");
        let resource = registry.resource_by_uri(&uri).unwrap();
        let properties = resource
            .contents()
            .get("properties")
            .and_then(|v| v.as_object())
            .unwrap();

        assert!(
            !properties.contains_key("foo"),
            "Registry should replace the earlier explicit input resource"
        );
        assert!(properties.contains_key("bar"));
    }

    #[test]
    fn test_resolver_debug() {
        let registry = SPECIFICATIONS
            .add("http://example.com", json!({}))
            .expect("Invalid resource")
            .prepare()
            .expect("Invalid resource");
        let resolver =
            registry.resolver(from_str("http://127.0.0.1/schema").expect("Invalid base URI"));
        assert_eq!(
            format!("{resolver:?}"),
            "Resolver { base_uri: \"http://127.0.0.1/schema\", scopes: \"[]\" }"
        );
    }

    #[test]
    fn test_prepare_with_specifications_registry() {
        let registry = SPECIFICATIONS
            .add("http://example.com", json!({}))
            .expect("Invalid resource")
            .prepare()
            .expect("Invalid resource");
        let resolver = registry.resolver(from_str("").expect("Invalid base URI"));
        let resolved = resolver
            .lookup("http://json-schema.org/draft-06/schema#/definitions/schemaArray")
            .expect("Lookup failed");
        assert_eq!(
            resolved.contents(),
            &json!({
                "type": "array",
                "minItems": 1,
                "items": { "$ref": "#" }
            })
        );
    }

    #[test]
    fn test_prepare_preserves_existing_local_entries() {
        let original = Registry::new()
            .add(
                "http://example.com/root",
                Resource::from_contents(json!({
                    "$defs": {
                        "embedded": {
                            "$id": "http://example.com/embedded",
                            "type": "string"
                        }
                    }
                })),
            )
            .expect("Invalid root schema")
            .prepare()
            .expect("Invalid root schema");

        let extended = original
            .add(
                "http://example.com/other",
                Resource::from_contents(json!({"type": "number"})),
            )
            .expect("Registry extension should succeed")
            .prepare()
            .expect("Registry extension should succeed");

        let resolver = extended.resolver(from_str("").expect("Invalid base URI"));
        let embedded = resolver
            .lookup("http://example.com/embedded")
            .expect("Embedded subresource URI should stay indexed after extension");
        assert_eq!(
            embedded.contents(),
            &json!({
                "$id": "http://example.com/embedded",
                "type": "string"
            })
        );
    }

    #[test]
    fn test_invalid_reference() {
        let resource = Draft::Draft202012.create_resource(json!({"$schema": "$##"}));
        let _ = Registry::new()
            .add("http://#/", resource)
            .and_then(crate::registry::RegistryBuilder::prepare);
    }
}

#[cfg(all(test, feature = "retrieve-async"))]
mod async_tests {
    use crate::{uri, DefaultRetriever, Draft, OpenApi, Registry, Resource, Uri};
    use ahash::AHashMap;
    use serde_json::{json, Value};
    use std::{
        error::Error,
        sync::atomic::{AtomicUsize, Ordering},
    };

    struct TestAsyncRetriever {
        schemas: AHashMap<String, Value>,
    }

    impl TestAsyncRetriever {
        fn with_schema(uri: impl Into<String>, schema: Value) -> Self {
            TestAsyncRetriever {
                schemas: { AHashMap::from_iter([(uri.into(), schema)]) },
            }
        }
    }

    #[cfg_attr(target_family = "wasm", async_trait::async_trait(?Send))]
    #[cfg_attr(not(target_family = "wasm"), async_trait::async_trait)]
    impl crate::AsyncRetrieve for TestAsyncRetriever {
        async fn retrieve(
            &self,
            uri: &Uri<String>,
        ) -> Result<Value, Box<dyn std::error::Error + Send + Sync>> {
            self.schemas
                .get(uri.as_str())
                .cloned()
                .ok_or_else(|| "Schema not found".into())
        }
    }

    #[tokio::test]
    async fn test_default_async_retriever_with_remote_refs() {
        let result = Registry::new()
            .async_retriever(DefaultRetriever)
            .add(
                "http://example.com/schema1",
                Resource::from_contents(json!({"$ref": "http://example.com/schema2"})),
            )
            .expect("Resource should be accepted")
            .async_prepare()
            .await;

        let error = result.expect_err("Should fail");
        assert_eq!(error.to_string(), "Resource 'http://example.com/schema2' is not present in a registry and retrieving it failed: Default retriever does not fetch resources");
        assert!(error.source().is_some());
    }

    #[tokio::test]
    async fn test_async_prepare() {
        let _registry = Registry::new()
            .async_retriever(DefaultRetriever)
            .add("", Draft::default().create_resource(json!({})))
            .expect("Invalid resources")
            .async_prepare()
            .await
            .expect("Invalid resources");
    }

    #[tokio::test]
    async fn test_async_registry_with_duplicate_input_uris() {
        let registry = Registry::new()
            .async_retriever(DefaultRetriever)
            .add(
                "http://example.com/schema",
                json!({
                    "type": "object",
                    "properties": {
                        "foo": { "type": "string" }
                    }
                }),
            )
            .expect("First resource should be accepted")
            .add(
                "http://example.com/schema",
                json!({
                    "type": "object",
                    "properties": {
                        "bar": { "type": "number" }
                    }
                }),
            )
            .expect("Second resource should overwrite the first")
            .async_prepare()
            .await
            .expect("Registry should prepare");

        let uri = uri::from_str("http://example.com/schema").expect("Invalid schema URI");
        let resource = registry.resource_by_uri(&uri).unwrap();
        let properties = resource
            .contents()
            .get("properties")
            .and_then(|v| v.as_object())
            .unwrap();

        assert!(
            !properties.contains_key("foo"),
            "Registry should replace the earlier explicit input resource"
        );
        assert!(properties.contains_key("bar"));
    }

    #[tokio::test]
    async fn test_async_prepare_rejects_id_equal_to_openapi_self() {
        let document = json!({"openapi": "3.2.0", "$self": "http://example.com/api/openapi"});
        let error = Registry::new()
            .async_retriever(DefaultRetriever)
            .add(
                "http://example.com/openapi.json",
                OpenApi::document(&document),
            )
            .expect("Invalid resources")
            .add(
                "http://example.com/schema.json",
                json!({"$id": "http://example.com/api/openapi", "type": "string"}),
            )
            .expect("Invalid resources")
            .async_prepare()
            .await
            .expect_err("Two resources under one URI");
        assert_eq!(
            error.to_string(),
            "Two resources are registered under 'http://example.com/api/openapi'"
        );
    }

    #[tokio::test]
    async fn test_async_prepare_over_registry_with_openapi_document() {
        let document = json!({"openapi": "3.1.0", "components": {"schemas": {
            "Pet": {"$id": "http://example.com/pet", "properties": {"name": {}}}
        }}});
        let original = Registry::new()
            .add(
                "http://example.com/openapi.json",
                OpenApi::document(&document),
            )
            .expect("Invalid resources")
            .prepare()
            .expect("Invalid resources");
        let registry = original
            .add("http://example.com/schema.json", json!({"type": "string"}))
            .expect("Invalid resources")
            .async_retriever(DefaultRetriever)
            .async_prepare()
            .await
            .expect("Invalid resources");
        let resolver = registry
            .resolver(uri::from_str("http://example.com/openapi.json").expect("Invalid URI"));
        assert_eq!(
            resolver
                .lookup("#/components/schemas/Pet/properties/name")
                .expect("Unresolved pointer")
                .resolver()
                .base_uri()
                .as_str(),
            "http://example.com/pet"
        );
    }

    #[tokio::test]
    async fn test_async_prepare_resolves_anchor_in_openapi_schema_object() {
        let document = json!({
            "openapi": "3.1.0",
            "components": {"schemas": {
                "User": {"$anchor": "target", "$ref": "http://example.com/schema2"},
                "Pet": {"$id": "http://example.com/pet", "properties": {"name": {}}}
            }}
        });
        let registry = Registry::new()
            .async_retriever(TestAsyncRetriever::with_schema(
                "http://example.com/schema2",
                json!({"type": "object"}),
            ))
            .add(
                "http://example.com/openapi.json",
                OpenApi::document(&document),
            )
            .expect("Invalid resources")
            .async_prepare()
            .await
            .expect("Invalid resources");
        let resolver = registry
            .resolver(uri::from_str("http://example.com/openapi.json").expect("Invalid URI"));
        assert_eq!(
            resolver
                .lookup("#target")
                .expect("Unresolved anchor")
                .contents(),
            &document["components"]["schemas"]["User"]
        );
        assert_eq!(
            resolver
                .lookup("#/components/schemas/Pet/properties/name")
                .expect("Unresolved pointer")
                .resolver()
                .base_uri()
                .as_str(),
            "http://example.com/pet"
        );
        assert!(registry.contains_resource("http://example.com/schema2"));
    }

    #[tokio::test]
    async fn test_registry_builder_async_prepare_uses_async_retriever() {
        let registry = Registry::new()
            .async_retriever(TestAsyncRetriever::with_schema(
                "http://example.com/schema2",
                json!({"type": "object"}),
            ))
            .add(
                "http://example.com",
                json!({"$ref": "http://example.com/schema2"}),
            )
            .expect("Resource should be accepted")
            .async_prepare()
            .await
            .expect("Registry should prepare");

        let resolver = registry.resolver(uri::from_str("").expect("Invalid base URI"));
        let resolved = resolver
            .lookup("http://example.com/schema2")
            .expect("Lookup failed");
        assert_eq!(resolved.contents(), &json!({"type": "object"}));
    }

    #[tokio::test]
    async fn test_async_prepare_with_remote_resource() {
        let retriever = TestAsyncRetriever::with_schema(
            "http://example.com/schema2",
            json!({"type": "object"}),
        );

        let registry = Registry::new()
            .async_retriever(retriever)
            .add(
                "http://example.com",
                Resource::from_contents(json!({"$ref": "http://example.com/schema2"})),
            )
            .expect("Invalid resource")
            .async_prepare()
            .await
            .expect("Invalid resource");

        let resolver = registry.resolver(uri::from_str("").expect("Invalid base URI"));
        let resolved = resolver
            .lookup("http://example.com/schema2")
            .expect("Lookup failed");
        assert_eq!(resolved.contents(), &json!({"type": "object"}));
    }

    #[tokio::test]
    async fn test_async_prepare_preserves_existing_local_entries() {
        let original = Registry::new()
            .async_retriever(DefaultRetriever)
            .add(
                "http://example.com/root",
                Resource::from_contents(json!({
                    "$defs": {
                        "embedded": {
                            "$id": "http://example.com/embedded",
                            "type": "string"
                        }
                    }
                })),
            )
            .expect("Invalid root schema")
            .async_prepare()
            .await
            .expect("Invalid root schema");

        let extended = original
            .add(
                "http://example.com/other",
                Resource::from_contents(json!({"type": "number"})),
            )
            .expect("Registry extension should succeed")
            .async_prepare()
            .await
            .expect("Registry extension should succeed");

        let resolver = extended.resolver(uri::from_str("").expect("Invalid base URI"));
        let embedded = resolver
            .lookup("http://example.com/embedded")
            .expect("Embedded subresource URI should stay indexed after async extension");
        assert_eq!(
            embedded.contents(),
            &json!({
                "$id": "http://example.com/embedded",
                "type": "string"
            })
        );
    }

    #[tokio::test]
    async fn test_async_registry_with_multiple_refs() {
        let retriever = TestAsyncRetriever {
            schemas: AHashMap::from_iter([
                (
                    "http://example.com/schema2".to_string(),
                    json!({"type": "object"}),
                ),
                (
                    "http://example.com/schema3".to_string(),
                    json!({"type": "string"}),
                ),
            ]),
        };

        let registry = Registry::new()
            .async_retriever(retriever)
            .add(
                "http://example.com/schema1",
                Resource::from_contents(json!({
                    "type": "object",
                    "properties": {
                        "obj": {"$ref": "http://example.com/schema2"},
                        "str": {"$ref": "http://example.com/schema3"}
                    }
                })),
            )
            .expect("Invalid resource")
            .async_prepare()
            .await
            .expect("Invalid resource");

        let resolver = registry.resolver(uri::from_str("").expect("Invalid base URI"));

        let resolved2 = resolver
            .lookup("http://example.com/schema2")
            .expect("Lookup failed");
        assert_eq!(resolved2.contents(), &json!({"type": "object"}));

        let resolved3 = resolver
            .lookup("http://example.com/schema3")
            .expect("Lookup failed");
        assert_eq!(resolved3.contents(), &json!({"type": "string"}));
    }

    #[tokio::test]
    async fn test_async_registry_with_nested_refs() {
        let retriever = TestAsyncRetriever {
            schemas: AHashMap::from_iter([
                (
                    "http://example.com/address".to_string(),
                    json!({
                        "type": "object",
                        "properties": {
                            "street": {"type": "string"},
                            "city": {"$ref": "http://example.com/city"}
                        }
                    }),
                ),
                (
                    "http://example.com/city".to_string(),
                    json!({
                        "type": "string",
                        "minLength": 1
                    }),
                ),
            ]),
        };

        let registry = Registry::new()
            .async_retriever(retriever)
            .add(
                "http://example.com/person",
                Resource::from_contents(json!({
                    "type": "object",
                    "properties": {
                        "name": {"type": "string"},
                        "address": {"$ref": "http://example.com/address"}
                    }
                })),
            )
            .expect("Invalid resource")
            .async_prepare()
            .await
            .expect("Invalid resource");

        let resolver = registry.resolver(uri::from_str("").expect("Invalid base URI"));

        let resolved = resolver
            .lookup("http://example.com/city")
            .expect("Lookup failed");
        assert_eq!(
            resolved.contents(),
            &json!({"type": "string", "minLength": 1})
        );
    }

    // Refs to one external document under different fragments retrieve it once.
    #[tokio::test]
    async fn test_async_registry_with_duplicate_fragment_refs() {
        static FETCH_COUNT: AtomicUsize = AtomicUsize::new(0);

        struct CountingRetriever {
            inner: TestAsyncRetriever,
        }

        #[cfg_attr(target_family = "wasm", async_trait::async_trait(?Send))]
        #[cfg_attr(not(target_family = "wasm"), async_trait::async_trait)]
        impl crate::AsyncRetrieve for CountingRetriever {
            async fn retrieve(
                &self,
                uri: &Uri<String>,
            ) -> Result<Value, Box<dyn std::error::Error + Send + Sync>> {
                FETCH_COUNT.fetch_add(1, Ordering::SeqCst);
                self.inner.retrieve(uri).await
            }
        }

        FETCH_COUNT.store(0, Ordering::SeqCst);

        let retriever = CountingRetriever {
            inner: TestAsyncRetriever::with_schema(
                "http://example.com/external",
                json!({
                    "$defs": {
                        "foo": {
                            "type": "object",
                            "properties": {
                                "nested": { "type": "string" }
                            }
                        },
                        "bar": {
                            "type": "object",
                            "properties": {
                                "value": { "type": "integer" }
                            }
                        }
                    }
                }),
            ),
        };

        // Schema references the same external URL with different fragments
        let registry = Registry::new()
            .async_retriever(retriever)
            .add(
                "http://example.com/main",
                Resource::from_contents(json!({
                    "type": "object",
                    "properties": {
                        "name": { "$ref": "http://example.com/external#/$defs/foo" },
                        "age": { "$ref": "http://example.com/external#/$defs/bar" }
                    }
                })),
            )
            .expect("Invalid resource")
            .async_prepare()
            .await
            .expect("Invalid resource");

        let fetches = FETCH_COUNT.load(Ordering::SeqCst);
        assert_eq!(
            fetches, 1,
            "External schema should be fetched only once, but was fetched {fetches} times"
        );

        let resolver =
            registry.resolver(uri::from_str("http://example.com/main").expect("Invalid base URI"));

        let foo = resolver
            .lookup("http://example.com/external#/$defs/foo")
            .expect("Lookup failed");
        assert_eq!(
            foo.contents(),
            &json!({
                "type": "object",
                "properties": {
                    "nested": { "type": "string" }
                }
            })
        );

        let bar = resolver
            .lookup("http://example.com/external#/$defs/bar")
            .expect("Lookup failed");
        assert_eq!(
            bar.contents(),
            &json!({
                "type": "object",
                "properties": {
                    "value": { "type": "integer" }
                }
            })
        );
    }
}
