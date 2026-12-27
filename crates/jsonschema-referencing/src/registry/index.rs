//! Lookup structures produced by the build pass.
use std::{num::NonZeroUsize, sync::Arc};

use crate::hash::{AHashMap, AHashSet};
use fluent_uri::Uri;

use serde_json::Value;

use crate::{
    anchor::Anchor, draft::Draft, pointer::ParsedPointer, small_map::SmallMap, Registry,
    ResourceRef,
};

use super::build::{schema_ptr, StoredResource};

/// The draft each custom meta-schema builds on, `None` when it cannot be found.
pub(super) type CustomDrafts = AHashMap<Uri<String>, Option<Draft>>;

/// Lookup tables mapping canonical URIs to resources and anchors.
#[derive(Debug, Clone, Default)]
pub(super) struct Index<'a> {
    pub(super) resources: SmallMap<Arc<Uri<String>>, IndexedResource<'a>>,
    pub(super) anchors: SmallMap<Arc<Uri<String>>, SmallMap<Box<str>, IndexedAnchor<'a>>>,
    /// For each subschema whose vocabularies its resource root does not decide, by address, the
    /// `$schema` above it they come from.
    pub(super) nested_dialects: AHashMap<NonZeroUsize, Arc<str>>,
    pub(super) custom_drafts: CustomDrafts,
    /// Open API documents, by address. Their roots are not schemas.
    pub(super) openapi_documents: AHashSet<NonZeroUsize>,
    /// For each URI of an Open API document, its base URI there.
    pub(super) openapi_bases: AHashMap<Arc<Uri<String>>, Arc<Uri<String>>>,
    /// The documents with each `$id`, by the URIs they are stored under. Without those whose `$id`
    /// is that URI.
    pub(super) documents_by_id: AHashMap<Arc<Uri<String>>, Vec<Arc<Uri<String>>>>,
    pub(super) named_uris: NamedUris,
}

/// The URIs that references name, without fragments. A reference to the base URI it is under names
/// none, as it leads to its own document (RFC 3986, 4.4).
pub(super) type NamedUris = AHashMap<Uri<String>, NamedBy>;

/// Where the references that name a URI are.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum NamedBy {
    /// All in the document stored under this URI.
    Document(Arc<Uri<String>>),
    Anywhere,
}

impl NamedBy {
    pub(super) fn and(self, other: &Self) -> Self {
        if self == *other {
            self
        } else {
            Self::Anywhere
        }
    }
}

/// Whether `contents` has a `$ref` that overrides the keywords beside it, as before Draft 2019-09.
/// Published schemas still reference anchors declared there, so such an anchor resolves unless
/// another schema has the same name.
fn is_beside_overriding_ref(contents: &Value, draft: Draft) -> bool {
    matches!(draft, Draft::Draft4 | Draft::Draft6 | Draft::Draft7) && contents.get("$ref").is_some()
}

/// What to do with the entries that already have the names of a schema being indexed.
#[derive(Clone, Copy)]
pub(super) enum Existing<'b> {
    Replace,
    /// Keep them, and those of the registry being extended. Only a reference leads to the schema,
    /// and keywords lead to the others.
    Keep(Option<&'b Registry<'b>>),
}

impl<'a> Index<'a> {
    pub(super) fn keeps_resource(&self, existing: Existing<'_>, uri: &Uri<String>) -> bool {
        match existing {
            Existing::Replace => false,
            Existing::Keep(baseline) => {
                self.resources.get(uri).is_some()
                    || baseline.is_some_and(|baseline| baseline.resource_by_uri(uri).is_some())
            }
        }
    }

