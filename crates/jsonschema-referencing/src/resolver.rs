use core::fmt;
use std::{borrow::Cow, sync::Arc};

use fluent_uri::Uri;
use serde_json::Value;

use crate::{
    list::List, spec::openapi, uri, Anchor, Draft, Error, Registry, ResourceRef, VocabularySet,
};

/// A reference resolver.
///
/// Resolves references against the base URI and looks up the result in the registry.
#[derive(Clone)]
pub struct Resolver<'r> {
    pub(crate) registry: &'r Registry<'r>,
    base_uri: Arc<Uri<String>>,
    scopes: List<Uri<String>>,
}

impl PartialEq for Resolver<'_> {
    fn eq(&self, other: &Self) -> bool {
        self.base_uri == other.base_uri
    }
}
impl Eq for Resolver<'_> {}

impl fmt::Debug for Resolver<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Resolver")
            .field("base_uri", &self.base_uri.as_str())
            .field("scopes", &{
                let mut buf = String::from("[");
                let mut values = self.scopes.iter();
                if let Some(value) = values.next() {
                    buf.push_str(value.as_str());
                }
                for value in values {
                    buf.push_str(", ");
                    buf.push_str(value.as_str());
                }
                buf.push(']');
                buf
            })
            .finish()
    }
}

impl<'r> Resolver<'r> {
    #[inline]
    pub(crate) fn new(registry: &'r Registry<'r>, base_uri: Arc<Uri<String>>) -> Self {
        Self {
            registry,
            base_uri,
            scopes: List::new(),
        }
    }
    /// Returns the current base URI of this resolver.
    #[must_use]
    #[inline]
    pub fn base_uri(&self) -> Arc<Uri<String>> {
        self.base_uri.clone()
    }
    /// Resolve a reference to the resource it points to.
    ///
    /// # Errors
    ///
    /// If the reference cannot be resolved or is invalid.
    pub fn lookup(&self, reference: &str) -> Result<Resolved<'r>, Error> {
        let target = self.lookup_target(reference)?;
        Ok(self.enter(&target))
    }
    /// Enter the resource at `uri`, a base URI of some resolver, as a reference to it does.
    ///
    /// The base URI of a document that shares its `$id` with a different one does not tell where
    /// that `$id` leads as a reference.
    ///
    /// # Errors
    ///
    /// If there is no resource at `uri`.
    #[doc(hidden)]
    pub fn enter_resource(&self, uri: &Arc<Uri<String>>) -> Result<Resolved<'r>, Error> {
        let target = match uri.as_str().rsplit_once('#') {
            // A resolver can start at a URI with a fragment
            Some((_, anchor)) => {
                let mut document = (**uri).clone();
                document.set_fragment(None);
                self.target_in(Arc::new(document), anchor)?
            }
            None => self.target_in(Arc::clone(uri), "")?,
        };
        Ok(self.enter(&target))
    }
    /// Resolve a `$dynamicRef` to the resource it points to.
    ///
    /// A fragment naming a `$dynamicAnchor` resolves to the outermost resource with a
    /// `$dynamicAnchor` of that name, in the dynamic scope or at this resolver's base URI. When
    /// that resource is another one, the resource at the base URI joins the dynamic scope of the
    /// returned resolver if it declares a `$dynamicAnchor` that no resource in the scope declares.
    /// Any other reference resolves as [`Resolver::lookup`] does.
    ///
    /// # Errors
    ///
    /// If the reference cannot be resolved or is invalid.
    pub fn lookup_dynamic_ref(&self, reference: &str) -> Result<Resolved<'r>, Error> {
        let target = self.lookup_target(reference)?;
        self.enter_dynamic_ref(&target)
    }
    /// Resolve a reference to a target that [`Resolver::enter`] turns into what
    /// [`Resolver::lookup`] returns, and [`Resolver::enter_dynamic_ref`] into what
    /// [`Resolver::lookup_dynamic_ref`] returns.
    #[doc(hidden)]
    ///
    /// The target depends only on the base URI and the reference, not on the dynamic scope, so
    /// any resolver with this base URI can enter it.
    ///
    /// # Errors
    ///
    /// If the reference cannot be resolved or is invalid.
    pub fn lookup_target(&self, reference: &str) -> Result<Target<'r>, Error> {
        let (uri, fragment) = if let Some(reference) = reference.strip_prefix('#') {
            (self.base_uri.clone(), reference)
        } else {
            let (uri, fragment) = if let Some((uri, fragment)) = reference.rsplit_once('#') {
                (uri, fragment)
            } else {
                (reference, "")
            };
            let uri = self.registry.resolve_uri(&self.base_uri.borrow(), uri)?;
            (uri, fragment)
        };
        self.target_in(uri, fragment)
    }
    /// The target of `fragment` in the resource at `uri`.
    fn target_in(&self, uri: Arc<Uri<String>>, fragment: &str) -> Result<Target<'r>, Error> {
        let Some(retrieved) = self.registry.resource_by_uri(&uri) else {
            return Err(Error::unretrievable(
                uri.as_str(),
                "Retrieving external resources is not supported once the registry is populated"
                    .into(),
            ));
        };
        // Under its retrieval URI, a resource is based at its `$id`. Under its `$id` URI it already
        // is, and resolving a relative `$id` again would not lead back to the same resource.
        let uri = match self.registry.id_of(&uri, retrieved) {
            Some(id) => {
                let canonical = self.registry.resolve_uri(&uri.borrow(), id)?;
                if self
                    .registry
                    .resource_by_uri(&canonical)
                    .is_some_and(|resource| std::ptr::eq(resource.contents(), retrieved.contents()))
                {
                    canonical
                } else {
                    uri
                }
            }
            None => uri,
        };

        let fragment: &str = &with_decoded_leading_slash(fragment);
        if fragment.starts_with('/') {
            // One call of `ResourceRef::pointer` below, so that it stays inlined.
            let mut resolver = self.evolve(Arc::clone(&uri));
            let mut resource = retrieved;
            let mut pointer = fragment;
            let inside;
            let mut entered = false;
            if self.registry.is_openapi_document(retrieved.contents()) {
                if let Some(schema_object) =
                    enter_openapi_schema_object(retrieved, fragment, &resolver)?
                {
                    if schema_object.pointer.is_empty() {
                        return Ok(Target {
                            #[cfg(debug_assertions)]
                            origin: Arc::clone(&self.base_uri),
                            document: uri,
                            kind: TargetKind::Resolved {
                                contents: schema_object.schema.contents(),
                                base_uri: schema_object.resolver.base_uri,
                                draft: schema_object.schema.draft(),
                            },
                        });
                    }
                    resource = schema_object.schema;
                    resolver = schema_object.resolver;
                    inside = schema_object.pointer;
                    pointer = &inside;
                    entered = true;
                }
            }
            let resolved = resource.pointer(pointer, resolver).map_err(|error| {
                if entered {
                    error.with_pointer(fragment)
                } else {
                    error
                }
            })?;
            return Ok(Target {
                #[cfg(debug_assertions)]
                origin: Arc::clone(&self.base_uri),
                document: uri,
                kind: TargetKind::Resolved {
                    contents: resolved.contents,
                    base_uri: resolved.resolver.base_uri,
                    draft: resolved.draft,
                },
            });
        }

        if !fragment.is_empty() {
            let kind = match self.lookup_anchor(&uri, fragment)? {
                Anchor::Default { resource, .. } => TargetKind::Resolved {
                    contents: resource.contents(),
                    base_uri: Arc::clone(&uri),
                    draft: resource.draft(),
                },
                Anchor::Dynamic { name, resource } => TargetKind::DynamicAnchor { name, resource },
            };
            return Ok(Target {
                #[cfg(debug_assertions)]
                origin: Arc::clone(&self.base_uri),
                document: uri,
                kind,
            });
        }

        Ok(Target {
            #[cfg(debug_assertions)]
            origin: Arc::clone(&self.base_uri),
            kind: TargetKind::Resolved {
                contents: retrieved.contents(),
                base_uri: Arc::clone(&uri),
                draft: retrieved.draft(),
            },
            document: uri,
        })
    }
    /// Enter a target returned by [`Resolver::lookup_target`] on a resolver with this base URI.
    #[doc(hidden)]
    #[must_use]
    pub fn enter(&self, target: &Target<'r>) -> Resolved<'r> {
        #[cfg(debug_assertions)]
        assert_eq!(
            target.origin, self.base_uri,
            "a target is entered on a resolver with the base URI it was resolved from"
        );
        match &target.kind {
            TargetKind::Resolved {
                contents,
                base_uri,
                draft,
            } => {
                // A pointer that lands in an embedded resource also leaves the current one.
                let leaves = target.document != self.base_uri || *base_uri != target.document;
                let resolver = self.with_base_uri(Arc::clone(base_uri), leaves);
                Resolved::new(contents, resolver, *draft)
            }
            TargetKind::DynamicAnchor { resource, .. } => Resolved::new(
                resource.contents(),
                self.evolve(Arc::clone(&target.document)),
                resource.draft(),
            ),
        }
    }
    /// Enter a target as `$dynamicRef` does: a dynamic anchor resolves in this dynamic scope.
    #[doc(hidden)]
    ///
    /// # Errors
    ///
    /// If the target is a dynamic anchor that cannot be resolved in this dynamic scope.
    pub fn enter_dynamic_ref(&self, target: &Target<'r>) -> Result<Resolved<'r>, Error> {
        match &target.kind {
            TargetKind::Resolved { .. } => Ok(self.enter(target)),
            TargetKind::DynamicAnchor { name, resource } => {
                #[cfg(debug_assertions)]
                assert_eq!(
                    target.origin, self.base_uri,
                    "a target is entered on a resolver with the base URI it was resolved from"
                );
                crate::anchor::resolve_dynamic(name, *resource, &target.document, self)
            }
        }
    }
    /// Resolve a recursive reference.
    ///
    /// This method implements the recursive reference resolution algorithm
    /// as specified in JSON Schema Draft 2019-09.
    ///
    /// It resolves "#", and when that resource has `$recursiveAnchor: true`, lands on the
    /// outermost resource in the dynamic scope with `$recursiveAnchor: true` instead. Resources
    /// in between without it do not end the search.
    ///
    /// # Errors
    ///
    /// This method can return any error that [`Resolver::lookup`] can return.
    pub fn lookup_recursive_ref(&self) -> Result<Resolved<'r>, Error> {
        let mut resolved = self.lookup("#")?;
        if self.has_recursive_anchor(resolved.draft, resolved.contents) {
            for uri in self.scopes.iter_shared() {
                let next = self.enter_resource(uri)?;
                if self.has_recursive_anchor(next.draft, next.contents) {
                    resolved = next;
                }
            }
        }
        Ok(resolved)
    }

    /// Whether the base URI is that of a document in place of its `$id`, which is also the URI of a
    /// different document.
    #[doc(hidden)]
    #[must_use]
    pub fn has_shared_id(&self) -> bool {
        self.registry.has_shared_id(&self.base_uri)
    }

    /// Whether `contents` is an Open API document of the registry.
    #[doc(hidden)]
    #[must_use]
    pub fn is_openapi_document(&self, contents: &Value) -> bool {
        self.registry.is_openapi_document(contents)
    }

    /// Whether `contents`, the root of a resource in `draft`, has `$recursiveAnchor: true`. An Open
    /// API document is not a schema, so it has none.
    #[doc(hidden)]
    #[must_use]
    pub fn has_recursive_anchor(&self, draft: Draft, contents: &Value) -> bool {
        // A custom meta-schema may build on Draft 2019-09, the only one with the keyword
        matches!(draft, Draft::Draft201909 | Draft::Unknown)
            && contents.get("$recursiveAnchor").and_then(Value::as_bool) == Some(true)
            && !self.registry.is_openapi_document(contents)
    }

    #[inline]
    pub(crate) fn lookup_anchor<'a>(
        &self,
        uri: &'a Uri<String>,
        name: &'a str,
    ) -> Result<Anchor<'r>, Error> {
        self.registry.anchor(uri, name)
    }

    /// Create a resolver for a subresource.
    ///
    /// # Errors
    ///
    /// Returns an error if the resource id cannot be resolved against the base URI of this resolver.
    #[inline]
    pub fn in_subresource(&self, subresource: ResourceRef<'_>) -> Result<Self, Error> {
        if let Some(id) = subresource.id() {
            let base_uri = self.registry.enter_id(&self.base_uri, id)?;
            Ok(Resolver {
                registry: self.registry,
                base_uri,
                scopes: self.scopes.clone(),
            })
        } else {
            Ok(self.clone())
        }
    }
    /// The resolver for a subschema that evaluation descends into. A subschema whose `$id` names
    /// another resource starts it, and the resource it is embedded in joins the dynamic scope, as
    /// it does when a reference leaves it.
    #[doc(hidden)]
    ///
    /// # Errors
    ///
    /// Returns an error if the resource id cannot be resolved against the base URI of this resolver.
    pub fn descend_into(&self, subresource: ResourceRef<'_>) -> Result<Self, Error> {
        let Some(id) = subresource.id() else {
            return Ok(self.clone());
        };
        let base_uri = self.registry.enter_id(&self.base_uri, id)?;
        // `moved` pushes this resource onto an empty scope for a reference that stays in it.
        let scopes = if base_uri == self.base_uri
            || self.scopes.iter().next() == Some(self.base_uri.as_ref())
        {
            self.scopes.clone()
        } else {
            self.scopes.push_front(Arc::clone(&self.base_uri))
        };
        Ok(Resolver {
            registry: self.registry,
            base_uri,
            scopes,
        })
    }
    /// The resolver a `$ref` to this resolver's own resource enters; the resource joins an empty
    /// dynamic scope.
    #[doc(hidden)]
    #[must_use]
    pub fn in_dynamic_scope(&self) -> Self {
        self.evolve(Arc::clone(&self.base_uri))
    }
    /// The base URI of the resource found under `uri`: its `$id`, when the resource is there too.
    pub(crate) fn base_of(&self, uri: &Arc<Uri<String>>) -> Result<Arc<Uri<String>>, Error> {
        if let Some(resource) = self.registry.resource_by_uri(uri) {
            if let Some(id) = self.registry.id_of(uri, resource) {
                let canonical = self.registry.resolve_uri(&uri.borrow(), id)?;
                if self
                    .registry
                    .resource_by_uri(&canonical)
                    .is_some_and(|found| std::ptr::eq(found.contents(), resource.contents()))
                {
                    return Ok(canonical);
                }
            }
        }
        Ok(Arc::clone(uri))
    }
    /// The resolver for the target of a `$dynamicRef` in this resolver's resource, which landed in
    /// the resource at `landed`. Landing in another resource keeps this one in the dynamic scope,
    /// which matters only when it declares a `$dynamicAnchor` no resource in the scope declares.
    pub(crate) fn dynamic_ref_lands_in(&self, landed: Arc<Uri<String>>) -> Self {
        let leaves = landed != self.base_uri && self.adds_dynamic_anchors();
        self.with_base_uri(landed, leaves)
    }
    /// Whether the resource at the base URI declares a `$dynamicAnchor` no resource in the dynamic
    /// scope declares.
    fn adds_dynamic_anchors(&self) -> bool {
        let mut adds = false;
        self.registry
            .for_each_dynamic_anchor(&self.base_uri, |name| {
                adds = adds || !self.declares_dynamic_anchor(&self.scopes, name);
            });
        adds
    }
    /// Visit the name of every `$dynamicAnchor` a `$dynamicRef` finds in the resource at `uri`.
    #[doc(hidden)]
    pub fn for_each_dynamic_anchor(&self, uri: &Uri<String>, visit: impl FnMut(&'r str)) {
        self.registry.for_each_dynamic_anchor(uri, visit);
    }
    #[must_use]
    #[inline]
    pub fn dynamic_scope(&self) -> List<Uri<String>> {
        self.scopes.clone()
    }
    /// Whether every `$dynamicRef` and `$recursiveRef` resolves alike in the dynamic scope `outer`
    /// and in this one, also after both extend by the same resources; `false` unless this scope
    /// extends `outer`.
    ///
    /// A `$dynamicRef` resolves to the outermost resource in the scope with a `$dynamicAnchor` of
    /// its name, so the resources this scope adds change only names no resource in `outer`
    /// declares.
    #[doc(hidden)]
    #[must_use]
    pub fn binds_dynamic_anchors_like(&self, outer: &List<Uri<String>>) -> bool {
        let Some(mut added) = self.scopes.prefix_before(outer) else {
            return false;
        };
        self.binds_recursive_anchor_like(outer)
            && added.all(|uri| {
                outer.iter().any(|resource| resource == uri) || {
                    let mut declared = true;
                    self.registry.for_each_dynamic_anchor(uri, |name| {
                        declared = declared && self.declares_dynamic_anchor(outer, name);
                    });
                    declared
                }
            })
    }
    /// Whether `$recursiveRef` resolves alike in `outer` and in this scope, which extends it.
    ///
    /// It resolves to the outermost resource with `$recursiveAnchor: true`. The current resource
    /// is the next to join both scopes.
    fn binds_recursive_anchor_like(&self, outer: &List<Uri<String>>) -> bool {
        let has_anchor = |uri: &&Uri<String>| {
            self.registry.resource_by_uri(uri).is_some_and(|resource| {
                self.has_recursive_anchor(resource.draft(), resource.contents())
            })
        };
        self.scopes
            .prefix_before(outer)
            .and_then(|added| added.filter(has_anchor).last())
            .is_none_or(|outermost| {
                *outermost == *self.base_uri || outer.iter().any(|uri| has_anchor(&uri))
            })
    }
    /// Whether a resource in `scope` declares a `$dynamicAnchor` called `name`.
    fn declares_dynamic_anchor(&self, scope: &List<Uri<String>>, name: &str) -> bool {
        scope
            .iter()
            .any(|uri| matches!(self.registry.anchor(uri, name), Ok(Anchor::Dynamic { .. })))
    }
    #[inline]
    fn evolve(&self, base_uri: Arc<Uri<String>>) -> Resolver<'r> {
        let leaves = base_uri != self.base_uri;
        self.with_base_uri(base_uri, leaves)
    }
    /// This resolver based at `base_uri`; the current resource joins the dynamic scope when the
    /// scope is empty or `leaves` is set.
    #[inline]
    fn with_base_uri(&self, base_uri: Arc<Uri<String>>, leaves: bool) -> Resolver<'r> {
        if !self.base_uri.as_str().is_empty() && (self.scopes.is_empty() || leaves) {
            Resolver {
                registry: self.registry,
                base_uri,
                scopes: self.scopes.push_front(self.base_uri.clone()),
            }
        } else {
            Resolver {
                registry: self.registry,
                base_uri,
                scopes: self.scopes.clone(),
            }
        }
    }
    /// The draft of `schema`, which a schema in `draft` encloses. A custom meta-schema stands for
    /// the draft it builds on.
    #[doc(hidden)]
    #[must_use]
    #[inline]
    pub fn detect_draft(&self, draft: Draft, schema: &Value) -> Draft {
        self.registry.detect_draft(draft, schema)
    }
    /// Resolve a reference against a base.
    ///
    /// # Errors
    ///
    /// If the reference is invalid.
    #[inline]
    pub fn resolve_uri(&self, base: &Uri<&str>, uri: &str) -> Result<Arc<Uri<String>>, Error> {
        self.registry.resolve_uri(base, uri)
    }

    /// The vocabularies of [`dialect`](Self::dialect), or those of `draft` without one.
    #[must_use]
    pub fn find_vocabularies(&self, draft: Draft, contents: &Value) -> VocabularySet {
        self.registry
            .vocabularies_declared(draft, self.dialect(contents))
    }

    /// Whether some subschema takes its [`dialect`](Self::dialect) from a `$schema` that its resource
    /// root does not decide.
    #[inline]
    #[must_use]
    pub fn has_nested_dialects(&self) -> bool {
        self.registry.has_nested_dialects()
    }

    /// The `$schema` that `contents` declares; otherwise the `$schema` above it that its resource
    /// root does not decide, or that of the containing resource root (the resolver's base URI), so
    /// a subschema without `$schema` inherits it.
    #[must_use]
    pub fn dialect<'a>(&'a self, contents: &'a Value) -> Option<&'a str> {
        if let Some(declared) = contents.get("$schema") {
            return declared.as_str();
        }
        if let Some(declared) = self.registry.nested_dialect(contents) {
            return Some(declared);
        }
        // An Open API document is not a schema, so it declares no `$schema`.
        self.registry
            .resource_by_uri(self.base_uri.as_ref())
            .filter(|resource| !self.registry.is_openapi_document(resource.contents()))?
            .contents()
            .get("$schema")?
            .as_str()
    }
}

