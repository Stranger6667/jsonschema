//! BFS pipeline that processes pending resources into the prepared index.
//!
//! [`StoredResource`] holds a borrowed, owned or shared ([`Arc<Value>`]) document.

use std::{
    borrow::Cow,
    cell::RefCell,
    collections::{BTreeSet, VecDeque},
    num::NonZeroUsize,
    sync::Arc,
};

use crate::hash::{AHashMap, AHashSet};
use fluent_uri::Uri;
use percent_encoding::percent_decode_str;
use serde_json::{Map, Value};

use crate::{
    cache::{is_same_document, UriCache},
    meta::{bundled_meta_schema_draft, metas_for_draft, META_SCHEMAS_ALL},
    path::JsonPointerSegment,
    pointer::{parse_index, pointer, ParsedPointer, ParsedPointerSegment},
    resource::{draft_outside_keywords, unescape_segment},
    segments::{Segment, Segments},
    spec::{
        self,
        openapi::{self, Untracked},
        Children, ObjectAnalysis,
    },
    uri, Draft, Error, JsonPointerNode, Registry, ResourceRef, Retrieve,
};

use super::{
    equivalence::are_equivalent,
    index::{CustomDrafts, Existing, Index, IndexedResource, NamedBy, NamedUris},
    input::PendingResource,
};

#[derive(Debug)]
enum StoredValue<'a> {
    Borrowed(&'a Value),
    Owned(Value),
    Shared(Arc<Value>),
}

/// A schema document stored in the registry: borrowed from the caller, owned, or shared.
#[derive(Debug)]
pub(super) struct StoredResource<'a> {
    value: StoredValue<'a>,
    draft: Draft,
    /// An Open API document, whose root is not a schema.
    openapi: bool,
}

impl<'a> StoredResource<'a> {
    #[inline]
    pub(super) fn owned(value: Value, draft: Draft) -> Self {
        Self {
            value: StoredValue::Owned(value),
            draft,
            openapi: false,
        }
    }

    #[inline]
    pub(super) fn borrowed(value: &'a Value, draft: Draft) -> Self {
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

    #[inline]
    pub(super) fn into_openapi(mut self) -> Self {
        self.openapi = true;
        self
    }

    #[inline]
    pub(super) fn is_openapi(&self) -> bool {
        self.openapi
    }

    #[inline]
    pub(super) fn contents(&self) -> &Value {
        match &self.value {
            StoredValue::Borrowed(value) => value,
            StoredValue::Owned(value) => value,
            StoredValue::Shared(value) => value,
        }
    }

    #[inline]
    pub(super) fn borrowed_contents(&self) -> Option<&'a Value> {
        match &self.value {
            StoredValue::Borrowed(value) => Some(value),
            StoredValue::Owned(_) | StoredValue::Shared(_) => None,
        }
    }

    #[inline]
    pub(super) fn draft(&self) -> Draft {
        self.draft
    }

    fn declared_dialect(&self) -> Option<&str> {
        dialect_declared_by(self.contents(), self.openapi)
    }
}

pub(super) type ResourceStore<'a> = AHashMap<Arc<Uri<String>>, Arc<StoredResource<'a>>>;
pub(super) type KnownResources = AHashSet<Arc<Uri<String>>>;
type VisitedLocalRefs<'a> = AHashSet<(NonZeroUsize, &'a str)>;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum ReferenceKind {
    DollarRef,
    DollarSchema,
}

/// What a task crawls.
enum CrawlTarget<'a> {
    /// A JSON Pointer relative to the document root (`""` means root).
    Pointer(String),
    /// A Schema Object of a borrowed Open API document.
    Borrowed(&'a Value),
}

/// Where a crawl meets a schema.
#[derive(Clone, Copy, PartialEq, Eq)]
enum SchemaPosition {
    DocumentRoot,
    /// The target of a reference whose own `$id` does not count.
    IgnoredId,
    Subschema,
}

/// An entry in the processing queue.
///
/// JSON Pointers count from the document root.
struct CrawlTask<'a> {
    base_uri: Arc<Uri<String>>,
    document_root_uri: Arc<Uri<String>>,
    target: CrawlTarget<'a>,
    draft: Draft,
}

/// A deferred local `$ref` target.
struct PendingLocalRef {
    document_root_uri: Arc<Uri<String>>,
    /// The base URI of the reference, which names the resource `pointer` starts from.
    resource_uri: Arc<Uri<String>>,
    pointer: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
struct VisitedSchemaContext {
    schema_ptr: NonZeroUsize,
    base_ptr: NonZeroUsize,
    draft: Draft,
}

struct DeferredTarget<'a> {
    base: Arc<Uri<String>>,
    /// The base URI around the target, which differs from `base` when the target's own `$id` counts.
    enclosing_base: Arc<Uri<String>>,
    draft: Draft,
    /// The innermost `$schema` on the way from the resource to the target.
    declared: Option<Arc<str>>,
    contents: &'a Value,
}

/// A resource, or a schema in it, with what the index needs to find it again.
enum Stored<'r, 'doc> {
    Borrowed(&'r Value),
    Owned {
        document: &'doc Arc<StoredResource<'r>>,
        /// Where `contents` is in the document.
        pointer: ParsedPointer,
        contents: &'doc Value,
    },
}

impl<'r: 'doc, 'doc> Stored<'r, 'doc> {
    fn contents(&self) -> &'doc Value {
        match self {
            Stored::Borrowed(contents) | Stored::Owned { contents, .. } => contents,
        }
    }

    /// What the JSON Pointer `path` leads to.
    fn at(self, path: &str) -> Option<Self> {
        Some(match self {
            Stored::Borrowed(contents) => Stored::Borrowed(pointer(contents, path)?),
            Stored::Owned {
                document,
                pointer: mut location,
                contents,
            } => {
                location
                    .segments
                    .extend(ParsedPointer::from_json_pointer(path)?.segments);
                Stored::Owned {
                    document,
                    pointer: location,
                    contents: pointer(contents, path)?,
                }
            }
        })
    }
}

/// A resource that the JSON Pointer in a reference starts from.
struct ReferencedResource<'r, 'doc> {
    stored: Stored<'r, 'doc>,
    draft: Draft,
    /// The base URI inside the resource.
    base: Arc<Uri<String>>,
    is_openapi: bool,
}

/// Lifetime-free traversal state passed to external-resource collection helpers.
struct CrawlState {
    external: AHashSet<(String, Arc<Uri<String>>, ReferenceKind)>,
    named_uris: NamedUris,
    /// References into other documents whose targets are already deferred.
    known_targets: AHashSet<Arc<Uri<String>>>,
    /// Drafts whose bundled meta-schemas a reference names.
    referenced_meta_schema_drafts: BTreeSet<Draft>,
    /// Schema/base/draft contexts already walked by `record_refs_recursive`, or by the crawl of a
    /// Schema Object of an Open API document.
    visited_schemas: AHashSet<VisitedSchemaContext>,
    deferred_refs: Vec<PendingLocalRef>,
    /// Whether the target of a reference is being crawled or walked. Validation may not follow
    /// everything below it, so what a URN base does not resolve there is not an error.
    in_reference_target: bool,
    /// Schema/base/draft contexts already crawled in such targets, which may overlap, and whether
    /// each was in an ignored `then` or `else`, whose references are not scanned.
    crawled_in_targets: AHashSet<(VisitedSchemaContext, bool)>,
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
    owners: AHashMap<NonZeroUsize, Arc<Uri<String>>>,
    /// Reference targets already looked up.
    looked_up_targets: AHashSet<Arc<Uri<String>>>,
}

impl CrawlState {
    /// Queue `references` to be resolved as `$ref`s of added resources are.
    fn record_references(&mut self, references: impl IntoIterator<Item = Uri<String>>) {
        for reference in references {
            if let Some(draft) = bundled_meta_schema_draft(reference.as_str()) {
                self.referenced_meta_schema_drafts.insert(draft);
                continue;
            }
            self.record_name(&reference, NamedBy::Anywhere);
            self.external.insert((
                reference.to_string(),
                Arc::new(reference),
                ReferenceKind::DollarRef,
            ));
        }
    }

    fn record_name(&mut self, uri: &Uri<String>, named_by: NamedBy) {
        let uri = uri.strip_fragment();
        if let Some(existing) = self.named_uris.get_mut(uri.as_str()) {
            if *existing != named_by {
                *existing = NamedBy::Anywhere;
            }
            return;
        }
        self.named_uris.insert(uri.to_owned(), named_by);
    }

    /// Whether the target of a reference is crawled in this context for the first time.
    fn enter_in_target(&mut self, context: VisitedSchemaContext) -> bool {
        self.crawled_in_targets
            .insert((context, self.ignored_depth > 0))
    }

    fn record_ignored(&mut self, schema: &Value, document_root_uri: &Arc<Uri<String>>) {
        self.ignored
            .get_or_insert_with(Box::default)
            .owners
            .insert(schema_ptr(schema), Arc::clone(document_root_uri));
    }
}

impl CrawlState {
    fn new(retrieve_known_draft_meta_schemas: bool, skip_ignored_conditionals: bool) -> Self {
        Self {
            external: AHashSet::default(),
            named_uris: NamedUris::default(),
            known_targets: AHashSet::default(),
            referenced_meta_schema_drafts: BTreeSet::new(),
            visited_schemas: AHashSet::default(),
            deferred_refs: Vec::new(),
            in_reference_target: false,
            crawled_in_targets: AHashSet::default(),
            retrieve_known_draft_meta_schemas,
            skip_ignored_conditionals,
            ignored_depth: 0,
            ignored: None,
            targets: Vec::new(),
        }
    }
}

/// Reads the drafts of subschemas.
#[derive(Clone, Copy)]
struct Drafts<'s> {
    custom: &'s CustomDrafts,
    /// Custom meta-schemas met before the draft they build on is known. `None` where a `$schema`
    /// is not retrieved.
    undecided_meta_schemas: Option<&'s RefCell<Vec<String>>>,
}

impl<'s> Drafts<'s> {
    fn recording(index: &'s Index<'_>, undecided_meta_schemas: &'s RefCell<Vec<String>>) -> Self {
        Self {
            custom: &index.custom_drafts,
            undecided_meta_schemas: Some(undecided_meta_schemas),
        }
    }

    /// The draft of `schema`, which a schema in `draft` encloses.
    #[inline]
    fn detect(self, draft: Draft, schema: &Value) -> Draft {
        match draft.detect(schema) {
            Draft::Unknown => match declared_meta_schema(schema) {
                Some(declared) => self.of_custom_meta_schema(declared),
                None => Draft::Unknown,
            },
            draft => draft,
        }
    }

    #[inline]
    fn of_meta_schema(self, declared: &str) -> Draft {
        match Draft::from_schema_uri(declared) {
            Draft::Unknown => self.of_custom_meta_schema(declared),
            draft => draft,
        }
    }

    #[cold]
    fn of_custom_meta_schema(self, declared: &str) -> Draft {
        if let Some(draft) = bundled_meta_schema_draft(declared) {
            return draft;
        }
        let Some(uri) = meta_schema_uri(declared) else {
            return Draft::Unknown;
        };
        if let Some(draft) = self.custom.get(&uri) {
            return draft.unwrap_or(Draft::Unknown);
        }
        if let Some(undecided_meta_schemas) = self.undecided_meta_schemas {
            undecided_meta_schemas
                .borrow_mut()
                .push(declared.to_owned());
        }
        Draft::Unknown
    }
}

struct BuildState<'a> {
    queue: VecDeque<CrawlTask<'a>>,
    custom_metaschemas: Vec<String>,
    /// Everything stored so far, to index again once more drafts are decided.
    added: Vec<Added<'a>>,
    /// References to resolve as `$ref`s of added resources are.
    references: Vec<Uri<String>>,
    /// Custom meta-schemas of subschemas met before the draft they build on is known.
    undecided_meta_schemas: RefCell<Vec<String>>,
    index: Index<'a>,
    crawl: CrawlState,
    /// The state of crawls that index what is below an ignored `$id`.
    indexing_only: Option<Box<CrawlState>>,
    /// The registry being extended, which holds documents this build does not.
    baseline: Option<&'a Registry<'a>>,
}

impl<'a> BuildState<'a> {
    fn has_pending_work(&self) -> bool {
        !(self.queue.is_empty()
            && self.crawl.external.is_empty()
            && self.crawl.deferred_refs.is_empty())
    }

    fn has_undecided_meta_schemas(&mut self) -> bool {
        !self.undecided_meta_schemas.get_mut().is_empty()
    }

    fn drafts(&self) -> Drafts<'_> {
        Drafts {
            custom: &self.index.custom_drafts,
            // The references of an ignored `then` or `else` are not retrieved
            undecided_meta_schemas: (self.crawl.ignored_depth == 0)
                .then_some(&self.undecided_meta_schemas),
        }
    }

    fn schema_object_draft(&self, default: Draft, schema: &Value) -> Draft {
        openapi::schema_draft(default, schema, |draft, schema| {
            self.drafts().detect(draft, schema)
        })
    }

    /// What to do with the entries of the index when the schema being crawled has the same names.
    fn existing_entries(&self) -> Existing<'a> {
        if self.crawl.in_reference_target {
            Existing::Keep(self.baseline)
        } else {
            Existing::Replace
        }
    }

    fn new(
        baseline: Option<&'a Registry<'a>>,
        references: Vec<Uri<String>>,
        retrieve_known_draft_meta_schemas: bool,
        skip_ignored_conditionals: bool,
    ) -> Self {
        Self {
            queue: VecDeque::new(),
            custom_metaschemas: Vec::new(),
            added: Vec::new(),
            references,
            undecided_meta_schemas: RefCell::new(Vec::new()),
            index: Index::default(),
            crawl: CrawlState::new(retrieve_known_draft_meta_schemas, skip_ignored_conditionals),
            indexing_only: None,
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

pub(super) fn index_resources<'a>(
    pairs: impl IntoIterator<Item = (Uri<String>, PendingResource<'a>)>,
    references: Vec<Uri<String>>,
    baseline: Option<&'a Registry<'a>>,
    retriever: &dyn Retrieve,
    documents: &mut ResourceStore<'a>,
    known_resources: &mut KnownResources,
    resolution_cache: &mut UriCache,
    draft_override: Option<Draft>,
    retrieve_known_draft_meta_schemas: bool,
    skip_ignored_conditionals: bool,
) -> Result<(Vec<String>, Index<'a>), Error> {
    let mut state = BuildState::new(
        baseline,
        references,
        retrieve_known_draft_meta_schemas,
        skip_ignored_conditionals,
    );
    let mut added = collect_resources(pairs, draft_override)?;
    let added_count = added.len();
    decide_drafts(
        &mut added,
        documents,
        &mut state,
        resolution_cache,
        meta_schema_draft(draft_override),
        retriever,
    )?;
    let default_draft = default_draft(draft_override, &added[..added_count]);
    enqueue_resources(added, documents, known_resources, &mut state);
    state
        .crawl
        .record_references(state.references.iter().cloned());
    fetch_and_index(
        &mut state,
        documents,
        known_resources,
        resolution_cache,
        default_draft,
        retriever,
    )?;
    reject_replaced_openapi_documents(&state.index, documents)?;
    Ok((state.custom_metaschemas, state.index))
}

#[cfg(feature = "retrieve-async")]
pub(super) async fn index_resources_async<'a>(
    pairs: impl IntoIterator<Item = (Uri<String>, PendingResource<'a>)>,
    references: Vec<Uri<String>>,
    baseline: Option<&'a Registry<'a>>,
    retriever: &dyn crate::AsyncRetrieve,
    documents: &mut ResourceStore<'a>,
    known_resources: &mut KnownResources,
    resolution_cache: &mut UriCache,
    draft_override: Option<Draft>,
    retrieve_known_draft_meta_schemas: bool,
    skip_ignored_conditionals: bool,
) -> Result<(Vec<String>, Index<'a>), Error> {
    let mut state = BuildState::new(
        baseline,
        references,
        retrieve_known_draft_meta_schemas,
        skip_ignored_conditionals,
    );
    let mut added = collect_resources(pairs, draft_override)?;
    let added_count = added.len();
    decide_drafts_async(
        &mut added,
        documents,
        &mut state,
        resolution_cache,
        meta_schema_draft(draft_override),
        retriever,
    )
    .await?;
    let default_draft = default_draft(draft_override, &added[..added_count]);
    enqueue_resources(added, documents, known_resources, &mut state);
    state
        .crawl
        .record_references(state.references.iter().cloned());
    fetch_and_index_async(
        &mut state,
        documents,
        known_resources,
        resolution_cache,
        default_draft,
        retriever,
    )
    .await?;
    reject_replaced_openapi_documents(&state.index, documents)?;
    Ok((state.custom_metaschemas, state.index))
}

/// Index only the drafts that the custom meta-schemas `declared` build on. Their references are
/// not followed, and one that leads to no draft has no effect on the others.
pub(super) fn index_drafts<'a>(
    pairs: impl IntoIterator<Item = (Uri<String>, PendingResource<'a>)>,
    declared: impl IntoIterator<Item = String>,
    baseline: Option<&'a Registry<'a>>,
    retriever: &dyn Retrieve,
    resolution_cache: &mut UriCache,
    draft_override: Option<Draft>,
) -> Result<Index<'a>, Error> {
    let mut state = BuildState::new(baseline, Vec::new(), false, false);
    let documents = ResourceStore::default();
    let mut added = collect_resources(pairs, draft_override)?;
    for declared in declared {
        let Some(uri) = meta_schema_uri(&declared) else {
            continue;
        };
        let draft = loop {
            match underlying_draft(&declared, &added, &documents, &mut state, resolution_cache) {
                Ok(draft) => break draft,
                Err(UndecidedDraft::Circular { .. }) => break None,
                Err(UndecidedDraft::Missing(uri)) => match retriever.retrieve(&uri) {
                    Ok(contents) => {
                        let default_draft = meta_schema_draft(draft_override);
                        added.push(Added::retrieved(uri, contents, default_draft));
                    }
                    Err(_) => {
                        state.index.custom_drafts.insert(uri, None);
                    }
                },
            }
        };
        state.index.custom_drafts.insert(uri, draft);
    }
    Ok(state.index)
}

/// Build prepared local index data for all documents already in `documents`.
pub(super) fn build_index_from_stored<'a>(
    documents: &ResourceStore<'a>,
    resolution_cache: &mut UriCache,
) -> Result<Index<'a>, Error> {
    let mut state = BuildState::new(None, Vec::new(), true, false);
    let mut known_resources = KnownResources::default();

    for (doc_uri, document) in documents {
        known_resources.insert(Arc::clone(doc_uri));
        state.index.register_document(doc_uri, document);
    }

    for (doc_uri, document) in documents {
        let document_root = document
            .borrowed_contents()
            .expect("build_index_from_stored is only called with borrowed documents");
        let mut visited_local_refs = VisitedLocalRefs::default();
        crawl_borrowed_at(
            Arc::clone(doc_uri),
            doc_uri,
            document_root,
            SchemaPosition::DocumentRoot,
            document.draft(),
            &mut state,
            &mut known_resources,
            resolution_cache,
            &mut visited_local_refs,
        )?;
    }
    Ok(state.index)
}

/// Whether the resource at `uri` is added or retrieved already, here or in the registry being
/// extended.
fn is_known(
    uri: &Uri<String>,
    known_resources: &KnownResources,
    baseline: Option<&Registry<'_>>,
) -> bool {
    known_resources.contains(uri) || baseline.is_some_and(|baseline| baseline.is_known(uri))
}