    /// The registry being extended, when its anchors at `uri` stay.
    fn baseline_keeping_anchors<'b>(
        &self,
        existing: Existing<'b>,
        uri: &Uri<String>,
    ) -> Option<&'b Registry<'b>> {
        match existing {
            Existing::Replace => None,
            Existing::Keep(baseline) => baseline.filter(|_| self.resources.get(uri).is_none()),
        }
    }

    /// Register a document: its resource entry and the anchors on its root object.
    pub(super) fn register_document(
        &mut self,
        key: &Arc<Uri<String>>,
        document: &Arc<StoredResource<'a>>,
    ) {
        self.insert_document(key, document);
        if let Some(contents) = document.borrowed_contents() {
            self.register_borrowed_subresource(
                key,
                document.draft(),
                false,
                contents,
                Existing::Replace,
            );
        } else {
            let pointer = ParsedPointer::default();
            self.register_owned_subresource(
                key,
                document,
                &pointer,
                document.draft(),
                false,
                document.contents(),
                Existing::Replace,
            );
        }
    }

    /// Record that the document stored under `uri` has the `$id` `id`.
    pub(super) fn add_document_with_id(&mut self, id: Arc<Uri<String>>, uri: &Arc<Uri<String>>) {
        self.documents_by_id
            .entry(id)
            .or_default()
            .push(Arc::clone(uri));
    }

    fn insert_document(&mut self, key: &Arc<Uri<String>>, document: &Arc<StoredResource<'a>>) {
        let resource = match document.borrowed_contents() {
            Some(contents) => IndexedResource::Borrowed {
                resource: ResourceRef::new(contents, document.draft()),
                named_by_id: false,
            },
            None => IndexedResource::Owned {
                document: Arc::clone(document),
                pointer: ParsedPointer::default(),
                draft: document.draft(),
                named_by_id: false,
            },
        };
        self.resources.insert(Arc::clone(key), resource);
    }

    /// Register an Open API document based at `base_uri`: its resource entry only, since its
    /// root is not a schema.
    pub(super) fn register_openapi_document(
        &mut self,
        key: &Arc<Uri<String>>,
        document: &Arc<StoredResource<'a>>,
        base_uri: &Arc<Uri<String>>,
    ) {
        self.insert_document(key, document);
        self.openapi_bases
            .insert(Arc::clone(key), Arc::clone(base_uri));
        self.openapi_documents
            .insert(schema_ptr(document.contents()));
    }

    /// Register a subresource discovered during BFS traversal of a borrowed document.
    /// If `has_id` is true, the subresource is also registered as a resource entry.
    pub(super) fn register_borrowed_subresource(
        &mut self,
        key: &Arc<Uri<String>>,
        draft: Draft,
        has_id: bool,
        contents: &'a Value,
        existing: Existing<'_>,
    ) {
        if has_id && !self.is_anchor_in_known_resource(key, draft, contents) {
            self.resources.insert(
                Arc::clone(key),
                IndexedResource::Borrowed {
                    resource: ResourceRef::new(contents, draft),
                    named_by_id: true,
                },
            );
        }
        let baseline = self.baseline_keeping_anchors(existing, key);
        let anchors = self.anchors.get_or_insert_default(Arc::clone(key));
        for anchor in draft.anchors(contents) {
            let keeps = matches!(existing, Existing::Keep(_));
            if (keeps || is_beside_overriding_ref(contents, draft))
                && anchors.get(anchor.name()).is_some()
                || baseline
                    .is_some_and(|baseline| baseline.anchor_exact(key, anchor.name()).is_some())
            {
                continue;
            }
            anchors.insert(
                anchor.name().to_string().into_boxed_str(),
                IndexedAnchor::Borrowed(anchor),
            );
        }
    }

    /// Whether the identifier of `contents` is an anchor in another schema, the one at `key`.
    fn is_anchor_in_known_resource(
        &self,
        key: &Arc<Uri<String>>,
        draft: Draft,
        contents: &Value,
    ) -> bool {
        draft.has_anchor_in_id(contents) && self.resources.get(key).is_some()
    }

    /// Register a subresource discovered during BFS traversal of an owned document.
    /// If `has_id` is true, the subresource is also registered as a resource entry.
    pub(super) fn register_owned_subresource(
        &mut self,
        key: &Arc<Uri<String>>,
        document: &Arc<StoredResource<'a>>,
        pointer: &ParsedPointer,
        draft: Draft,
        has_id: bool,
        contents: &Value,
        existing: Existing<'_>,
    ) {
        if has_id && !self.is_anchor_in_known_resource(key, draft, contents) {
            self.resources.insert(
                Arc::clone(key),
                IndexedResource::Owned {
                    document: Arc::clone(document),
                    pointer: pointer.clone(),
                    draft,
                    named_by_id: true,
                },
            );
        }
        let baseline = self.baseline_keeping_anchors(existing, key);
        let anchors = self.anchors.get_or_insert_default(Arc::clone(key));
        for anchor in draft.anchors(contents) {
            let keeps = matches!(existing, Existing::Keep(_));
            if (keeps || is_beside_overriding_ref(contents, draft))
                && anchors.get(anchor.name()).is_some()
                || baseline
                    .is_some_and(|baseline| baseline.anchor_exact(key, anchor.name()).is_some())
            {
                continue;
            }
            let (name, kind) = match anchor {
                Anchor::Default { name, .. } => (name, AnchorKind::Default),
                Anchor::Dynamic { name, .. } => (name, AnchorKind::Dynamic),
            };
            let name = name.to_string().into_boxed_str();
            anchors.insert(
                name.clone(),
                IndexedAnchor::Owned {
                    document: Arc::clone(document),
                    pointer: pointer.clone(),
                    draft,
                    kind,
                    name,
                },
            );
        }
    }
}

