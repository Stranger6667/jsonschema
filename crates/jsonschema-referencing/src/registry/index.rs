//! Lookup structures produced by the build pass.
use std::sync::Arc;

use ahash::{AHashMap, AHashSet};
use fluent_uri::Uri;
use jsonschema_value::{HoldsValues, Json, NodeIdentity, SerdeJson};
use serde_json::Value;

use crate::{
    anchor::{self, Anchor, AnchorKind},
    draft::Draft,
    node::DocumentNode,
    pointer::ParsedPointer,
    small_map::SmallMap,
    ResourceRef,
};

use super::build::StoredResource;

type AnchorsByName<N> = SmallMap<Box<str>, IndexedAnchor<N>>;

/// Lookup tables mapping canonical URIs to resources and anchors.
#[derive(Clone)]
pub(super) struct Index<N> {
    pub(super) resources: SmallMap<Arc<Uri<String>>, IndexedResource<N>>,
    pub(super) anchors: SmallMap<Arc<Uri<String>>, AnchorsByName<N>>,
    /// For each subschema whose vocabularies its resource root does not decide, the `$schema`
    /// above it they come from.
    pub(super) nested_dialects: AHashMap<NodeIdentity, Arc<str>>,
    /// Open API documents. Their roots are not schemas.
    pub(super) openapi_documents: AHashSet<NodeIdentity>,
    /// For each URI of an Open API document, its base URI there.
    pub(super) openapi_bases: AHashMap<Arc<Uri<String>>, Arc<Uri<String>>>,
}

impl<N> Default for Index<N> {
    fn default() -> Self {
        Self {
            resources: SmallMap::default(),
            anchors: SmallMap::default(),
            nested_dialects: AHashMap::default(),
            openapi_documents: AHashSet::default(),
            openapi_bases: AHashMap::default(),
        }
    }
}

impl<N: Clone> Index<N> {
    /// Register a document: its resource entry and the anchors on its root object.
    pub(super) fn register_document<'a, J: HoldsValues + Json<Node<'a> = N>>(
        &mut self,
        key: &Arc<Uri<String>>,
        document: &Arc<StoredResource<N>>,
    ) {
        if let Some(value) = document.value() {
            let pointer = ParsedPointer::default();
            self.register_owned_subresource(key, document, &pointer, document.draft(), true, value);
        } else if let Some(contents) = document.borrowed_node() {
            self.register_borrowed_subresource::<J>(key, document.draft(), true, contents.clone());
        }
    }

    /// Register an Open API document based at `base_uri`: its resource entry only, since its
    /// root is not a schema.
    pub(super) fn register_openapi_document<'a, J: HoldsValues + Json<Node<'a> = N>>(
        &mut self,
        key: &Arc<Uri<String>>,
        document: &Arc<StoredResource<N>>,
        base_uri: &Arc<Uri<String>>,
    ) where
        N: 'a,
    {
        let resource = match document.borrowed_node() {
            Some(contents) => IndexedResource::Borrowed {
                contents: contents.clone(),
                draft: document.draft(),
            },
            None => IndexedResource::Owned {
                document: Arc::clone(document),
                pointer: ParsedPointer::default(),
                draft: document.draft(),
            },
        };
        self.resources.insert(Arc::clone(key), resource);
        self.openapi_bases
            .insert(Arc::clone(key), Arc::clone(base_uri));
        if let Some(root) = document.identity::<J>() {
            self.openapi_documents.insert(root);
        }
    }

    /// Register a subresource discovered during BFS traversal of a borrowed document.
    /// If `has_id` is true, the subresource is also registered as a resource entry.
    pub(super) fn register_borrowed_subresource<'a, J: Json<Node<'a> = N>>(
        &mut self,
        key: &Arc<Uri<String>>,
        draft: Draft,
        has_id: bool,
        contents: N,
    ) {
        let anchors = self.anchors.get_or_insert_default(Arc::clone(key));
        for (kind, name) in anchor::anchors::<J>(draft, &contents) {
            let name: Box<str> = name.into();
            anchors.insert(
                name.clone(),
                IndexedAnchor::Borrowed {
                    contents: contents.clone(),
                    draft,
                    kind,
                    name,
                },
            );
        }
        if has_id {
            self.resources.insert(
                Arc::clone(key),
                IndexedResource::Borrowed { contents, draft },
            );
        }
    }
}

impl<N> Index<N> {
    /// Register a subresource discovered during BFS traversal of an owned document.
    /// If `has_id` is true, the subresource is also registered as a resource entry.
    pub(super) fn register_owned_subresource(
        &mut self,
        key: &Arc<Uri<String>>,
        document: &Arc<StoredResource<N>>,
        pointer: &ParsedPointer,
        draft: Draft,
        has_id: bool,
        contents: &Value,
    ) {
        if has_id {
            self.resources.insert(
                Arc::clone(key),
                IndexedResource::Owned {
                    document: Arc::clone(document),
                    pointer: pointer.clone(),
                    draft,
                },
            );
        }
        let anchors = self.anchors.get_or_insert_default(Arc::clone(key));
        for (kind, name) in anchor::anchors::<SerdeJson>(draft, &contents) {
            let name: Box<str> = name.into();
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
#[derive(Clone)]
pub(super) enum IndexedResource<N> {
    Borrowed {
        contents: N,
        draft: Draft,
    },
    Owned {
        document: Arc<StoredResource<N>>,
        pointer: ParsedPointer,
        draft: Draft,
    },
}

impl<N> IndexedResource<N> {
    #[inline]
    pub(super) fn resolve<'r>(&'r self) -> Option<ResourceRef<'r, N::Json>>
    where
        N: DocumentNode + 'r,
    {
        match self {
            IndexedResource::Borrowed { contents, draft } => {
                Some(ResourceRef::from_node(contents.read(), *draft))
            }
            IndexedResource::Owned {
                document,
                pointer,
                draft,
            } => {
                let contents = pointer.lookup(document.value()?)?;
                Some(ResourceRef::from_node(
                    N::Json::value_node(contents),
                    *draft,
                ))
            }
        }
    }
}

/// An anchor in the index: either borrowed from the caller or owned by the registry.
#[derive(Clone)]
pub(super) enum IndexedAnchor<N> {
    Borrowed {
        contents: N,
        draft: Draft,
        kind: AnchorKind,
        name: Box<str>,
    },
    Owned {
        document: Arc<StoredResource<N>>,
        pointer: ParsedPointer,
        draft: Draft,
        kind: AnchorKind,
        name: Box<str>,
    },
}

impl<N> IndexedAnchor<N> {
    #[inline]
    pub(super) fn resolve<'r>(&'r self) -> Option<Anchor<'r, N::Json>>
    where
        N: DocumentNode + 'r,
    {
        match self {
            IndexedAnchor::Borrowed {
                contents,
                draft,
                kind,
                name,
            } => Some(Anchor::new(
                *kind,
                name,
                ResourceRef::from_node(contents.read(), *draft),
            )),
            IndexedAnchor::Owned {
                document,
                pointer,
                draft,
                kind,
                name,
            } => {
                let contents = pointer.lookup(document.value()?)?;
                Some(Anchor::new(
                    *kind,
                    name,
                    ResourceRef::from_node(N::Json::value_node(contents), *draft),
                ))
            }
        }
    }
}