pub(super) fn validate_custom_metaschemas(
    custom_metaschemas: &[String],
    known_resources: &KnownResources,
    baseline: Option<&Registry<'_>>,
) -> Result<(), Error> {
    for schema_uri in custom_metaschemas {
        match uri::from_str(schema_uri) {
            Ok(mut meta_uri) => {
                meta_uri.set_fragment(None);
                if !is_known(&meta_uri, known_resources, baseline) {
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
fn fetch_and_index<'a>(
    state: &mut BuildState<'a>,
    documents: &mut ResourceStore<'a>,
    known_resources: &mut KnownResources,
    resolution_cache: &mut UriCache,
    default_draft: Draft,
    retriever: &dyn Retrieve,
) -> Result<(), Error> {
    loop {
        while state.has_pending_work() {
            let flushed = flush_pending(state, documents, known_resources, resolution_cache);
            if state.has_undecided_meta_schemas() {
                let mut retrieved = Vec::new();
                decide_drafts(
                    &mut retrieved,
                    documents,
                    state,
                    resolution_cache,
                    default_draft,
                    retriever,
                )?;
                index_again(retrieved, documents, known_resources, state);
                continue;
            }
            flushed?;
            fetch_external_resources(
                state,
                documents,
                known_resources,
                resolution_cache,
                default_draft,
                retriever,
            )?;
        }
        if !separate_documents_with_one_uri(state, documents, known_resources, resolution_cache)? {
            break;
        }
    }

    finalize_index(state, documents, known_resources, resolution_cache)
}

/// Async [`fetch_and_index`]; each round retrieves its external resources with one `join_all`.
#[cfg(feature = "retrieve-async")]
async fn fetch_and_index_async<'a>(
    state: &mut BuildState<'a>,
    documents: &mut ResourceStore<'a>,
    known_resources: &mut KnownResources,
    resolution_cache: &mut UriCache,
    default_draft: Draft,
    retriever: &dyn crate::AsyncRetrieve,
) -> Result<(), Error> {
    loop {
        while state.has_pending_work() {
            let flushed = flush_pending(state, documents, known_resources, resolution_cache);
            if state.has_undecided_meta_schemas() {
                let mut retrieved = Vec::new();
                decide_drafts_async(
                    &mut retrieved,
                    documents,
                    state,
                    resolution_cache,
                    default_draft,
                    retriever,
                )
                .await?;
                index_again(retrieved, documents, known_resources, state);
                continue;
            }
            flushed?;
            fetch_external_resources_async(
                state,
                documents,
                known_resources,
                resolution_cache,
                default_draft,
                retriever,
            )
            .await?;
        }
        if !separate_documents_with_one_uri(state, documents, known_resources, resolution_cache)? {
            break;
        }
    }

    finalize_index(state, documents, known_resources, resolution_cache)
}

/// Index everything stored so far and `retrieved` again. What the crawl found below a subschema
/// is wrong until the draft of the subschema is decided.
#[cold]
fn index_again<'a>(
    retrieved: Vec<Added<'a>>,
    documents: &mut ResourceStore<'a>,
    known_resources: &mut KnownResources,
    state: &mut BuildState<'a>,
) {
    let mut fresh = BuildState::new(
        state.baseline,
        std::mem::take(&mut state.references),
        state.crawl.retrieve_known_draft_meta_schemas,
        state.crawl.skip_ignored_conditionals,
    );
    fresh.custom_metaschemas = std::mem::take(&mut state.custom_metaschemas);
    fresh.index.custom_drafts = std::mem::take(&mut state.index.custom_drafts);
    let mut added = std::mem::take(&mut state.added);
    added.extend(retrieved);
    *state = fresh;
    known_resources.clear();
    enqueue_resources(added, documents, known_resources, state);
    state
        .crawl
        .record_references(state.references.iter().cloned());
}

/// The draft of a retrieved meta-schema without `$schema`. `Draft::Unknown` in place of a draft
/// stands for the one the custom meta-schema of the added resource builds on.
fn meta_schema_draft(draft_override: Option<Draft>) -> Draft {
    draft_override
        .filter(|draft| *draft != Draft::Unknown)
        .unwrap_or_default()
}

/// The draft of a retrieved document without `$schema`, once the drafts of `added` are decided.
fn default_draft(draft_override: Option<Draft>, added: &[Added<'_>]) -> Draft {
    match (draft_override, added) {
        (Some(Draft::Unknown), [root]) => root.draft,
        _ => draft_override.unwrap_or_default(),
    }
}

/// Convert resources into documents to store.
///
/// `draft` replaces detection for `Value`, `&Value` and `Arc<Value>` inputs; a `Resource` keeps
/// its own draft. In an Open API document it applies to Schema Objects that declare none.
fn collect_resources<'a>(
    pairs: impl IntoIterator<Item = (Uri<String>, PendingResource<'a>)>,
    draft: Option<Draft>,
) -> Result<Vec<Added<'a>>, Error> {
    let mut added = Vec::new();
    // The error for the smallest URI is the one returned.
    let mut invalid: Option<(Arc<Uri<String>>, Error)> = None;
    let mut has_self = false;
    for (uri, resource) in pairs {
        let key = Arc::new(uri);
        let openapi_draft = |document: &Value| {
            draft.unwrap_or_else(|| {
                openapi::default_dialect(document)
                    .map(Draft::from_schema_uri)
                    // Without Schema Objects nothing is read by the custom meta-schema
                    .filter(|draft| {
                        *draft != Draft::Unknown
                            || !openapi::schema_objects::<Untracked>(document).is_empty()
                    })
                    .unwrap_or_default()
            })
        };
        let (draft, document) = match resource {
            PendingResource::Value(value) => {
                let draft = draft.unwrap_or_else(|| Draft::default().detect(&value));
                (draft, StoredResource::owned(value, draft))
            }
            PendingResource::ValueRef(value) => {
                let draft = draft.unwrap_or_else(|| Draft::default().detect(value));
                (draft, StoredResource::borrowed(value, draft))
            }
            PendingResource::SharedValue(value) => {
                let draft = draft.unwrap_or_else(|| Draft::default().detect(&value));
                (draft, StoredResource::shared(value, draft))
            }
            PendingResource::Resource(resource) => {
                let (draft, contents) = resource.into_inner();
                (draft, StoredResource::owned(contents, draft))
            }
            PendingResource::ResourceRef(resource) => {
                let draft = resource.draft();
                (draft, StoredResource::borrowed(resource.contents(), draft))
            }
            PendingResource::OpenApi(document) => {
                let document = document.into_inner();
                let draft = openapi_draft(&document);
                (draft, StoredResource::owned(document, draft).into_openapi())
            }
            PendingResource::OpenApiRef(document) => {
                let document = document.into_inner();
                let draft = openapi_draft(document);
                (
                    draft,
                    StoredResource::borrowed(document, draft).into_openapi(),
                )
            }
            PendingResource::SharedOpenApi(document) => {
                let document = document.into_inner();
                let draft = openapi_draft(&document);
                (
                    draft,
                    StoredResource::shared(document, draft).into_openapi(),
                )
            }
        };
        let document = Arc::new(document);
        // The base URI of an Open API document.
        let base_uri = if document.is_openapi() {
            match openapi::self_uri(document.contents())
                .map(|self_uri| uri::resolve_against(&key.borrow(), self_uri))
            {
                Some(Ok(base_uri)) if base_uri != *key => {
                    has_self = true;
                    Some(Arc::new(base_uri))
                }
                Some(Ok(_)) | None => Some(Arc::clone(&key)),
                Some(Err(error)) => {
                    if invalid.as_ref().is_none_or(|(uri, _)| key < *uri) {
                        invalid = Some((key, error));
                    }
                    continue;
                }
            }
        } else {
            None
        };
        added.push(Added {
            key,
            draft,
            document,
            base_uri,
        });
    }
    if let Some((_, error)) = invalid {
        return Err(error);
    }
    if has_self {
        decide_openapi_base_uris(&mut added)?;
    }
    // Subschemas of two documents may declare one `$id`, so documents are indexed in the order of
    // their URIs.
    sort_by_uri(&mut added);
    Ok(added)
}

fn sort_by_uri(added: &mut [Added<'_>]) {
    added.sort_unstable_by(|left, right| left.key.cmp(&right.key));
}

/// Store `added`, register it with the index, and enqueue it for BFS traversal.
///
/// Resources are added to `known_resources` here so the retriever does not re-fetch them
/// during the BFS loop.
fn enqueue_resources<'a>(
    added: Vec<Added<'a>>,
    documents: &mut ResourceStore<'a>,
    known_resources: &mut KnownResources,
    state: &mut BuildState<'a>,
) {
    // A single document keeps the small maps inline
    if added.len() > 1 {
        let additional = added.len();
        documents.reserve(additional);
        known_resources.reserve(additional);
        state.added.reserve(additional);
        state.queue.reserve(additional);
        state.index.resources.reserve(additional);
        state.index.anchors.reserve(additional);
    }
    for resource in added {
        let Added {
            key,
            draft,
            document,
            base_uri,
        } = resource.clone();
        state.added.push(resource);
        documents.insert(Arc::clone(&key), Arc::clone(&document));
        known_resources.insert(Arc::clone(&key));

        if let Some(base_uri) = base_uri {
            // The document is not a schema: only its Schema Objects are crawled.
            state
                .index
                .register_openapi_document(&key, &document, &base_uri);
            if base_uri != key {
                known_resources.insert(Arc::clone(&base_uri));
                state
                    .index
                    .register_openapi_document(&base_uri, &document, &base_uri);
                documents.insert(Arc::clone(&base_uri), Arc::clone(&document));
            }
            let dialect: Option<Arc<str>> =
                document.declared_dialect().filter(is_custom).map(Arc::from);
            if let Some(document_root) = document.borrowed_contents() {
                for schema in openapi::schema_objects::<Untracked>(document_root)
                    .into_iter()
                    .filter(|schema| schema.contents.is_object())
                {
                    if let Some(dialect) = &dialect {
                        index_dialect(dialect, vec![schema.contents], draft, &mut state.index);
                    }
                    state.queue.push_back(CrawlTask {
                        base_uri: Arc::clone(&base_uri),
                        document_root_uri: Arc::clone(&key),
                        draft: state.schema_object_draft(draft, schema.contents),
                        target: CrawlTarget::Borrowed(schema.contents),
                    });
                }
            } else {
                for schema in openapi::schema_objects::<String>(document.contents())
                    .into_iter()
                    .filter(|schema| schema.contents.is_object())
                {
                    if let Some(dialect) = &dialect {
                        index_dialect(dialect, vec![schema.contents], draft, &mut state.index);
                    }
                    state.queue.push_back(CrawlTask {
                        base_uri: Arc::clone(&base_uri),
                        document_root_uri: Arc::clone(&key),
                        draft: state.schema_object_draft(draft, schema.contents),
                        target: CrawlTarget::Pointer(schema.location),
                    });
                }
            }
            continue;
        }
        state.index.register_document(&key, &document);

        // Draft::Unknown means the resource declared a custom $schema; collect its URI
        // for post-build validation that a matching meta-schema was registered.
        if draft == Draft::Unknown {
            if let Some(meta) = declared_meta_schema(document.contents()) {
                state.custom_metaschemas.push(meta.to_string());
            }
        }

        state.queue.push_back(CrawlTask {
            base_uri: Arc::clone(&key),
            document_root_uri: key,
            target: CrawlTarget::Pointer(String::new()),
            draft,
        });
    }
}

/// A resource added to the registry or retrieved, before it is indexed.
#[derive(Clone)]
struct Added<'a> {
    key: Arc<Uri<String>>,
    draft: Draft,
    document: Arc<StoredResource<'a>>,
    /// The base URI of an Open API document, `None` for any other resource.
    base_uri: Option<Arc<Uri<String>>>,
}

impl<'a> Added<'a> {
    fn decide_draft(&mut self, draft: Draft) -> &StoredResource<'a> {
        self.draft = draft;
        let document =
            Arc::get_mut(&mut self.document).expect("a document is shared only once it is stored");
        document.draft = draft;
        document
    }

    /// A document of the registry being extended.
    fn prepared(uri: &Arc<Uri<String>>, resource: ResourceRef<'a>) -> Self {
        let draft = resource.draft();
        Self {
            key: Arc::clone(uri),
            draft,
            document: Arc::new(StoredResource::borrowed(resource.contents(), draft)),
            base_uri: None,
        }
    }

    fn retrieved(uri: Uri<String>, contents: Value, default_draft: Draft) -> Self {
        let draft = default_draft.detect(&contents);
        Self {
            key: Arc::new(uri),
            draft,
            document: Arc::new(StoredResource::owned(contents, draft)),
            base_uri: None,
        }
    }
}

/// The URI of the meta-schema that `declared`, a `$schema`, names.
pub(super) fn meta_schema_uri(declared: &str) -> Option<Uri<String>> {
    let mut uri = uri::from_str(declared).ok()?;
    uri.set_fragment(None);
    Some(uri)
}

/// The `$schema` that `document` sets for the schemas in it. An Open API document is not a schema,
/// so its own `$schema` has no meaning.
fn dialect_declared_by(document: &Value, is_openapi: bool) -> Option<&str> {
    if is_openapi {
        openapi::default_dialect(document)
    } else {
        declared_meta_schema(document)
    }
}

/// Whether the `$schema` `declared` does not name the meta-schema of a draft.
fn is_custom(declared: &&str) -> bool {
    Draft::from_schema_uri(declared) == Draft::Unknown
}

/// Whether the `$schema` `declared` names a meta-schema that the JSON Schema or Open API
/// specifications publish. Nothing is retrieved for it.
fn is_published_meta_schema(declared: &str) -> bool {
    Draft::from_schema_uri(declared) != Draft::Unknown
        || declared.starts_with("https://json-schema.org/draft/")
        || declared.starts_with("http://json-schema.org/draft-")
}

pub(crate) fn declared_meta_schema(schema: &Value) -> Option<&str> {
    schema.get("$schema").and_then(Value::as_str)
}

/// Give each resource in `added` with a custom meta-schema the draft that meta-schema builds on,
/// and find the drafts of the custom meta-schemas that subschemas name. Meta-schemas retrieved on
/// the way are appended to `added`.
///
/// What identifies a schema depends on its draft, so this comes before indexing.
fn decide_drafts<'a>(
    added: &mut Vec<Added<'a>>,
    documents: &ResourceStore<'a>,
    state: &mut BuildState<'a>,
    resolution_cache: &mut UriCache,
    default_draft: Draft,
    retriever: &dyn Retrieve,
) -> Result<(), Error> {
    let mut decided_count = 0;
    while let Some(uri) = next_missing_meta_schema(
        added,
        &mut decided_count,
        documents,
        state,
        resolution_cache,
    )? {
        match retriever.retrieve(&uri) {
            Ok(contents) => added.push(Added::retrieved(uri, contents, default_draft)),
            Err(_) => {
                state.index.custom_drafts.insert(uri, None);
            }
        }
    }
    Ok(())
}

/// Async [`decide_drafts`].
#[cfg(feature = "retrieve-async")]
async fn decide_drafts_async<'a>(
    added: &mut Vec<Added<'a>>,
    documents: &ResourceStore<'a>,
    state: &mut BuildState<'a>,
    resolution_cache: &mut UriCache,
    default_draft: Draft,
    retriever: &dyn crate::AsyncRetrieve,
) -> Result<(), Error> {
    let mut decided_count = 0;
    while let Some(uri) = next_missing_meta_schema(
        added,
        &mut decided_count,
        documents,
        state,
        resolution_cache,
    )? {
        match retriever.retrieve(&uri).await {
            Ok(contents) => added.push(Added::retrieved(uri, contents, default_draft)),
            Err(_) => {
                state.index.custom_drafts.insert(uri, None);
            }
        }
    }
    Ok(())
}

/// Decide the drafts of `added` past the first `decided_count`, then those of the custom
/// meta-schemas that subschemas name, up to the first that needs a meta-schema to be retrieved,
/// and return the URI of that meta-schema.
fn next_missing_meta_schema<'a>(
    added: &mut [Added<'a>],
    decided_count: &mut usize,
    documents: &ResourceStore<'a>,
    state: &mut BuildState<'a>,
    resolution_cache: &mut UriCache,
) -> Result<Option<Uri<String>>, Error> {
    while let Some(resource) = added.get(*decided_count) {
        let declared = resource
            .document
            .declared_dialect()
            .filter(|_| resource.draft == Draft::Unknown);
        if let Some(declared) = declared {
            match underlying_draft(declared, added, documents, state, resolution_cache) {
                Ok(Some(draft)) => {
                    let document = added[*decided_count].decide_draft(draft);
                    // Earlier drafts read nothing but the draft from the meta-schema
                    if draft >= Draft::Draft201909 {
                        if let Some(meta_schema) = document.declared_dialect() {
                            state.custom_metaschemas.push(meta_schema.to_string());
                        }
                    }
                }
                // Schema Objects are read without the meta-schema
                Ok(None) if added[*decided_count].document.is_openapi() => {
                    added[*decided_count].decide_draft(Draft::default());
                }
                Ok(None) => {}
                Err(UndecidedDraft::Missing(uri)) => return Ok(Some(uri)),
                // A meta-schema in the circle is of no use, but nothing has to use it
                Err(UndecidedDraft::Circular { chain, .. }) if chain.contains(&*resource.key) => {}
                Err(UndecidedDraft::Circular { repeated, .. }) => {
                    return Err(Error::circular_metaschema(repeated.as_str()))
                }
            }
        }
        *decided_count += 1;
    }
    while let Some(declared) = state.undecided_meta_schemas.get_mut().pop() {
        match underlying_draft(&declared, added, documents, state, resolution_cache) {
            Ok(draft) => {
                if let Some(uri) = meta_schema_uri(&declared) {
                    state.index.custom_drafts.insert(uri, draft);
                }
            }
            Err(UndecidedDraft::Missing(uri)) => {
                state.undecided_meta_schemas.get_mut().push(declared);
                return Ok(Some(uri));
            }
            Err(UndecidedDraft::Circular { repeated, .. }) => {
                return Err(Error::circular_metaschema(repeated.as_str()))
            }
        }
    }
    Ok(None)
}

/// Why a chain of meta-schemas does not tell the draft it builds on.
pub(super) enum UndecidedDraft {
    /// The meta-schema at this URI has to be retrieved.
    Missing(Uri<String>),
    /// The chain leads back to `repeated`.
    Circular {
        chain: Vec<Uri<String>>,
        repeated: Uri<String>,
    },
}

/// Follow the `$schema` `declared` through custom meta-schemas to the draft they build on, `None`
/// when they do not lead to one.
///
/// `decided` tells the drafts found before and `find` the meta-schema at a URI. The URIs of the
/// meta-schemas on the way are added to `chain`.
pub(super) fn follow_meta_schemas<'v>(
    mut declared: &'v str,
    chain: &mut Vec<Uri<String>>,
    decided: impl Fn(&Uri<String>) -> Option<Option<Draft>>,
    mut find: impl FnMut(&Uri<String>) -> Option<ResourceRef<'v>>,
) -> Result<Option<Draft>, UndecidedDraft> {
    loop {
        let known = match Draft::from_schema_uri(declared) {
            Draft::Unknown => bundled_meta_schema_draft(declared),
            draft => Some(draft),
        };
        if known.is_some() {
            return Ok(known);
        }
        let Some(uri) = meta_schema_uri(declared) else {
            return Ok(None);
        };
        if let Some(draft) = decided(&uri) {
            return Ok(draft);
        }
        if chain.contains(&uri) {
            return Err(UndecidedDraft::Circular {
                chain: std::mem::take(chain),
                repeated: uri,
            });
        }
        let Some(resource) = find(&uri) else {
            // The crawl does not retrieve these either
            if declared.starts_with('#')
                || uri::is_relative(declared)
                || is_published_meta_schema(declared)
            {
                return Ok(None);
            }
            return Err(UndecidedDraft::Missing(uri));
        };
        chain.push(uri);
        if resource.draft() != Draft::Unknown {
            return Ok(Some(resource.draft()));
        }
        let Some(next) = declared_meta_schema(resource.contents()) else {
            return Ok(None);
        };
        declared = next;
    }
}

/// The draft that the `$schema` `declared` leads to while the registry is built, `None` when it
/// does not lead to one.
fn underlying_draft<'a>(
    declared: &str,
    added: &[Added<'a>],
    documents: &ResourceStore<'a>,
    state: &mut BuildState<'a>,
    resolution_cache: &mut UriCache,
) -> Result<Option<Draft>, UndecidedDraft> {
    let mut chain = Vec::new();
    let find = |uri: &Uri<String>| {
        added
            .iter()
            .find(|other| *other.key == *uri && other.base_uri.is_none())
            .map(|other| ResourceRef::new(other.document.contents(), other.draft))
            .or_else(|| {
                let document = documents
                    .get(uri)
                    .filter(|document| !document.is_openapi())?;
                Some(ResourceRef::new(document.contents(), document.draft()))
            })
            .or_else(|| state.index.resources.get(uri)?.resolve())
            .or_else(|| state.baseline?.resource_by_uri(uri))
            .or_else(|| {
                added.iter().chain(&state.added).find_map(|other| {
                    let document = ResourceRef::new(other.document.contents(), other.draft);
                    embedded_resource(document, &other.key, uri, resolution_cache)
                })
            })
    };
    let decided = |uri: &Uri<String>| state.index.custom_drafts.get(uri).copied();
    let draft = follow_meta_schemas(declared, &mut chain, decided, find)?;
    for uri in chain {
        state.index.custom_drafts.insert(uri, draft);
    }
    Ok(draft)
}

