use std::{
    borrow::Cow,
    fmt,
    sync::{Arc, LazyLock},
};

use ahash::AHashMap;
use fluent_uri::Uri;
use jsonschema_value::{HoldsValues, NodeIdentity, SerdeJson};
use serde_json::Value;

use crate::{
    cache::{SharedUriCache, UriCache},
    meta,
    node::{identity, string_member, DocumentNode, NodeOf},
    uri,
    vocabularies::{self, VocabularySet},
    Anchor, DefaultRetriever, Draft, Error, Resolver, ResourceRef, Retrieve,
};

mod build;
use build::{KnownResources, ResourceStore, StoredResource};

mod index;
use index::{Index, IndexedAnchor, IndexedResource};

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
#[derive(Clone)]
pub struct Registry<'a, N = &'a Value> {
    baseline: Option<&'a Registry<'a>>,
    resolution_cache: SharedUriCache,
    known_resources: KnownResources,
    index: Index<N>,
    /// Whether this registry or one below it holds an Open API document.
    has_openapi_documents: bool,
}

impl<N> fmt::Debug for Registry<'_, N> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Registry")
            .field("has_baseline", &self.baseline.is_some())
            .field("known_resources", &self.known_resources)
            .finish_non_exhaustive()
    }
}

impl<'a> RegistryBuilder<'a> {
    fn new() -> Self {
        Self {
            baseline: None,
            pending: AHashMap::new(),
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
            pending: AHashMap::new(),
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
        let mut pending: AHashMap<Uri<String>, PendingResource<'b>> =
            self.pending.into_iter().collect();
        input::private::Sealed::insert_into(resource, &mut pending, parsed);
        Ok(RegistryBuilder {
            baseline: self.baseline,
            pending,
            references: self.references,
            retriever: self.retriever,
            #[cfg(feature = "retrieve-async")]
            async_retriever: self.async_retriever,
            draft: self.draft,
            skip_ignored_conditionals: self.skip_ignored_conditionals,
            retrieve_known_draft_meta_schemas: self.retrieve_known_draft_meta_schemas,
        })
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
        let mut builder = RegistryBuilder {
            baseline: self.baseline,
            pending: self.pending.into_iter().collect(),
            references: self.references,
            retriever: self.retriever,
            #[cfg(feature = "retrieve-async")]
            async_retriever: self.async_retriever,
            draft: self.draft,
            skip_ignored_conditionals: self.skip_ignored_conditionals,
            retrieve_known_draft_meta_schemas: self.retrieve_known_draft_meta_schemas,
        };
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
    /// `$schema` is not in the registry, or an Open API document and a different resource have
    /// one URI.
    pub fn prepare(self) -> Result<Registry<'a>, Error> {
        // When extending an existing registry, seed known resources from the baseline so the
        // retriever skips URIs already owned by the parent.
        let mut known_resources = self
            .baseline
            .map(|b| b.known_resources.clone())
            .unwrap_or_default();
        let mut documents = ResourceStore::new();
        let mut resolution_cache = UriCache::new();
        let (custom_metaschemas, index_data) = build::index_resources::<SerdeJson>(
            self.pending,
            [],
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
        build::validate_custom_metaschemas(&custom_metaschemas, &known_resources)?;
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

    #[cfg(feature = "retrieve-async")]
    /// Retrieve every external resource the added ones reference, asynchronously, and build
    /// the registry.
    ///
    /// # Errors
    ///
    /// Returns an error if a URI is invalid, a `$ref` target cannot be retrieved, a custom
    /// `$schema` is not in the registry, or an Open API document and a different resource have
    /// one URI.
    pub async fn async_prepare(self) -> Result<Registry<'a>, Error> {
        let retriever = self
            .async_retriever
            .unwrap_or_else(|| Arc::new(DefaultRetriever));
        let mut known_resources = self
            .baseline
            .map(|b| b.known_resources.clone())
            .unwrap_or_default();
        let mut documents = ResourceStore::new();
        let mut resolution_cache = UriCache::new();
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
        build::validate_custom_metaschemas(&custom_metaschemas, &known_resources)?;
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

impl<'a> RegistryBuilder<'a> {
    /// Build the registry with `documents`, held in another JSON representation, each at its URI.
    ///
    /// # Errors
    ///
    /// As [`RegistryBuilder::prepare`], and if a URI is invalid.
    pub fn prepare_with<J: HoldsValues>(
        self,
        documents: impl IntoIterator<Item = (impl AsRef<str>, NodeOf<'a, J>)>,
    ) -> Result<Registry<'a, NodeOf<'a, J>>, Error>
    where
        NodeOf<'a, J>: DocumentNode<Json = J>,
    {
        let roots = documents
            .into_iter()
            .map(|(uri, root)| Ok((uri::from_str(uri.as_ref().trim_end_matches('#'))?, root)))
            .collect::<Result<Vec<_>, Error>>()?;
        let mut known_resources = self
            .baseline
            .map(|b| b.known_resources.clone())
            .unwrap_or_default();
        let mut documents = ResourceStore::new();
        let mut resolution_cache = UriCache::new();
        let (custom_metaschemas, index_data) = build::index_resources::<J>(
            self.pending,
            roots,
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
        build::validate_custom_metaschemas(&custom_metaschemas, &known_resources)?;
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
        let mut documents = ResourceStore::with_capacity(schemas.len());
        let mut known_resources = KnownResources::with_capacity(schemas.len());

        for (uri, schema) in schemas {
            let parsed =
                uri::from_str(uri.trim_end_matches('#')).expect("meta-schema URI must be valid");
            let key = Arc::new(parsed);
            let draft = Draft::default().detect(schema);
            known_resources.insert((*key).clone());
            documents.insert(key, Arc::new(StoredResource::borrowed(*schema, draft)));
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
}

impl<'a, N: DocumentNode + 'a> Registry<'a, N> {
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
    pub fn resolver(&self, base_uri: Uri<String>) -> Resolver<'_, N> {
        Resolver::new(self, Arc::new(base_uri))
    }

    /// Returns the vocabulary set `draft` puts in effect for a schema with the given `contents`.
    ///
    /// A `$schema` naming a custom meta-schema is the one case where `contents` decides: its
    /// `$vocabulary` is read from the registry.
    #[must_use]
    // By value, as every entry point taking a node.
    #[allow(clippy::needless_pass_by_value)]
    pub fn find_vocabularies(&self, draft: Draft, contents: NodeOf<'_, N::Json>) -> VocabularySet {
        let declared = string_member::<N::Json>(&contents, "$schema");
        self.vocabularies_declared(draft, declared.as_deref())
    }

    /// The vocabulary set `draft` puts in effect under a `$schema` of `declared`.
    pub(crate) fn vocabularies_declared(
        &self,
        draft: Draft,
        declared: Option<&str>,
    ) -> VocabularySet {
        // Only a custom meta-schema declares vocabularies of its own; every other schema takes
        // them from `draft`, which the caller may have chosen over the `$schema` declaration.
        match declared.map_or(draft, Draft::from_schema_uri) {
            Draft::Unknown => {
                if let Some(specification) = declared {
                    if let Ok(mut uri) = uri::from_str(specification) {
                        uri.set_fragment(None);
                        if let Some(resource) = self.resource_by_uri(&uri) {
                            if let Ok(Some(vocabularies)) =
                                vocabularies::find::<N::Json>(&resource.contents())
                            {
                                return vocabularies;
                            }
                        }
                    }
                }
                Draft::Unknown.default_vocabularies()
            }
            _ => draft.default_vocabularies(),
        }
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

    /// The `$id` of `resource`, found under `uri`. An Open API document has its base URI there in
    /// its place, when that is another URI.
    #[inline]
    pub(crate) fn id_of<'s>(
        &'s self,
        uri: &Uri<String>,
        resource: &ResourceRef<'s, N::Json>,
    ) -> Option<Cow<'s, str>> {
        if self.has_openapi_documents {
            return self.id_among_openapi_documents(uri, resource);
        }
        resource.node_id()
    }

    #[cold]
    fn id_among_openapi_documents<'s>(
        &'s self,
        uri: &Uri<String>,
        resource: &ResourceRef<'s, N::Json>,
    ) -> Option<Cow<'s, str>> {
        if identity::<N::Json>(&resource.contents())
            .is_some_and(|contents| self.openapi_documents_contain(contents))
        {
            return self
                .openapi_base(uri)
                .filter(|base| *base != uri.as_str())
                .map(Cow::Borrowed);
        }
        resource.node_id()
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
    pub(crate) fn is_openapi_document(&self, contents: &NodeOf<'_, N::Json>) -> bool {
        self.has_openapi_documents
            && identity::<N::Json>(contents)
                .is_some_and(|contents| self.openapi_documents_contain(contents))
    }

    #[cold]
    fn openapi_documents_contain(&self, contents: NodeIdentity) -> bool {
        self.index.openapi_documents.contains(&contents)
            || self
                .baseline
                .is_some_and(|baseline| baseline.openapi_documents_contain(contents))
    }

    #[inline]
    /// The `$schema` above `contents` its vocabularies come from, when its resource root does not
    /// decide them.
    pub(crate) fn nested_dialect(&self, contents: NodeIdentity) -> Option<&str> {
        if !self.index.nested_dialects.is_empty() {
            if let Some(dialect) = self.index.nested_dialects.get(&contents) {
                return Some(dialect);
            }
        }
        self.baseline
            .and_then(|baseline| baseline.nested_dialect(contents))
    }

    pub(crate) fn resource_by_uri(&self, uri: &Uri<String>) -> Option<ResourceRef<'_, N::Json>> {
        self.index
            .resources
            .get(uri)
            .and_then(IndexedResource::resolve)
            .or_else(|| {
                let resource = self.baseline?.resource_by_uri(uri)?;
                Some(ResourceRef::from_node(
                    N::Json::value_node(resource.contents()),
                    resource.draft(),
                ))
            })
    }

    pub(crate) fn anchor(
        &self,
        uri: &Uri<String>,
        name: &str,
    ) -> Result<Anchor<'_, N::Json>, Error> {
        if let Some(anchor) = self.anchor_exact(uri, name) {
            return Ok(anchor);
        }

        if let Some(resource) = self.resource_by_uri(uri) {
            if let Some(id) = self.id_of(uri, &resource) {
                let canonical = uri::from_str(&id)?;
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
                .id_of(uri, &resource)
                .filter(|id| *id != uri.as_str())
                .map(|id| uri::from_str(&id))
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

    fn local_anchor_by_uri(&self, uri: &Uri<String>, name: &str) -> Option<Anchor<'_, N::Json>> {
        self.index
            .anchors
            .get(uri)
            .and_then(|entries| entries.get(name))
            .and_then(IndexedAnchor::resolve)
    }

    fn anchor_exact(&self, uri: &Uri<String>, name: &str) -> Option<Anchor<'_, N::Json>> {
        self.local_anchor_by_uri(uri, name).or_else(|| {
            let anchor = self.baseline_holding(uri)?.anchor_exact(uri, name)?;
            Some(match anchor {
                Anchor::Default { name, resource } => Anchor::Default {
                    name,
                    resource: ResourceRef::from_node(
                        N::Json::value_node(resource.contents()),
                        resource.draft(),
                    ),
                },
                Anchor::Dynamic { name, resource } => Anchor::Dynamic {
                    name,
                    resource: ResourceRef::from_node(
                        N::Json::value_node(resource.contents()),
                        resource.draft(),
                    ),
                },
            })
        })
    }

    /// The registry this one extends, unless a resource added here replaces the one at `uri`.
    fn baseline_holding(&self, uri: &Uri<String>) -> Option<&'a Registry<'a>> {
        self.baseline
            .filter(|_| self.index.resources.get(uri).is_none())
    }
}
