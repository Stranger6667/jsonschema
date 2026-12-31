//! One node per subschema a schema applies, and one edge per keyword that applies one.
pub mod keyword_value;
mod memo;

pub use memo::{
    memo_points, nodes_between, AppliedEdge, EdgeKind, ExclusiveEdges, MemoNode, MemoNodes,
    MergedEdges, RepeatedEdges, SameInstanceCycle, SameInstanceCycles, SharedInstances,
};

use std::sync::Arc;

use ahash::AHashMap;
use referencing::{
    write_escaped_str, write_index, Draft, Error, Resolved, Resolver, Uri, Vocabulary,
    VocabularySet,
};
use serde_json::{Map, Value};

/// A subschema in a [`SchemaGraph`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct NodeId(u32);

impl NodeId {
    #[must_use]
    pub fn index(self) -> usize {
        self.0 as usize
    }

    fn from_index(index: usize) -> Self {
        NodeId(u32::try_from(index).expect("fewer than 2^32 nodes"))
    }
}

/// A keyword that applies a subschema.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Keyword {
    Ref,
    DynamicRef,
    RecursiveRef,
    AllOf,
    AnyOf,
    OneOf,
    Not,
    If,
    Then,
    Else,
    Dependencies,
    DependentSchemas,
    Properties,
    PatternProperties,
    AdditionalProperties,
    UnevaluatedProperties,
    PropertyNames,
    PrefixItems,
    Items,
    AdditionalItems,
    Contains,
    UnevaluatedItems,
}

/// The value a subschema applies to, relative to the instance of the schema holding the keyword.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Position<'r> {
    Instance,
    Member(&'r str),
    AnyMember,
    /// The name of a member, as a string instance.
    MemberName,
    Item(usize),
    AnyItem,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Edge<'r> {
    pub keyword: Keyword,
    pub position: Position<'r>,
    pub target: NodeId,
}

#[derive(Debug)]
pub struct Node<'r> {
    contents: &'r Value,
    draft: Draft,
    resource: Arc<Uri<String>>,
    pointer: String,
}

impl<'r> Node<'r> {
    #[must_use]
    pub fn contents(&self) -> &'r Value {
        self.contents
    }
    #[must_use]
    pub fn draft(&self) -> Draft {
        self.draft
    }
    /// The resource the subschema sits in.
    #[must_use]
    pub fn resource(&self) -> &Uri<String> {
        &self.resource
    }
    /// The JSON Pointer to the subschema from the root of its resource.
    #[must_use]
    pub fn pointer(&self) -> &str {
        &self.pointer
    }
}

pub struct SchemaGraph<'r> {
    nodes: Vec<Node<'r>>,
    /// The edges of each node, by [`NodeId::index`].
    edges: Vec<Vec<Edge<'r>>>,
}

impl<'r> SchemaGraph<'r> {
    /// The graph of every subschema `root` applies, directly or through references.
    ///
    /// # Errors
    ///
    /// If a reference does not resolve.
    pub fn build(root: Resolved<'r>) -> Result<Self, Error> {
        let (contents, resolver, draft) = root.into_inner();
        let vocabularies = resolver.find_vocabularies(draft, contents);
        let mut builder = Builder {
            graph: SchemaGraph {
                nodes: Vec::new(),
                edges: Vec::new(),
            },
            by_address: AHashMap::new(),
            pointers: AHashMap::new(),
            pending: Vec::new(),
        };
        let root = builder.resource_root(&resolver, contents)?;
        builder.add(contents, draft, resolver, vocabularies, root);
        while let Some(pending) = builder.pending.pop() {
            builder.walk(pending)?;
        }
        Ok(builder.graph)
    }

    #[must_use]
    pub fn root(&self) -> NodeId {
        NodeId(0)
    }

    pub fn nodes(&self) -> impl Iterator<Item = NodeId> {
        (0..self.nodes.len()).map(NodeId::from_index)
    }