/// The schema inside `document` whose identifier is `uri`, before `document` is indexed.
pub(super) fn embedded_resource<'v>(
    document: ResourceRef<'v>,
    document_uri: &Arc<Uri<String>>,
    uri: &Uri<String>,
    resolution_cache: &mut UriCache,
) -> Option<ResourceRef<'v>> {
    let mut pending = vec![(
        Arc::clone(document_uri),
        document.draft(),
        document.contents(),
    )];
    while let Some((enclosing, draft, schema)) = pending.pop() {
        // The draft may not be known, so either keyword may hold the identifier
        let base = ["$id", "id"]
            .iter()
            .find_map(|keyword| schema.get(*keyword)?.as_str())
            .and_then(|id| resolve_id(&enclosing, id, resolution_cache).ok())
            .unwrap_or(enclosing);
        if *base == *uri {
            return Some(ResourceRef::new(schema, draft));
        }
        let draft = match draft {
            Draft::Unknown => Draft::default(),
            draft => draft,
        };
        pending.extend(
            Draft::default()
                .subresources_of(schema)
                .map(|child| (Arc::clone(&base), draft.detect(child), child)),
        );
    }
    None
}

/// Give each Open API document added under several URIs one base URI at each, or an error when
/// its `$self` names a different resource. Resources are added in no particular order, so two of
/// them under one URI are not a choice between them.
///
/// One document may be added under several URIs: it is the same document by address. Added under
/// the URI its `$self` gives it too, it is based there, as a relative `$self` resolved once more
/// would name yet another URI.
fn decide_openapi_base_uris(added: &mut [Added<'_>]) -> Result<(), Error> {
    // Each `$self` with the document it names, by address.
    let self_named: AHashSet<_> = added
        .iter()
        .filter_map(|resource| {
            let base_uri = resource.base_uri.as_ref()?;
            (*base_uri != resource.key).then(|| {
                (
                    Arc::clone(base_uri),
                    schema_ptr(resource.document.contents()),
                )
            })
        })
        .collect();
    for resource in added.iter_mut() {
        let named = (
            Arc::clone(&resource.key),
            schema_ptr(resource.document.contents()),
        );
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
                    .then(|| schema_ptr(resource.document.contents())),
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
        let address = schema_ptr(resource.document.contents());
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

/// The documents of a registry that one URI leads to.
struct SharingDocuments<'s, 'a> {
    /// The document stored under the URI, whether it is added in this build.
    stored: Option<(ResourceRef<'s>, bool)>,
    /// Added documents with the URI as `$id`, by the URIs they are stored under.
    added: Vec<(&'s Arc<Uri<String>>, ResourceRef<'s>)>,
    /// Those of the registry being extended.
    prepared: Vec<(&'s Arc<Uri<String>>, ResourceRef<'a>)>,
}

impl<'s, 'a: 's> SharingDocuments<'s, 'a> {
    fn find(
        id: &Uri<String>,
        baseline: Option<&'a Registry<'a>>,
        index: &'s Index<'a>,
        documents: &'s ResourceStore<'a>,
    ) -> Self {
        let resource = |document: &'s StoredResource<'a>| {
            ResourceRef::new(document.contents(), document.draft())
        };
        let stored = match documents.get(id) {
            Some(document) if document.is_openapi() => None,
            Some(document) => Some((resource(document), true)),
            None => baseline
                .and_then(|baseline| baseline.stored_document(id))
                .map(|document| (document, false)),
        };
        let mut sharing = Self {
            stored,
            added: index
                .documents_by_id
                .get(id)
                .into_iter()
                .flatten()
                .filter_map(|uri| Some((uri, resource(documents.get(uri)?))))
                .collect(),
            prepared: baseline
                .into_iter()
                .flat_map(|baseline| {
                    baseline
                        .documents_with_id(id)
                        .into_iter()
                        .filter(|uri| !documents.contains_key(*uri))
                        .filter_map(|uri| Some((uri, baseline.resource_by_uri(uri)?)))
                })
                .collect(),
        };
        // An `$id` with an anchor names a schema in the document that has the URI without one
        let is_whole =
            |document: &ResourceRef<'_>| !document.draft().has_anchor_in_id(document.contents());
        if sharing.stored.is_some() || sharing.with_id().any(|document| is_whole(&document)) {
            sharing.added.retain(|(_, document)| is_whole(document));
            sharing.prepared.retain(|(_, document)| is_whole(document));
        }
        sharing
    }

    /// Whether the document stored under `uri` has `id` when no other one does.
    fn may_keep(&self, id: &Uri<String>, uri: &Uri<String>) -> bool {
        if self.stored.is_some() {
            return uri == id;
        }
        let prepared = self.prepared.iter().map(|(uri, _)| *uri);
        let mut uris = self.added.iter().map(|(uri, _)| *uri).chain(prepared);
        uris.any(|other| **other == *uri)
    }

    fn with_id(&self) -> impl Iterator<Item = ResourceRef<'s>> + '_ {
        let prepared = self.prepared.iter().map(|(_, document)| *document);
        self.added
            .iter()
            .map(|(_, document)| *document)
            .chain(prepared)
    }

    /// Whether it matters which of the documents a reference to `id` leads to.
    fn are_different(&self, id: &Uri<String>, resolution_cache: &mut UriCache) -> bool {
        let mut documents = self.with_id();
        let Some(first) = documents.next() else {
            return false;
        };
        let differs_from_stored = self.stored.is_some_and(|(stored, _)| {
            !is_based_at(id, stored, resolution_cache) || !are_equivalent(stored, first)
        });
        differs_from_stored || documents.any(|document| !are_equivalent(first, document))
    }
}

/// Tell apart different documents under one URI, which is the `$id` of a document or the URI it is
/// stored under: all but one of them get the URI they are stored under as the base URI. Returns
/// whether some did, so that the documents are indexed again.
///
/// An error when a reference in another document names the URI, as it may lead to any of them.
fn separate_documents_with_one_uri<'a>(
    state: &mut BuildState<'a>,
    documents: &mut ResourceStore<'a>,
    known_resources: &mut KnownResources,
    resolution_cache: &mut UriCache,
) -> Result<bool, Error> {
    let baseline = state.baseline;
    state.index.named_uris = std::mem::take(&mut state.crawl.named_uris);
    let index = &state.index;
    let mut ambiguous: Option<&Uri<String>> = None;
    let mut shared_ids = resolution_cache.shared_ids().clone();
    let mut has_separated = false;
    let mut prepared: Vec<Added<'a>> = Vec::new();
    // Documents of the registry being extended may share a URI that no document here has as `$id`
    let prepared_ids = baseline.into_iter().flat_map(|baseline| {
        let uris = documents.keys().map(AsRef::as_ref);
        uris.chain(index.named_uris.keys())
            .filter(|uri| !baseline.documents_with_id(uri).is_empty())
    });
    let ids = index.documents_by_id.keys().map(AsRef::as_ref);
    for id in ids.chain(prepared_ids) {
        let has_one_document = baseline.is_none()
            && index.documents_by_id.get(id).map_or(0, Vec::len) == 1
            && !documents.contains_key(id);
        if has_one_document {
            continue;
        }
        let sharing = SharingDocuments::find(id, baseline, index, documents);
        if !sharing.are_different(id, resolution_cache) {
            continue;
        }
        let below = baseline.and_then(|baseline| baseline.named_by(id));
        let named_by = index.named_uris.get(id).cloned().into_iter().chain(below);
        let kept = match named_by.reduce(|here, below| here.and(&below)) {
            // A document added here that is stored under the `$id` leaves it to no other, and
            // the root of a build is the first one
            None if matches!(sharing.stored, Some((_, true))) => None,
            None => {
                let mut added = sharing.added.iter().map(|(uri, _)| *uri);
                added.find(|uri| !shared_ids.contains(uri)).cloned()
            }
            Some(NamedBy::Document(uri)) if sharing.may_keep(id, &uri) => Some(uri),
            Some(_) => {
                if ambiguous.is_none_or(|smallest| id < smallest) {
                    ambiguous = Some(id);
                }
                continue;
            }
        };
        let id = Arc::new(id.clone());
        let mut separate = |uri: &Arc<Uri<String>>| {
            let is_separated = kept.as_ref() != Some(uri) && !shared_ids.contains(uri);
            if is_separated {
                shared_ids.insert(uri, Arc::clone(&id));
                has_separated = true;
            }
            is_separated
        };
        for (uri, _) in sharing.added {
            separate(uri);
        }
        for (uri, document) in sharing.prepared {
            if separate(uri) {
                prepared.push(Added::prepared(uri, document));
            }
        }
    }
    if let Some(uri) = ambiguous {
        return Err(Error::duplicate_uri(uri.as_str()));
    }
    if !has_separated {
        return Ok(false);
    }
    // What is resolved so far is resolved against other base URIs
    *resolution_cache = UriCache::new(shared_ids);
    sort_by_uri(&mut prepared);
    // Schemas in the documents added here replace those with the same `$id`
    state.added.splice(..0, prepared);
    index_again(Vec::new(), documents, known_resources, state);
    Ok(true)
}

/// Whether `uri`, which `document` is stored under, is the base URI in it too.
fn is_based_at(
    uri: &Uri<String>,
    document: ResourceRef<'_>,
    resolution_cache: &mut UriCache,
) -> bool {
    document.id().is_none_or(|id| {
        is_same_document(id)
            || resolution_cache
                .resolve_against(&uri.borrow(), id)
                .is_ok_and(|id| *id == *uri)
    })
}

/// An error when an `$id` took the URI of an Open API document, which is crawled after every
/// document is registered.
fn reject_replaced_openapi_documents(
    index: &Index<'_>,
    documents: &ResourceStore<'_>,
) -> Result<(), Error> {
    if index.openapi_documents.is_empty() {
        return Ok(());
    }
    let replaced = documents
        .iter()
        .filter(|(uri, document)| {
            document.is_openapi()
                && !index
                    .resources
                    .get(*uri)
                    .and_then(IndexedResource::resolve)
                    .is_some_and(|resource| std::ptr::eq(resource.contents(), document.contents()))
        })
        .map(|(uri, _)| uri.as_str())
        .min();
    match replaced {
        Some(uri) => Err(Error::duplicate_uri(uri)),
        None => Ok(()),
    }
}

/// Local references seen in the Schema Objects of one Open API document, which reference the same
/// targets.
struct OpenApiLocalRefs<'a> {
    document_root_uri: Arc<Uri<String>>,
    visited: VisitedLocalRefs<'a>,
}

fn drain_queue<'r>(
    state: &mut BuildState<'r>,
    documents: &ResourceStore<'r>,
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
                visited: VisitedLocalRefs::default(),
            });
            // The key of a visited reference does not name its document.
            if local_refs.document_root_uri != root_uri {
                local_refs.document_root_uri = Arc::clone(&root_uri);
                local_refs.visited.clear();
            }
            &mut local_refs.visited
        } else {
            task_visited_local_refs = VisitedLocalRefs::default();
            &mut task_visited_local_refs
        };
        let pointer_path = match target {
            CrawlTarget::Pointer(pointer_path) => pointer_path,
            CrawlTarget::Borrowed(subschema) => {
                mark_schema_object_visited(
                    &base,
                    subschema,
                    draft,
                    &mut state.crawl,
                    resolution_cache,
                )?;
                crawl_borrowed_at(
                    base,
                    &root_uri,
                    subschema,
                    SchemaPosition::Subschema,
                    draft,
                    state,
                    known_resources,
                    resolution_cache,
                    visited_local_refs,
                )?;
                continue;
            }
        };
        if let Some(document_root) = document.borrowed_contents() {
            let (subschema, position) = if pointer_path.is_empty() {
                (document_root, SchemaPosition::DocumentRoot)
            } else if let Some(subschema) = pointer(document_root, &pointer_path) {
                (subschema, SchemaPosition::Subschema)
            } else {
                continue;
            };
            crawl_borrowed_at(
                base,
                &root_uri,
                subschema,
                position,
                draft,
                state,
                known_resources,
                resolution_cache,
                visited_local_refs,
            )?;
            continue;
        }
        let (subschema, position) = if pointer_path.is_empty() {
            (document.contents(), SchemaPosition::DocumentRoot)
        } else if let Some(subschema) = pointer(document.contents(), &pointer_path) {
            (subschema, SchemaPosition::Subschema)
        } else {
            continue;
        };
        crawl_owned_at(
            base,
            &root_uri,
            document,
            &ParsedPointer::from_json_pointer(&pointer_path).unwrap_or_default(),
            subschema,
            position,
            draft,
            state,
            known_resources,
            resolution_cache,
            visited_local_refs,
        )?;
    }
    Ok(())
}

fn flush_pending<'a>(
    state: &mut BuildState<'a>,
    documents: &ResourceStore<'a>,
    known_resources: &mut KnownResources,
    resolution_cache: &mut UriCache,
) -> Result<(), Error> {
    let mut visited_local_refs = VisitedLocalRefs::default();
    drain_queue(state, documents, known_resources, resolution_cache)?;
    loop {
        process_deferred_refs(
            state,
            documents,
            known_resources,
            resolution_cache,
            &mut visited_local_refs,
        )?;
        if !activate_referenced_branches(state, resolution_cache)? {
            break;
        }
    }
    Ok(())
}

/// Scan explicitly referenced schemas that the root crawl only indexed.
fn activate_referenced_branches(
    state: &mut BuildState<'_>,
    resolution_cache: &mut UriCache,
) -> Result<bool, Error> {
    if state.crawl.targets.is_empty() {
        return Ok(false);
    }
    let Some(mut ignored) = state.crawl.ignored.take() else {
        return Ok(false);
    };
    let pending = std::mem::take(&mut state.crawl.targets);
    let registry = Registry {
        baseline: None,
        resolution_cache: UriCache::new(resolution_cache.shared_ids().clone()).into_shared(),
        known_resources: KnownResources::default(),
        has_openapi_documents: !state.index.openapi_documents.is_empty(),
        index: std::mem::take(&mut state.index),
    };
    let drafts = Drafts::recording(&registry.index, &state.undecided_meta_schemas);
    let mut unresolved = Vec::new();
    let result = (|| {
        let mut activated = false;
        let mut visited = VisitedLocalRefs::default();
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
            let draft = drafts.detect(draft, contents);
            let Some(doc_key) = ignored.owners.get(&schema_ptr(contents)).cloned() else {
                continue;
            };
            let base = resolver.base_uri();
            let base = resolution_cache.resolve_against(&base.borrow(), base.as_str())?;
            if state
                .crawl
                .visited_schemas
                .contains(&visited_schema_context(&base, draft, contents))
            {
                continue;
            }
            record_refs_recursive(
                &base,
                contents,
                &mut state.crawl,
                resolution_cache,
                draft,
                drafts,
                &doc_key,
                &mut visited,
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

/// Crawl the deferred targets of references, and those of the references in them, until none remain.
///
/// Runs after `drain_queue`: targets the crawl of the document root reached (`is_crawled_path`, e.g.
/// `#/definitions/Foo`) are skipped, others (e.g. `#/components/schemas/Foo`) are crawled here.
fn process_deferred_refs<'r: 'doc, 'doc>(
    state: &mut BuildState<'r>,
    documents: &'doc ResourceStore<'r>,
    known_resources: &mut KnownResources,
    resolution_cache: &mut UriCache,
    visited_local_refs: &mut VisitedLocalRefs<'doc>,
) -> Result<(), Error> {
    while !state.crawl.deferred_refs.is_empty() {
        let batch = std::mem::take(&mut state.crawl.deferred_refs);
        for PendingLocalRef {
            document_root_uri: doc_key,
            resource_uri,
            pointer: pointer_path,
        } in batch
        {
            // The target of an anchor is indexed, so it was crawled
            if !pointer_path.starts_with('/') {
                continue;
            }
            let document = deferred_document(&doc_key, state, documents, resolution_cache)?
                .filter(|document| resource_uri == doc_key || resource_uri == document.base);
            if let Some(document) = document {
                if !document.is_openapi
                    && is_crawled_path(
                        document.stored.contents(),
                        document.draft,
                        &pointer_path,
                        state.drafts(),
                    )
                {
                    continue;
                }
                crawl_reference_target(
                    &doc_key,
                    document,
                    &pointer_path,
                    state,
                    known_resources,
                    resolution_cache,
                    visited_local_refs,
                )?;
            } else {
                crawl_target_in_embedded_resource(
                    &resource_uri,
                    &pointer_path,
                    &doc_key,
                    state,
                    known_resources,
                    resolution_cache,
                )?;
            }
        }
    }
    Ok(())
}

/// The document stored at `uri` in this build or in the registry being extended.
fn deferred_document<'r: 'doc, 'doc>(
    uri: &Arc<Uri<String>>,
    state: &BuildState<'r>,
    documents: &'doc ResourceStore<'r>,
    resolution_cache: &mut UriCache,
) -> Result<Option<ReferencedResource<'r, 'doc>>, Error> {
    let (stored, draft, openapi_base) = if let Some(document) = documents.get(uri) {
        let stored = match document.borrowed_contents() {
            Some(contents) => Stored::Borrowed(contents),
            None => Stored::Owned {
                document,
                pointer: ParsedPointer::default(),
                contents: document.contents(),
            },
        };
        let openapi_base = document
            .is_openapi()
            .then(|| Arc::clone(state.index.openapi_bases.get(uri).unwrap_or(uri)));
        (stored, document.draft(), openapi_base)
    } else if let Some((baseline, resource)) = state
        .baseline
        .and_then(|baseline| Some((baseline, baseline.resource_by_uri(uri)?)))
    {
        let openapi_base = if baseline.is_openapi_document(resource.contents()) {
            Some(match baseline.openapi_base(uri) {
                Some(base) => resolution_cache.resolve_against(&uri.borrow(), base)?,
                None => Arc::clone(uri),
            })
        } else {
            None
        };
        (
            Stored::Borrowed(resource.contents()),
            resource.draft(),
            openapi_base,
        )
    } else {
        return Ok(None);
    };
    let is_openapi = openapi_base.is_some();
    let base = match openapi_base {
        Some(base) => base,
        None if resolution_cache.shared_ids().contains(uri) => Arc::clone(uri),
        None => enter_id(uri, draft, stored.contents(), resolution_cache)?,
    };
    Ok(Some(ReferencedResource {
        stored,
        draft,
        base,
        is_openapi,
    }))
}

/// Crawl the target of a JSON Pointer that starts from the resource `uri` names inside a document.
fn crawl_target_in_embedded_resource(
    uri: &Arc<Uri<String>>,
    pointer_path: &str,
    document_root_uri: &Arc<Uri<String>>,
    state: &mut BuildState<'_>,
    known_resources: &mut KnownResources,
    resolution_cache: &mut UriCache,
) -> Result<(), Error> {
    let indexed = if let Some(indexed) = state.index.resources.get(&**uri) {
        Cow::Borrowed(indexed)
    } else if let Some(resource) = state
        .baseline
        .and_then(|baseline| baseline.resource_by_uri(uri))
    {
        Cow::Owned(IndexedResource::Borrowed {
            resource,
            named_by_id: true,
        })
    } else {
        return Ok(());
    };
    let Some(resource) = indexed.resolve() else {
        return Ok(());
    };
    let draft = resource.draft();
    if is_crawled_path(resource.contents(), draft, pointer_path, state.drafts()) {
        return Ok(());
    }
    let indexed = indexed.into_owned();
    let stored = match &indexed {
        IndexedResource::Borrowed { resource, .. } => Stored::Borrowed(resource.contents()),
        IndexedResource::Owned {
            document, pointer, ..
        } => {
            let Some(contents) = pointer.lookup(document.contents()) else {
                return Ok(());
            };
            Stored::Owned {
                document,
                pointer: pointer.clone(),
                contents,
            }
        }
    };
    crawl_reference_target(
        document_root_uri,
        ReferencedResource {
            stored,
            draft,
            base: Arc::clone(uri),
            is_openapi: false,
        },
        pointer_path,
        state,
        known_resources,
        resolution_cache,
        &mut VisitedLocalRefs::default(),
    )
}

/// Inject meta-schemas if referenced, then run a final queue pass to index them.
fn finalize_index<'a>(
    state: &mut BuildState<'a>,
    documents: &mut ResourceStore<'a>,
    known_resources: &mut KnownResources,
    resolution_cache: &mut UriCache,
) -> Result<(), Error> {
    inject_metaschemas(documents, known_resources, state)?;

    if !state.queue.is_empty() {
        let mut visited_local_refs = VisitedLocalRefs::default();
        drain_queue(state, documents, known_resources, resolution_cache)?;
        process_deferred_refs(
            state,
            documents,
            known_resources,
            resolution_cache,
            &mut visited_local_refs,
        )?;
    }

    Ok(())
}

/// Fetch all pending external resources synchronously and enqueue the results.
fn fetch_external_resources<'a>(
    state: &mut BuildState<'a>,
    documents: &mut ResourceStore<'a>,
    known_resources: &mut KnownResources,
    resolution_cache: &mut UriCache,
    default_draft: Draft,
    retriever: &dyn Retrieve,
) -> Result<(), Error> {
    if defer_known_targets(documents, known_resources, state.baseline, &mut state.crawl) {
        return Ok(());
    }
    let external = std::mem::take(&mut state.crawl.external);
    let mut added = Vec::with_capacity(external.len());
    for (original, uri, kind) in external {
        let fragmentless = without_fragment(&uri);
        if kind == ReferenceKind::DollarSchema
            && state.index.custom_drafts.contains_key(&*fragmentless)
        {
            continue;
        }
        if !is_known(&fragmentless, known_resources, state.baseline) {
            let retrieved = match retriever.retrieve(&fragmentless) {
                Ok(retrieved) => retrieved,
                Err(error) => {
                    handle_retrieve_error(&uri, &original, &fragmentless, error, kind)?;
                    continue;
                }
            };
            let resource = Added::retrieved(fragmentless.into_owned(), retrieved, default_draft);
            known_resources.insert(Arc::clone(&resource.key));
            added.push(resource);
        }
        if kind == ReferenceKind::DollarRef {
            defer_target(uri, documents, &mut state.crawl);
        }
    }
    // They come in no particular order
    sort_by_uri(&mut added);
    decide_drafts(
        &mut added,
        documents,
        state,
        resolution_cache,
        default_draft,
        retriever,
    )?;
    enqueue_resources(added, documents, known_resources, state);
    Ok(())
}

