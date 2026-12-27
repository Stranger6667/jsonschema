//! Input normalization for resources entering the registry.
use std::sync::Arc;

use crate::hash::AHashMap;
use fluent_uri::Uri;
use serde_json::Value;

use crate::{spec::openapi, Resource, ResourceRef, Retrieve};

/// A resource waiting to enter the registry.
#[derive(Clone)]
pub(crate) enum PendingResource<'a> {
    Value(Value),
    ValueRef(&'a Value),
    SharedValue(Arc<Value>),
    Resource(Resource),
    ResourceRef(ResourceRef<'a>),
    OpenApi(OpenApi<Value>),
    OpenApiRef(OpenApi<&'a Value>),
    SharedOpenApi(OpenApi<Arc<Value>>),
}

pub(crate) mod private {
    use crate::hash::AHashMap;
    use fluent_uri::Uri;

    use super::PendingResource;

    pub(crate) trait Sealed<'a> {
        fn insert_into(
            self,
            pending: &mut AHashMap<Uri<String>, PendingResource<'a>>,
            uri: Uri<String>,
        );
    }
}

#[allow(private_bounds)]
pub trait IntoRegistryResource<'a>: private::Sealed<'a> {}

impl<'a, T> IntoRegistryResource<'a> for T where T: private::Sealed<'a> {}

impl<'a> private::Sealed<'a> for Resource {
    fn insert_into(
        self,
        pending: &mut AHashMap<Uri<String>, PendingResource<'a>>,
        uri: Uri<String>,
    ) {
        pending.insert(uri, PendingResource::Resource(self));
    }
}

impl<'a> private::Sealed<'a> for &'a Resource {
    fn insert_into(
        self,
        pending: &mut AHashMap<Uri<String>, PendingResource<'a>>,
        uri: Uri<String>,
    ) {
        pending.insert(
            uri,
            PendingResource::ResourceRef(ResourceRef::new(self.contents(), self.draft())),
        );
    }
}

impl<'a> private::Sealed<'a> for &'a Value {
    fn insert_into(
        self,
        pending: &mut AHashMap<Uri<String>, PendingResource<'a>>,
        uri: Uri<String>,
    ) {
        pending.insert(uri, PendingResource::ValueRef(self));
    }
}

impl<'a> private::Sealed<'a> for ResourceRef<'a> {
    fn insert_into(
        self,
        pending: &mut AHashMap<Uri<String>, PendingResource<'a>>,
        uri: Uri<String>,
    ) {
        pending.insert(uri, PendingResource::ResourceRef(self));
    }
}

impl<'a> private::Sealed<'a> for Value {
    fn insert_into(
        self,
        pending: &mut AHashMap<Uri<String>, PendingResource<'a>>,
        uri: Uri<String>,
    ) {
        pending.insert(uri, PendingResource::Value(self));
    }
}

impl<'a> private::Sealed<'a> for Arc<Value> {
    fn insert_into(
        self,
        pending: &mut AHashMap<Uri<String>, PendingResource<'a>>,
        uri: Uri<String>,
    ) {
        pending.insert(uri, PendingResource::SharedValue(self));
    }
}

/// An Open API document as a registry resource.
///
/// The document is not a schema itself: its Schema Objects are, so a reference to an `$id` or an
/// `$anchor` one of them declares resolves wherever the object is in the document. Schema Objects
/// are read as JSON Schema, which they are from Open API 3.1 on. From Open API 3.2 on,
/// `$self` is the base URI of the document, which is also registered under it. The URI
/// `$self` names held by a different resource of the registry is an error, and so is an `$id`
/// equal to a URI of the document other than its base URI. Two copies of a
/// document are different resources, so a document with one `$self` under several URIs is one
/// `&Value` or `Arc<Value>` added under each. Added under a URI its `$self` names, the document is
/// based at that URI.
///
/// ```
/// use referencing::{uri, OpenApi, Registry};
/// use serde_json::json;
///
/// let document = json!({
///     "openapi": "3.1.0",
///     "components": {
///         "schemas": {
///             "User": {"$anchor": "user", "type": "object"}
///         }
///     }
/// });
/// let registry = Registry::new()
///     .add("https://example.com/openapi.json", OpenApi::document(&document))?
///     .prepare()?;
/// let resolver = registry.resolver(uri::from_str("https://example.com/openapi.json")?);
/// assert_eq!(
///     resolver.lookup("#user")?.contents(),
///     &json!({"$anchor": "user", "type": "object"})
/// );
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// ```
#[derive(Debug, Clone)]
pub struct OpenApi<T> {
    document: T,
}

impl<T> OpenApi<T> {
    /// Wrap the contents of an Open API document.
    pub fn document(document: T) -> Self {
        Self { document }
    }

    pub(crate) fn into_inner(self) -> T {
        self.document
    }
}

impl OpenApi<&Value> {
    /// Whether the JSON Pointer `pointer` leads to a Schema Object of the document or into one.
    #[doc(hidden)]
    #[must_use]
    pub fn has_schema_object_at(&self, pointer: &str) -> bool {
        pointer
            .strip_prefix('/')
            .is_some_and(|pointer| openapi::enter_schema_object(self.document, pointer).is_some())
    }
}

impl<'a> OpenApi<&'a Value> {
    /// The Schema Objects of the document with their JSON Pointers, without the schemas nested in
    /// them.
    #[doc(hidden)]
    pub fn schema_objects(&self) -> impl Iterator<Item = (String, &'a Value)> {
        openapi::schema_objects::<String>(self.document)
            .into_iter()
            .map(|schema| (schema.location, schema.contents))
    }
}

impl<'a> private::Sealed<'a> for OpenApi<&'a Value> {
    fn insert_into(
        self,
        pending: &mut AHashMap<Uri<String>, PendingResource<'a>>,
        uri: Uri<String>,
    ) {
        pending.insert(uri, PendingResource::OpenApiRef(self));
    }
}

impl<'a> private::Sealed<'a> for OpenApi<Value> {
    fn insert_into(
        self,
        pending: &mut AHashMap<Uri<String>, PendingResource<'a>>,
        uri: Uri<String>,
    ) {
        pending.insert(uri, PendingResource::OpenApi(self));
    }
}

impl<'a> private::Sealed<'a> for OpenApi<Arc<Value>> {
    fn insert_into(
        self,
        pending: &mut AHashMap<Uri<String>, PendingResource<'a>>,
        uri: Uri<String>,
    ) {
        pending.insert(uri, PendingResource::SharedOpenApi(self));
    }
}

pub trait IntoRetriever {
    fn into_retriever(self) -> Arc<dyn Retrieve>;
}

impl<T: Retrieve + 'static> IntoRetriever for T {
    fn into_retriever(self) -> Arc<dyn Retrieve> {
        Arc::new(self)
    }
}

impl IntoRetriever for Arc<dyn Retrieve> {
    fn into_retriever(self) -> Arc<dyn Retrieve> {
        self
    }
}

#[cfg(feature = "retrieve-async")]
pub trait IntoAsyncRetriever {
    fn into_retriever(self) -> Arc<dyn crate::AsyncRetrieve>;
}

#[cfg(feature = "retrieve-async")]
impl<T: crate::AsyncRetrieve + 'static> IntoAsyncRetriever for T {
    fn into_retriever(self) -> Arc<dyn crate::AsyncRetrieve> {
        Arc::new(self)
    }
}

#[cfg(feature = "retrieve-async")]
impl IntoAsyncRetriever for Arc<dyn crate::AsyncRetrieve> {
    fn into_retriever(self) -> Arc<dyn crate::AsyncRetrieve> {
        self
    }
}
