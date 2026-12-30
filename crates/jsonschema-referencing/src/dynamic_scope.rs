//! What a schema observes of the dynamic scope it is entered in.
use std::{
    cell::{OnceCell, RefCell},
    collections::VecDeque,
    rc::Rc,
    sync::Arc,
};

use fluent_uri::Uri;
use serde_json::Value;

use crate::{
    hash::{AHashMap, AHashSet},
    list::List,
    registry::Registry,
    resolver::TargetKind,
    Draft, Resolver, ResourceRef,
};

/// Where the dynamic scope leads the `$dynamicRef`s and `$recursiveRef`s that a resource reaches.
///
/// For one resource and one [`DynamicScopes`], every reference leads to the same schemas under equal
/// bindings. Under the default ones they lead where they do in an empty dynamic scope.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub struct DynamicBindings(u32);

/// A name in an [`Analysis`].
type NameId = u32;
/// A resource in an [`Analysis`].
type ResourceId = u32;

/// `$recursiveAnchor: true`, which has no name. `$recursiveRef` looks it up.
const RECURSIVE_ANCHOR: NameId = 0;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
struct Binding {
    name: NameId,
    /// The outermost resource of the dynamic scope with the anchor.
    resource: ResourceId,
}

/// The [`DynamicBindings`] of the dynamic scopes one registry is read under.
#[derive(Default)]
pub struct DynamicScopes<'r> {
    /// Built once a dynamic scope holds an anchor.
    analysis: OnceCell<Analysis<'r>>,
    /// Whether a resource of each dynamic scope has a dynamic anchor.
    has_anchors: RefCell<AHashMap<List<Uri<String>>, bool>>,
    /// Where each dynamic scope leads the names that more than one resource declares, by name.
    bound: RefCell<AHashMap<List<Uri<String>>, SharedBindings>>,
    observed: RefCell<AHashMap<Observer, DynamicBindings>>,
    /// The last one asked for. Subschemas of one resource ask for the same.
    last: RefCell<Option<(Observer, DynamicBindings)>>,
    interned: RefCell<Interned>,
}

type SharedBindings = Rc<[Binding]>;

/// A resource entered in a dynamic scope.
#[derive(Clone, PartialEq, Eq, Hash)]
struct Observer {
    base_uri: Arc<Uri<String>>,
    scope: List<Uri<String>>,
}

impl Observer {
    fn is_at(&self, resolver: &Resolver<'_>) -> bool {
        self.base_uri == resolver.base_uri && self.scope == *resolver.scopes()
    }
}

#[derive(Default)]
struct Interned {
    numbers: AHashMap<SharedBindings, DynamicBindings>,
    /// By [`DynamicBindings`], from 1.
    bindings: Vec<SharedBindings>,
}

impl<'r> DynamicScopes<'r> {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// What the resource `resolver` is based at observes of the dynamic scope of `resolver`.
    ///
    /// Every resolver passed here has the same registry.
    #[must_use]
    pub fn bindings(&self, resolver: &Resolver<'r>) -> DynamicBindings {
        // The anchors of a resource itself count in every scope
        if resolver.scopes().holds_only(&resolver.base_uri) {
            return DynamicBindings::default();
        }
        if let Some((observer, bindings)) = &*self.last.borrow() {
            if observer.is_at(resolver) {
                return *bindings;
            }
        }
        let observer = Observer {
            base_uri: resolver.base_uri(),
            scope: resolver.scopes().clone(),
        };
        let bindings = self.observe(&observer, resolver);
        *self.last.borrow_mut() = Some((observer, bindings));
        bindings
    }

    fn observe(&self, observer: &Observer, resolver: &Resolver<'r>) -> DynamicBindings {
        if !self.has_anchors(resolver) {
            return DynamicBindings::default();
        }
        if let Some(bindings) = self.observed.borrow().get(observer) {
            return *bindings;
        }
        let analysis = self
            .analysis
            .get_or_init(|| Analysis::new(resolver.registry, resolver));
        let base = analysis.resource_at(&observer.base_uri);
        let observed: Vec<Binding> = self
            .bound(analysis, &observer.scope)
            .iter()
            .filter(|binding| base.is_none_or(|base| base.observes(**binding)))
            .copied()
            .collect();
        let bindings = self.interned.borrow_mut().number(observed);
        self.observed
            .borrow_mut()
            .insert(observer.clone(), bindings);
        bindings
    }