/// `uri` without its fragment, copied only when it has one.
fn without_fragment(uri: &Uri<String>) -> Cow<'_, Uri<String>> {
    if uri.fragment().is_none() {
        return Cow::Borrowed(uri);
    }
    let mut fragmentless = uri.clone();
    fragmentless.set_fragment(None);
    Cow::Owned(fragmentless)
}

/// The JSON Pointer in the fragment of `uri`, percent-decoded.
fn pointer_of(uri: &Uri<String>) -> Option<String> {
    let pointer = percent_decode_str(uri.fragment()?.as_str())
        .decode_utf8()
        .ok()?;
    pointer.starts_with('/').then(|| pointer.into_owned())
}

/// Defer the targets of references into documents already stored, keeping the references that still
/// need a document. Returns whether targets wait to be crawled: an `$id` below one may be what
/// another reference names.
fn defer_known_targets(
    documents: &ResourceStore<'_>,
    known_resources: &KnownResources,
    baseline: Option<&Registry<'_>>,
    crawl: &mut CrawlState,
) -> bool {
    for (original, uri, kind) in std::mem::take(&mut crawl.external) {
        if !is_known(&without_fragment(&uri), known_resources, baseline) {
            crawl.external.insert((original, uri, kind));
        } else if kind == ReferenceKind::DollarRef {
            defer_target(uri, documents, crawl);
        }
    }
    !crawl.deferred_refs.is_empty()
}

/// Defer the JSON Pointer target of `uri`, a reference into another document: a target no keyword
/// leads to is not crawled with its document.
fn defer_target(uri: Arc<Uri<String>>, documents: &ResourceStore<'_>, crawl: &mut CrawlState) {
    let Some(pointer) = pointer_of(&uri) else {
        return;
    };
    let mut fragmentless = (*uri).clone();
    fragmentless.set_fragment(None);
    if !crawl.known_targets.insert(uri) {
        return;
    }
    let document_root_uri = match documents.get_key_value(&fragmentless) {
        Some((key, _)) => Arc::clone(key),
        None => Arc::new(fragmentless),
    };
    crawl.deferred_refs.push(PendingLocalRef {
        resource_uri: Arc::clone(&document_root_uri),
        document_root_uri,
        pointer,
    });
}

/// Fetch all pending external resources concurrently and enqueue the results.
/// Groups requests by fragment-less URI and issues them in one `join_all` batch.
#[cfg(feature = "retrieve-async")]
async fn fetch_external_resources_async<'a>(
    state: &mut BuildState<'a>,
    documents: &mut ResourceStore<'a>,
    known_resources: &mut KnownResources,
    resolution_cache: &mut UriCache,
    default_draft: Draft,
    retriever: &dyn crate::AsyncRetrieve,
) -> Result<(), Error> {
    type ExternalRefsByBase = AHashMap<Uri<String>, Vec<(String, Arc<Uri<String>>, ReferenceKind)>>;

    if defer_known_targets(documents, known_resources, state.baseline, &mut state.crawl)
        || state.crawl.external.is_empty()
    {
        return Ok(());
    }

    let mut grouped = ExternalRefsByBase::default();
    let external = std::mem::take(&mut state.crawl.external);
    for (original, uri, kind) in external {
        let fragmentless = without_fragment(&uri).into_owned();
        if kind == ReferenceKind::DollarSchema
            && state.index.custom_drafts.contains_key(&fragmentless)
        {
            continue;
        }
        grouped
            .entry(fragmentless)
            .or_default()
            .push((original, uri, kind));
    }

    // Use grouped.keys() for futures (borrows) then grouped.into_iter() for results (consumes).
    // The map is not mutated between the two iterations, so zip order is stable.
    let results = futures::future::join_all(grouped.keys().map(|u| retriever.retrieve(u))).await;

    let mut added = Vec::with_capacity(results.len());
    let mut references = Vec::with_capacity(results.len());
    for ((fragmentless, refs), result) in grouped.into_iter().zip(results) {
        match result {
            Ok(retrieved) => {
                added.push(Added::retrieved(fragmentless, retrieved, default_draft));
                references.push(refs);
            }
            Err(error) => {
                if let Some((original, uri, kind)) = refs.into_iter().next() {
                    handle_retrieve_error(&uri, &original, &fragmentless, error, kind)?;
                }
            }
        }
    }
    // They come in no particular order
    sort_by_uri(&mut added);
    decide_drafts_async(
        &mut added,
        documents,
        state,
        resolution_cache,
        default_draft,
        retriever,
    )
    .await?;
    enqueue_resources(added, documents, known_resources, state);
    for (_, uri, _) in references.into_iter().flatten() {
        defer_target(uri, documents, &mut state.crawl);
    }
    Ok(())
}

// Recursion depth at which the crawl stops descending and defers the remaining subtree to a heap
// work-list. Real schemas nest far shallower, so the list stays empty and the crawl runs as plain
// recursion; only pathologically deep documents pay for the iterative fallback that avoids a
// stack overflow.
const RECURSION_DEPTH_CAP: usize = 128;

struct DeferredBorrowed<'v> {
    in_ignored_branch: bool,
    base: Arc<Uri<String>>,
    subschema: &'v Value,
    draft: Draft,
}

// Traversal state shared across the borrowed crawl, bundled so the hot recursive call stays small.
struct BorrowedCrawl<'v, 'd, 'a> {
    document_root_uri: &'a Arc<Uri<String>>,
    state: &'a mut BuildState<'v>,
    known_resources: &'a mut KnownResources,
    resolution_cache: &'a mut UriCache,
    visited_local_refs: &'a mut VisitedLocalRefs<'d>,
    deferred: Vec<DeferredBorrowed<'v>>,
}

fn crawl_borrowed_at<'r: 'd, 'd>(
    current_base_uri: Arc<Uri<String>>,
    document_root_uri: &Arc<Uri<String>>,
    subschema: &'r Value,
    position: SchemaPosition,
    draft: Draft,
    state: &mut BuildState<'r>,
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
    crawl_schema(&mut crawl, current_base_uri, subschema, draft, position, 0)?;
    while let Some(DeferredBorrowed {
        in_ignored_branch,
        base,
        subschema,
        draft,
    }) = crawl.deferred.pop()
    {
        crawl.state.crawl.ignored_depth = u32::from(in_ignored_branch);
        crawl_schema(
            &mut crawl,
            base,
            subschema,
            draft,
            SchemaPosition::Subschema,
            0,
        )?;
        crawl.state.crawl.ignored_depth = 0;
    }
    Ok(())
}

