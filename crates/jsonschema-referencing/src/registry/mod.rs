use std::{
    fmt,
    sync::{Arc, LazyLock},
};

use crate::hash::{AHashMap, ProcessState};
use fluent_uri::Uri;
use serde_json::Value;

use crate::{
    cache::{SharedIds, SharedUriCache, UriCache},
    meta, uri,
    vocabularies::{self, VocabularySet},
    Anchor, DefaultRetriever, Draft, Error, Resolver, ResourceRef, Retrieve,
};

mod build;
pub(crate) use build::declared_meta_schema;
use build::{KnownResources, ResourceStore, StoredResource, UndecidedDraft};

mod equivalence;
mod index;
use index::{Index, IndexedAnchor, IndexedResource, NamedBy};

mod input;
#[cfg(feature = "retrieve-async")]
pub(crate) use input::IntoAsyncRetriever;
pub use input::{IntoRegistryResource, OpenApi};
pub(crate) use input::{IntoRetriever, PendingResource};

/// Pre-loaded registry containing all JSON Schema meta-schemas and their vocabularies
pub static SPECIFICATIONS: LazyLock<Registry<'static>> =
    LazyLock::new(|| Registry::from_meta_schemas(meta::META_SCHEMAS_ALL.as_slice()));

#[derive(Clone)]
pub struct RegistryBuilder<'a> {
    baseline: Option<&'a Registry<'a>>,
    pending: AHashMap<Uri<String>, PendingResource<'a>>,
    references: Vec<Uri<String>>,
    skip_ignored_conditionals: bool,
    retriever: Arc<dyn Retrieve>,
    #[cfg(feature = "retrieve-async")]
    async_retriever: Option<Arc<dyn crate::AsyncRetrieve>>,
    draft: Option<Draft>,
    retrieve_known_draft_meta_schemas: bool,
}

impl fmt::Debug for RegistryBuilder<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RegistryBuilder")
            .field("has_baseline", &self.baseline.is_some())
            .field("pending_len", &self.pending.len())
            .field("draft", &self.draft)
            .finish()
    }
}

/// A registry of JSON Schema resources, each identified by their canonical URIs.
///
/// `Registry` is a prepared registry: add resources with [`Registry::new`] and
/// [`RegistryBuilder::add`], then call [`RegistryBuilder::prepare`] to build the
/// reusable registry. To resolve `$ref` references directly, create a [`Resolver`]
/// from the prepared registry:
///
/// ```rust
/// use referencing::Registry;
///
/// # fn main() -> Result<(), Box<dyn std::error::Error>> {
/// let schema = serde_json::json!({
///     "$schema": "https://json-schema.org/draft/2020-12/schema",
///     "$id": "https://example.com/root",
///     "$defs": { "item": { "type": "string" } },
///     "items": { "$ref": "#/$defs/item" }
/// });
///
/// let registry = Registry::new()
///     .add("https://example.com/root", schema)?
///     .prepare()?;
///
/// let resolver = registry.resolver(referencing::uri::from_str("https://example.com/root")?);
/// # Ok(())
/// # }
/// ```
#[derive(Debug, Clone)]
pub struct Registry<'a> {
    baseline: Option<&'a Registry<'a>>,
    resolution_cache: SharedUriCache,
    /// Without those of the registry this one extends.
    known_resources: KnownResources,
    index: Index<'a>,
    /// Whether this registry or one below it holds an Open API document.
    has_openapi_documents: bool,
}

impl<'a> RegistryBuilder<'a> {
    fn new() -> Self {
        Self {
            baseline: None,
            pending: AHashMap::default(),
            references: Vec::new(),
            skip_ignored_conditionals: false,
            retriever: Arc::new(DefaultRetriever),
            #[cfg(feature = "retrieve-async")]
            async_retriever: None,
            draft: None,
            retrieve_known_draft_meta_schemas: true,
        }
    }

    fn from_registry(registry: &'a Registry<'a>) -> Self {
        Self {
            baseline: Some(registry),
            pending: AHashMap::default(),
            references: Vec::new(),
            skip_ignored_conditionals: false,
            retriever: Arc::new(DefaultRetriever),
            #[cfg(feature = "retrieve-async")]
            async_retriever: None,
            draft: None,
            retrieve_known_draft_meta_schemas: true,
        }
    }