    #[must_use]
    pub fn node(&self, node: NodeId) -> &Node<'r> {
        &self.nodes[node.index()]
    }

    #[must_use]
    pub fn edges(&self, node: NodeId) -> &[Edge<'r>] {
        &self.edges[node.index()]
    }

    /// How many edges lead to each node, by [`NodeId::index`].
    #[must_use]
    pub fn incoming(&self) -> Vec<usize> {
        let mut incoming = vec![0; self.nodes.len()];
        for edge in self.edges.iter().flatten() {
            incoming[edge.target.index()] += 1;
        }
        incoming
    }

    /// The sets of nodes that reach each other, with the order of their ids following the edges:
    /// a component comes after every component it reaches.
    #[must_use]
    pub fn components(&self) -> Components {
        self.components_by(|_| true)
    }

    /// [`SchemaGraph::components`] over the edges `follow` keeps.
    #[must_use]
    pub fn components_by(&self, follow: impl Fn(&Edge<'r>) -> bool) -> Components {
        const UNVISITED: u32 = u32::MAX;
        let count = self.nodes.len();
        let mut order = vec![UNVISITED; count];
        let mut lowest = vec![0; count];
        let mut on_stack = vec![false; count];
        let mut stack = Vec::new();
        // The node being visited and the next of its edges to follow.
        let mut visiting: Vec<(usize, usize)> = Vec::new();
        let mut next_order = 0;
        let mut components = Components {
            of: vec![ComponentId(0); count],
            members: Vec::new(),
            cyclic: Vec::new(),
        };
        for start in 0..count {
            if order[start] != UNVISITED {
                continue;
            }
            order[start] = next_order;
            lowest[start] = next_order;
            next_order += 1;
            stack.push(start);
            on_stack[start] = true;
            visiting.push((start, 0));
            while let Some(&mut (node, ref mut next_edge)) = visiting.last_mut() {
                if let Some(edge) = self.edges[node].get(*next_edge) {
                    *next_edge += 1;
                    if !follow(edge) {
                        continue;
                    }
                    let target = edge.target.index();
                    if order[target] == UNVISITED {
                        order[target] = next_order;
                        lowest[target] = next_order;
                        next_order += 1;
                        stack.push(target);
                        on_stack[target] = true;
                        visiting.push((target, 0));
                    } else if on_stack[target] {
                        lowest[node] = lowest[node].min(order[target]);
                    }
                    continue;
                }
                visiting.pop();
                if let Some(&(parent, _)) = visiting.last() {
                    lowest[parent] = lowest[parent].min(lowest[node]);
                }
                if lowest[node] == order[node] {
                    let id = ComponentId::from_index(components.members.len());
                    let mut members = Vec::new();
                    while let Some(member) = stack.pop() {
                        on_stack[member] = false;
                        components.of[member] = id;
                        members.push(NodeId::from_index(member));
                        if member == node {
                            break;
                        }
                    }
                    let cyclic = members.len() > 1
                        || self.edges[node]
                            .iter()
                            .any(|edge| edge.target.index() == node && follow(edge));
                    components.members.push(members);
                    components.cyclic.push(cyclic);
                }
            }
        }
        components
    }
}

/// A node whose keywords are not walked yet.
struct Pending<'r> {
    node: NodeId,
    resolver: Resolver<'r>,
    vocabularies: VocabularySet,
    /// The root of the resource the node is in.
    root: &'r Value,
}

struct Builder<'r> {
    graph: SchemaGraph<'r>,
    /// Nodes by the address of their schema, so every name of one subschema is one node.
    by_address: AHashMap<usize, NodeId>,
    /// JSON Pointers to the subschemas of each resource, by their address, from its root; by the
    /// root's address, as two resources can share a URI.
    pointers: AHashMap<usize, AHashMap<usize, String>>,
    pending: Vec<Pending<'r>>,
}

impl<'r> Builder<'r> {
    fn add(
        &mut self,
        contents: &'r Value,
        draft: Draft,
        resolver: Resolver<'r>,
        vocabularies: VocabularySet,
        root: &'r Value,
    ) -> NodeId {
        let address = std::ptr::from_ref(contents) as usize;
        if let Some(&node) = self.by_address.get(&address) {
            return node;
        }
        let resource = resolver.base_uri();
        let pointer = self.pointer(root, address);
        let node = NodeId::from_index(self.graph.nodes.len());
        self.graph.nodes.push(Node {
            contents,
            draft,
            resource,
            pointer,
        });
        self.graph.edges.push(Vec::new());
        self.by_address.insert(address, node);
        self.pending.push(Pending {
            node,
            resolver,
            vocabularies,
            root,
        });
        node
    }

    /// The JSON Pointer to the value at `address` from `root`.
    fn pointer(&mut self, root: &'r Value, address: usize) -> String {
        self.pointers_from(root)
            .get(&address)
            .cloned()
            .expect("a subschema sits in the resource it was found in")
    }

    fn pointers_from(&mut self, root: &'r Value) -> &AHashMap<usize, String> {
        self.pointers
            .entry(std::ptr::from_ref(root) as usize)
            .or_insert_with(|| index_pointers(root))
    }