fn crawl_schema<'v: 'd, 'd>(
    crawl: &mut BorrowedCrawl<'v, 'd, '_>,
    mut base: Arc<Uri<String>>,
    subschema: &'v Value,
    draft: Draft,
    position: SchemaPosition,
    depth: usize,
) -> Result<(), Error> {
    let Some(object) = subschema.as_object() else {
        return Ok(());
    };
    let is_document_root = position == SchemaPosition::DocumentRoot;
    let (draft, analysis) = analyze_child(draft, object, depth != 0, crawl.state.drafts());
    if analysis.meta_schema.is_some() {
        index_nested_dialect(
            subschema,
            draft,
            &analysis,
            is_document_root,
            &mut crawl.state.index,
        );
    }

    let mut has_own_uri = false;
    let mut is_indexed = analysis.has_anchor && !is_document_root;
    if let Some(id) = analysis
        .id
        .filter(|_| position != SchemaPosition::IgnoredId)
    {
        let Some(ResolvedId {
            base: new_base,
            uri_changed,
        }) = resolve_schema_id(
            &base,
            id,
            is_document_root,
            crawl.state,
            crawl.known_resources,
            crawl.resolution_cache,
        )?
        else {
            return Ok(());
        };
        base = new_base;
        has_own_uri = uri_changed;
        is_indexed = !(is_document_root && base.as_ref() == crawl.document_root_uri.as_ref())
            && (uri_changed || analysis.has_anchor);
    }
    if crawl.state.crawl.in_reference_target
        && !crawl
            .state
            .crawl
            .enter_in_target(visited_schema_context(&base, draft, subschema))
    {
        return Ok(());
    }
    if is_indexed {
        let existing = crawl.state.existing_entries();
        let has_own_uri = has_own_uri && !crawl.state.index.keeps_resource(existing, &base);
        crawl.state.index.register_borrowed_subresource(
            &base,
            draft,
            has_own_uri,
            subschema,
            existing,
        );
    }

    if crawl.state.crawl.ignored_depth == 0 {
        if analysis.dollar_ref.is_some()
            || analysis.dynamic_ref.is_some()
            || analysis.meta_schema.is_some()
        {
            record_refs(
                &base,
                analysis.dollar_ref,
                analysis.dynamic_ref,
                analysis.meta_schema,
                &mut crawl.state.crawl,
                crawl.resolution_cache,
                draft,
                crawl.document_root_uri,
                crawl.visited_local_refs,
            )?;
        }
    } else {
        crawl
            .state
            .crawl
            .record_ignored(subschema, crawl.document_root_uri);
        if analysis.has_anchor {
            record_dynamic_anchor_target(
                &mut crawl.state.crawl,
                crawl.resolution_cache,
                &base,
                object,
                draft,
            );
        }
    }

    if crawl.state.crawl.skip_ignored_conditionals {
        draft.walk_children(object, &mut |key, _sub, child, child_draft| {
            let ignored = spec::is_ignored_conditional_branch(object, key);
            crawl.state.crawl.ignored_depth += u32::from(ignored);
            let result = if depth + 1 >= RECURSION_DEPTH_CAP {
                crawl.deferred.push(DeferredBorrowed {
                    in_ignored_branch: crawl.state.crawl.ignored_depth > 0,
                    base: Arc::clone(&base),
                    subschema: child,
                    draft: crawl.state.drafts().detect(child_draft, child),
                });
                Ok(())
            } else {
                crawl_schema(
                    crawl,
                    Arc::clone(&base),
                    child,
                    child_draft,
                    SchemaPosition::Subschema,
                    depth + 1,
                )
            };
            crawl.state.crawl.ignored_depth -= u32::from(ignored);
            result
        })
    } else {
        draft.walk_children(object, &mut |_key, _sub, child, child_draft| {
            if depth + 1 >= RECURSION_DEPTH_CAP {
                crawl.deferred.push(DeferredBorrowed {
                    in_ignored_branch: false,
                    base: Arc::clone(&base),
                    subschema: child,
                    draft: crawl.state.drafts().detect(child_draft, child),
                });
                Ok(())
            } else {
                crawl_schema(
                    crawl,
                    Arc::clone(&base),
                    child,
                    child_draft,
                    SchemaPosition::Subschema,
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

fn crawl_owned_at<'r, 'doc>(
    current_base_uri: Arc<Uri<String>>,
    document_root_uri: &Arc<Uri<String>>,
    document: &'doc Arc<StoredResource<'r>>,
    pointer: &ParsedPointer,
    subschema: &'doc Value,
    position: SchemaPosition,
    draft: Draft,
    state: &mut BuildState<'r>,
    known_resources: &mut KnownResources,
    resolution_cache: &mut UriCache,
    visited_local_refs: &mut VisitedLocalRefs<'doc>,
) -> Result<(), Error> {
    if document.is_openapi() {
        mark_schema_object_visited(
            &current_base_uri,
            subschema,
            draft,
            &mut state.crawl,
            resolution_cache,
        )?;
    }
    let mut deferred = Vec::new();

    crawl_owned_schema(
        current_base_uri,
        subschema,
        draft,
        position,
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
            SchemaPosition::Subschema,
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
fn crawl_owned_schema<'r, 'doc>(
    mut base: Arc<Uri<String>>,
    subschema: &'doc Value,
    draft: Draft,
    position: SchemaPosition,
    base_pointer: &[ParsedPointerSegment],
    path: &JsonPointerNode<'_, '_>,
    depth: usize,
    deferred: &mut Vec<DeferredOwned<'doc>>,
    document_root_uri: &Arc<Uri<String>>,
    document: &Arc<StoredResource<'r>>,
    state: &mut BuildState<'r>,
    known_resources: &mut KnownResources,
    resolution_cache: &mut UriCache,
    visited_local_refs: &mut VisitedLocalRefs<'doc>,
) -> Result<(), Error> {
    let Some(object) = subschema.as_object() else {
        return Ok(());
    };
    let is_document_root = position == SchemaPosition::DocumentRoot;
    let (draft, analysis) = analyze_child(draft, object, depth != 0, state.drafts());
    if analysis.meta_schema.is_some() {
        index_nested_dialect(
            subschema,
            draft,
            &analysis,
            is_document_root,
            &mut state.index,
        );
    }

    let mut has_own_uri = false;
    let mut is_indexed = analysis.has_anchor && !is_document_root;
    if let Some(id) = analysis
        .id
        .filter(|_| position != SchemaPosition::IgnoredId)
    {
        let Some(ResolvedId {
            base: new_base,
            uri_changed,
        }) = resolve_schema_id(
            &base,
            id,
            is_document_root,
            state,
            known_resources,
            resolution_cache,
        )?
        else {
            return Ok(());
        };
        base = new_base;
        has_own_uri = uri_changed;
        is_indexed = !(is_document_root && base.as_ref() == document_root_uri.as_ref())
            && (uri_changed || analysis.has_anchor);
    }
    if state.crawl.in_reference_target
        && !state
            .crawl
            .enter_in_target(visited_schema_context(&base, draft, subschema))
    {
        return Ok(());
    }
    if is_indexed {
        let pointer = absolute_pointer(base_pointer, path);
        let existing = state.existing_entries();
        let has_own_uri = has_own_uri && !state.index.keeps_resource(existing, &base);
        state.index.register_owned_subresource(
            &base,
            document,
            &pointer,
            draft,
            has_own_uri,
            subschema,
            existing,
        );
    }

    if state.crawl.ignored_depth == 0 {
        if analysis.dollar_ref.is_some()
            || analysis.dynamic_ref.is_some()
            || analysis.meta_schema.is_some()
        {
            record_refs(
                &base,
                analysis.dollar_ref,
                analysis.dynamic_ref,
                analysis.meta_schema,
                &mut state.crawl,
                resolution_cache,
                draft,
                document_root_uri,
                visited_local_refs,
            )?;
        }
    } else {
        state.crawl.record_ignored(subschema, document_root_uri);
        if analysis.has_anchor {
            record_dynamic_anchor_target(&mut state.crawl, resolution_cache, &base, object, draft);
        }
    }

    if state.crawl.skip_ignored_conditionals {
        draft.walk_children(object, &mut |key, sub, child_value, child_draft| {
            let ignored = spec::is_ignored_conditional_branch(object, key);
            state.crawl.ignored_depth += u32::from(ignored);
            let result = with_owned_child_path(path, key, sub.as_ref(), |child_path| {
                if depth + 1 >= RECURSION_DEPTH_CAP {
                    deferred.push(DeferredOwned {
                        in_ignored_branch: state.crawl.ignored_depth > 0,
                        base: Arc::clone(&base),
                        subschema: child_value,
                        draft: state.drafts().detect(child_draft, child_value),
                        pointer: absolute_pointer(base_pointer, child_path),
                    });
                    Ok(())
                } else {
                    crawl_owned_schema(
                        Arc::clone(&base),
                        child_value,
                        child_draft,
                        SchemaPosition::Subschema,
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
        draft.walk_children(object, &mut |key, sub, child_value, child_draft| {
            with_owned_child_path(path, key, sub.as_ref(), |child_path| {
                if depth + 1 >= RECURSION_DEPTH_CAP {
                    deferred.push(DeferredOwned {
                        in_ignored_branch: false,
                        base: Arc::clone(&base),
                        subschema: child_value,
                        draft: state.drafts().detect(child_draft, child_value),
                        pointer: absolute_pointer(base_pointer, child_path),
                    });
                    Ok(())
                } else {
                    crawl_owned_schema(
                        Arc::clone(&base),
                        child_value,
                        child_draft,
                        SchemaPosition::Subschema,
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
fn index_nested_dialect(
    subschema: &Value,
    draft: Draft,
    analysis: &ObjectAnalysis<'_>,
    is_document_root: bool,
    index: &mut Index<'_>,
) {
    let Some(meta_schema) = analysis.meta_schema else {
        return;
    };
    if (is_document_root || analysis.id.is_some())
        && Draft::from_schema_uri(meta_schema) != Draft::Unknown
    {
        return;
    }
    let dialect = Arc::from(meta_schema);
    let children = draft.subresources_of(subschema).collect();
    index_dialect(&dialect, children, draft, index);
}

/// Index `schemas` and what is below them under `dialect`, up to those with a `$schema` of their
/// own.
fn index_dialect(
    dialect: &Arc<str>,
    mut schemas: Vec<&Value>,
    draft: Draft,
    index: &mut Index<'_>,
) {
    while let Some(schema) = schemas.pop() {
        if schema.get("$schema").is_some() {
            continue;
        }
        let indexed = index
            .nested_dialects
            .insert(schema_ptr(schema), Arc::clone(dialect));
        // What is below is indexed too
        if indexed.is_some_and(|indexed| indexed == *dialect) {
            continue;
        }
        schemas.extend(draft.subresources_of(schema));
    }
}

/// The `$schema` that decides the vocabularies of a reference target found in `resource` with
/// `declared` as the innermost `$schema` on the way. `None` when the draft decides them.
fn dialect_of_target(
    resource: &ReferencedResource<'_, '_>,
    declared: Option<Arc<str>>,
    state: &BuildState<'_>,
) -> Option<Arc<str>> {
    if declared.is_some() {
        return declared;
    }
    let root = resource.stored.contents();
    if let Some(dialect) = state.index.nested_dialects.get(&schema_ptr(root)) {
        return Some(Arc::clone(dialect));
    }
    state
        .baseline
        .and_then(|baseline| baseline.nested_dialect(root))
        .or_else(|| dialect_declared_by(root, resource.is_openapi).filter(is_custom))
        .map(Arc::from)
}

// Children arrive with their parent's draft; a child's own `$schema` switches it. Entry nodes
// (depth 0) already carry the draft their caller chose, which may be a forced override.
#[inline]
fn analyze_child<'v>(
    draft: Draft,
    object: &'v serde_json::Map<String, Value>,
    inherited: bool,
    drafts: Drafts<'_>,
) -> (Draft, crate::spec::ObjectAnalysis<'v>) {
    let analysis = draft.analyze_object(object);
    if inherited {
        if let Some(meta_schema) = analysis.meta_schema {
            let own = drafts.of_meta_schema(meta_schema);
            if own != draft {
                return (own, own.analyze_object(object));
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
    dollar_ref: Option<&'doc str>,
    dynamic_ref: Option<&'doc str>,
    meta_schema: Option<&'doc str>,
    crawl: &mut CrawlState,
    resolution_cache: &mut UriCache,
    draft: Draft,
    doc_key: &Arc<Uri<String>>,
    visited: &mut VisitedLocalRefs<'doc>,
) -> Result<(), Error> {
    let retrieves_meta_schema = draft == Draft::Unknown || crawl.retrieve_known_draft_meta_schemas;
    if let Some(declared) = meta_schema.filter(|_| !retrieves_meta_schema) {
        // Nothing is retrieved for it, but the registry may hold its vocabularies
        if bundled_meta_schema_draft(declared).is_none() {
            if let Ok(uri) = resolution_cache.resolve_against(&base.borrow(), declared) {
                crawl.record_name(&uri, NamedBy::Anywhere);
            }
        }
    }
    let meta_schema = meta_schema.filter(|_| retrieves_meta_schema);
    for (reference, key) in [
        (dollar_ref, "$ref"),
        (dynamic_ref, "$dynamicRef"),
        (meta_schema, "$schema"),
    ] {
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
        if key == "$schema" && is_published_meta_schema(reference) {
            // One of the meta-schemas that make up a draft may name vocabularies of its own
            if Draft::from_schema_uri(reference) == Draft::Unknown {
                if let Some(draft) = bundled_meta_schema_draft(reference) {
                    crawl.referenced_meta_schema_drafts.insert(draft);
                }
            }
            continue;
        }
        if is_local {
            if reference.len() > 1 && record_local_ref_visit(visited, base, reference) {
                if crawl.skip_ignored_conditionals {
                    record_local_target(crawl, resolution_cache, base, reference);
                }
                if let Ok(pointer) =
                    percent_decode_str(reference.trim_start_matches('#')).decode_utf8()
                {
                    crawl.deferred_refs.push(PendingLocalRef {
                        document_root_uri: Arc::clone(doc_key),
                        resource_uri: Arc::clone(base),
                        pointer: pointer.into_owned(),
                    });
                }
            }
            continue;
        }
        // Bundled meta-schemas are injected after the crawl, whatever draft names them. An
        // absolute reference names one without resolution.
        if let Some(draft) = bundled_meta_schema_draft(reference) {
            crawl.referenced_meta_schema_drafts.insert(draft);
            continue;
        }
        let resolved = match resolution_cache.resolve_against(&base.borrow(), reference) {
            Ok(resolved) => resolved,
            Err(_) if crawl.in_reference_target && is_urn(base) => continue,
            Err(error) => return Err(error),
        };
        if let Some(draft) = bundled_meta_schema_draft(resolved.as_str()) {
            crawl.referenced_meta_schema_drafts.insert(draft);
            continue;
        }
        if crawl.skip_ignored_conditionals {
            crawl.targets.push(Arc::clone(&resolved));
        }
        if key == "$schema" {
            // No schema is its own meta-schema
            crawl.record_name(&resolved, NamedBy::Anywhere);
        } else if resolved.strip_fragment() != base.strip_fragment() {
            crawl.record_name(&resolved, NamedBy::Document(Arc::clone(doc_key)));
        }
        let kind = if key == "$schema" {
            ReferenceKind::DollarSchema
        } else {
            ReferenceKind::DollarRef
        };
        crawl
            .external
            .insert((reference.to_string(), resolved, kind));
    }
    Ok(())
}

fn is_urn(uri: &Uri<String>) -> bool {
    uri.scheme().as_str() == "urn"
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
fn record_dynamic_anchor_target(
    crawl: &mut CrawlState,
    resolution_cache: &mut UriCache,
    base: &Arc<Uri<String>>,
    object: &Map<String, Value>,
    draft: Draft,
) {
    if !matches!(draft, Draft::Draft202012 | Draft::Unknown) {
        return;
    }
    if let Some(anchor) = object.get("$dynamicAnchor").and_then(Value::as_str) {
        if let Ok(uri) = resolution_cache.resolve_against(&base.borrow(), format!("#{anchor}")) {
            crawl.targets.push(uri);
        }
    }
}

fn record_refs_from_object<'doc>(
    base: &Arc<Uri<String>>,
    contents: &'doc Value,
    crawl: &mut CrawlState,
    resolution_cache: &mut UriCache,
    draft: Draft,
    doc_key: &Arc<Uri<String>>,
    visited: &mut VisitedLocalRefs<'doc>,
) -> Result<(), Error> {
    if let Some(object) = contents.as_object() {
        let dollar_ref = object.get("$ref").and_then(Value::as_str);
        let dynamic_ref = object
            .get("$dynamicRef")
            .filter(|_| draft.is_known_keyword("$dynamicRef"))
            .and_then(Value::as_str);
        let meta_schema = object.get("$schema").and_then(Value::as_str);
        if dollar_ref.is_some() || dynamic_ref.is_some() || meta_schema.is_some() {
            record_refs(
                base,
                dollar_ref,
                dynamic_ref,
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

struct DeferredRefs<'doc> {
    base: Arc<Uri<String>>,
    contents: &'doc Value,
    draft: Draft,
}

fn record_refs_recursive<'doc>(
    base: &Arc<Uri<String>>,
    contents: &'doc Value,
    crawl: &mut CrawlState,
    resolution_cache: &mut UriCache,
    draft: Draft,
    drafts: Drafts<'_>,
    doc_key: &Arc<Uri<String>>,
    visited_refs: &mut VisitedLocalRefs<'doc>,
) -> Result<(), Error> {
    crawl.in_reference_target = true;
    let mut deferred = Vec::new();
    record_refs_in_schema(
        base,
        contents,
        crawl,
        resolution_cache,
        draft,
        drafts,
        doc_key,
        visited_refs,
        0,
        &mut deferred,
    )?;
    while let Some(DeferredRefs {
        base,
        contents,
        draft,
    }) = deferred.pop()
    {
        record_refs_in_schema(
            &base,
            contents,
            crawl,
            resolution_cache,
            draft,
            drafts,
            doc_key,
            visited_refs,
            0,
            &mut deferred,
        )?;
    }
    crawl.in_reference_target = false;
    Ok(())
}

fn record_refs_in_schema<'doc>(
    base: &Arc<Uri<String>>,
    contents: &'doc Value,
    crawl: &mut CrawlState,
    resolution_cache: &mut UriCache,
    draft: Draft,
    drafts: Drafts<'_>,
    doc_key: &Arc<Uri<String>>,
    visited_refs: &mut VisitedLocalRefs<'doc>,
    depth: usize,
    deferred: &mut Vec<DeferredRefs<'doc>>,
) -> Result<(), Error> {
    if !crawl
        .visited_schemas
        .insert(visited_schema_context(base, draft, contents))
    {
        return Ok(());
    }

    record_refs_from_object(
        base,
        contents,
        crawl,
        resolution_cache,
        draft,
        doc_key,
        visited_refs,
    )?;

    let Some(object) = contents.as_object() else {
        return Ok(());
    };
    draft.walk_children(object, &mut |key, _sub, child, child_draft| {
        if crawl.skip_ignored_conditionals && spec::is_ignored_conditional_branch(object, key) {
            return Ok(());
        }
        let child_draft = drafts.detect(child_draft, child);
        let child_base = match enter_id(base, child_draft, child, resolution_cache) {
            Ok(child_base) => child_base,
            Err(_) if is_urn(base) => return Ok(()),
            Err(error) => return Err(error),
        };
        if depth + 1 >= RECURSION_DEPTH_CAP {
            deferred.push(DeferredRefs {
                base: child_base,
                contents: child,
                draft: child_draft,
            });
            return Ok(());
        }
        record_refs_in_schema(
            &child_base,
            child,
            crawl,
            resolution_cache,
            child_draft,
            drafts,
            doc_key,
            visited_refs,
            depth + 1,
            deferred,
        )
    })
}

/// Crawl what `pointer_path` leads to in `resource` with the base URI and draft `Resolver::lookup`
/// gives it.
fn crawl_reference_target<'r: 'doc, 'doc>(
    document_root_uri: &Arc<Uri<String>>,
    resource: ReferencedResource<'r, 'doc>,
    pointer_path: &str,
    state: &mut BuildState<'r>,
    known_resources: &mut KnownResources,
    resolution_cache: &mut UriCache,
    visited_local_refs: &mut VisitedLocalRefs<'doc>,
) -> Result<(), Error> {
    let Some(DeferredTarget {
        base,
        enclosing_base,
        draft,
        declared,
        contents,
    }) = resolve_deferred_target(&resource, pointer_path, state.drafts(), resolution_cache)?
    else {
        return Ok(());
    };
    if !state
        .index
        .nested_dialects
        .contains_key(&schema_ptr(contents))
    {
        if let Some(dialect) = dialect_of_target(&resource, declared, state) {
            index_dialect(&dialect, vec![contents], draft, &mut state.index);
        }
    }
    // Another crawl may have reached this target.
    let context = visited_schema_context(&base, draft, contents);
    if state.crawl.crawled_in_targets.contains(&(context, false))
        || state.crawl.visited_schemas.contains(&context)
    {
        return Ok(());
    }
    let Some(target) = resource.stored.at(pointer_path) else {
        return Ok(());
    };
    let mut position = SchemaPosition::Subschema;
    // The target is not based at an ignored `$id`, which may even be one that does not resolve
    let own_base = enter_id(&enclosing_base, draft, contents, resolution_cache).ok();
    if own_base.as_ref() != Some(&base) {
        position = SchemaPosition::IgnoredId;
    }
    if let Some(own_base) = own_base.filter(|own_base| *own_base != base) {
        let context = visited_schema_context(&own_base, draft, contents);
        if !state.crawl.crawled_in_targets.contains(&(context, false)) {
            // A reference may name the URI of the ignored `$id` or what is below it. Index them as in
            // an ignored `then` or `else`, without scanning references.
            let mut indexing_only = state
                .indexing_only
                .take()
                .unwrap_or_else(|| Box::new(CrawlState::new(false, true)));
            indexing_only.ignored_depth = 1;
            indexing_only.in_reference_target = true;
            std::mem::swap(&mut state.crawl, &mut indexing_only);
            let indexed = crawl_stored(
                &target,
                Arc::clone(&enclosing_base),
                document_root_uri,
                SchemaPosition::Subschema,
                draft,
                state,
                known_resources,
                resolution_cache,
                &mut VisitedLocalRefs::default(),
            );
            std::mem::swap(&mut state.crawl, &mut indexing_only);
            state.indexing_only = Some(indexing_only);
            indexed?;
        }
    }
    state.crawl.in_reference_target = true;
    let crawled = crawl_stored(
        &target,
        enclosing_base,
        document_root_uri,
        position,
        draft,
        state,
        known_resources,
        resolution_cache,
        visited_local_refs,
    );
    state.crawl.in_reference_target = false;
    crawled
}

fn crawl_stored<'r: 'doc, 'doc>(
    schema: &Stored<'r, 'doc>,
    current_base_uri: Arc<Uri<String>>,
    document_root_uri: &Arc<Uri<String>>,
    position: SchemaPosition,
    draft: Draft,
    state: &mut BuildState<'r>,
    known_resources: &mut KnownResources,
    resolution_cache: &mut UriCache,
    visited_local_refs: &mut VisitedLocalRefs<'doc>,
) -> Result<(), Error> {
    match schema {
        Stored::Borrowed(contents) => crawl_borrowed_at(
            current_base_uri,
            document_root_uri,
            contents,
            position,
            draft,
            state,
            known_resources,
            resolution_cache,
            visited_local_refs,
        ),
        Stored::Owned {
            document,
            pointer,
            contents,
        } => crawl_owned_at(
            current_base_uri,
            document_root_uri,
            document,
            pointer,
            contents,
            position,
            draft,
            state,
            known_resources,
            resolution_cache,
            visited_local_refs,
        ),
    }
}

fn inject_metaschemas<'a>(
    documents: &mut ResourceStore<'a>,
    known_resources: &mut KnownResources,
    state: &mut BuildState<'a>,
) -> Result<(), Error> {
    // A `$schema` naming one of the bundled vocabulary meta-schemas is never retrieved, so the
    // bundle has to supply it, whatever draft it belongs to.
    let names_bundled_meta_schema = state
        .custom_metaschemas
        .iter()
        .any(|uri| uri.starts_with("https://json-schema.org/draft/"));
    if names_bundled_meta_schema {
        return inject_bundled(
            META_SCHEMAS_ALL.as_slice(),
            documents,
            known_resources,
            state,
        );
    }
    for draft in std::mem::take(&mut state.crawl.referenced_meta_schema_drafts) {
        inject_bundled(metas_for_draft(draft), documents, known_resources, state)?;
    }
    Ok(())
}

fn inject_bundled<'a>(
    schemas: &[(&str, &'static Value)],
    documents: &mut ResourceStore<'a>,
    known_resources: &mut KnownResources,
    state: &mut BuildState<'a>,
) -> Result<(), Error> {
    for (uri, schema) in schemas {
        let key = Arc::new(uri::from_str(uri.trim_end_matches('#'))?);
        if documents.contains_key(&key) {
            continue;
        }
        let draft = Draft::default().detect(schema);
        documents.insert(
            Arc::clone(&key),
            Arc::new(StoredResource::borrowed(schema, draft)),
        );
        known_resources.insert(Arc::clone(&key));
        state.index.register_document(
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

fn record_local_ref_visit<'a>(
    visited_local_refs: &mut VisitedLocalRefs<'a>,
    base: &Arc<Uri<String>>,
    reference: &'a str,
) -> bool {
    visited_local_refs.insert((base_uri_ptr(base), reference))
}

/// Find the target of a JSON Pointer with the base URI and draft `Resolver::lookup` gives it: an
/// `$id` counts only in a subschema, a `$schema` also for what its keywords lead to.
fn resolve_deferred_target<'doc>(
    resource: &ReferencedResource<'_, 'doc>,
    pointer_path: &str,
    drafts: Drafts<'_>,
    resolution_cache: &mut UriCache,
) -> Result<Option<DeferredTarget<'doc>>, Error> {
    let mut contents = resource.stored.contents();
    let mut draft = resource.draft;
    let mut base = Arc::clone(&resource.base);
    let mut enclosing_base = Arc::clone(&base);
    let mut declared = None;
    let mut rest = pointer_path.strip_prefix('/');

    if resource.is_openapi {
        if let Some(entered) =
            rest.and_then(|pointer| openapi::enter_schema_object(contents, pointer))
        {
            contents = entered.contents;
            draft = openapi::schema_draft(draft, contents, |draft, schema| {
                drafts.detect(draft, schema)
            });
            base = enter_id(&base, draft, contents, resolution_cache)?;
            declared = declared_meta_schema(contents);
            rest = entered.rest;
        }
    }
    let mut segments = Segments::new();
    let mut in_subschema = true;
    for token in rest.into_iter().flat_map(|rest| rest.split('/')) {
        let token = unescape_segment(token);
        let step: Option<(Segment, _)> = match contents {
            Value::Object(object) => object.get(&*token).map(|next| (token.into(), next)),
            Value::Array(items) => {
                parse_index(&token).and_then(|index| Some((index.into(), items.get(index)?)))
            }
            _ => None,
        };
        let Some((segment, next)) = step else {
            return Ok(None);
        };
        contents = next;
        segments.push(segment, contents);
        enclosing_base = Arc::clone(&base);
        in_subschema = draft.is_subschema(&segments);
        if in_subschema {
            let own = drafts.detect(draft, contents);
            let own_base = enter_id(&base, own, contents, resolution_cache)?;
            // Keyword positions count from the innermost resource or `$schema`, in its draft.
            if own_base != base || own != draft {
                segments = Segments::new();
            }
            base = own_base;
            draft = own;
            declared = declared_meta_schema(contents).or(declared);
        }
    }
    if !in_subschema {
        if let Some((schema, own)) =
            draft_outside_keywords(&segments, |schema| drafts.detect(draft, schema))
        {
            draft = own;
            declared = declared_meta_schema(schema);
        }
    }

    Ok(Some(DeferredTarget {
        base,
        enclosing_base,
        draft,
        declared: declared.map(Arc::from),
        contents,
    }))
}

/// The base URI inside `schema`, which `base` encloses.
fn enter_id(
    base: &Arc<Uri<String>>,
    draft: Draft,
    schema: &Value,
    resolution_cache: &mut UriCache,
) -> Result<Arc<Uri<String>>, Error> {
    match draft.id_of(schema) {
        Some(id) => resolve_id(base, id, resolution_cache),
        None => Ok(Arc::clone(base)),
    }
}

/// Whether `pointer_path` leads from the document root to a node the crawl of that root visits
/// with the base URI and draft `resolve_deferred_target` computes for it: every step enters a
/// subschema keyword of the enclosing schema the way `Draft::walk_children` does, and no
/// container of subschemas has a `$schema` or an id.
fn is_crawled_path(
    root: &Value,
    root_draft: Draft,
    pointer_path: &str,
    drafts: Drafts<'_>,
) -> bool {
    let Some(rest) = pointer_path.strip_prefix('/') else {
        return pointer_path.is_empty();
    };
    let mut current = root;
    // Draft of the schema enclosing `current`.
    let mut draft = root_draft;
    let mut pending = Children::None;
    for token in rest.split('/').map(unescape_segment) {
        let index = parse_index(&token);
        let next = match (current, index) {
            (Value::Object(object), None) => object.get(&*token),
            (Value::Array(items), Some(index)) => items.get(index),
            _ => None,
        };
        let Some(next) = next else {
            return false;
        };
        pending = match pending {
            Children::None => match draft.children(&token, next) {
                Children::Single => Children::None,
                Children::None => return false,
                many => many,
            },
            Children::Array if index.is_some() => Children::None,
            Children::Object => Children::None,
            Children::ObjectOfObjects if next.is_object() => Children::None,
            _ => return false,
        };
        current = next;
        let own = drafts.detect(draft, current);
        if pending == Children::None {
            draft = own;
        } else if own != draft || draft.id_of(current).is_some() {
            return false;
        }
    }
    pending == Children::None
}

/// Mark a Schema Object of an Open API document as walked: its crawl records every reference
/// `record_refs_recursive` finds below it with the same base URI and draft.
fn mark_schema_object_visited(
    base: &Arc<Uri<String>>,
    schema: &Value,
    draft: Draft,
    crawl: &mut CrawlState,
    resolution_cache: &mut UriCache,
) -> Result<(), Error> {
    let base = enter_id(base, draft, schema, resolution_cache)?;
    crawl
        .visited_schemas
        .insert(visited_schema_context(&base, draft, schema));
    Ok(())
}

fn visited_schema_context(
    base: &Arc<Uri<String>>,
    draft: Draft,
    schema: &Value,
) -> VisitedSchemaContext {
    VisitedSchemaContext {
        schema_ptr: schema_ptr(schema),
        base_ptr: base_uri_ptr(base),
        draft,
    }
}

fn base_uri_ptr(base: &Arc<Uri<String>>) -> NonZeroUsize {
    NonZeroUsize::new(Arc::as_ptr(base) as usize).expect("Arc pointer should never be null")
}

pub(super) fn schema_ptr(schema: &Value) -> NonZeroUsize {
    NonZeroUsize::new(std::ptr::from_ref::<Value>(schema) as usize)
        .expect("Value pointer should never be null")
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

/// Resolve the `$id` of a schema that a crawl meets, `None` when nothing below the schema can be
/// reached and that is not an error.
fn resolve_schema_id(
    current_base_uri: &Arc<Uri<String>>,
    id: &str,
    is_document_root: bool,
    state: &mut BuildState<'_>,
    known_resources: &mut KnownResources,
    resolution_cache: &mut UriCache,
) -> Result<Option<ResolvedId>, Error> {
    if is_document_root {
        let shared_ids = resolution_cache.shared_ids();
        if let Some(shared_id) = shared_ids.get(current_base_uri.as_str()) {
            known_resources.insert(Arc::clone(shared_id));
            state
                .index
                .add_document_with_id(Arc::clone(shared_id), current_base_uri);
            return Ok(Some(ResolvedId {
                base: Arc::clone(current_base_uri),
                uri_changed: false,
            }));
        }
    }
    let base = match resolve_id(current_base_uri, id, resolution_cache) {
        Ok(base) => base,
        Err(_) if state.crawl.in_reference_target && is_urn(current_base_uri) => return Ok(None),
        Err(error) => return Err(error),
    };
    let uri_changed = base != *current_base_uri;
    known_resources.insert(Arc::clone(&base));
    if is_document_root && uri_changed {
        state
            .index
            .add_document_with_id(Arc::clone(&base), current_base_uri);
    }
    Ok(Some(ResolvedId { base, uri_changed }))
}

#[cfg(test)]
mod tests {
    use std::{
        error::Error as _,
        sync::{Arc, Mutex},
    };

    use crate::hash::AHashMap;
    use fluent_uri::Uri;
    use serde_json::{json, Value};
    use test_case::test_case;

    use super::RECURSION_DEPTH_CAP;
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

    #[test_case("urn:example:root", json!({"$ref": "item.json"}); "in an added document")]
    #[test_case("http://a/root.json", json!({"$ref": "#/components/a", "components": {"a": {"$ref": "http://a/remote.json"}}}); "in a document that the target of a reference needs")]
    fn test_prepare_rejects_a_relative_reference_without_a_hierarchical_base(
        uri: &str,
        schema: Value,
    ) {
        let error = Registry::new()
            .retriever(create_test_retriever(&[(
                "http://a/remote.json",
                json!({"$id": "urn:example:root", "$ref": "item.json"}),
            )]))
            .add(uri, schema)
            .expect("Resource should be accepted")
            .prepare()
            .expect_err("Should fail");

        assert_eq!(
            error.to_string(),
            "Failed to resolve 'item.json' against 'urn:example:root': when base has a rootless path and no authority, reference should either have scheme, be empty or start with '#'"
        );
        let uri_error = error.source().expect("Should have a source");
        assert_eq!(uri_error.to_string(), error.to_string());
        let resolve_error = uri_error.source().expect("Should have a source");
        assert_eq!(
            resolve_error.to_string(),
            "when base has a rootless path and no authority, reference should either have scheme, be empty or start with '#'"
        );
    }

    #[test]
    fn test_prepare_rejects_an_invalid_id_in_the_target_of_a_reference() {
        let error = Registry::new()
            .add(
                "http://a/root.json",
                json!({"$ref": "#/components/a", "components": {"a": {"allOf": [{"$id": "http://[a"}]}}}),
            )
            .expect("Resource should be accepted")
            .prepare()
            .expect_err("Should fail");
        assert_eq!(
            error.to_string(),
            "Invalid URI reference 'http://[a': invalid IPv6 address at index 8"
        );
    }

    // A broken fragment is reported when it is looked up, not while preparing.
    #[test_case(true, "/%FF", "Invalid percent encoding in pointer '/%FF': the decoded bytes do not represent valid UTF-8"; "fragment that is not UTF-8 into an added document")]
    #[test_case(false, "/%FF", "Invalid percent encoding in pointer '/%FF': the decoded bytes do not represent valid UTF-8"; "fragment that is not UTF-8 into a retrieved document")]
    #[test_case(true, "/type/name", "Pointer '/type/name' does not exist"; "pointer through a string of an added document")]
    #[test_case(false, "/type/name", "Pointer '/type/name' does not exist"; "pointer through a string of a retrieved document")]
    fn test_reference_to_a_missing_part_of_another_document_fails_on_lookup(
        is_added: bool,
        fragment: &str,
        expected: &str,
    ) {
        let reference = format!("http://example.com/other#{fragment}");
        let other = json!({"type": "array"});
        let mut builder = Registry::new()
            .retriever(create_test_retriever(&[(
                "http://example.com/other",
                other.clone(),
            )]))
            .add("http://example.com/root", json!({"$ref": reference}))
            .expect("Resource should be accepted");
        if is_added {
            builder = builder
                .add("http://example.com/other", other)
                .expect("Resource should be accepted");
        }
        let registry = builder.prepare().expect("Registry should prepare");

        let resolver =
            registry.resolver(from_str("http://example.com/root").expect("Invalid base URI"));
        let error = resolver.lookup(&reference).expect_err("Should fail");
        assert_eq!(error.to_string(), expected);
    }

    #[test]
    fn test_malformed_uri_names_no_resource() {
        let registry = Registry::new()
            .add("http://example.com/root", json!({}))
            .expect("Resource should be accepted")
            .prepare()
            .expect("Registry should prepare");
        assert!(!registry.contains_resource("http://[example.com/root"));
    }

    // Without `if`, `then` is reached through its `$dynamicAnchor` alone.
    #[test_case("$dynamicAnchor", true; "dynamic anchor")]
    #[test_case("$anchor", false; "anchor nothing references")]
    fn test_ignored_branch_is_scanned_for_its_dynamic_anchor(anchor: &str, retrieved: bool) {
        let registry = Registry::new()
            .skip_ignored_conditionals()
            .retriever(create_test_retriever(&[(
                "http://example.com/remote.json",
                json!({"type": "integer"}),
            )]))
            .add(
                "http://example.com/root.json",
                json!({"then": {anchor: "node", "$ref": "remote.json"}}),
            )
            .expect("Resource should be accepted")
            .prepare()
            .expect("Registry should prepare");
        assert_eq!(
            registry.contains_resource("http://example.com/remote.json"),
            retrieved
        );
    }

    // Scanning `then` covers `a` as well; `else` is still scanned after both.
    #[test]
    fn test_ignored_branches_are_scanned_after_a_reference_inside_another_one() {
        let registry = Registry::new()
            .skip_ignored_conditionals()
            .retriever(create_test_retriever(&[
                ("http://example.com/a.json", json!({"type": "integer"})),
                ("http://example.com/else.json", json!({"type": "string"})),
            ]))
            .add(
                "http://example.com/root.json",
                json!({
                    "allOf": [
                        {"$ref": "#/then"},
                        {"$ref": "#/then/properties/a"},
                        {"$ref": "#/else"}
                    ],
                    "then": {"properties": {"a": {"$ref": "a.json"}}},
                    "else": {"$ref": "else.json"}
                }),
            )
            .expect("Resource should be accepted")
            .prepare()
            .expect("Registry should prepare");
        assert!(registry.contains_resource("http://example.com/a.json"));
        assert!(registry.contains_resource("http://example.com/else.json"));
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

    #[test_case("", &json!({"$defs": {"x": {"$anchor": "x"}}}); "empty")]
    #[test_case("#", &json!({"$defs": {"x": {"$anchor": "x"}}}); "root")]
    #[test_case("#/$defs/x", &json!({"$anchor": "x"}); "pointer")]
    #[test_case("#x", &json!({"$anchor": "x"}); "anchor")]
    fn test_lookup_local_reference_against_base_with_empty_fragment(
        reference: &str,
        expected: &Value,
    ) {
        let registry = Registry::new()
            .add(
                "http://example.com/root#",
                json!({"$defs": {"x": {"$anchor": "x"}}}),
            )
            .expect("Invalid resources")
            .prepare()
            .expect("Invalid resources");

        let resolver =
            registry.resolver(from_str("http://example.com/root#").expect("Invalid base URI"));
        assert_eq!(resolver.base_uri().as_str(), "http://example.com/root");

        let resolved = resolver.lookup(reference).expect("Should resolve");
        assert_eq!(resolved.contents(), expected);
        assert_eq!(
            resolved.resolver().base_uri().as_str(),
            "http://example.com/root"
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
    fn nested_all_of(depth: usize, mut schema: Value) -> Value {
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
            .add(
                "https://example.com/deep",
                nested_all_of(5000, json!({"type": "integer"})),
            )
            .expect("valid resource")
            .prepare()
            .expect("prepare should not overflow");
        assert!(registry.contains_resource("https://example.com/deep"));
        std::mem::forget(registry);
    }

    #[cfg_attr(miri, ignore)]
    #[test]
    fn deeply_nested_borrowed_resource_does_not_overflow() {
        let schema = nested_all_of(5000, json!({"type": "integer"}));
        let registry = Registry::new()
            .add("https://example.com/deep", &schema)
            .expect("valid resource")
            .prepare()
            .expect("prepare should not overflow");
        assert!(registry.contains_resource("https://example.com/deep"));
        drop(registry);
        std::mem::forget(schema);
    }

    #[cfg_attr(miri, ignore)]
    #[test_case("integer", None; "equal")]
    #[test_case("string", Some("Two resources are registered under 'https://example.com/deep'"); "different")]
    fn deeply_nested_documents_with_one_identifier_do_not_overflow(
        kind: &str,
        expected: Option<&str>,
    ) {
        let document = |kind: &str| {
            let mut document = nested_all_of(5000, json!({"type": kind}));
            document["$id"] = json!("https://example.com/deep");
            document
        };
        let documents = [document("integer"), document(kind)];
        let reference = json!({"$ref": "https://example.com/deep"});
        let result = Registry::new()
            .extend([
                ("https://example.com/a", &documents[0]),
                ("https://example.com/b", &documents[1]),
                ("https://example.com/c", &reference),
            ])
            .expect("valid resources")
            .prepare();
        assert_eq!(
            result.err().map(|error| error.to_string()).as_deref(),
            expected
        );
        std::mem::forget(documents);
    }

    fn reference_to_nested_all_of_outside_subschema_keywords(depth: usize) -> Value {
        let mut document = json!({
            "$ref": "#/components/schemas/Deep",
            "components": {"schemas": {}}
        });
        document["components"]["schemas"]["Deep"] =
            nested_all_of(depth, json!({"type": "integer"}));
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

    fn prepare_accepted(builder: Result<RegistryBuilder<'_>, crate::Error>) -> Registry<'_> {
        builder
            .expect("Schema should be accepted")
            .prepare()
            .expect("Registry should prepare")
    }

    // A local `$ref` target holding a remote `$ref`, at a path the crawl may or may not walk
    #[test_case(json!({"$ref": "#/allOf/x", "allOf": {"x": {"$ref": "remote.json"}}}); "object under an array keyword")]
    #[test_case(json!({"$ref": "#/not/properties/p", "not": {"properties": {"p": {"$ref": "remote.json"}}}}); "under a single subschema keyword")]
    #[test_case(json!({"$ref": "#/paths/~1x/200", "paths": {"/x": {"200": {"$ref": "remote.json"}}}}); "numeric object key")]
    #[test_case(json!({"$ref": "#/properties/200", "properties": {"200": {"$ref": "remote.json"}}}); "numeric property name")]
    #[test_case(json!({"$ref": "#/items/0", "items": [{"$ref": "remote.json"}]}); "array index under a non-array keyword")]
    #[test_case(json!({"$schema": "http://json-schema.org/draft-07/schema#", "allOf": [{"$ref": "#/dependencies/c"}], "dependencies": {"a": ["b"], "c": {"$ref": "remote.json"}}}); "dependencies beside a property list")]
    #[test_case(json!({"allOf": [{"$id": "inner", "$ref": "#/components/a", "components": {"a": {"$ref": "remote.json"}}}]}); "in an embedded resource")]
    #[test_case(json!({"allOf": [{"$id": "nested/", "$ref": "#/components/a", "components": {"a": {"$ref": "../remote.json"}}}]}); "in an embedded resource with a relative directory")]
    #[test_case(json!({"allOf": [{"$id": "inner", "$ref": "#/components/a", "components": {"a": {"$ref": "#/components/b"}, "b": {"$ref": "remote.json"}}}]}); "behind another local reference in an embedded resource")]
    #[test_case(json!({"allOf": [{"$id": "inner", "$schema": "http://json-schema.org/draft-07/schema#", "allOf": [{"$ref": "#/components/a"}], "components": {"a": {"additionalItems": {"$ref": "remote.json"}}}}]}); "in an embedded resource of another draft")]
    #[test_case(json!({"$ref": "inner#/components/a", "$defs": {"i": {"$id": "inner", "components": {"a": {"$ref": "remote.json"}}}}}); "in an embedded resource named by its URI")]
    #[allow(clippy::needless_pass_by_value)]
    fn test_prepare_collects_refs_under_local_ref_targets(schema: Value) {
        let builder = Registry::new().retriever(create_test_retriever(&[(
            "http://a/remote.json",
            json!({"type": "integer"}),
        )]));
        let borrowed = builder.clone().add("http://a/root.json", &schema);
        let owned = builder.add("http://a/root.json", schema.clone());
        assert!(prepare_accepted(borrowed).contains_resource("http://a/remote.json"));
        assert!(prepare_accepted(owned).contains_resource("http://a/remote.json"));
    }

    // A URN resolves no relative reference, so the target holds absolute ones or changes the base
    #[test_case(json!({"$id": "urn:example:root", "$ref": "#/components/a", "components": {"a": {"$ref": "http://a/remote.json"}}}), &["http://a/remote.json"]; "absolute reference")]
    #[test_case(json!({"$schema": "http://json-schema.org/draft-04/schema#", "id": "urn:example:root", "allOf": [{"$ref": "#/components/a"}], "components": {"a": {"$ref": "http://a/remote.json"}}}), &["http://a/remote.json"]; "absolute reference in draft 4")]
    #[test_case(json!({"$id": "urn:example:root", "$ref": "#/components/a", "components": {"a": {"$ref": "#/components/b"}, "b": {"$ref": "http://a/remote.json"}}}), &["http://a/remote.json"]; "behind another local reference")]
    #[test_case(json!({"$id": "urn:example:root", "$ref": "#/components/a", "components": {"a": {"$ref": "urn:example:root#/components/b"}, "b": {"$ref": "http://a/remote.json"}}}), &["http://a/remote.json"]; "behind a reference that names the document")]
    #[test_case(json!({"$id": "urn:example:root", "allOf": [{"$ref": "#/components/a"}, {"$ref": "#/components/a"}, {"$ref": "#/components/b"}], "components": {"a": {"$ref": "http://a/remote.json"}, "b": {"$ref": "http://a/remote.json#/$defs/x"}}}), &["http://a/remote.json"]; "several references to one document")]
    #[test_case(json!({"$id": "urn:example:root", "$ref": "#/components/a", "components": {"a": {"$ref": "http://a/remote.json", "$defs": {"x": {"$ref": "remote.json"}}}}}), &["http://a/remote.json"]; "beside a relative reference")]
    #[test_case(json!({"$id": "urn:example:root", "$ref": "#/components/a", "components": {"a": {"allOf": [{"$id": "http://a/nested/", "$ref": "remote.json"}]}}}), &["http://a/nested/remote.json"]; "URL inside a URN")]
    #[test_case(json!({"$schema": "http://json-schema.org/draft-04/schema#", "id": "urn:example:root", "allOf": [{"$ref": "#/components/a"}], "components": {"a": {"allOf": [{"id": "http://a/nested/", "allOf": [{"$ref": "remote.json"}]}]}}}), &["http://a/nested/remote.json"]; "URL inside a URN in draft 4")]
    #[test_case(json!({"$ref": "#/components/a", "components": {"a": {"allOf": [{"$id": "urn:example:nested", "$ref": "http://a/remote.json"}]}}}), &["http://a/remote.json"]; "URN inside a URL")]
    #[test_case(json!({"allOf": [{"$id": "urn:example:nested", "$ref": "#/components/a", "components": {"a": {"$ref": "http://a/remote.json"}}}]}), &["http://a/remote.json"]; "in an embedded resource")]
    #[test_case(json!({"$id": "urn:example:root", "$ref": "#/components/a", "components": {"a": nested_all_of(200, json!({"$ref": "http://a/remote.json"}))}}), &["http://a/remote.json"]; "in a deeply nested target")]
    #[test_case(json!({"$id": "urn:example:root", "$ref": "#/components/a", "components": {"a": {"$defs": {"x": {"$ref": "remote.json"}}}}}), &[]; "only a relative reference")]
    #[test_case(json!({"$id": "urn:example:root", "$ref": "#/components/a", "components": {"a": {"$defs": {"x": {"$ref": "#/components/b"}}}, "b": {"$defs": {"x": {"$id": "nested/", "$ref": "remote.json"}}}}}), &[]; "relative id behind another local reference")]
    #[test_case(json!({"$id": "urn:example:root", "$ref": "#/components/a", "components": {"a": {"$id": "nested/", "$ref": "http://a/remote.json"}}}), &["http://a/remote.json"]; "relative id of the target")]
    #[test_case(json!({"$id": "urn:example:root", "$ref": "#/components/a", "components": {"a": {"default": {"$ref": "http://a/remote.json"}}, "b": {"$ref": "http://a/remote.json"}}}), &[]; "outside of the target")]
    #[allow(clippy::needless_pass_by_value)]
    fn test_prepare_requests_what_local_ref_targets_need_under_a_urn(
        schema: Value,
        expected: &[&str],
    ) {
        let remote = json!({"$defs": {"x": {"type": "integer"}}});
        let requested = Arc::new(Mutex::new(Vec::new()));
        let builder = || {
            Registry::new().retriever(RecordingRetriever {
                schemas: expected
                    .iter()
                    .map(|uri| ((*uri).to_string(), remote.clone()))
                    .collect(),
                requested: Arc::clone(&requested),
            })
        };
        prepare_accepted(builder().add("http://a/root.json", &schema));
        let borrowed = std::mem::take(&mut *requested.lock().expect("No panic while recording"));
        prepare_accepted(builder().add("http://a/root.json", schema.clone()));
        let owned = std::mem::take(&mut *requested.lock().expect("No panic while recording"));
        assert_eq!(borrowed, expected);
        assert_eq!(owned, expected);
    }

    // `$id` counts only where a keyword leads to a schema, `$schema` also for what its keywords
    // lead to
    #[test_case(json!({"components": {"$id": "nested/", "a": {"$ref": "remote.json"}}}), "#/components/a", "http://a/remote.json"; "id under an unknown keyword")]
    #[test_case(json!({"$defs": {"$id": "nested/", "a": {"$ref": "remote.json"}}}), "#/$defs/a", "http://a/remote.json"; "id among definitions")]
    #[test_case(json!({"properties": {"p": {"$id": "nested/", "parts": {"$id": "deeper/", "a": {"$ref": "remote.json"}}}}}), "#/properties/p/parts/a", "http://a/nested/remote.json"; "id under an unknown keyword of an embedded resource")]
    #[test_case(json!({"components": {"$id": "nested/", "a": {"$id": "own/", "$ref": "remote.json"}}}), "#/components/a", "http://a/remote.json"; "id of the target under an unknown keyword")]
    #[test_case(json!({"$defs": {"a": {"$id": "own/", "$ref": "remote.json"}}}), "#/$defs/a", "http://a/own/remote.json"; "id of the target among definitions")]
    #[test_case(json!({"components": {"$schema": "http://json-schema.org/draft-04/schema#", "a": {"id": "nested/", "allOf": [{"$ref": "remote.json"}]}}}), "#/components/a", "http://a/remote.json"; "draft under an unknown keyword")]
    #[test_case(json!({"$schema": "http://json-schema.org/draft-07/schema#", "components": {"a": {"$schema": "https://json-schema.org/draft/2020-12/schema", "prefixItems": [{"$ref": "remote.json"}]}}}), "#/components/a", "http://a/remote.json"; "draft of the target under an unknown keyword")]
    #[test_case(json!({"$schema": "http://json-schema.org/draft-07/schema#", "components": [{"$schema": "https://json-schema.org/draft/2020-12/schema", "$defs": {"a": {"prefixItems": [{"$ref": "remote.json"}]}}}]}), "#/components/0/$defs/a", "http://a/remote.json"; "draft around the target under an unknown keyword")]
    #[test_case(json!({"$schema": "http://json-schema.org/draft-07/schema#", "definitions": {"p": {"$id": "nested/", "parts": {"a": {"$schema": "https://json-schema.org/draft/2020-12/schema", "prefixItems": [{"$ref": "remote.json"}]}}}}}), "#/definitions/p/parts/a", "http://a/nested/remote.json"; "draft of the target under an unknown keyword of an embedded resource")]
    #[test_case(json!({"openapi": "3.1.0", "components": {"$id": "nested/", "schemas": {"a": {"$ref": "remote.json"}}}}), "#/components/schemas/a", "http://a/remote.json"; "id outside of Open API schema objects")]
    #[test_case(json!({"components": {"a": {"$id": "urn:example:own", "$ref": "remote.json"}}}), "#/components/a", "http://a/remote.json"; "URN of the target under an unknown keyword")]
    #[test_case(json!({"$id": "http://b/dir/root.json", "components": {"a": {"$ref": "remote.json"}}}), "#/components/a", "http://b/dir/remote.json"; "absolute id of the document")]
    #[test_case(json!({"$id": "http://b/dir/root.json", "paths": {"{id}": {"$ref": "remote.json"}}}), "#/paths/%7Bid%7D", "http://b/dir/remote.json"; "percent-encoded pointer")]
    #[test_case(json!({"$id": "nested/", "components": {"a": {"$ref": "remote.json"}}}), "#/components/a", "http://a/nested/remote.json"; "relative id of the document")]
    #[test_case(json!({"$id": "http://b/dir/root.json", "$defs": {"a": {"$ref": "remote.json"}}}), "#/$defs/a", "http://b/dir/remote.json"; "id of the document with the target among definitions")]
    #[test_case(json!({"$schema": "http://json-schema.org/draft-04/schema#", "id": "http://b/dir/root.json", "components": {"a": {"allOf": [{"$ref": "remote.json"}]}}}), "#/components/a", "http://b/dir/remote.json"; "id of a draft 4 document")]
    #[test_case(json!({"$schema": "http://json-schema.org/draft-04/schema#", "definitions": {"p": {"id": "nested/", "parts": {"a": {"allOf": [{"$ref": "remote.json"}]}}}}}), "#/definitions/p/parts/a", "http://a/nested/remote.json"; "id on the way in a draft 4 document")]
    #[test_case(json!({"$schema": "http://json-schema.org/draft-07/schema#", "components": {"a": {"additionalItems": {"$ref": "remote.json"}}}}), "#/components/a", "http://a/remote.json"; "keyword of the draft of the document")]
    #[test_case(json!({"$schema": "http://json-schema.org/draft-07/schema#", "items": {"parts": {"a": {"$id": "own/", "allOf": [{"$ref": "remote.json"}]}}}}), "#/items/parts/a", "http://a/remote.json"; "id of the target under an unknown keyword of draft 7 items")]
    #[test_case(json!({"$schema": "http://json-schema.org/draft-07/schema#", "items": {"parts": {"$id": "nested/", "a": {"allOf": [{"$ref": "remote.json"}]}}}}), "#/items/parts/a", "http://a/remote.json"; "id under an unknown keyword of draft 7 items")]
    #[test_case(json!({"$schema": "http://json-schema.org/draft-07/schema#", "items": [{"parts": {"$id": "nested/", "a": {"allOf": [{"$ref": "remote.json"}]}}}]}), "#/items/0/parts/a", "http://a/remote.json"; "id under an unknown keyword of an item in a draft 7 array")]
    #[test_case(json!({"$schema": "http://json-schema.org/draft-04/schema#", "items": {"parts": {"id": "nested/", "a": {"allOf": [{"$ref": "remote.json"}]}}}}), "#/items/parts/a", "http://a/remote.json"; "id under an unknown keyword of draft 4 items")]
    #[test_case(json!({"$schema": "https://json-schema.org/draft/2019-09/schema", "items": {"parts": {"$id": "nested/", "a": {"$ref": "remote.json"}}}}), "#/items/parts/a", "http://a/remote.json"; "id under an unknown keyword of draft 2019-09 items")]
    #[test_case(json!({"$schema": "http://json-schema.org/draft-07/schema#", "dependencies": {"p": {"parts": {"$id": "nested/", "a": {"allOf": [{"$ref": "remote.json"}]}}}}}), "#/dependencies/p/parts/a", "http://a/remote.json"; "id under an unknown keyword of a draft 7 dependency")]
    #[test_case(json!({"$schema": "http://json-schema.org/draft-07/schema#", "dependencies": {"$id": "nested/", "a": {"allOf": [{"$ref": "remote.json"}]}}}), "#/dependencies/a", "http://a/remote.json"; "id among draft 7 dependencies")]
    #[test_case(json!({"$schema": "http://json-schema.org/draft-07/schema#", "items": {"$id": "nested/", "parts": {"a": {"allOf": [{"$ref": "remote.json"}]}}}}), "#/items/parts/a", "http://a/nested/remote.json"; "id of draft 7 items")]
    #[test_case(json!({"$schema": "http://json-schema.org/draft-07/schema#", "items": [{"$id": "nested/", "parts": {"a": {"allOf": [{"$ref": "remote.json"}]}}}]}), "#/items/0/parts/a", "http://a/nested/remote.json"; "id of an item in a draft 7 array")]
    #[test_case(json!({"$schema": "http://json-schema.org/draft-07/schema#", "dependencies": {"p": {"$id": "nested/", "parts": {"a": {"allOf": [{"$ref": "remote.json"}]}}}}}), "#/dependencies/p/parts/a", "http://a/nested/remote.json"; "id of a draft 7 dependency")]
    #[allow(clippy::needless_pass_by_value)]
    fn test_prepare_resolves_refs_under_ref_targets_as_lookup_does(
        mut document: Value,
        reference: &str,
        expected: &str,
    ) {
        let remote = (expected, json!({"type": "integer"}));
        let is_openapi = document.get("openapi").is_some();
        if !is_openapi {
            let root = json!({"$ref": format!("http://a/other.json{reference}")});
            let registry = Registry::new()
                .retriever(create_test_retriever(&[
                    ("http://a/other.json", document.clone()),
                    remote.clone(),
                ]))
                .add("http://a/root.json", &root)
                .expect("Schema should be accepted")
                .prepare()
                .expect("Registry should prepare");
            assert_eq!(
                uri_of_remote_under(&registry, "http://a/other.json", reference),
                expected
            );
        }

        let referrer = json!({"$ref": reference});
        if is_openapi {
            document["components"]["schemas"]["referrer"] = referrer;
        } else {
            document["allOf"] = json!([referrer]);
        }
        let builder = Registry::new().retriever(create_test_retriever(&[remote]));
        let builder = if is_openapi {
            builder.add("http://a/root.json", OpenApi::document(&document))
        } else {
            builder.add("http://a/root.json", &document)
        };
        let registry = builder
            .expect("Document should be accepted")
            .prepare()
            .expect("Registry should prepare");
        assert_eq!(
            uri_of_remote_under(&registry, "http://a/root.json", reference),
            expected
        );
    }

    // The URI `remote.json` resolves to in the target of `reference` in the document at `uri`.
    fn uri_of_remote_under(registry: &Registry<'_>, uri: &str, reference: &str) -> String {
        let resolver = registry.resolver(from_str(uri).expect("Invalid URI"));
        let target = resolver.lookup(reference).expect("Unresolved pointer");
        target
            .resolver()
            .lookup("remote.json")
            .expect("Unresolved reference")
            .resolver()
            .base_uri()
            .to_string()
    }

    #[test_case(json!({"$ref": "#/components/a", "components": {"a": {"$id": "http://c/ignored.json", "$anchor": "found"}}}), "http://c/ignored.json"; "id of the target")]
    #[test_case(json!({"$ref": "#/components/a", "components": {"a": nested_all_of(200, json!({"$anchor": "found"}))}}), "#found"; "in a deeply nested target")]
    #[allow(clippy::needless_pass_by_value)]
    fn test_prepare_indexes_what_a_reference_in_added_documents_reaches(
        root: Value,
        reference: &str,
    ) {
        let borrowed = Registry::new().add("http://a/root.json", &root);
        let owned = Registry::new().add("http://a/root.json", root.clone());
        for registry in [prepare_accepted(borrowed), prepare_accepted(owned)] {
            let resolver = registry.resolver(from_str("http://a/root.json").expect("Invalid URI"));
            let found = resolver.lookup(reference).expect("Unresolved reference");
            assert_eq!(found.contents()["$anchor"], json!("found"));
        }
    }

    // A name both under `$defs` and in the target of a reference is the one under `$defs`
    #[test_case("#name"; "anchor")]
    #[test_case("http://b/name.json"; "id")]
    #[test_case("http://b/name.json#nested"; "anchor in an embedded resource")]
    fn test_prepare_keeps_what_keywords_lead_to(reference: &str) {
        let schema = |title: &str| {
            json!({
                "allOf": [
                    {"$anchor": "name", "title": title},
                    {"$id": "http://b/name.json", "$anchor": "nested", "title": title}
                ]
            })
        };
        let document =
            json!({"components": {"a": schema("target")}, "$defs": {"a": schema("keyword")}});
        let root = json!({"$ref": "document.json#/components/a"});
        let title_in = |registry: &Registry<'_>| {
            let resolver =
                registry.resolver(from_str("http://a/document.json").expect("Invalid URI"));
            let found = resolver.lookup(reference).expect("Unresolved reference");
            found.contents()["title"].clone()
        };

        let retrieved = Registry::new()
            .retriever(create_test_retriever(&[(
                "http://a/document.json",
                document.clone(),
            )]))
            .add("http://a/root.json", &root);
        assert_eq!(title_in(&prepare_accepted(retrieved)), json!("keyword"));

        let borrowed = Registry::new()
            .add("http://a/document.json", &document)
            .expect("Schema should be accepted")
            .add("http://a/root.json", &root);
        assert_eq!(title_in(&prepare_accepted(borrowed)), json!("keyword"));

        let prepared = prepare_accepted(Registry::new().add("http://a/document.json", document));
        let extended = prepare_accepted(prepared.add("http://a/root.json", &root));
        assert_eq!(title_in(&extended), json!("keyword"));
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
                "components": {"schemas": {"User": {
                    "$id": "https://example.com/user",
                    "properties": {"name": {
                        "$id": "name",
                        "$ref": "#/x-shared/Name",
                        "x-shared": {"Name": {"$ref": name}}
                    }}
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
        // The URI names the schema of the document added last
        let resolver = registry.resolver(from_str("https://example.com/name").expect("valid URI"));
        let shared = resolver
            .lookup("#/x-shared/Name")
            .expect("Unresolved pointer");
        assert_eq!(shared.contents(), &json!({"$ref": "second-name.json"}));
        assert!(shared.resolver().lookup("second-name.json").is_ok());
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
    fn test_openapi_document_root_id_equal_to_the_id_of_documents() {
        let id = "https://example.com/shared";
        let registry = Registry::new()
            .add(
                OPENAPI_URI,
                OpenApi::document(openapi_document_with_root_id(id)),
            )
            .expect("Invalid resources")
            .extend([
                ("https://example.com/a", json!({"$id": id})),
                ("https://example.com/b", json!({"$id": id})),
            ])
            .expect("Invalid resources")
            .prepare()
            .expect("Invalid resources");
        let resolver = registry.resolver(from_str(id).expect("Invalid URI"));
        assert_eq!(
            resolver.lookup("").expect("Should resolve").contents(),
            &json!({"$id": id})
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

    #[test]
    fn test_openapi_pointer_through_array_index_uses_the_base_of_the_schema_object() {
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
            .lookup("#/paths/~1users/parameters/0/schema")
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
    #[test_case("#/components/schemas/Either/anyOf/00", "Pointer '/components/schemas/Either/anyOf/00' does not exist"; "array index with a leading zero inside a schema object")]
    #[test_case("#/paths/~1users/parameters/00/schema", "Pointer '/paths/~1users/parameters/00/schema' does not exist"; "array index with a leading zero on the way to a schema object")]
    fn test_openapi_pointer_error_names_the_whole_pointer(pointer: &str, expected: &str) {
        let document = json!({
            "openapi": "3.1.0",
            "paths": {"/users": {"parameters": [{"schema": {"type": "string"}}]}},
            "components": {"schemas": {
                "User": {"properties": {"name": {"type": "string"}}},
                "Either": {"anyOf": [{"type": "string"}]}
            }}
        });
        let error = lookup_in_openapi(&document, pointer).expect_err("Unresolved pointer");
        assert_eq!(error.to_string(), expected);
    }

    #[test_case("#/components/schemas/User/properties/first%20name/type"; "space")]
    #[test_case("#/components/schemas/User/properties/100%25/type"; "percent sign")]
    #[test_case("#/components/schemas/User/properties/a%2520b/type"; "percent sign before two digits")]
    #[test_case("#/components/schemas/Us%65r/properties/first%20name/type"; "in the name of the schema object too")]
    #[test_case("#%2Fcomponents%2Fschemas%2FUser%2Fproperties%2Ffirst%20name%2Ftype"; "every slash encoded")]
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

    #[test_case("http://example.com/meta/custom"; "custom uri")]
    #[test_case("https://json-schema.org/draft/2020-12/schema "; "draft uri with a trailing space")]
    fn test_prepare_requires_registered_custom_meta_schema(meta_schema: &str) {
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
            "$schema": meta_schema,
            "type": "string"
        }));

        let error = base_registry
            .add("http://example.com/custom", custom_schema)
            .expect("Schema should be accepted")
            .prepare()
            .expect_err("Extending registry must fail when the custom $schema is not registered");

        assert_eq!(
            error.to_string(),
            format!("Unknown meta-schema: '{meta_schema}'. Custom meta-schemas must be registered in the registry before use")
        );
    }

    #[test]
    fn test_prepare_requires_custom_meta_schema_of_retrieved_document() {
        let error = Registry::new()
            .retriever(create_test_retriever(&[(
                "http://example.com/remote.json",
                json!({"$schema": "http://example.com/meta/custom", "type": "string"}),
            )]))
            .add(
                "http://example.com/root.json",
                json!({"$ref": "remote.json"}),
            )
            .expect("Resource should be accepted")
            .prepare()
            .expect_err("Should fail");
        assert_eq!(
            error.to_string(),
            "Unknown meta-schema: 'http://example.com/meta/custom'. Custom meta-schemas must be registered in the registry before use"
        );
    }

    // Such meta-schemas are an error once a schema uses them
    #[test_case(&[("http://example.com/a", "http://example.com/b"), ("http://example.com/b", "http://example.com/a")]; "two")]
    #[test_case(&[("http://example.com/a", "http://example.com/b#"), ("http://example.com/b", "http://example.com/a#")]; "two with empty fragments")]
    #[test_case(&[("http://example.com/a", "http://example.com/a")]; "one")]
    fn test_prepare_accepts_circular_meta_schemas(meta_schemas: &[(&str, &str)]) {
        let resources = meta_schemas
            .iter()
            .map(|(uri, own)| (*uri, json!({"$schema": own})));
        let registry = prepare_accepted(Registry::new().extend(resources));

        let error = registry
            .add(
                "http://example.com/root",
                json!({"$schema": "http://example.com/a"}),
            )
            .expect("Schema should be accepted")
            .prepare()
            .expect_err("Should fail");
        assert_eq!(
            error.to_string(),
            "Circular meta-schema reference detected at 'http://example.com/a'"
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

    const META7: &str = "http://x/meta7";

    // In Draft 7 the `$id` beside `$ref` does not count, so `leaf.json` is next to the document
    fn document_in(meta_schema: &str) -> Value {
        json!({
            "$schema": meta_schema,
            "definitions": {"a": {"$id": "other/", "$ref": "leaf.json"}},
            "allOf": [{"$ref": "#/definitions/a"}]
        })
    }

    fn meta7() -> Value {
        json!({"$id": META7, "$schema": "http://json-schema.org/draft-07/schema#"})
    }

    fn nested_around_the_depth_cap(schema: &Value) -> Vec<Value> {
        (RECURSION_DEPTH_CAP - 4..RECURSION_DEPTH_CAP + 4)
            .map(|depth| (0..depth).fold(schema.clone(), |schema, _| json!({"items": schema})))
            .collect()
    }

    fn draft_of(registry: &Registry<'_>, uri: &str) -> Draft {
        registry
            .resource_by_uri(&from_str(uri).expect("Valid URI"))
            .expect("Resource should be present")
            .draft()
    }

    #[test_case(document_in(META7), &[(META7, meta7())]; "one meta-schema")]
    #[test_case(document_in("http://x/meta7#"), &[(META7, meta7())]; "meta-schema with an empty fragment")]
    #[test_case(document_in("http://x/chain"), &[(META7, meta7()), ("http://x/chain", json!({"$schema": META7}))]; "chain of meta-schemas")]
    #[test_case(document_in(META7), &[("http://x/file.json", json!({"$ref": META7})), (META7, meta7())]; "meta-schema another document references")]
    #[allow(clippy::needless_pass_by_value)]
    fn test_prepare_decides_draft_from_custom_meta_schema(
        document: Value,
        others: &[(&str, Value)],
    ) {
        let uri = "http://x/doc.json";
        let leaf = ("http://x/leaf.json", json!({"type": "integer"}));
        let root = json!({"allOf": [{"$ref": uri}, {"$ref": others[0].0}]});
        let mut documents = others.to_vec();
        documents.push(leaf.clone());
        documents.push((uri, document.clone()));

        let retrieved = Registry::new()
            .retriever(create_test_retriever(&documents))
            .add("http://x/root.json", &root)
            .expect("Resource should be accepted")
            .prepare()
            .expect("Registry should prepare");
        let added = Registry::new()
            .extend(documents)
            .expect("Resources should be accepted")
            .prepare()
            .expect("Registry should prepare");
        let baseline = Registry::new()
            .extend(others.to_vec())
            .expect("Resources should be accepted")
            .prepare()
            .expect("Registry should prepare");
        let extended = baseline
            .extend([(uri, document), leaf])
            .expect("Resources should be accepted")
            .prepare()
            .expect("Registry should prepare");

        for registry in [&retrieved, &added, &extended] {
            assert_eq!(draft_of(registry, uri), Draft::Draft7);
        }
    }

    #[test]
    fn test_prepare_decides_draft_from_embedded_meta_schema() {
        let mut document = document_in(META7);
        document["definitions"][META7] = meta7();
        // Not in the retriever, as the document holds it
        let requested = Arc::new(Mutex::new(Vec::new()));
        let registry = Registry::new()
            .retriever(RecordingRetriever {
                schemas: AHashMap::from_iter([(
                    "http://x/leaf.json".to_string(),
                    json!({"type": "integer"}),
                )]),
                requested: Arc::clone(&requested),
            })
            .add("http://x/doc.json", document)
            .expect("Resource should be accepted")
            .prepare()
            .expect("Registry should prepare");

        assert_eq!(draft_of(&registry, "http://x/doc.json"), Draft::Draft7);
        assert_eq!(
            *requested.lock().expect("No panic while recording"),
            ["http://x/leaf.json"]
        );
    }

    #[test_case("https://spec.openapis.org/oas/3.1/dialect/base", Draft::Draft202012; "Open API dialect")]
    #[test_case("https://json-schema.org/draft-07/schema#", Draft::Draft7; "draft 7 over https")]
    #[test_case("https://json-schema.org/draft-04/schema", Draft::Draft4; "draft 4 over https")]
    #[test_case("http://json-schema.org/schema#", Draft::Draft202012; "the version-less URI")]
    fn test_prepare_does_not_retrieve_a_known_meta_schema(meta_schema: &str, draft: Draft) {
        let document = json!({"$schema": meta_schema, "items": {"$schema": meta_schema}});
        let requested = Arc::new(Mutex::new(Vec::new()));
        let registry = Registry::new()
            .retriever(RecordingRetriever {
                schemas: AHashMap::default(),
                requested: Arc::clone(&requested),
            })
            .add("http://x/doc.json", document)
            .expect("Resource should be accepted")
            .prepare()
            .expect("Registry should prepare");

        assert_eq!(draft_of(&registry, "http://x/doc.json"), draft);
        assert_eq!(
            *requested.lock().expect("No panic while recording"),
            Vec::<String>::new()
        );
    }

    #[test_case(|subschema| json!({"items": subschema}); "below a keyword")]
    #[test_case(|subschema| json!({"items": {"$schema": "http://x/chain", "items": subschema}}); "below another custom meta-schema")]
    #[test_case(|subschema| json!({"items": subschema, "$defs": {META7: meta7()}}); "beside its meta-schema")]
    #[test_case(|subschema| json!({"$ref": "#/components/a", "components": {"a": {"items": subschema}}}); "in the target of a reference")]
    #[test_case(|subschema| json!({"then": subschema, "$ref": "#/then"}); "in a branch without a condition")]
    #[test_case(|subschema| json!({"allOf": [{"$ref": "#/components/a/allOf/0"}], "components": {"a": subschema}}); "below a place only a reference names")]
    #[test_case(|subschema| json!({"$ref": "#/items/dependentSchemas/a", "items": {"$schema": META7, "dependentSchemas": {"a": subschema}}}); "in a keyword its draft does not have")]
    fn test_prepare_decides_draft_of_subschema(place: fn(Value) -> Value) {
        assert_draft_of_subschema_is_decided(place);
    }

    #[test_case(|subschema| json!({"allOf": nested_around_the_depth_cap(&subschema)}); "deep")]
    #[test_case(|subschema| json!({"then": {"allOf": nested_around_the_depth_cap(&subschema)}, "$ref": "#/then"}); "deep in a branch without a condition")]
    #[test_case(|subschema| json!({"$ref": "#/components/a", "components": {"a": {"allOf": nested_around_the_depth_cap(&subschema)}}}); "deep in the target of a reference")]
    // Too slow under Miri
    #[cfg_attr(miri, ignore)]
    fn test_prepare_decides_draft_of_deep_subschema(place: fn(Value) -> Value) {
        assert_draft_of_subschema_is_decided(place);
    }

    fn assert_draft_of_subschema_is_decided(place: fn(Value) -> Value) {
        // In Draft 7 the `$id` beside `$ref` does not count, so `leaf.json` is next to the document
        let document = place(json!({
            "$schema": META7,
            "allOf": [{"$id": "http://y/other/", "$ref": "leaf.json"}]
        }));
        let requested_for = |build: &dyn Fn(RecordingRetriever) -> Result<(), crate::Error>| {
            let requested = Arc::new(Mutex::new(Vec::new()));
            let retriever = RecordingRetriever {
                schemas: AHashMap::from_iter([
                    ("http://x/leaf.json".to_string(), json!({})),
                    ("http://x/doc.json".to_string(), document.clone()),
                    ("http://x/chain".to_string(), json!({"$schema": META7})),
                    (META7.to_string(), meta7()),
                ]),
                requested: Arc::clone(&requested),
            };
            build(retriever).expect("Registry should prepare");
            let mut requested = requested.lock().expect("No panic while recording").clone();
            requested.retain(|uri| !uri.starts_with("http://x/chain") && uri != META7);
            requested
        };

        let borrowed = requested_for(&|retriever| {
            Registry::new()
                .retriever(retriever)
                .add("http://x/doc.json", &document)?
                .prepare()
                .map(drop)
        });
        let owned = requested_for(&|retriever| {
            Registry::new()
                .retriever(retriever)
                .add("http://x/doc.json", document.clone())?
                .prepare()
                .map(drop)
        });
        let without_ignored = requested_for(&|retriever| {
            Registry::new()
                .retriever(retriever)
                .skip_ignored_conditionals()
                .add("http://x/doc.json", &document)?
                .prepare()
                .map(drop)
        });
        let owned_without_ignored = requested_for(&|retriever| {
            Registry::new()
                .retriever(retriever)
                .skip_ignored_conditionals()
                .add("http://x/doc.json", document.clone())?
                .prepare()
                .map(drop)
        });
        let mut retrieved = requested_for(&|retriever| {
            Registry::new()
                .retriever(retriever)
                .add("http://x/root.json", json!({"$ref": "doc.json"}))?
                .prepare()
                .map(drop)
        });
        retrieved.retain(|uri| uri != "http://x/doc.json");

        for requested in [
            borrowed,
            owned,
            without_ignored,
            owned_without_ignored,
            retrieved,
        ] {
            assert_eq!(requested, ["http://x/leaf.json"]);
        }
    }

    #[test_case(json!({META7: meta7()}), true; "found")]
    #[test_case(json!({}), false; "not found")]
    fn test_prepare_requests_the_meta_schema_of_subschemas_once(schemas: Value, is_found: bool) {
        let requested = Arc::new(Mutex::new(Vec::new()));
        let registry = Registry::new()
            .retriever(RecordingRetriever {
                schemas: serde_json::from_value(schemas).expect("Schemas by URI"),
                requested: Arc::clone(&requested),
            })
            .extend([
                ("http://x/a", json!({"items": {"$schema": META7}})),
                (
                    "http://x/b",
                    json!({"items": {"$schema": META7}, "not": {"$schema": "http://x/meta7#"}}),
                ),
            ])
            .expect("Resources should be accepted")
            .prepare()
            .expect("Registry should prepare");

        assert_eq!(
            *requested.lock().expect("No panic while recording"),
            [META7]
        );
        let meta_schema = from_str(META7).expect("Valid URI");
        assert_eq!(registry.resource_by_uri(&meta_schema).is_some(), is_found);
    }

    // Draft 2019-09 has no `prefixItems`, so nothing defines the meta-schema of the document
    #[test_case(&json!({}); "alone")]
    #[test_case(&json!({"$schema": "http://x/unknown"}); "above another custom meta-schema")]
    fn test_prepare_requires_the_meta_schema_of_a_document(items: &Value) {
        let error = Registry::new()
            .add(
                "http://x/a",
                json!({
                    "$schema": "http://x/meta",
                    "items": items,
                    "prefixItems": [{
                        "$id": "http://x/meta",
                        "$schema": "https://json-schema.org/draft/2019-09/schema"
                    }]
                }),
            )
            .expect("Resource should be accepted")
            .prepare()
            .expect_err("Should fail");

        assert_eq!(
            error.to_string(),
            "Unknown meta-schema: 'http://x/meta'. Custom meta-schemas must be registered in the registry before use"
        );
    }

    // `then` without `if` does not count, so nothing it names is retrieved
    #[test]
    fn test_prepare_does_not_request_the_meta_schema_of_an_ignored_branch() {
        let requested = Arc::new(Mutex::new(Vec::new()));
        Registry::new()
            .retriever(RecordingRetriever {
                schemas: AHashMap::from_iter([(META7.to_string(), meta7())]),
                requested: Arc::clone(&requested),
            })
            .skip_ignored_conditionals()
            .add("http://x/a", json!({"then": {"$schema": META7}}))
            .expect("Resource should be accepted")
            .prepare()
            .expect("Registry should prepare");

        assert_eq!(
            *requested.lock().expect("No panic while recording"),
            Vec::<String>::new()
        );
    }

    #[test]
    fn test_prepare_forgets_what_the_draft_of_a_subschema_does_not_read() {
        // In Draft 7 the `$id` beside `$ref` does not count, so another document has this URI
        let requested = Arc::new(Mutex::new(Vec::new()));
        let registry = Registry::new()
            .retriever(RecordingRetriever {
                schemas: AHashMap::from_iter([
                    (META7.to_string(), meta7()),
                    ("http://x/a".to_string(), json!({"type": "string"})),
                ]),
                requested: Arc::clone(&requested),
            })
            .add(
                "http://x/doc.json",
                json!({
                    "$ref": "a",
                    "items": {
                        "$schema": META7,
                        "allOf": [{"$id": "a", "$ref": "#/definitions/any"}],
                    },
                    "definitions": {"any": {}}
                }),
            )
            .expect("Resource should be accepted")
            .prepare()
            .expect("Registry should prepare");

        assert_eq!(
            *requested.lock().expect("No panic while recording"),
            [META7, "http://x/a"]
        );
        let resolver = registry.resolver(from_str("http://x/doc.json").expect("Valid URI"));
        assert_eq!(
            resolver.lookup("a").expect("Lookup failed").contents(),
            &json!({"type": "string"})
        );
    }

    #[test]
    fn test_prepare_follows_references_to_a_document_whose_subschema_has_a_custom_meta_schema() {
        let requested = Arc::new(Mutex::new(Vec::new()));
        Registry::new()
            .retriever(RecordingRetriever {
                schemas: AHashMap::from_iter([
                    (META7.to_string(), meta7()),
                    ("http://x/leaf.json".to_string(), json!({})),
                    (
                        "http://x/doc.json".to_string(),
                        json!({
                            "items": {"$schema": META7},
                            "components": {"a": {"$ref": "leaf.json"}}
                        }),
                    ),
                ]),
                requested: Arc::clone(&requested),
            })
            .reference(from_str("http://x/doc.json#/components/a").expect("Valid URI"))
            .prepare()
            .expect("Registry should prepare");

        assert_eq!(
            *requested.lock().expect("No panic while recording"),
            ["http://x/doc.json", META7, "http://x/leaf.json"]
        );
    }

    #[test_case("#/items"; "subschema")]
    #[test_case("#/items/allOf/0"; "below the subschema")]
    #[test_case("http://x/named"; "embedded resource")]
    #[test_case("http://x/named#/allOf/0"; "below the embedded resource")]
    #[test_case("http://x/named#anchor"; "anchor")]
    fn test_lookup_gives_the_draft_of_a_custom_meta_schema(reference: &str) {
        let documents = Registry::new()
            .extend([
                (META7, meta7()),
                (
                    "http://x/doc.json",
                    json!({
                        "items": {"$schema": META7, "allOf": [{}]},
                        "not": {
                            "$schema": META7,
                            "$id": "http://x/named",
                            "allOf": [{"$id": "#anchor"}]
                        }
                    }),
                ),
            ])
            .expect("Resources should be accepted")
            .prepare()
            .expect("Registry should prepare");
        let extended = documents
            .add("http://x/other.json", json!({}))
            .expect("Resource should be accepted")
            .prepare()
            .expect("Registry should prepare");

        for registry in [&documents, &extended] {
            let resolver = registry.resolver(from_str("http://x/doc.json").expect("Valid URI"));
            let (_, _, draft) = resolver
                .lookup(reference)
                .expect("Lookup failed")
                .into_inner();
            assert_eq!(draft, Draft::Draft7);
        }
    }

    #[test_case(json!({}), &["http://x/meta", "http://x/other"], "Unknown meta-schema: 'http://x/meta'. Custom meta-schemas must be registered in the registry before use"; "meta-schema that cannot be retrieved")]
    #[test_case(json!({"http://x/meta": {"$schema": "http://x/meta"}, "http://x/other": {"$schema": "http://x/meta"}}), &["http://x/meta"], "Circular meta-schema reference detected at 'http://x/meta'"; "meta-schema of itself")]
    #[test_case(json!({"http://x/meta": {"$schema": "http://x/other"}, "http://x/other": {"$schema": "http://x/meta"}}), &["http://x/meta", "http://x/other"], "Circular meta-schema reference detected at 'http://x/meta'"; "meta-schemas of each other")]
    #[allow(clippy::needless_pass_by_value)]
    fn test_prepare_requests_each_meta_schema_once(
        schemas: Value,
        expected: &[&str],
        message: &str,
    ) {
        let requested = Arc::new(Mutex::new(Vec::new()));
        let error = Registry::new()
            .retriever(RecordingRetriever {
                schemas: serde_json::from_value(schemas).expect("Schemas by URI"),
                requested: Arc::clone(&requested),
            })
            .extend([
                ("http://x/a", json!({"$schema": "http://x/meta"})),
                ("http://x/b", json!({"$schema": "http://x/meta"})),
                ("http://x/c", json!({"$schema": "http://x/other"})),
            ])
            .expect("Resources should be accepted")
            .prepare()
            .expect_err("Should fail");

        assert_eq!(error.to_string(), message);
        let mut requested = requested.lock().expect("No panic while recording").clone();
        requested.sort_unstable();
        assert_eq!(requested, expected);
    }

    // `jsonSchemaDialect` is the `$schema` of the Schema Objects that have none
    #[test_case(json!({}), None; "that cannot be retrieved")]
    #[test_case(json!({"http://x/meta": {"$schema": "http://x/gone"}}), Some("Unknown meta-schema: 'http://x/gone'. Custom meta-schemas must be registered in the registry before use"); "with a meta-schema that cannot be retrieved")]
    #[test_case(json!({"http://x/meta": {"$ref": "http://x/gone"}}), Some("Resource 'http://x/gone' is not present in a registry and retrieving it failed: Failed to find http://x/gone"); "with a reference that cannot be retrieved")]
    #[test_case(json!({"http://x/meta": {"$schema": "http://x/meta"}}), Some("Circular meta-schema reference detected at 'http://x/meta'"); "of itself")]
    #[allow(clippy::needless_pass_by_value)]
    fn test_prepare_openapi_document_with_a_custom_meta_schema(
        schemas: Value,
        expected: Option<&str>,
    ) {
        let prepare = |document: Value| {
            let requested = Arc::new(Mutex::new(Vec::new()));
            let error = Registry::new()
                .retriever(RecordingRetriever {
                    schemas: serde_json::from_value(schemas.clone()).expect("Schemas by URI"),
                    requested: Arc::clone(&requested),
                })
                .add(OPENAPI_URI, OpenApi::document(document))
                .expect("Document should be accepted")
                .prepare()
                .err()
                .map(|error| error.to_string());
            let requested = requested.lock().expect("No panic while recording").clone();
            (error, requested)
        };

        let (error, _) = prepare(json!({
            "openapi": "3.1.0",
            "components": {"schemas": {"Item": {"$schema": "http://x/meta"}}}
        }));
        assert_eq!(error.as_deref(), expected);
        let (error, _) = prepare(json!({
            "openapi": "3.1.0",
            "jsonSchemaDialect": "http://x/meta",
            "components": {"schemas": {"Item": {}}}
        }));
        assert_eq!(error.as_deref(), expected);
        let without_schema_objects = prepare(
            json!({"openapi": "3.1.0", "jsonSchemaDialect": "http://x/meta", "components": {}}),
        );
        assert_eq!(without_schema_objects, (None, Vec::new()));
    }

    struct RecordingRetriever {
        schemas: AHashMap<String, Value>,
        requested: Arc<Mutex<Vec<String>>>,
    }

    impl Retrieve for RecordingRetriever {
        fn retrieve(
            &self,
            uri: &Uri<String>,
        ) -> Result<Value, Box<dyn std::error::Error + Send + Sync>> {
            self.requested
                .lock()
                .expect("No panic while recording")
                .push(uri.to_string());
            self.schemas
                .get(uri.as_str())
                .cloned()
                .ok_or_else(|| format!("Failed to find {uri}").into())
        }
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
    fn test_cloned_registry_resolves_references_without_the_original() {
        let original = Registry::new()
            .add(
                "http://example.com/root",
                json!({"$ref": "nested/item.json"}),
            )
            .expect("Resource should be accepted")
            .add(
                "http://example.com/nested/item.json",
                json!({"type": "string"}),
            )
            .expect("Resource should be accepted")
            .prepare()
            .expect("Registry should prepare");
        let registry = original.clone();
        drop(original);

        let resolver =
            registry.resolver(from_str("http://example.com/root").expect("Invalid base URI"));
        let item = resolver.lookup("nested/item.json").expect("Should resolve");
        assert_eq!(item.contents(), &json!({"type": "string"}));
        assert_eq!(
            item.resolver().base_uri().as_str(),
            "http://example.com/nested/item.json"
        );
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

    #[test_case("https://example.com/shared"; "uri")]
    #[test_case("https://example.com/shared#main"; "anchor")]
    fn test_resource_added_over_a_prepared_one_replaces_its_id_with_a_fragment(reference: &str) {
        let document = |kind: &str| {
            json!({
                "$schema": "http://json-schema.org/draft-07/schema#",
                "$id": "https://example.com/shared#main",
                "type": kind
            })
        };
        let original = Registry::new()
            .add("https://example.com/schema.json", document("string"))
            .expect("Resource should be accepted")
            .prepare()
            .expect("Registry should prepare");
        let registry = original
            .add("https://example.com/schema.json", document("integer"))
            .expect("Resource should be accepted")
            .prepare()
            .expect("Registry should prepare");
        let resolver =
            registry.resolver(from_str("https://example.com/schema.json").expect("Invalid URI"));
        let resolved = resolver.lookup(reference).expect("Should resolve");
        assert_eq!(resolved.contents(), &document("integer"));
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
    use crate::{hash::AHashMap, uri, DefaultRetriever, Draft, OpenApi, Registry, Resource, Uri};
    use serde_json::{json, Value};
    use std::{
        error::Error,
        sync::atomic::{AtomicUsize, Ordering},
    };
    use test_case::test_case;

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

    // The draft is given, so the meta-schema is only read where it can be retrieved.
    #[tokio::test]
    async fn test_async_prepare_ignores_unavailable_meta_schema_of_known_draft() {
        let schema = json!({"$schema": "http://example.com/meta/custom", "type": "string"});
        let registry = Registry::new()
            .async_retriever(TestAsyncRetriever::with_schema(
                "http://example.com/other",
                json!({}),
            ))
            .add(
                "http://example.com/root",
                Draft::Draft7.create_resource(schema.clone()),
            )
            .expect("Resource should be accepted")
            .async_prepare()
            .await
            .expect("Registry should prepare");

        let resolver =
            registry.resolver(uri::from_str("http://example.com/root").expect("Invalid base URI"));
        let (contents, _, draft) = resolver.lookup("").expect("Lookup failed").into_inner();
        assert_eq!((contents, draft), (&schema, Draft::Draft7));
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

    // The document and its meta-schema are retrieved together, or the meta-schema only by its URI
    #[test_case(json!({"allOf": [{"$ref": "http://x/doc.json"}, {"$ref": "http://x/chain"}]}); "referenced meta-schema")]
    #[test_case(json!({"$ref": "http://x/doc.json"}); "meta-schema named only by the document")]
    #[tokio::test]
    async fn test_async_prepare_decides_draft_from_custom_meta_schema(root: Value) {
        let retriever = TestAsyncRetriever {
            schemas: AHashMap::from_iter([
                (
                    "http://x/doc.json".to_string(),
                    json!({
                        "$schema": "http://x/chain",
                        "definitions": {"a": {"$id": "other/", "$ref": "leaf.json"}},
                        "allOf": [{"$ref": "#/definitions/a"}]
                    }),
                ),
                (
                    "http://x/chain".to_string(),
                    json!({"$schema": "http://x/meta7"}),
                ),
                (
                    "http://x/meta7".to_string(),
                    json!({"$schema": "http://json-schema.org/draft-07/schema#"}),
                ),
                ("http://x/leaf.json".to_string(), json!({"type": "integer"})),
            ]),
        };
        let registry = Registry::new()
            .async_retriever(retriever)
            .add("http://x/root.json", root)
            .expect("Resource should be accepted")
            .async_prepare()
            .await
            .expect("Registry should prepare");

        let resolver = registry.resolver(uri::from_str("http://x/").expect("Invalid base URI"));
        let (_, _, draft) = resolver
            .lookup("doc.json")
            .expect("Lookup failed")
            .into_inner();
        assert_eq!(draft, Draft::Draft7);
    }

    // Two references into one document, retrieved together
    #[tokio::test]
    async fn test_async_prepare_resolves_refs_under_ref_targets_as_lookup_does() {
        let retriever = TestAsyncRetriever {
            schemas: AHashMap::from_iter([
                (
                    "http://a/other.json".to_string(),
                    json!({
                        "$schema": "http://json-schema.org/draft-07/schema#",
                        "$id": "http://b/dir/other.json",
                        "components": {
                            "first": {"additionalItems": {"$ref": "first.json"}},
                            "second": {"$id": "own/", "allOf": [{"$ref": "second.json"}]}
                        }
                    }),
                ),
                ("http://b/dir/first.json".to_string(), json!({})),
                ("http://b/dir/second.json".to_string(), json!({})),
            ]),
        };
        let registry = Registry::new()
            .async_retriever(retriever)
            .add(
                "http://a/root.json",
                json!({"allOf": [
                    {"$ref": "http://a/other.json#/components/first"},
                    {"$ref": "http://a/other.json#/components/second"}
                ]}),
            )
            .expect("Resource should be accepted")
            .async_prepare()
            .await
            .expect("Registry should prepare");

        assert!(registry.contains_resource("http://b/dir/first.json"));
        assert!(registry.contains_resource("http://b/dir/second.json"));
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