    #[must_use]
    pub fn draft(mut self, draft: Draft) -> Self {
        self.draft = Some(draft);
        self
    }

    /// Resolve `reference` while preparing, as a `$ref` in an added resource is.
    #[doc(hidden)]
    #[must_use]
    pub fn reference(mut self, reference: Uri<String>) -> Self {
        self.references.push(reference);
        self
    }

    /// Skip reference discovery in `then` and `else` without a sibling `if`, unless a reference
    /// selects them.
    #[doc(hidden)]
    #[must_use]
    pub fn skip_ignored_conditionals(mut self) -> Self {
        self.skip_ignored_conditionals = true;
        self
    }

    /// Whether to retrieve the `$schema` of a resource whose draft is known. On by default, as
    /// a custom meta-schema may still declare the vocabularies of such a resource.
    ///
    /// A resource of an unknown draft always has its `$schema` retrieved.
    #[must_use]
    pub fn retrieve_known_draft_meta_schemas(mut self, retrieve: bool) -> Self {
        self.retrieve_known_draft_meta_schemas = retrieve;
        self
    }

    #[must_use]
    pub fn retriever(mut self, retriever: impl IntoRetriever) -> Self {
        self.retriever = retriever.into_retriever();
        self
    }

    #[cfg(feature = "retrieve-async")]
    #[must_use]
    pub fn async_retriever(mut self, retriever: impl IntoAsyncRetriever) -> Self {
        self.async_retriever = Some(retriever.into_retriever());
        self
    }

    /// Add a resource to the registry builder.
    ///
    /// # Errors
    ///
    /// Returns an error if the URI is invalid.
    pub fn add<'b>(
        self,
        uri: impl AsRef<str>,
        resource: impl IntoRegistryResource<'b>,
    ) -> Result<RegistryBuilder<'b>, Error>
    where
        'a: 'b,
    {
        let parsed = uri::from_str(uri.as_ref().trim_end_matches('#'))?;
        let mut builder: RegistryBuilder<'b> = self;
        input::private::Sealed::insert_into(resource, &mut builder.pending, parsed);
        Ok(builder)
    }

    /// Add multiple resources to the registry builder.
    ///
    /// # Errors
    ///
    /// Returns an error if any URI is invalid.
    pub fn extend<'b, I, U, T>(self, pairs: I) -> Result<RegistryBuilder<'b>, Error>
    where
        'a: 'b,
        I: IntoIterator<Item = (U, T)>,
        U: AsRef<str>,
        T: IntoRegistryResource<'b>,
    {
        let mut builder: RegistryBuilder<'b> = self;
        for (uri, resource) in pairs {
            builder = builder.add(uri, resource)?;
        }
        Ok(builder)
    }

    /// Retrieve every external resource the added ones reference and build the registry.
    ///
    /// # Errors
    ///
    /// Returns an error if a URI is invalid, a `$ref` target cannot be retrieved, a custom
    /// `$schema` is not in the registry or leads to meta-schemas that name each other in a circle,
    /// or an Open API document and a different resource have one URI. Two different documents may
    /// share an `$id`, or one may have the URI of the other as its `$id`, unless a reference in
    /// another document names that URI.
    pub fn prepare(self) -> Result<Registry<'a>, Error> {
        let mut known_resources = KnownResources::default();
        let mut documents = ResourceStore::default();
        let mut resolution_cache = UriCache::new(self.shared_ids());
        let (custom_metaschemas, index_data) = build::index_resources(
            self.pending,
            self.references,
            self.baseline,
            &*self.retriever,
            &mut documents,
            &mut known_resources,
            &mut resolution_cache,
            self.draft,
            self.retrieve_known_draft_meta_schemas,
            self.skip_ignored_conditionals,
        )?;
        build::validate_custom_metaschemas(&custom_metaschemas, &known_resources, self.baseline)?;
        Ok(Registry {
            baseline: self.baseline,
            resolution_cache: resolution_cache.into_shared(),
            known_resources,
            has_openapi_documents: !index_data.openapi_documents.is_empty()
                || self
                    .baseline
                    .is_some_and(|baseline| baseline.has_openapi_documents),
            index: index_data,
        })
    }

    /// Build a registry that tells the draft of a schema whose `$schema` is one of `declared` and
    /// holds no resources. A meta-schema embedded in an added resource is not retrieved, and one
    /// that leads to no draft is left out.
    ///
    /// # Errors
    ///
    /// Returns an error if the `$self` of an added Open API document is invalid.
    #[doc(hidden)]
    pub fn prepare_drafts(
        self,
        declared: impl IntoIterator<Item = String>,
    ) -> Result<Registry<'a>, Error> {
        let mut resolution_cache = UriCache::new(self.shared_ids());
        let index = build::index_drafts(
            self.pending,
            declared,
            self.baseline,
            &*self.retriever,
            &mut resolution_cache,
            self.draft,
        )?;
        Ok(Registry {
            baseline: self.baseline,
            resolution_cache: resolution_cache.into_shared(),
            known_resources: KnownResources::default(),
            has_openapi_documents: self
                .baseline
                .is_some_and(|baseline| baseline.has_openapi_documents),
            index,
        })
    }

    #[cfg(feature = "retrieve-async")]
    /// Retrieve every external resource the added ones reference, asynchronously, and build
    /// the registry.
    ///
    /// # Errors
    ///
    /// Returns an error if a URI is invalid, a `$ref` target cannot be retrieved, a custom
    /// `$schema` is not in the registry or leads to meta-schemas that name each other in a circle,
    /// or an Open API document and a different resource have one URI. Two different documents may
    /// share an `$id`, or one may have the URI of the other as its `$id`, unless a reference in
    /// another document names that URI.
    pub async fn async_prepare(self) -> Result<Registry<'a>, Error> {
        let mut resolution_cache = UriCache::new(self.shared_ids());
        let retriever = self
            .async_retriever
            .unwrap_or_else(|| Arc::new(DefaultRetriever));
        let mut known_resources = KnownResources::default();
        let mut documents = ResourceStore::default();
        let (custom_metaschemas, index_data) = build::index_resources_async(
            self.pending,
            self.references,
            self.baseline,
            &*retriever,
            &mut documents,
            &mut known_resources,
            &mut resolution_cache,
            self.draft,
            self.retrieve_known_draft_meta_schemas,
            self.skip_ignored_conditionals,
        )
        .await?;
        build::validate_custom_metaschemas(&custom_metaschemas, &known_resources, self.baseline)?;
        Ok(Registry {
            baseline: self.baseline,
            resolution_cache: resolution_cache.into_shared(),
            known_resources,
            has_openapi_documents: !index_data.openapi_documents.is_empty()
                || self
                    .baseline
                    .is_some_and(|baseline| baseline.has_openapi_documents),
            index: index_data,
        })
    }
}