/// `fragment` with a percent-encoded leading `/` decoded, so that it reads as the JSON Pointer it is.
/// The rest stays encoded: the pointer is decoded as a whole when followed.
fn with_decoded_leading_slash(fragment: &str) -> Cow<'_, str> {
    if !fragment.starts_with('/') && uri::is_pointer_fragment(fragment) {
        Cow::Owned(format!("/{}", &fragment[3..]))
    } else {
        Cow::Borrowed(fragment)
    }
}

/// A JSON Pointer into an Open API document, split at the Schema Object on its way.
struct PointerInSchemaObject<'r, 'f> {
    schema: ResourceRef<'r>,
    /// Based at the Schema Object.
    resolver: Resolver<'r>,
    /// The pointer inside the Schema Object, as a URI fragment. Empty at its root.
    pointer: Cow<'f, str>,
}

/// Split `fragment`, a JSON Pointer into an Open API document, at the Schema Object on its way.
/// The Schema Object is a schema, while the objects around it are not.
#[cold]
fn enter_openapi_schema_object<'r, 'f>(
    document: ResourceRef<'r>,
    fragment: &'f str,
    resolver: &Resolver<'r>,
) -> Result<Option<PointerInSchemaObject<'r, 'f>>, Error> {
    let decoded = percent_encoding::percent_decode_str(&fragment[1..])
        .decode_utf8()
        .map_err(|error| Error::invalid_percent_encoding(fragment, error))?;
    let Some(entered) = openapi::enter_schema_object(document.contents(), &decoded) else {
        return Ok(None);
    };
    let draft = openapi::schema_draft(document.draft(), entered.contents);
    let schema = ResourceRef::new(entered.contents, draft);
    // A call of `Resolver::in_subresource` here would stop its inlining at its other call site.
    let base_uri = match schema.id() {
        Some(id) => resolver
            .registry
            .resolve_uri(&resolver.base_uri.borrow(), id)?,
        None => Arc::clone(&resolver.base_uri),
    };
    Ok(Some(PointerInSchemaObject {
        schema,
        resolver: Resolver {
            registry: resolver.registry,
            base_uri,
            scopes: resolver.scopes.clone(),
        },
        pointer: match (entered.rest, &decoded) {
            (None, _) => Cow::Borrowed(""),
            // Nothing was decoded, so the rest is the end of the fragment.
            (Some(rest), Cow::Borrowed(_)) => {
                Cow::Borrowed(&fragment[fragment.len() - rest.len() - 1..])
            }
            (Some(rest), Cow::Owned(_)) => Cow::Owned(format!("/{}", rest.replace('%', "%25"))),
        },
    }))
}