    /// The root of the resource `contents` is in, for a schema `resolver` found.
    fn resource_root(
        &mut self,
        resolver: &Resolver<'r>,
        contents: &'r Value,
    ) -> Result<&'r Value, Error> {
        let root = resolver.lookup("")?.contents();
        let address = std::ptr::from_ref(contents) as usize;
        if self.pointers_from(root).contains_key(&address) {
            Ok(root)
        } else {
            // The URI names another resource with the same `$id`
            Ok(contents)
        }
    }

    fn walk(&mut self, pending: Pending<'r>) -> Result<(), Error> {
        let Pending {
            node,
            resolver,
            vocabularies,
            root,
        } = pending;
        let draft = self.graph.nodes[node.index()].draft;
        let Value::Object(schema) = self.graph.nodes[node.index()].contents else {
            return Ok(());
        };
        let mut edges = Vec::new();
        if matches!(draft, Draft::Draft4 | Draft::Draft6 | Draft::Draft7) {
            // Drafts 4-7 ignore every sibling of `$ref`
            if let Some(reference) = schema.get("$ref") {
                self.reference(&resolver, Keyword::Ref, reference, &mut edges)?;
                self.graph.edges[node.index()] = edges;
                return Ok(());
            }
        }
        // Drafts before 2019-09 have no vocabularies: every keyword they define applies
        let has = |vocabulary: &Vocabulary| {
            draft < Draft::Draft201909 || vocabularies.contains(vocabulary)
        };
        let applicator = has(&Vocabulary::Applicator);
        let unevaluated = match draft {
            Draft::Draft201909 => applicator,
            _ => has(&Vocabulary::Unevaluated),
        };
        let since_draft6 = draft != Draft::Draft4;
        let since_draft7 = !matches!(draft, Draft::Draft4 | Draft::Draft6);
        let since_draft201909 = since_draft7 && draft != Draft::Draft7;
        let since_draft202012 = since_draft201909 && draft != Draft::Draft201909;
        let conditional = since_draft7 && applicator && schema.contains_key("if");
        let mut children = Vec::new();
        for (keyword, value) in schema {
            match keyword.as_str() {
                "$ref" => self.reference(&resolver, Keyword::Ref, value, &mut edges)?,
                "$recursiveRef" if draft == Draft::Draft201909 => {
                    self.reference(&resolver, Keyword::RecursiveRef, value, &mut edges)?;
                }
                "$dynamicRef" if since_draft202012 => {
                    self.reference(&resolver, Keyword::DynamicRef, value, &mut edges)?;
                }
                "allOf" | "anyOf" | "oneOf" if applicator => {
                    let keyword = match keyword.as_str() {
                        "allOf" => Keyword::AllOf,
                        "anyOf" => Keyword::AnyOf,
                        _ => Keyword::OneOf,
                    };
                    for branch in value.as_array().into_iter().flatten() {
                        children.push((keyword, Position::Instance, branch));
                    }
                }
                "not" if applicator => children.push((Keyword::Not, Position::Instance, value)),
                "if" if conditional => children.push((Keyword::If, Position::Instance, value)),
                "then" if conditional => children.push((Keyword::Then, Position::Instance, value)),
                "else" if conditional => children.push((Keyword::Else, Position::Instance, value)),
                "dependencies" if applicator => {
                    for dependency in value.as_object().into_iter().flat_map(Map::values) {
                        children.push((Keyword::Dependencies, Position::Instance, dependency));
                    }
                }
                "dependentSchemas" if applicator && since_draft201909 => {
                    for dependency in value.as_object().into_iter().flat_map(Map::values) {
                        children.push((Keyword::DependentSchemas, Position::Instance, dependency));
                    }
                }
                "properties" if applicator => {
                    for (name, property) in value.as_object().into_iter().flatten() {
                        children.push((Keyword::Properties, Position::Member(name), property));
                    }
                }
                "patternProperties" if applicator => {
                    for property in value.as_object().into_iter().flat_map(Map::values) {
                        children.push((Keyword::PatternProperties, Position::AnyMember, property));
                    }
                }
                "additionalProperties" if applicator => {
                    children.push((Keyword::AdditionalProperties, Position::AnyMember, value));
                }
                "unevaluatedProperties" if unevaluated && since_draft201909 => {
                    children.push((Keyword::UnevaluatedProperties, Position::AnyMember, value));
                }
                "propertyNames" if applicator && since_draft6 => {
                    children.push((Keyword::PropertyNames, Position::MemberName, value));
                }
                "prefixItems" if applicator && since_draft202012 => {
                    for (index, item) in value.as_array().into_iter().flatten().enumerate() {
                        children.push((Keyword::PrefixItems, Position::Item(index), item));
                    }
                }
                "items" if applicator => match value {
                    Value::Array(items) => {
                        for (index, item) in items.iter().enumerate() {
                            children.push((Keyword::Items, Position::Item(index), item));
                        }
                    }
                    _ => children.push((Keyword::Items, Position::AnyItem, value)),
                },
                // `additionalItems` applies only beside an array of `items`
                "additionalItems"
                    if applicator
                        && !since_draft202012
                        && matches!(schema.get("items"), Some(Value::Array(_))) =>
                {
                    children.push((Keyword::AdditionalItems, Position::AnyItem, value));
                }
                "contains" if applicator && since_draft6 => {
                    children.push((Keyword::Contains, Position::AnyItem, value));
                }
                "unevaluatedItems" if unevaluated && since_draft201909 => {
                    children.push((Keyword::UnevaluatedItems, Position::AnyItem, value));
                }
                _ => {}
            }
            for (keyword, position, child) in children.drain(..) {
                // Only objects and booleans are schemas: `dependencies` also holds arrays of names
                if !matches!(child, Value::Object(_) | Value::Bool(_)) {
                    continue;
                }
                let target = self.child(&resolver, draft, &vocabularies, root, child)?;
                edges.push(Edge {
                    keyword,
                    position,
                    target,
                });
            }
        }
        self.graph.edges[node.index()] = edges;
        Ok(())
    }

    /// The node of a subschema evaluation descends into from a schema written in `draft`.
    fn child(
        &mut self,
        resolver: &Resolver<'r>,
        draft: Draft,
        vocabularies: &VocabularySet,
        root: &'r Value,
        contents: &'r Value,
    ) -> Result<NodeId, Error> {
        let child_draft = resolver.detect_draft(draft, contents);
        let resource = child_draft.create_resource_ref(contents);
        // A subschema with its own identifier starts a resource
        let root = if resource.id().is_some() {
            contents
        } else {
            root
        };
        let resolver = resolver.in_subresource(resource)?;
        // A `$schema` below the root names its own vocabularies, even in the same draft
        let vocabularies = if child_draft == draft && contents.get("$schema").is_none() {
            vocabularies.clone()
        } else {
            resolver.find_vocabularies(child_draft, contents)
        };
        Ok(self.add(contents, child_draft, resolver, vocabularies, root))
    }

    fn reference(
        &mut self,
        resolver: &Resolver<'r>,
        keyword: Keyword,
        reference: &Value,
        edges: &mut Vec<Edge<'r>>,
    ) -> Result<(), Error> {
        let Some(reference) = reference.as_str() else {
            return Ok(());
        };
        let (contents, resolver, draft) = resolver.lookup(reference)?.into_inner();
        let vocabularies = resolver.find_vocabularies(draft, contents);
        let root = self.resource_root(&resolver, contents)?;
        let target = self.add(contents, draft, resolver, vocabularies, root);
        edges.push(Edge {
            keyword,
            position: Position::Instance,
            target,
        });
        Ok(())
    }
}