impl Registry<'_> {
    /// Whether this registry or one below it has a resource at `uri`, which needs no retrieval.
    fn is_known(&self, uri: &Uri<String>) -> bool {
        self.known_resources.contains(uri)
            || self.baseline.is_some_and(|baseline| baseline.is_known(uri))
    }
}

impl RegistryBuilder<'_> {
    /// The shared `$id`s of the registry being extended, without those of documents that an added
    /// one replaces.
    fn shared_ids(&self) -> SharedIds {
        let Some(baseline) = self.baseline else {
            return SharedIds::default();
        };
        let mut shared_ids = baseline.resolution_cache.shared_ids().clone();
        for uri in self.pending.keys() {
            shared_ids.remove(uri);
        }
        shared_ids
    }
}

impl<'a> Registry<'a> {
    #[allow(clippy::new_ret_no_self)]
    #[must_use]
    pub fn new<'b>() -> RegistryBuilder<'b> {
        RegistryBuilder::new()
    }
    /// Add a resource to a prepared registry, returning a builder that must be prepared again.
    ///
    /// # Errors
    ///
    /// Returns an error if the URI is invalid.
    pub fn add<'b>(
        &'b self,
        uri: impl AsRef<str>,
        resource: impl IntoRegistryResource<'b>,
    ) -> Result<RegistryBuilder<'b>, Error>
    where
        'a: 'b,
    {
        RegistryBuilder::from_registry(self).add(uri, resource)
    }

    /// Add multiple resources to a prepared registry, returning a builder that
    /// must be prepared again.
    ///
    /// # Errors
    ///
    /// Returns an error if any URI is invalid.
    pub fn extend<'b, I, U, T>(&'b self, pairs: I) -> Result<RegistryBuilder<'b>, Error>
    where
        'a: 'b,
        I: IntoIterator<Item = (U, T)>,
        U: AsRef<str>,
        T: IntoRegistryResource<'b>,
    {
        RegistryBuilder::from_registry(self).extend(pairs)
    }

    /// Build a registry of the given meta-schemas.
    pub(crate) fn from_meta_schemas(schemas: &[(&'static str, &'static Value)]) -> Self {
        let mut documents =
            ResourceStore::with_capacity_and_hasher(schemas.len(), ProcessState::default());
        let mut known_resources =
            KnownResources::with_capacity_and_hasher(schemas.len(), ProcessState::default());

        for (uri, schema) in schemas {
            let parsed =
                uri::from_str(uri.trim_end_matches('#')).expect("meta-schema URI must be valid");
            let key = Arc::new(parsed);
            let draft = Draft::default().detect(schema);
            known_resources.insert(Arc::clone(&key));
            documents.insert(key, Arc::new(StoredResource::borrowed(schema, draft)));
        }

        let mut resolution_cache = UriCache::with_capacity(35);
        let index_data = build::build_index_from_stored(&documents, &mut resolution_cache)
            .expect("meta-schema index data must build");

        Self {
            baseline: None,
            resolution_cache: resolution_cache.into_shared(),
            known_resources,
            index: index_data,
            has_openapi_documents: false,
        }
    }

    /// The schema in `document`, which is stored under `document_uri`, whose identifier is `uri`.
    #[doc(hidden)]
    #[must_use]
    pub fn embedded_resource<'v>(
        document: &'v Value,
        document_uri: &Uri<String>,
        uri: &Uri<String>,
    ) -> Option<&'v Value> {
        let document = ResourceRef::new(document, Draft::default().detect(document));
        let mut resolution_cache = UriCache::new(SharedIds::default());
        build::embedded_resource(
            document,
            &Arc::new(document_uri.clone()),
            uri,
            &mut resolution_cache,
        )
        .map(|resource| resource.contents())
    }

    /// Returns `true` if the registry contains a resource at the given URI.
    ///
    /// Returns `false` if the URI is malformed.
    #[must_use]
    pub fn contains_resource(&self, uri: &str) -> bool {
        let Ok(uri) = uri::from_str(uri) else {
            return false;
        };
        self.resource_by_uri(&uri).is_some()
    }

    /// Creates a [`Resolver`] rooted at `base_uri`.
    ///
    /// The returned resolver borrows from this registry and cannot outlive it.
    #[must_use]
    pub fn resolver(&self, mut base_uri: Uri<String>) -> Resolver<'_> {
        // Resources are stored without an empty fragment
        if base_uri
            .fragment()
            .is_some_and(|fragment| fragment.as_str().is_empty())
        {
            base_uri.set_fragment(None);
        }
        Resolver::new(self, Arc::new(base_uri))
    }

    /// Returns the vocabulary set `draft` puts in effect for a schema with the given `contents`.
    ///
    /// A `$schema` naming a custom meta-schema is the one case where `contents` decides: its
    /// `$vocabulary` is read from the registry.
    #[must_use]
    pub fn find_vocabularies(&self, draft: Draft, contents: &Value) -> VocabularySet {
        let declared = contents
            .as_object()
            .and_then(|obj| obj.get("$schema"))
            .and_then(Value::as_str);
        self.vocabularies_declared(draft, declared)
    }

    /// The vocabulary set `draft` puts in effect under a `$schema` of `declared`.
    pub(crate) fn vocabularies_declared(
        &self,
        draft: Draft,
        declared: Option<&str>,
    ) -> VocabularySet {
        // Only a custom meta-schema declares vocabularies of its own; every other schema takes
        // them from `draft`, which the caller may have chosen over the `$schema` declaration.
        // `$vocabulary` is not a keyword before Draft 2019-09.
        declared
            .filter(|declared| {
                draft >= Draft::Draft201909 && Draft::from_schema_uri(declared) == Draft::Unknown
            })
            .and_then(build::meta_schema_uri)
            .and_then(|uri| {
                self.resource_by_uri(&uri)
                    .or_else(|| meta::bundled_meta_schema(uri.as_str()))
            })
            .and_then(|meta_schema| vocabularies::find(meta_schema.contents()).ok()?)
            .unwrap_or_else(|| draft.default_vocabularies())
    }

    /// Resolves `uri` against `base` and returns the resulting absolute URI.
    ///
    /// Results are cached.
    ///
    /// # Errors
    ///
    /// Returns an error if `uri` is not a URI reference or cannot be resolved against `base`.
    pub fn resolve_uri(&self, base: &Uri<&str>, uri: &str) -> Result<Arc<Uri<String>>, Error> {
        self.resolution_cache.resolve_against(base, uri)
    }

    /// The base URI that `id`, the `$id` of a schema which `base` encloses, sets.
    pub(crate) fn enter_id(
        &self,
        base: &Arc<Uri<String>>,
        id: &str,
    ) -> Result<Arc<Uri<String>>, Error> {
        // A relative `$id` of the document does not resolve against the URI it sets
        if self.has_shared_id(base)
            && self
                .resource_by_uri(base)
                .is_some_and(|document| document.id() == Some(id))
        {
            return Ok(Arc::clone(base));
        }
        self.resolve_uri(&base.borrow(), id)
    }

    /// Whether the document stored under `uri` shares its `$id` with a different one, so `uri` is
    /// its base URI.
    #[inline]
    pub(crate) fn has_shared_id(&self, uri: &Uri<String>) -> bool {
        self.resolution_cache.shared_ids().contains(uri)
    }

    /// The `$id` of `resource`, found under `uri`, `None` when it is shared with a different
    /// document. An Open API document has its base URI there in its place, when that is another
    /// URI.
    #[inline]
    pub(crate) fn id_of<'s>(
        &'s self,
        uri: &Uri<String>,
        resource: ResourceRef<'s>,
    ) -> Option<&'s str> {
        if self.has_shared_id(uri) {
            return None;
        }
        if self.has_openapi_documents {
            return self.id_among_openapi_documents(uri, resource);
        }
        resource.id()
    }

    #[cold]
    fn id_among_openapi_documents<'s>(
        &'s self,
        uri: &Uri<String>,
        resource: ResourceRef<'s>,
    ) -> Option<&'s str> {
        if self.openapi_documents_contain(resource.contents()) {
            return self.openapi_base(uri).filter(|base| *base != uri.as_str());
        }
        resource.id()
    }

    fn openapi_base(&self, uri: &Uri<String>) -> Option<&str> {
        self.index
            .openapi_bases
            .get(uri)
            .map(|base| base.as_str())
            .or_else(|| {
                self.baseline
                    .and_then(|baseline| baseline.openapi_base(uri))
            })
    }

    /// Whether `contents` is an Open API document added to this registry or one below it.
    #[inline]
    pub(crate) fn is_openapi_document(&self, contents: &Value) -> bool {
        self.has_openapi_documents && self.openapi_documents_contain(contents)
    }

    #[cold]
    fn openapi_documents_contain(&self, contents: &Value) -> bool {
        self.index
            .openapi_documents
            .contains(&build::schema_ptr(contents))
            || self
                .baseline
                .is_some_and(|baseline| baseline.openapi_documents_contain(contents))
    }

    /// Whether [`nested_dialect`](Self::nested_dialect) finds a `$schema` for any subschema.
    #[inline]
    pub(crate) fn has_nested_dialects(&self) -> bool {
        !self.index.nested_dialects.is_empty()
            || self.baseline.is_some_and(Self::has_nested_dialects)
    }

    #[inline]
    /// The `$schema` above `contents` its vocabularies come from, when its resource root does not
    /// decide them.
    pub(crate) fn nested_dialect(&self, contents: &Value) -> Option<&str> {
        if !self.index.nested_dialects.is_empty() {
            if let Some(dialect) = self.index.nested_dialects.get(&build::schema_ptr(contents)) {
                return Some(dialect);
            }
        }
        self.baseline
            .and_then(|baseline| baseline.nested_dialect(contents))
    }

    /// The draft of `schema`, which a schema in `draft` encloses. A custom meta-schema stands for
    /// the draft it builds on.
    #[doc(hidden)]
    #[must_use]
    #[inline]
    pub fn detect_draft(&self, draft: Draft, schema: &Value) -> Draft {
        match draft.detect(schema) {
            Draft::Unknown => self.custom_draft(schema),
            draft => draft,
        }
    }

    #[cold]
    fn custom_draft(&self, schema: &Value) -> Draft {
        build::declared_meta_schema(schema)
            .and_then(|declared| self.meta_schema_draft(declared).ok()?)
            .unwrap_or(Draft::Unknown)
    }

    /// The draft that `declared`, a `$schema`, leads to, `None` when the registry does not hold a
    /// meta-schema that tells it.
    ///
    /// # Errors
    ///
    /// Returns an error if the meta-schemas name each other in a circle.
    #[doc(hidden)]
    pub fn meta_schema_draft(&self, declared: &str) -> Result<Option<Draft>, Error> {
        match build::follow_meta_schemas(
            declared,
            &mut Vec::new(),
            |uri| self.decided_draft(uri).map(Some),
            |uri| self.resource_by_uri(uri),
        ) {
            Ok(draft) => Ok(draft),
            Err(UndecidedDraft::Missing(_)) => Ok(None),
            Err(UndecidedDraft::Circular { repeated, .. }) => {
                Err(Error::circular_metaschema(repeated.as_str()))
            }
        }
    }

    /// The draft found for the custom meta-schema at `uri` while this registry or one below it was
    /// built.
    fn decided_draft(&self, uri: &Uri<String>) -> Option<Draft> {
        self.index
            .custom_drafts
            .get(uri)
            .copied()
            .flatten()
            .or_else(|| self.baseline?.decided_draft(uri))
    }

    pub(crate) fn resource_by_uri(&self, uri: &Uri<String>) -> Option<ResourceRef<'_>> {
        self.index
            .resources
            .get(uri)
            .and_then(IndexedResource::resolve)
            .or_else(|| {
                self.baseline
                    .and_then(|baseline| baseline.resource_by_uri(uri))
            })
    }

    /// The URIs of the documents with the `$id` `id` that are stored under another URI.
    fn documents_with_id(&self, id: &Uri<String>) -> Vec<&Arc<Uri<String>>> {
        let mut documents = self
            .baseline
            .map(|baseline| baseline.documents_with_id(id))
            .unwrap_or_default();
        documents.retain(|uri| !self.stores_document(uri));
        documents.extend(self.index.documents_by_id.get(id).into_iter().flatten());
        documents
    }

    /// Whether a document was added or retrieved under `uri` in this registry, and not one below it.
    fn stores_document(&self, uri: &Uri<String>) -> bool {
        self.index
            .resources
            .get(uri)
            .is_some_and(|resource| !resource.is_named_by_id())
    }

    /// The document stored under `uri` in this registry or one below it.
    fn stored_document(&self, uri: &Uri<String>) -> Option<ResourceRef<'_>> {
        match self.index.resources.get(uri) {
            Some(resource) if !resource.is_named_by_id() => resource.resolve(),
            _ => self.baseline?.stored_document(uri),
        }
    }

    /// Where the references to `uri` in this registry and those below it are.
    fn named_by(&self, uri: &Uri<String>) -> Option<NamedBy> {
        let named_by = self.index.named_uris.get(uri).cloned();
        let below = self.baseline.and_then(|baseline| baseline.named_by(uri));
        named_by
            .into_iter()
            .chain(below)
            .reduce(|here, below| here.and(&below))
    }

    /// Whether `uri` is the `$id` URI of the resource there, and not the URI it was added or
    /// retrieved under.
    #[doc(hidden)]
    #[must_use]
    pub fn is_named_by_id(&self, uri: &Uri<String>) -> bool {
        match self.index.resources.get(uri) {
            Some(resource) => resource.is_named_by_id(),
            None => self
                .baseline
                .is_some_and(|baseline| baseline.is_named_by_id(uri)),
        }
    }

    pub(crate) fn anchor(&self, uri: &Uri<String>, name: &str) -> Result<Anchor<'_>, Error> {
        if let Some(anchor) = self.anchor_exact(uri, name) {
            return Ok(anchor);
        }

        if let Some(resource) = self.resource_by_uri(uri) {
            if let Some(id) = self.id_of(uri, resource) {
                let canonical = uri::from_str(id)?;
                if let Some(anchor) = self.anchor_exact(&canonical, name) {
                    return Ok(anchor);
                }
            }
        }

        if name.contains('/') {
            Err(Error::invalid_anchor(name.to_string()))
        } else {
            Err(Error::no_such_anchor(name.to_string()))
        }
    }

    /// The URIs of the resources in this registry, without those only in one below it.
    pub(crate) fn local_uris(&self) -> impl Iterator<Item = &Arc<Uri<String>>> {
        self.index.resources.keys()
    }

    /// Whether `contents`, the root of a resource in `draft`, has `$recursiveAnchor: true`. An Open
    /// API document is not a schema, so it has none.
    pub(crate) fn has_recursive_anchor(&self, draft: Draft, contents: &Value) -> bool {
        // A custom meta-schema may build on Draft 2019-09, the only one with the keyword
        matches!(draft, Draft::Draft201909 | Draft::Unknown)
            && contents.get("$recursiveAnchor").and_then(Value::as_bool) == Some(true)
            && !self.is_openapi_document(contents)
    }

    /// Whether the root of the resource at `uri` has `$recursiveAnchor: true`.
    pub(crate) fn declares_recursive_anchor(&self, uri: &Uri<String>) -> bool {
        self.resource_by_uri(uri).is_some_and(|resource| {
            self.has_recursive_anchor(resource.draft(), resource.contents())
        })
    }

    /// Whether a resource has a `$dynamicAnchor` or `$recursiveAnchor: true`, so that where a
    /// reference leads can depend on the dynamic scope.
    #[doc(hidden)]
    #[must_use]
    pub fn has_dynamic_anchors(&self) -> bool {
        let mut has_anchor = self
            .index
            .resources
            .keys()
            .filter_map(|uri| self.resource_by_uri(uri))
            .any(|resource| {
                resource.contents().get("$recursiveAnchor") == Some(&Value::Bool(true))
            });
        for uri in self.index.anchors.keys() {
            self.for_each_dynamic_anchor(uri, |_| has_anchor = true);
        }
        has_anchor || self.baseline.is_some_and(Self::has_dynamic_anchors)
    }

    /// Visit the name of every `$dynamicAnchor` that [`Registry::anchor`] finds at `uri`.
    pub(crate) fn for_each_dynamic_anchor<'s>(
        &'s self,
        uri: &Uri<String>,
        mut visit: impl FnMut(&'s str),
    ) {
        let mut visit_dynamic = |name: &'s str| {
            if matches!(self.anchor(uri, name), Ok(Anchor::Dynamic { .. })) {
                visit(name);
            }
        };
        self.for_each_anchor_name(uri, &mut visit_dynamic);
        if let Some(resource) = self.resource_by_uri(uri) {
            // An `$id` equal to `uri` indexes no other anchors
            if let Some(Ok(canonical)) = self
                .id_of(uri, resource)
                .filter(|id| *id != uri.as_str())
                .map(uri::from_str)
            {
                self.for_each_anchor_name(&canonical, &mut visit_dynamic);
            }
        }
    }

    fn for_each_anchor_name<'s>(&'s self, uri: &Uri<String>, visit: &mut impl FnMut(&'s str)) {
        if let Some(entries) = self.index.anchors.get(uri) {
            for name in entries.keys() {
                visit(name);
            }
        }
        if let Some(baseline) = self.baseline_holding(uri) {
            baseline.for_each_anchor_name(uri, visit);
        }
    }

    fn local_anchor_by_uri(&self, uri: &Uri<String>, name: &str) -> Option<Anchor<'_>> {
        self.index
            .anchors
            .get(uri)
            .and_then(|entries| entries.get(name))
            .and_then(IndexedAnchor::resolve)
    }

    fn anchor_exact(&self, uri: &Uri<String>, name: &str) -> Option<Anchor<'_>> {
        self.local_anchor_by_uri(uri, name).or_else(|| {
            self.baseline_holding(uri)
                .and_then(|baseline| baseline.anchor_exact(uri, name))
        })
    }

    /// The registry this one extends, unless a resource added here replaces the one at `uri`.
    fn baseline_holding(&self, uri: &Uri<String>) -> Option<&'a Registry<'a>> {
        self.baseline
            .filter(|_| self.index.resources.get(uri).is_none())
    }
}