    /// The name of each anchor in `bindings`, `None` for `$recursiveAnchor`, and the URI of the
    /// resource it leads to.
    #[must_use]
    pub fn resources(&self, bindings: DynamicBindings) -> Vec<(Option<&'r str>, Arc<Uri<String>>)> {
        let interned = self.interned.borrow();
        self.analysis
            .get()
            .zip((bindings.0 as usize).checked_sub(1))
            .into_iter()
            .flat_map(|(analysis, index)| {
                interned.bindings[index]
                    .iter()
                    .map(move |binding| (analysis, binding))
            })
            .map(|(analysis, binding)| {
                (
                    analysis.names[binding.name as usize],
                    Arc::clone(&analysis.resources[binding.resource as usize].uri),
                )
            })
            .collect()
    }

    fn has_anchors(&self, resolver: &Resolver<'r>) -> bool {
        let mut without_anchors = Vec::new();
        let mut current = resolver.scopes().clone();
        let has_anchors = loop {
            if let Some(has_anchors) = self.has_anchors.borrow().get(&current) {
                break *has_anchors;
            }
            let Some((uri, outer)) = current.split_first() else {
                break false;
            };
            let mut declares = resolver.registry.declares_recursive_anchor(uri);
            resolver
                .registry
                .for_each_dynamic_anchor(uri, |_| declares = true);
            if declares {
                break true;
            }
            without_anchors.push(std::mem::replace(&mut current, outer));
        };
        // Looking at one resource is as cheap as finding the answer
        if without_anchors.len() > 1 {
            let mut known = self.has_anchors.borrow_mut();
            known.extend(
                without_anchors
                    .into_iter()
                    .map(|scope| (scope, has_anchors)),
            );
        }
        has_anchors
    }

    fn bound(&self, analysis: &Analysis<'r>, scope: &List<Uri<String>>) -> SharedBindings {
        let mut known = self.bound.borrow_mut();
        let mut inner = Vec::new();
        let mut current = scope.clone();
        let mut bound: SharedBindings = loop {
            if let Some(bound) = known.get(&current) {
                break Rc::clone(bound);
            }
            let Some((uri, outer)) = current.split_first() else {
                break Rc::from([]);
            };
            inner.push((Arc::clone(uri), std::mem::replace(&mut current, outer)));
        };
        // Outermost first, and the outermost resource with an anchor is the one it leads to
        for (uri, scope) in inner.into_iter().rev() {
            let added = analysis.added_bindings(&uri, &bound);
            if !added.is_empty() {
                let mut extended: Vec<Binding> = bound.iter().copied().chain(added).collect();
                extended.sort_unstable_by_key(|binding| binding.name);
                bound = Rc::from(extended);
            }
            known.insert(scope, Rc::clone(&bound));
        }
        bound
    }
}

impl Interned {
    fn number(&mut self, bindings: Vec<Binding>) -> DynamicBindings {
        if bindings.is_empty() {
            return DynamicBindings::default();
        }
        let bindings: SharedBindings = Rc::from(bindings);
        if let Some(number) = self.numbers.get(&bindings) {
            return *number;
        }
        self.bindings.push(Rc::clone(&bindings));
        let number = DynamicBindings(to_u32(self.bindings.len()));
        self.numbers.insert(bindings, number);
        number
    }
}

/// Which dynamic anchors the references of each resource can look up.
struct Analysis<'r> {
    names: Vec<Option<&'r str>>,
    resources: Vec<Resource>,
    by_uri: AHashMap<Arc<Uri<String>>, ResourceId>,
}

struct Resource {
    uri: Arc<Uri<String>>,
    /// The same resource under its `$id`.
    canonical: ResourceId,
    /// The anchors it declares, of those that some reference looks up and another resource
    /// declares too.
    declares: Vec<NameId>,
    /// The anchors that its references and those they lead to look up, sorted.
    looks_up: LookedUp,
}