/// JSON Pointers from `root` to itself and to each object and boolean below it, by address.
fn index_pointers(root: &Value) -> AHashMap<usize, String> {
    let mut pointers = AHashMap::new();
    let mut pending = vec![(root, String::new())];
    while let Some((value, pointer)) = pending.pop() {
        match value {
            Value::Object(object) => {
                for (key, child) in object {
                    let mut child_pointer = pointer.clone();
                    child_pointer.push('/');
                    write_escaped_str(&mut child_pointer, key);
                    pending.push((child, child_pointer));
                }
            }
            Value::Array(array) => {
                for (index, child) in array.iter().enumerate() {
                    let mut child_pointer = pointer.clone();
                    child_pointer.push('/');
                    write_index(&mut child_pointer, index);
                    pending.push((child, child_pointer));
                }
            }
            _ => {}
        }
        // The root is a node whatever it holds: an invalid schema still gets a graph
        if pointer.is_empty() || matches!(value, Value::Object(_) | Value::Bool(_)) {
            pointers.insert(std::ptr::from_ref(value) as usize, pointer);
        }
    }
    pointers
}

/// A set of nodes that reach each other.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ComponentId(u32);

impl ComponentId {
    fn from_index(index: usize) -> Self {
        ComponentId(u32::try_from(index).expect("fewer than 2^32 nodes"))
    }
}

pub struct Components {
    of: Vec<ComponentId>,
    members: Vec<Vec<NodeId>>,
    cyclic: Vec<bool>,
}

impl Components {
    #[must_use]
    pub fn of(&self, node: NodeId) -> ComponentId {
        self.of[node.index()]
    }
    #[must_use]
    pub fn members(&self, component: ComponentId) -> &[NodeId] {
        &self.members[component.0 as usize]
    }
    #[must_use]
    pub fn is_cyclic(&self, component: ComponentId) -> bool {
        self.cyclic[component.0 as usize]
    }
}