/// A reference resolved by [`Resolver::lookup_target`], before entering the dynamic scope.
#[doc(hidden)]
#[derive(Debug, Clone)]
pub struct Target<'r> {
    /// The base URI the reference was resolved from.
    #[cfg(debug_assertions)]
    origin: Arc<Uri<String>>,
    /// The document the reference names.
    document: Arc<Uri<String>>,
    kind: TargetKind<'r>,
}

impl Target<'_> {
    /// The document the reference names, before a JSON Pointer fragment enters any resource
    /// embedded in it.
    #[must_use]
    pub fn document(&self) -> &Arc<Uri<String>> {
        &self.document
    }
}

#[derive(Debug, Clone)]
enum TargetKind<'r> {
    Resolved {
        contents: &'r Value,
        base_uri: Arc<Uri<String>>,
        draft: Draft,
    },
    /// `$dynamicRef` resolves it in the dynamic scope it is entered in.
    DynamicAnchor {
        name: &'r str,
        resource: ResourceRef<'r>,
    },
}

/// A reference resolved to its contents by a [`Resolver`].
#[derive(Debug)]
pub struct Resolved<'r> {
    /// The contents of the resolved reference.
    contents: &'r Value,
    /// Resolver for references inside `contents`.
    resolver: Resolver<'r>,
    draft: Draft,
}

impl<'r> Resolved<'r> {
    pub(crate) fn new(contents: &'r Value, resolver: Resolver<'r>, draft: Draft) -> Self {
        Self {
            contents,
            resolver,
            draft,
        }
    }
    /// Resolved contents.
    #[must_use]
    pub fn contents(&self) -> &'r Value {
        self.contents
    }
    /// Resolver for references inside the resolved contents.
    #[must_use]
    pub fn resolver(&self) -> &Resolver<'r> {
        &self.resolver
    }
    #[must_use]
    pub fn into_inner(self) -> (&'r Value, Resolver<'r>, Draft) {
        (self.contents, self.resolver, self.draft)
    }
}