impl Resource {
    /// Whether `binding` changes where a reference that this resource reaches leads. Its own anchors
    /// count in every scope, so a binding to it is the same as none.
    fn observes(&self, binding: Binding) -> bool {
        binding.resource != self.canonical
            && match &self.looks_up {
                LookedUp::Names(names) => names.binary_search(&binding.name).is_ok(),
                LookedUp::Any => true,
            }
    }
}

enum LookedUp {
    Names(Vec<NameId>),
    /// Not known, so every name.
    Any,
}

impl<'r> Analysis<'r> {
    fn new(registry: &'r Registry<'r>, start: &Resolver<'r>) -> Self {
        let mut walk = Walk::new(registry);
        for uri in registry.local_uris() {
            walk.resource(uri);
        }
        walk.resource(&start.base_uri());
        for uri in start.scopes().iter_shared() {
            walk.resource(uri);
        }
        while let Some(resource) = walk.pending.pop_front() {
            walk.enter(resource);
        }
        walk.finish()
    }

    fn resource_at(&self, uri: &Uri<String>) -> Option<&Resource> {
        self.by_uri
            .get(uri)
            .map(|resource| &self.resources[*resource as usize])
    }

    /// The bindings of the anchors at `uri` that are not among `bound`.
    fn added_bindings(&self, uri: &Uri<String>, bound: &[Binding]) -> Vec<Binding> {
        let resource = self
            .resource_at(uri)
            .expect("the resources of a dynamic scope are in its registry");
        resource
            .declares
            .iter()
            .filter(|name| {
                bound
                    .binary_search_by_key(name, |binding| &binding.name)
                    .is_err()
            })
            .map(|name| Binding {
                name: *name,
                resource: resource.canonical,
            })
            .collect()
    }
}

/// The walk over every schema of every resource that builds an [`Analysis`].
struct Walk<'r> {
    registry: &'r Registry<'r>,
    names: Vec<Option<&'r str>>,
    by_name: AHashMap<&'r str, NameId>,
    resources: Vec<WalkedResource>,
    by_uri: AHashMap<Arc<Uri<String>>, ResourceId>,
    pending: VecDeque<ResourceId>,
}

struct WalkedResource {
    uri: Arc<Uri<String>>,
    /// The resources its references name or that are embedded in it.
    leads_to: Vec<ResourceId>,
    /// The anchors its own references look up.
    looks_up: Vec<NameId>,
    /// Where some of its references lead is not known.
    is_unknown: bool,
}

/// How a value is reached from the root of its resource.
struct Visit<'r> {
    value: &'r Value,
    draft: Draft,
}

impl<'r> Walk<'r> {
    fn new(registry: &'r Registry<'r>) -> Self {
        Walk {
            registry,
            names: vec![None],
            by_name: AHashMap::default(),
            resources: Vec::new(),
            by_uri: AHashMap::default(),
            pending: VecDeque::new(),
        }
    }

    fn resource(&mut self, uri: &Arc<Uri<String>>) -> ResourceId {
        if let Some(resource) = self.by_uri.get(uri) {
            return *resource;
        }
        let resource = to_u32(self.resources.len());
        self.resources.push(WalkedResource {
            uri: Arc::clone(uri),
            leads_to: Vec::new(),
            looks_up: Vec::new(),
            is_unknown: false,
        });
        self.by_uri.insert(Arc::clone(uri), resource);
        self.pending.push_back(resource);
        resource
    }

    fn name(&mut self, name: &'r str) -> NameId {
        *self.by_name.entry(name).or_insert_with(|| {
            self.names.push(Some(name));
            to_u32(self.names.len() - 1)
        })
    }