/// A schema resource in the index: either borrowed from the caller or owned by the registry.
#[derive(Debug, Clone)]
pub(super) enum IndexedResource<'a> {
    Borrowed {
        resource: ResourceRef<'a>,
        named_by_id: bool,
    },
    Owned {
        document: Arc<StoredResource<'a>>,
        pointer: ParsedPointer,
        draft: Draft,
        named_by_id: bool,
    },
}

impl IndexedResource<'_> {
    #[inline]
    pub(super) fn resolve(&self) -> Option<ResourceRef<'_>> {
        match self {
            IndexedResource::Borrowed { resource, .. } => {
                Some(ResourceRef::new(resource.contents(), resource.draft()))
            }
            IndexedResource::Owned {
                document,
                pointer,
                draft,
                ..
            } => {
                let contents = pointer.lookup(document.contents())?;
                Some(ResourceRef::new(contents, *draft))
            }
        }
    }

    /// Whether the URI of this entry is the `$id` URI of the resource, and not the URI it was
    /// added or retrieved under.
    pub(super) fn is_named_by_id(&self) -> bool {
        match self {
            IndexedResource::Borrowed { named_by_id, .. }
            | IndexedResource::Owned { named_by_id, .. } => *named_by_id,
        }
    }
}

/// An anchor in the index: either borrowed from the caller or owned by the registry.
#[derive(Debug, Clone)]
pub(super) enum IndexedAnchor<'a> {
    Borrowed(Anchor<'a>),
    Owned {
        document: Arc<StoredResource<'a>>,
        pointer: ParsedPointer,
        draft: Draft,
        kind: AnchorKind,
        name: Box<str>,
    },
}

impl IndexedAnchor<'_> {
    #[inline]
    pub(super) fn resolve(&self) -> Option<Anchor<'_>> {
        match self {
            IndexedAnchor::Borrowed(anchor) => Some(match anchor {
                Anchor::Default { name, resource } => Anchor::Default {
                    name,
                    resource: ResourceRef::new(resource.contents(), resource.draft()),
                },
                Anchor::Dynamic { name, resource } => Anchor::Dynamic {
                    name,
                    resource: ResourceRef::new(resource.contents(), resource.draft()),
                },
            }),
            IndexedAnchor::Owned {
                document,
                pointer,
                draft,
                kind,
                name,
            } => {
                let contents = pointer.lookup(document.contents())?;
                let resource = ResourceRef::new(contents, *draft);
                Some(match kind {
                    AnchorKind::Default => Anchor::Default { name, resource },
                    AnchorKind::Dynamic => Anchor::Dynamic { name, resource },
                })
            }
        }
    }
}

/// Whether an anchor is a plain anchor (`$anchor`) or a dynamic anchor (`$dynamicAnchor`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum AnchorKind {
    Default,
    Dynamic,
}