    fn enter(&mut self, resource: ResourceId) {
        let uri = Arc::clone(&self.resources[resource as usize].uri);
        let Some(found) = self.registry.resource_by_uri(&uri) else {
            self.resources[resource as usize].is_unknown = true;
            return;
        };
        let root = found.contents();
        let resolver = Resolver::new(self.registry, uri);
        // Values that evaluation reads as schemas, by address
        let mut schemas = AHashSet::default();
        if !self.registry.is_openapi_document(root) {
            schemas.insert(address(root));
        }
        let mut pending = vec![Visit {
            value: root,
            draft: found.draft(),
        }];
        while let Some(Visit { value, draft }) = pending.pop() {
            match value {
                Value::Array(items) => {
                    pending.extend(items.iter().map(|value| Visit { value, draft }));
                }
                Value::Object(object) => {
                    let is_schema = schemas.contains(&address(value));
                    let draft = resolver.detect_draft(draft, value);
                    if self.leaves(resource, &resolver, value, draft, is_schema, root) {
                        continue;
                    }
                    if is_schema {
                        schemas.extend(draft.subresources_of(value).map(address));
                    }
                    for (key, value) in object {
                        match (key.as_str(), value) {
                            ("$ref", Value::String(reference)) => {
                                self.reference(resource, &resolver, reference, false);
                            }
                            ("$dynamicRef", Value::String(reference)) => {
                                self.reference(resource, &resolver, reference, true);
                            }
                            ("$recursiveRef", Value::String(_)) => {
                                self.look_up(resource, RECURSIVE_ANCHOR);
                            }
                            (_, Value::Array(_) | Value::Object(_)) => {
                                pending.push(Visit { value, draft });
                            }
                            _ => {}
                        }
                    }
                }
                _ => {}
            }
        }
    }

    /// Whether the `$id` of `value` starts another resource than `resource`, which holds it.
    fn leaves(
        &mut self,
        resource: ResourceId,
        resolver: &Resolver<'r>,
        value: &'r Value,
        draft: Draft,
        is_schema: bool,
        root: &Value,
    ) -> bool {
        // An Open API document is not a schema, so its root has no `$id`
        if !is_schema && std::ptr::eq(value, root) {
            return false;
        }
        let Some(id) = ResourceRef::new(value, draft).id() else {
            return false;
        };
        let Ok(uri) = self.registry.enter_id(&resolver.base_uri(), id) else {
            self.resources[resource as usize].is_unknown = true;
            return true;
        };
        if uri == resolver.base_uri() {
            return false;
        }
        let is_registered = self
            .registry
            .resource_by_uri(&uri)
            .is_some_and(|registered| std::ptr::eq(registered.contents(), value));
        let embedded = self.resource(&uri);
        self.resources[resource as usize].leads_to.push(embedded);
        // References can enter a value outside of the keywords that hold schemas both with and
        // without its `$id`, and the URI of an `$id` that is not registered can name another schema
        if !is_schema || !is_registered {
            self.resources[embedded as usize].is_unknown = true;
        }
        true
    }

    fn reference(
        &mut self,
        resource: ResourceId,
        resolver: &Resolver<'r>,
        reference: &str,
        is_dynamic: bool,
    ) {
        // Building a schema with a reference that leads nowhere fails
        let Ok(target) = resolver.lookup_target(reference) else {
            return;
        };
        let document = self.resource(target.document());
        self.resources[resource as usize].leads_to.push(document);
        match target.kind() {
            TargetKind::Resolved { base_uri, .. } => {
                let base = self.resource(base_uri);
                self.resources[resource as usize].leads_to.push(base);
            }
            TargetKind::DynamicAnchor { name, .. } if is_dynamic => {
                let name = self.name(name);
                self.look_up(resource, name);
            }
            TargetKind::DynamicAnchor { .. } => {}
        }
    }

    fn look_up(&mut self, resource: ResourceId, name: NameId) {
        self.resources[resource as usize].looks_up.push(name);
    }

    fn finish(self) -> Analysis<'r> {
        let canonical: Vec<ResourceId> = (0..)
            .zip(&self.resources)
            .map(|(resource, walked)| {
                Resolver::new(self.registry, Arc::clone(&walked.uri))
                    .base_of(&walked.uri)
                    .ok()
                    .and_then(|uri| self.by_uri.get(&uri).copied())
                    .unwrap_or(resource)
            })
            .collect();
        let mut declares: Vec<Vec<NameId>> = Vec::with_capacity(self.resources.len());
        // The first resource with each anchor, and whether another one has it
        let mut declared_by: Vec<(Option<ResourceId>, bool)> =
            vec![(None, false); self.names.len()];
        for (walked, canonical) in self.resources.iter().zip(&canonical) {
            let mut declared = Vec::new();
            if self.registry.declares_recursive_anchor(&walked.uri) {
                declared.push(RECURSIVE_ANCHOR);
            }
            self.registry.for_each_dynamic_anchor(&walked.uri, |name| {
                declared.extend(self.by_name.get(name));
            });
            for name in &declared {
                let (first, has_others) = &mut declared_by[*name as usize];
                *has_others |= *first.get_or_insert(*canonical) != *canonical;
            }
            declares.push(declared);
        }
        // An anchor of one resource leads there in any scope
        for declared in &mut declares {
            declared.retain(|name| declared_by[*name as usize].1);
        }
        let looks_up = looked_up(&self.resources, &declares, &declared_by);
        let resources = self
            .resources
            .into_iter()
            .zip(canonical)
            .zip(declares)
            .zip(looks_up)
            .map(|(((walked, canonical), declares), looks_up)| Resource {
                uri: walked.uri,
                canonical,
                declares,
                looks_up,
            })
            .collect();
        Analysis {
            names: self.names,
            resources,
            by_uri: self.by_uri,
        }
    }
}

/// The anchors that the references of each resource and those they lead to look up.
fn looked_up(
    resources: &[WalkedResource],
    declares: &[Vec<NameId>],
    declared_by: &[(Option<ResourceId>, bool)],
) -> Vec<LookedUp> {
    let mut led_to_by: Vec<Vec<ResourceId>> = vec![Vec::new(); resources.len()];
    let mut looked_up_by: Vec<Vec<ResourceId>> = vec![Vec::new(); declared_by.len()];
    let mut unknown = Vec::new();
    for (id, resource) in (0..).zip(resources) {
        for target in &resource.leads_to {
            led_to_by[*target as usize].push(id);
        }
        for name in &resource.looks_up {
            looked_up_by[*name as usize].push(id);
        }
        if resource.is_unknown {
            unknown.push(id);
        }
    }
    // Everything that leads to `pending`. Looking up an anchor leads to every resource with it.
    let leading_to = |mut pending: Vec<ResourceId>| {
        let mut reached = vec![false; resources.len()];
        let mut followed = vec![false; declared_by.len()];
        let mut all = Vec::new();
        while let Some(resource) = pending.pop() {
            if std::mem::replace(&mut reached[resource as usize], true) {
                continue;
            }
            all.push(resource);
            pending.extend(&led_to_by[resource as usize]);
            for name in &declares[resource as usize] {
                if !std::mem::replace(&mut followed[*name as usize], true) {
                    pending.extend(&looked_up_by[*name as usize]);
                }
            }
        }
        all
    };
    let mut looks_up: Vec<LookedUp> = resources
        .iter()
        .map(|_| LookedUp::Names(Vec::new()))
        .collect();
    for resource in leading_to(unknown) {
        looks_up[resource as usize] = LookedUp::Any;
    }
    for (name, (_, has_others)) in (0..).zip(declared_by) {
        if *has_others {
            for resource in leading_to(looked_up_by[name as usize].clone()) {
                if let LookedUp::Names(names) = &mut looks_up[resource as usize] {
                    names.push(name);
                }
            }
        }
    }
    looks_up
}

fn address(value: &Value) -> usize {
    std::ptr::from_ref(value) as usize
}

fn to_u32(index: usize) -> u32 {
    u32::try_from(index).expect("fewer than 2^32 resources, anchors and dynamic scopes")
}

#[cfg(test)]
mod tests {
    use serde_json::json;
    use test_case::test_case;

    use super::DynamicScopes;
    use crate::{uri, Registry};

    // The last resource entered is the one that observes the others.
    #[test_case(&["root", "leaf"], &["plain", "leaf"], true; "no dynamic anchors")]
    #[test_case(&["tree", "leaf"], &["root", "leaf"], true; "anchor that no reference looks up")]
    #[test_case(&["single", "single-reader"], &["root", "single-reader"], true; "anchor of one resource")]
    #[test_case(&["tree", "reader"], &["root", "reader"], false; "anchor that a reference looks up")]
    #[test_case(&["tree", "to-reader"], &["root", "to-reader"], false; "anchor that a referenced resource looks up")]
    #[test_case(&["tree", "to-tree"], &["root", "to-tree"], false; "anchor that the resource a dynamic reference leads to looks up")]
    #[test_case(&["tree", "holder"], &["root", "holder"], false; "anchor that an embedded resource looks up")]
    #[test_case(&["tree", "other", "reader"], &["tree", "reader"], true; "anchor below the outermost one")]
    #[test_case(&["other", "tree", "reader"], &["tree", "other", "reader"], false; "another outermost anchor")]
    #[test_case(&["reader", "root", "reader"], &["root", "reader"], true; "own anchor")]
    #[test_case(&["list", "leaf"], &["root", "leaf"], true; "recursive anchor that no reference looks up")]
    #[test_case(&["list", "recursive"], &["root", "recursive"], false; "recursive anchor")]
    #[test_case(&["list", "set", "recursive"], &["list", "recursive"], true; "recursive anchor below the outermost one")]
    #[test_case(&["recursive", "root", "recursive"], &["root", "recursive"], true; "own recursive anchor")]
    #[test_case(&["tree", "list", "both"], &["list", "tree", "both"], true; "different anchors in another order")]
    fn dynamic_scopes_are_observed_alike(entered: &[&str], other: &[&str], expected: bool) {
        let draft201909 = "https://json-schema.org/draft/2019-09/schema";
        let node = json!({"$dynamicAnchor": "node"});
        let look_up = json!({"n": {"$dynamicAnchor": "node"}, "r": {"$dynamicRef": "#node"}});
        let registry = Registry::new()
            .extend([
                ("https://example.com/root", json!({"type": "object"})),
                ("https://example.com/plain", json!({"type": "object"})),
                ("https://example.com/leaf", json!({"type": "string"})),
                ("https://example.com/tree", node.clone()),
                ("https://example.com/other", node.clone()),
                ("https://example.com/reader", json!({"$defs": look_up})),
                ("https://example.com/single", json!({"$dynamicAnchor": "single"})),
                ("https://example.com/single-reader", json!({"$dynamicRef": "single#single"})),
                ("https://example.com/to-reader", json!({"$ref": "reader"})),
                ("https://example.com/to-tree", json!({
                    "$defs": {"n": {"$dynamicAnchor": "far"}},
                    "$dynamicRef": "#far"
                })),
                ("https://example.com/far", json!({
                    "$dynamicAnchor": "far",
                    "items": {"$ref": "reader"}
                })),
                ("https://example.com/holder", json!({"items": {"$id": "embedded", "$defs": look_up}})),
                ("https://example.com/list", json!({"$schema": draft201909, "$recursiveAnchor": true})),
                ("https://example.com/set", json!({"$schema": draft201909, "$recursiveAnchor": true})),
                ("https://example.com/recursive", json!({
                    "$schema": draft201909, "$recursiveAnchor": true, "items": {"$recursiveRef": "#"}
                })),
                ("https://example.com/both", json!({
                    "allOf": [{"$ref": "reader"}, {"$ref": "recursive"}]
                })),
            ])
            .expect("Invalid resources")
            .prepare()
            .expect("Invalid resources");
        let scopes = DynamicScopes::new();
        let bindings = |names: &[&str]| {
            let base = uri::from_str("https://example.com/").expect("Invalid base URI");
            let first = uri::resolve_against(&base.borrow(), names[0]).expect("Invalid URI");
            let resolver = names[1..]
                .iter()
                .fold(registry.resolver(first), |resolver, name| {
                    let resolved = resolver.lookup(name).expect("Lookup failed");
                    resolved.resolver().clone()
                });
            scopes.bindings(&resolver)
        };
        assert_eq!(bindings(entered) == bindings(other), expected);
    }
}
