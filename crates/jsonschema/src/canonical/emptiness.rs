//! Deciding which `$ref` targets accept no value, and which accept every value.
//!
//! `$ref` stays symbolic, so what sits behind one is invisible to leaf normalization. Deciding a
//! target lets `parse` substitute `False` or `True` and the existing pipeline simplify the rest.

use std::{collections::BTreeSet, iter, sync::Arc};

use ahash::{AHashMap, AHashSet};

use referencing::Resolver;
use serde_json::Value;

use crate::canonical::{
    context::CanonicalizationContext,
    ir::{BoundCardinality, Nodes, ObjectViolation, Schema, SchemaKind},
    parse::{self, Assumptions, ParseOutput, Pruning},
    schema::DefinitionMap,
    CanonicalizationError, ROOT_DEFINITION_KEY,
};

/// Where a reference sits relative to the instance being validated.
///
/// A purely [`Position::InPlace`] cycle is ill-founded: what it accepts depends on the validator,
/// so it must never be assumed empty.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug)]
pub(crate) enum Position {
    /// Evaluated against the same instance: `allOf`, `anyOf`, `oneOf`, `not`, a bare `$ref`.
    InPlace,
    /// Evaluated against a proper sub-value: a property value, an array element, a property name.
    Consuming,
}

/// Whether some body in `definitions` references the document root.
pub(crate) fn reads_root(definitions: &DefinitionMap) -> bool {
    definitions.values().any(|body| {
        let mut references = Vec::new();
        collect_classified_references(body, Position::InPlace, &mut references);
        references
            .iter()
            .any(|(uri, _)| uri.as_ref() == ROOT_DEFINITION_KEY)
    })
}

/// Every reference written inside `schema`, paired with the position it occupies.
///
/// `position` is `schema`'s own; once a walk enters a leaf's children it stays
/// [`Position::Consuming`]. A node under several parents is read once for each position.
pub(crate) fn collect_classified_references<'a>(
    schema: &'a Schema,
    position: Position,
    out: &mut Vec<(&'a Arc<str>, Position)>,
) {
    // No path below a node leads back to it, so the first one is not looked up.
    if schema.contains_reference() {
        collect_references_below(schema, position, out, &mut None);
    }
}

/// `seen` holds the nodes already read, each with the position it was read at.
fn collect_references_once<'a>(
    schema: &'a Schema,
    position: Position,
    out: &mut Vec<(&'a Arc<str>, Position)>,
    seen: &mut Option<AHashSet<(usize, Position)>>,
) {
    if !schema.contains_reference()
        || (schema.recurs()
            && !seen
                .get_or_insert_with(AHashSet::new)
                .insert((schema.address(), position)))
    {
        return;
    }
    collect_references_below(schema, position, out, seen);
}

fn collect_references_below<'a>(
    schema: &'a Schema,
    position: Position,
    out: &mut Vec<(&'a Arc<str>, Position)>,
    seen: &mut Option<AHashSet<(usize, Position)>>,
) {
    match schema.kind() {
        SchemaKind::Reference(uri) => out.push((uri, position)),
        SchemaKind::Not(inner) | SchemaKind::TypedGroup { body: inner, .. } => {
            collect_references_once(inner, position, out, seen);
        }
        SchemaKind::AllOf(branches) | SchemaKind::AnyOf(branches) => {
            for branch in branches.as_slice() {
                collect_references_once(branch, position, out, seen);
            }
        }
        SchemaKind::OneOf(branches) => {
            for branch in branches {
                collect_references_once(branch, position, out, seen);
            }
        }
        SchemaKind::Array(leaf) => {
            let leaf = leaf.get();
            for schema in &leaf.prefix {
                collect_references_once(schema, Position::Consuming, out, seen);
            }
            if let Some(schema) = &leaf.items {
                collect_references_once(schema, Position::Consuming, out, seen);
            }
            for contains in &leaf.contains {
                collect_references_once(&contains.schema, Position::Consuming, out, seen);
            }
        }
        SchemaKind::Object(leaf) => {
            let leaf = leaf.get();
            // A property name is smaller than the object holding it, so it consumes structure.
            if let Some(schema) = &leaf.property_names {
                collect_references_once(schema, Position::Consuming, out, seen);
            }
            for schema in leaf.properties.values() {
                collect_references_once(schema, Position::Consuming, out, seen);
            }
            for schema in leaf.pattern_properties.values() {
                collect_references_once(schema, Position::Consuming, out, seen);
            }
            if let Some(schema) = &leaf.additional {
                collect_references_once(schema, Position::Consuming, out, seen);
            }
            for violation in &leaf.violations {
                match violation {
                    ObjectViolation::NameFails(schema)
                    | ObjectViolation::PatternValueFails { schema, .. } => {
                        collect_references_once(schema, Position::Consuming, out, seen);
                    }
                    ObjectViolation::UndeclaredValueFails { additional, .. } => {
                        collect_references_once(additional, Position::Consuming, out, seen);
                    }
                }
            }
        }
        SchemaKind::MultiType(_)
        | SchemaKind::String(_)
        | SchemaKind::Integer(_)
        | SchemaKind::Number(_)
        | SchemaKind::Const(_)
        | SchemaKind::Enum(_)
        | SchemaKind::True
        | SchemaKind::False
        | SchemaKind::Raw(_) => {}
    }
}

/// The definition keys `node` reaches, walked over the map itself.
///
/// `document_root` is followed where the walk reaches a pointer at the document, which is how a
/// node below that root reaches what the root names; a walk starting at the root itself passes
/// `None`.
pub(crate) fn reachable_definition_keys(
    node: &Schema,
    document_root: Option<&Schema>,
    definitions: &DefinitionMap,
) -> AHashSet<Arc<str>> {
    let mut pending = Vec::new();
    collect_definition_references(node, &mut pending);
    // Bodies name the same targets over and over, so a key is looked up in the map once.
    let mut seen: AHashSet<&str> = AHashSet::new();
    let mut reachable = AHashSet::new();
    let mut followed_document = false;
    while let Some(uri) = pending.pop() {
        if uri == ROOT_DEFINITION_KEY {
            // Following it once is enough - the root's own pointers join the same worklist.
            if let Some(root) = document_root {
                if !std::mem::replace(&mut followed_document, true) {
                    collect_definition_references(root, &mut pending);
                }
            }
            continue;
        }
        if !seen.insert(uri) {
            continue;
        }
        let Some((uri, schema)) = definitions.get_key_value(uri) else {
            continue;
        };
        reachable.insert(Arc::clone(uri));
        collect_definition_references(schema, &mut pending);
    }
    reachable
}

/// Every pointer `schema` names, position discarded.
///
/// Derived from the classifying walker rather than repeated: the two must agree on which fields
/// hold a schema, and a field missed here leaks a `$ref` to a definition nothing kept.
fn collect_definition_references<'a>(schema: &'a Schema, references: &mut Vec<&'a str>) {
    let mut found = Vec::new();
    collect_classified_references(schema, Position::InPlace, &mut found);
    references.extend(found.into_iter().map(|(uri, _)| uri.as_ref()));
}

/// The targets one body reaches and how, shared between the reads of one body.
pub(crate) type Targets = Arc<[(Arc<str>, Position)]>;

/// The reference graph over the root and definitions of one map, borrowed from it.
///
/// Each node is numbered by its key's rank in key order and its targets are stored as those
/// numbers, so a pointer is hashed once, when the graph is built, however many passes read it.
pub(crate) struct ReferenceGraph<'a> {
    /// Each node's key in the map; `None` is the root, which the map holds no entry for.
    keys: Vec<Option<&'a Arc<str>>>,
    bodies: Vec<&'a Schema>,
    /// The node each key names.
    nodes: AHashMap<&'a str, u32>,
    root: u32,
    /// The edges of node `n` are `edges[first_edge[n]..first_edge[n + 1]]`, ordered by target.
    first_edge: Vec<u32>,
    edges: Vec<Edge>,
    /// Whether a node's body names a pointer that is no node of the graph.
    names_outside: Vec<bool>,
}

#[derive(Clone, Copy)]
struct Edge {
    target: u32,
    position: Position,
}

/// Which edges a restricted subgraph keeps.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Edges {
    All,
    InPlaceOnly,
}

impl Edges {
    fn keeps(self, edge: Edge) -> bool {
        self == Edges::All || edge.position == Position::InPlace
    }
}

/// Strongly connected components, in the order Tarjan's algorithm closes them.
#[derive(Default)]
struct Components {
    members: Vec<u32>,
    /// Component `c` is `members[ends[c - 1]..ends[c]]`, from 0 for the first.
    ends: Vec<u32>,
}

impl Components {
    fn iter(&self) -> impl Iterator<Item = &[u32]> {
        let mut start = 0;
        self.ends.iter().map(move |end| {
            let component = &self.members[start..*end as usize];
            start = *end as usize;
            component
        })
    }
}

const NO_NODE: u32 = u32::MAX;

fn to_id(index: usize) -> u32 {
    u32::try_from(index).expect("a reference graph has fewer than `u32::MAX` nodes")
}

fn key_text(key: Option<&Arc<str>>) -> &str {
    key.map_or(ROOT_DEFINITION_KEY, AsRef::as_ref)
}

impl<'a> ReferenceGraph<'a> {
    /// The graph over `root` and every body of `definitions`; `known` holds the targets of bodies
    /// walked before.
    pub(crate) fn over(
        root: &'a Schema,
        definitions: &'a DefinitionMap,
        known: &KnownTargets,
    ) -> Self {
        let mut keys: Vec<Option<&'a Arc<str>>> = Vec::with_capacity(definitions.len() + 1);
        let mut bodies = Vec::with_capacity(definitions.len() + 1);
        for (key, body) in definitions {
            keys.push(Some(key));
            bodies.push(body);
        }
        let at = keys.partition_point(|key| key_text(*key) < ROOT_DEFINITION_KEY);
        keys.insert(at, None);
        bodies.insert(at, root);
        Self::build(keys, bodies, None, known)
    }

    /// The graph over `root` and the bodies of `definitions` it reaches.
    pub(crate) fn reachable(
        root: &'a Schema,
        definitions: &'a DefinitionMap,
        known: &KnownTargets,
    ) -> Self {
        Self::build(vec![None], vec![root], Some(definitions), known)
    }

    /// Walk the nodes in order, numbering each pointer that `discover` holds a body for when it is
    /// first named, then renumber in key order.
    fn build(
        mut keys: Vec<Option<&'a Arc<str>>>,
        mut bodies: Vec<&'a Schema>,
        discover: Option<&'a DefinitionMap>,
        known: &KnownTargets,
    ) -> Self {
        let mut nodes: AHashMap<&'a str, u32> = AHashMap::with_capacity(keys.len());
        for (id, key) in keys.iter().enumerate() {
            nodes.insert(key_text(*key), to_id(id));
        }
        let mut first_edge = Vec::with_capacity(keys.len() + 1);
        let mut edges = Vec::new();
        let mut names_outside = Vec::with_capacity(keys.len());
        let mut node = 0;
        while node < bodies.len() {
            let targets = known.get_or_walk(bodies[node]);
            first_edge.push(to_id(edges.len()));
            let mut outside = false;
            for (target, position) in targets.iter() {
                let target = if let Some(id) = nodes.get(target.as_ref()) {
                    *id
                } else if let Some((key, body)) =
                    discover.and_then(|map| map.get_key_value(target.as_ref()))
                {
                    let id = to_id(keys.len());
                    keys.push(Some(key));
                    bodies.push(body);
                    nodes.insert(key.as_ref(), id);
                    id
                } else {
                    outside = true;
                    continue;
                };
                edges.push(Edge {
                    target,
                    position: *position,
                });
            }
            names_outside.push(outside);
            node += 1;
        }
        first_edge.push(to_id(edges.len()));
        let root = nodes[ROOT_DEFINITION_KEY];
        let mut graph = Self {
            keys,
            bodies,
            nodes,
            root,
            first_edge,
            edges,
            names_outside,
        };
        if !graph
            .keys
            .is_sorted_by(|left, right| key_text(*left) < key_text(*right))
        {
            graph = graph.in_key_order();
        }
        graph.debug_assert_consistent();
        graph
    }

    /// The same graph with its nodes renumbered by key.
    fn in_key_order(self) -> Self {
        let mut order: Vec<u32> = (0..to_id(self.keys.len())).collect();
        order.sort_unstable_by(|left, right| {
            key_text(self.keys[*left as usize]).cmp(key_text(self.keys[*right as usize]))
        });
        let mut rank = vec![NO_NODE; order.len()];
        for (new, old) in order.iter().enumerate() {
            rank[*old as usize] = to_id(new);
        }
        let mut first_edge = Vec::with_capacity(self.first_edge.len());
        let mut edges = Vec::with_capacity(self.edges.len());
        for old in &order {
            first_edge.push(to_id(edges.len()));
            // Targets keep their order: `targets_of` sorts them by pointer, which is key order.
            edges.extend(self.edges_of(*old).iter().map(|edge| Edge {
                target: rank[edge.target as usize],
                position: edge.position,
            }));
        }
        first_edge.push(to_id(edges.len()));
        let mut nodes = self.nodes;
        for id in nodes.values_mut() {
            *id = rank[*id as usize];
        }
        Self {
            keys: order.iter().map(|old| self.keys[*old as usize]).collect(),
            bodies: order.iter().map(|old| self.bodies[*old as usize]).collect(),
            nodes,
            root: rank[self.root as usize],
            first_edge,
            edges,
            names_outside: order
                .iter()
                .map(|old| self.names_outside[*old as usize])
                .collect(),
        }
    }

    fn debug_assert_consistent(&self) {
        if !cfg!(debug_assertions) {
            return;
        }
        debug_assert!(
            self.keys
                .is_sorted_by(|left, right| key_text(*left) < key_text(*right)),
            "nodes are numbered in key order"
        );
        debug_assert_eq!(self.nodes.len(), self.keys.len(), "one node per key");
        for (id, key) in self.keys.iter().enumerate() {
            debug_assert_eq!(
                self.nodes.get(key_text(*key)).copied(),
                Some(to_id(id)),
                "a node's key names that node"
            );
        }
        debug_assert!(
            self.keys[self.root as usize].is_none(),
            "the root has no key"
        );
        for node in 0..self.keys.len() {
            let named: Vec<(&str, Position)> = self
                .edges_of(to_id(node))
                .iter()
                .map(|edge| (key_text(self.keys[edge.target as usize]), edge.position))
                .collect();
            let walked = targets_of(self.bodies[node]);
            let walked: Vec<(&str, Position)> = walked
                .iter()
                .filter(|(target, _)| self.nodes.contains_key(target.as_ref()))
                .map(|(target, position)| (target.as_ref(), *position))
                .collect();
            debug_assert_eq!(named, walked, "a node's edges are its body's targets");
        }
    }

    fn len(&self) -> usize {
        self.keys.len()
    }

    fn edges_of(&self, node: u32) -> &[Edge] {
        let node = node as usize;
        let edges = &self.edges[self.first_edge[node] as usize..self.first_edge[node + 1] as usize];
        debug_assert!(
            edges
                .iter()
                .all(|edge| (edge.target as usize) < self.keys.len()),
            "every edge leads to a node of the graph"
        );
        edges
    }

    fn key(&self, node: u32) -> Arc<str> {
        self.keys[node as usize].map_or_else(|| Arc::from(ROOT_DEFINITION_KEY), Arc::clone)
    }

    fn keys_of(&self, nodes: impl IntoIterator<Item = u32>) -> AHashSet<Arc<str>> {
        nodes.into_iter().map(|node| self.key(node)).collect()
    }

    /// Each reference between two nodes, as the keys of the reader and of its target.
    pub(crate) fn references(&self) -> impl Iterator<Item = (Arc<str>, Arc<str>)> + '_ {
        (0..to_id(self.len())).flat_map(move |reader| {
            self.edges_of(reader)
                .iter()
                .map(move |edge| (self.key(reader), self.key(edge.target)))
        })
    }

    /// Make the root, which references nothing, reference every definition in place.
    fn root_reads_every_definition(&mut self) {
        let root = self.root as usize;
        let end = self.first_edge[root + 1] as usize;
        debug_assert_eq!(
            self.first_edge[root] as usize, end,
            "the root references nothing"
        );
        let mut edges = Vec::with_capacity(self.edges.len() + self.len());
        edges.extend_from_slice(&self.edges[..end]);
        edges.extend(
            (0..to_id(self.len()))
                .filter(|node| *node != self.root)
                .map(|target| Edge {
                    target,
                    position: Position::InPlace,
                }),
        );
        let added = to_id(edges.len() - end);
        edges.extend_from_slice(&self.edges[end..]);
        for offset in &mut self.first_edge[root + 1..] {
            *offset += added;
        }
        self.edges = edges;
    }

    /// Every node, in ascending order.
    fn all(&self) -> Vec<u32> {
        (0..to_id(self.len())).collect()
    }

    fn components(&self) -> Components {
        self.components_among(&self.all(), Edges::All, &mut self.places())
    }

    /// A blank `place` argument for [`Self::components_among`].
    fn places(&self) -> Vec<u32> {
        vec![NO_NODE; self.len()]
    }

    /// Tarjan's strongly connected components of the subgraph over `members`, ascending, and the
    /// edges `keep` selects; iterative so a deep graph cannot overflow the stack.
    ///
    /// Components come out in reverse topological order of the condensation. `place` maps a node
    /// to where it sits in `members`; it holds [`NO_NODE`] for every node before and after, so
    /// one buffer serves every call over one graph.
    fn components_among(&self, members: &[u32], keep: Edges, place: &mut [u32]) -> Components {
        debug_assert!(
            members.is_sorted_by(|left, right| left < right),
            "members are distinct and ascending"
        );
        debug_assert!(
            place.iter().all(|place| *place == NO_NODE),
            "no node is placed before the pass"
        );
        for (index, member) in members.iter().enumerate() {
            place[*member as usize] = to_id(index);
        }
        let mut index_of: Vec<u32> = vec![NO_NODE; members.len()];
        let mut low_of: Vec<u32> = vec![0; members.len()];
        let mut on_stack: Vec<bool> = vec![false; members.len()];
        let mut stack: Vec<u32> = Vec::new();
        let mut components = Components::default();
        let mut next_index = 0;

        for start in 0..members.len() {
            if index_of[start] != NO_NODE {
                continue;
            }
            // Each frame is a member plus how many of its edges have been looked at.
            let mut frames: Vec<(u32, usize)> = vec![(to_id(start), 0)];
            index_of[start] = next_index;
            low_of[start] = next_index;
            next_index += 1;
            stack.push(to_id(start));
            on_stack[start] = true;

            while let Some((node, cursor)) = frames.pop() {
                let local = node as usize;
                let edges = self.edges_of(members[local]);
                let next = edges[cursor..]
                    .iter()
                    .position(|edge| keep.keeps(*edge) && place[edge.target as usize] != NO_NODE);
                if let Some(offset) = next {
                    let target = place[edges[cursor + offset].target as usize];
                    let target_local = target as usize;
                    frames.push((node, cursor + offset + 1));
                    if index_of[target_local] == NO_NODE {
                        index_of[target_local] = next_index;
                        low_of[target_local] = next_index;
                        next_index += 1;
                        stack.push(target);
                        on_stack[target_local] = true;
                        frames.push((target, 0));
                    } else if on_stack[target_local] {
                        low_of[local] = low_of[local].min(index_of[target_local]);
                    }
                    continue;
                }

                // Every edge looked at: close the member and propagate its low-link to the caller.
                if low_of[local] == index_of[local] {
                    while let Some(member) = stack.pop() {
                        on_stack[member as usize] = false;
                        components.members.push(members[member as usize]);
                        if member == node {
                            break;
                        }
                    }
                    components.ends.push(to_id(components.members.len()));
                }
                if let Some(&(parent, _)) = frames.last() {
                    let parent = parent as usize;
                    low_of[parent] = low_of[parent].min(low_of[local]);
                }
            }
        }
        for member in members {
            place[*member as usize] = NO_NODE;
        }
        components
    }

    /// Whether `component` contains a cycle over the edges `keep` selects.
    fn is_cyclic(&self, component: &[u32], keep: Edges) -> bool {
        match component {
            [only] => self
                .edges_of(*only)
                .iter()
                .any(|edge| edge.target == *only && keep.keeps(*edge)),
            _ => component.len() > 1,
        }
    }

    /// The members of cyclic components whose internal cycles all pass through a
    /// [`Position::Consuming`] edge.
    fn guarded_members(&self, components: &Components) -> Vec<u32> {
        let mut guarded = Vec::new();
        let mut place = self.places();
        for component in components
            .iter()
            .filter(|component| self.is_cyclic(component, Edges::All))
        {
            let mut members = component.to_vec();
            members.sort_unstable();
            let unguarded = self.in_place_cycle_members(&members, &mut place);
            let kept: Vec<u32> = members
                .iter()
                .copied()
                .filter(|member| unguarded.binary_search(member).is_err())
                .collect();
            // Filtering can leave nothing to prove, which ordinary simplification already handles.
            if self
                .components_among(&kept, Edges::All, &mut place)
                .iter()
                .any(|inner| self.is_cyclic(inner, Edges::All))
            {
                guarded.extend(kept);
            }
        }
        guarded
    }

    /// Members of `component`, ascending, lying on a cycle made only of in-place edges, which no
    /// assumption may include; returned ascending.
    ///
    /// Excluding just these keeps a well-founded member provable when an ill-founded one shares its
    /// component; dropping them can only destroy cycles among the rest.
    fn in_place_cycle_members(&self, component: &[u32], place: &mut [u32]) -> Vec<u32> {
        let mut members: Vec<u32> = self
            .components_among(component, Edges::InPlaceOnly, place)
            .iter()
            .filter(|inner| self.is_cyclic(inner, Edges::InPlaceOnly))
            .flatten()
            .copied()
            .collect();
        members.sort_unstable();
        members
    }

    /// Whether `node`'s body is built solely from references to `members`.
    fn names_only(&self, node: u32, members: &[bool], is_reference_combination: &[bool]) -> bool {
        is_reference_combination[node as usize]
            && !self.names_outside[node as usize]
            && self
                .edges_of(node)
                .iter()
                .all(|edge| members[edge.target as usize])
    }

    /// Per node, whether its body is made of references alone, under `allOf` and `anyOf`.
    fn reference_combinations(&self) -> Vec<bool> {
        self.bodies
            .iter()
            .map(|body| is_reference_combination(body))
            .collect()
    }
}

/// The definition keys `root` reaches, and the targets of the root and of every body it reaches.
///
/// `known` holds the targets of bodies walked before.
pub(crate) fn reachable_targets(
    root: &Schema,
    definitions: &DefinitionMap,
    known: &KnownTargets,
) -> (AHashSet<Arc<str>>, KnownTargets) {
    let mut reached: AHashSet<Arc<str>> = AHashSet::new();
    let mut kept = KnownTargets::default();
    let root_targets = known.get_or_walk(root);
    kept.insert(root, Arc::clone(&root_targets));
    let mut pending = vec![root_targets];
    while let Some(targets) = pending.pop() {
        for (target, _) in targets.iter() {
            if target.as_ref() == ROOT_DEFINITION_KEY || reached.contains(target) {
                continue;
            }
            let Some((key, body)) = definitions.get_key_value(target) else {
                continue;
            };
            reached.insert(Arc::clone(key));
            let targets = known.get_or_walk(body);
            kept.insert(body, Arc::clone(&targets));
            pending.push(targets);
        }
    }
    (reached, kept)
}

/// [`ReferenceGraph`] over `parsed`, reading the targets its parse already walked.
pub(crate) fn reference_graph_of(parsed: &ParseOutput) -> ReferenceGraph<'_> {
    ReferenceGraph::over(&parsed.root, &parsed.definitions, &parsed.known_targets)
}

/// The targets of bodies already walked, by the body itself, so a body several reads share is
/// walked once.
#[derive(Clone, Default)]
pub(crate) struct KnownTargets(AHashMap<usize, KnownBody>);

#[derive(Clone)]
struct KnownBody {
    /// Held only so that no other body can take the address it is keyed by.
    _pinned: Schema,
    targets: Targets,
}

impl KnownTargets {
    /// The targets `body` references, walking it when it is not known.
    fn get_or_walk(&self, body: &Schema) -> Targets {
        match self.0.get(&body.address()) {
            Some(known) => {
                debug_assert!(
                    known.targets == targets_of(body),
                    "a known body references the targets kept for it"
                );
                Arc::clone(&known.targets)
            }
            None => targets_of(body),
        }
    }

    pub(crate) fn remove(&mut self, body: &Schema) {
        self.0.remove(&body.address());
    }

    pub(crate) fn extend(&mut self, other: KnownTargets) {
        self.0.extend(other.0);
    }

    pub(crate) fn insert(&mut self, body: &Schema, targets: Targets) {
        self.0.insert(
            body.address(),
            KnownBody {
                _pinned: body.clone(),
                targets,
            },
        );
    }
}

/// The targets `body` references and how.
pub(crate) fn targets_of(body: &Schema) -> Targets {
    let mut found = Vec::new();
    collect_classified_references(body, Position::InPlace, &mut found);
    // Over the whole pair: a body reaching one target both in place and under a consuming
    // keyword must keep both edges, or `guarded_members` qualifies an ill-founded cycle.
    found.sort_unstable();
    found.dedup();
    // `Arc::clone`, not `Arc::from`: the IR already holds each target as an `Arc<str>`.
    found
        .into_iter()
        .map(|(uri, position)| (Arc::clone(uri), position))
        .collect()
}

/// Every definition key on a reference cycle. Following one leads back to where it started and
/// never finishes, so callers leave these unresolved.
///
/// Built on the same component pass the emptiness proofs use, so the keys found do not depend on
/// visit order.
pub(crate) fn cyclic_definition_keys(
    definitions: &DefinitionMap,
    within: &BTreeSet<Arc<str>>,
) -> BTreeSet<Arc<str>> {
    // A target nothing reaches is on no cycle anything enters, so building the graph over what the
    // operands reach drops whole `$defs` maps while finding the same keys.
    if within.is_empty() {
        return BTreeSet::new();
    }
    let reachable: DefinitionMap = definitions
        .iter()
        .filter(|(uri, _)| within.contains(*uri))
        .map(|(uri, body)| (Arc::clone(uri), body.clone()))
        .collect();
    // `#` is not a key of the map, so nothing resolves through it: the graph covers the definitions
    // alone, against a root that references nothing.
    let root = Schema::truthy();
    let graph = ReferenceGraph::over(&root, &reachable, &KnownTargets::default());
    graph
        .components()
        .iter()
        .filter(|component| graph.is_cyclic(component, Edges::All))
        .flatten()
        .filter(|node| **node != graph.root)
        .map(|node| graph.key(*node))
        .collect()
}

/// The definition keys in an order that puts a body after every body it reads, except among the
/// bodies of one cycle.
#[derive(PartialEq)]
pub(crate) struct DependencyOrder {
    pub(crate) keys: Vec<Arc<str>>,
    /// The keys on a reference cycle, the cycles through `#` included.
    pub(crate) cyclic: BTreeSet<Arc<str>>,
    /// Whether the root or a definition is on a reference cycle.
    pub(crate) has_cycles: bool,
}

pub(crate) fn dependency_order(root: &Schema, definitions: &DefinitionMap) -> DependencyOrder {
    let graph = ReferenceGraph::over(root, definitions, &KnownTargets::default());
    order_of(&graph.components(), &graph, definitions)
}

/// [`dependency_order`] from the components of `graph`.
fn order_of(
    components: &Components,
    graph: &ReferenceGraph<'_>,
    definitions: &DefinitionMap,
) -> DependencyOrder {
    let mut keys = Vec::with_capacity(definitions.len());
    let mut cyclic = BTreeSet::new();
    let mut has_cycles = false;
    // Tarjan hands a component back once everything it reaches is out, so targets come first.
    for component in components.iter() {
        let is_on_cycle = graph.is_cyclic(component, Edges::All);
        has_cycles |= is_on_cycle;
        // The graph holds the root and every definition, and nothing else.
        for node in component {
            let Some(key) = graph.keys[*node as usize] else {
                continue;
            };
            debug_assert!(
                definitions.contains_key(key),
                "a component holds only nodes of the graph"
            );
            if is_on_cycle {
                cyclic.insert(Arc::clone(key));
            }
            keys.push(Arc::clone(key));
        }
    }
    DependencyOrder {
        keys,
        cyclic,
        has_cycles,
    }
}

/// The keys of each reference cycle among the root and `definitions`, one list per strongly
/// connected component, the root left out.
pub(crate) fn cycles(root: &Schema, definitions: &DefinitionMap) -> Vec<Vec<Arc<str>>> {
    let graph = ReferenceGraph::over(root, definitions, &KnownTargets::default());
    graph
        .components()
        .iter()
        .filter(|component| graph.is_cyclic(component, Edges::All))
        .map(|component| {
            component
                .iter()
                .filter_map(|node| graph.keys[*node as usize].map(Arc::clone))
                .collect::<Vec<_>>()
        })
        .filter(|cycle| !cycle.is_empty())
        .collect()
}

/// Every definition key, ordered so a body comes after every body it reads. Only the bodies on one
/// cycle have no such order among themselves.
pub(crate) fn targets_first(definitions: &DefinitionMap) -> Vec<Arc<str>> {
    let root = Schema::truthy();
    let graph = ReferenceGraph::over(&root, definitions, &KnownTargets::default());
    graph
        .components()
        .iter()
        .flatten()
        .filter_map(|node| graph.keys[*node as usize].map(Arc::clone))
        .collect()
}

/// Every key of `graph` on a cyclic component whose internal cycles all pass through a
/// [`Position::Consuming`] edge. The rest keep their references symbolic.
///
/// Flat, not grouped: one hypothesis covers every member at once, so the grouping the component
/// pass produces has no consumer.
fn guarded_members_of(graph: &ReferenceGraph<'_>, components: &Components) -> AHashSet<Arc<str>> {
    graph.keys_of(graph.guarded_members(components))
}

/// The targets of `definitions` every cycle through which passes a consuming position.
///
/// `#` names a root the map does not hold, so a cycle through it is invisible here. The root is
/// taken to name every target in place, which leaves out any target reaching `#` in place.
pub(crate) fn guarded_targets(definitions: &DefinitionMap) -> AHashSet<Arc<str>> {
    let root = Schema::truthy();
    let mut graph = ReferenceGraph::over(&root, definitions, &KnownTargets::default());
    graph.root_reads_every_definition();
    let mut guarded = graph.guarded_members(&graph.components());
    guarded.retain(|node| *node != graph.root);
    graph.keys_of(guarded)
}

/// Definition keys on a cycle whose every edge is in place.
pub(crate) fn in_place_cycle_keys(
    root: &Schema,
    definitions: &DefinitionMap,
) -> AHashSet<Arc<str>> {
    // A cycle through a key the root reaches holds only keys the root reaches.
    let graph = ReferenceGraph::reachable(root, definitions, &KnownTargets::default());
    let mut found = Vec::new();
    let mut place = graph.places();
    for component in graph
        .components()
        .iter()
        .filter(|component| graph.is_cyclic(component, Edges::All))
    {
        let mut members = component.to_vec();
        members.sort_unstable();
        found.extend(graph.in_place_cycle_members(&members, &mut place));
    }
    graph.keys_of(found)
}

/// Whether `root` reads itself back on the same value through a body that inverts its operand.
///
/// The root is the target of its own `#`. The validator's result on a cycle through `not` or
/// `oneOf` depends on where it enters the cycle, so on such a cycle a copy of the root's body
/// accepts other values than the root does.
pub(crate) fn root_inverts_on_an_in_place_cycle(
    root: &Schema,
    definitions: &DefinitionMap,
) -> bool {
    // A way back to the root on one value passes only bodies the root reaches on that value.
    let mut bodies = DefinitionMap::new();
    let mut reaches_root = false;
    let mut pending = Vec::new();
    collect_in_place_references(root, &mut pending);
    while let Some(uri) = pending.pop() {
        if uri.as_ref() == ROOT_DEFINITION_KEY {
            reaches_root = true;
            continue;
        }
        let Some((uri, body)) = definitions.get_key_value(uri.as_ref()) else {
            continue;
        };
        if bodies.insert(Arc::clone(uri), body.clone()).is_none() {
            collect_in_place_references(body, &mut pending);
        }
    }
    if !reaches_root {
        return false;
    }
    let graph = ReferenceGraph::over(root, &bodies, &KnownTargets::default());
    graph
        .components_among(&graph.all(), Edges::InPlaceOnly, &mut graph.places())
        .iter()
        .find(|component| component.contains(&graph.root))
        .is_some_and(|component| {
            graph.is_cyclic(component, Edges::InPlaceOnly)
                && component
                    .iter()
                    .any(|node| inverts(graph.bodies[*node as usize]))
        })
}

/// The pointers `schema` reads against the value it is itself read on.
fn collect_in_place_references(schema: &Schema, out: &mut Vec<Arc<str>>) {
    let mut found = Vec::new();
    collect_classified_references(schema, Position::InPlace, &mut found);
    out.extend(
        found
            .into_iter()
            .filter(|(_, position)| *position == Position::InPlace)
            .map(|(uri, _)| Arc::clone(uri)),
    );
}

/// `value`'s canonical form with every resolved target replaced by `false` or `true`, and the
/// order of its bodies where it holds a reference.
pub(crate) fn simplify_definitions<'a>(
    parsed: ParseOutput,
    value: &'a Value,
    ctx: &CanonicalizationContext,
    resolver: &Resolver<'a>,
) -> Result<(ParseOutput, Option<DependencyOrder>), CanonicalizationError> {
    let resolved = resolve_definitions(&parsed, |assumptions, pruning| {
        parse::parse_with(value, ctx, resolver, assumptions, pruning)
    })?;
    Ok((resolved.simplified.unwrap_or(parsed), resolved.order))
}

/// What [`resolve_definitions`] settles on.
pub(crate) struct Resolved {
    /// The re-parsed form, or `None` where nothing is resolved.
    pub(crate) simplified: Option<ParseOutput>,
    /// The order of the bodies of the form settled on, where the proofs read its reference graph.
    pub(crate) order: Option<DependencyOrder>,
}

/// What `parse` makes of the document behind `first`, its form without assumptions, once every
/// resolved target is replaced by `false` or `true`.
///
/// Applying a proof simplifies definitions it did not name, which can expose a cycle the previous
/// round missed, so this repeats until nothing new is resolved and re-canonicalizing the result
/// simplifies nothing further.
pub(crate) fn resolve_definitions<E>(
    first: &ParseOutput,
    parse: impl Fn(&Assumptions, Pruning) -> Result<Option<ParseOutput>, E>,
) -> Result<Resolved, E> {
    // Terminates because both sets only grow, into the document's finite set of keys.
    let mut assumptions = Assumptions::default();
    let mut simplified: Option<ParseOutput> = None;
    loop {
        let parsed = simplified.as_ref().unwrap_or(first);
        let mut grew = false;
        // Without a reference there is no graph, no cycle, and nothing to prove.
        let graph = parsed.has_references.then(|| reference_graph_of(parsed));
        let components = graph
            .as_ref()
            .map_or_else(Components::default, ReferenceGraph::components);
        // Proving a target empty can leave a cycle with nothing on it, and removing one can
        // leave a target provably empty, so neither order is enough - only running both to a fixed
        // point is.
        // An inversion cannot appear on a cycle over a round that already resolved a target as
        // `true`: that only ever replaces a reference with `true`, which neither closes a cycle nor,
        // under `allOf` or `anyOf` - the only operators a qualifying body is built from - puts an
        // inversion anywhere.
        debug_assert!(
            graph
                .as_ref()
                .is_none_or(|graph| !inverts_on_a_cycle(graph, &components))
                || assumptions.accepts_all.is_empty(),
            "resolving a target as `true` never puts an inversion over a later round"
        );
        if let Some(graph) = &graph {
            for uri in unconstrained_members(graph, &components) {
                grew |= assumptions.accepts_all.insert(uri);
            }
            for uri in resolve_empty_definitions(parsed, graph, &components, &parse, &assumptions)?
            {
                grew |= assumptions.empty.insert(uri);
            }
        }
        if !grew {
            let order = graph
                .as_ref()
                .map(|graph| order_of(&components, graph, &parsed.definitions));
            return Ok(Resolved { simplified, order });
        }
        drop(graph);
        // Degrading to `Raw` leaves the proofs unapplied, which reports less but is safe.
        let Some(reparsed) = parse(&assumptions, Pruning::Prune)? else {
            return Ok(Resolved {
                simplified,
                order: None,
            });
        };
        simplified = Some(reparsed);
    }
}

/// Whether a proof could still resolve a body of `parsed` on a reference cycle to `true` or `false`.
///
/// `cyclic` holds every definition on a cycle.
pub(crate) fn may_resolve_a_cycle(parsed: &ParseOutput, cyclic: &BTreeSet<Arc<str>>) -> bool {
    let graph = reference_graph_of(parsed);
    let every_node = vec![true; graph.len()];
    let is_reference_combination = graph.reference_combinations();
    // Bodies that accept every value through a cycle name nothing but references, and the cycle
    // passes through at least one of them.
    let may_accept_all = cyclic
        .iter()
        .map(AsRef::as_ref)
        .chain(iter::once(ROOT_DEFINITION_KEY))
        .any(|key| {
            graph
                .nodes
                .get(key)
                .is_some_and(|node| graph.names_only(*node, &every_node, &is_reference_combination))
        });
    let components = graph.components();
    // `reference_to_definition` is the only producer of `Reference`, so without one no body
    // accepts every value through a cycle.
    (may_accept_all
        && parsed.has_references
        && !unconstrained_members(&graph, &components).is_empty())
        || !plausible_assumptions(parsed, guarded_members_of(&graph, &components)).is_empty()
}

/// Keys whose body names nothing but other such keys.
///
/// Closed under the reference edges and free of assertions, so every walk out of a member stays
/// inside the set forever without reaching one.
///
/// `components` are the ones [`ReferenceGraph::components`] found in `graph`.
fn unconstrained_members(
    graph: &ReferenceGraph<'_>,
    components: &Components,
) -> AHashSet<Arc<str>> {
    // `reference_to_definition` is the only producer of `Reference`, so a graph exists only where
    // a body may qualify. A member accepts every value wherever it is named, `not` and `oneOf`
    // included. A cycle through `not` or `oneOf` is another matter: it has no fixed point, so what
    // it accepts depends on the validator, and resolving a member it reads changes that result.
    // Both gates read the current IR, so a later round still resolves what an earlier one declined.
    //
    // e.g.  {"$defs": {"a": {"$ref": "#/$defs/a"}}, "not": {"$ref": "#/$defs/a"}}  =>  false
    if inverts_on_a_cycle(graph, components) {
        return AHashSet::default();
    }
    let mut members = vec![true; graph.len()];
    let is_reference_combination = graph.reference_combinations();
    // Who names each node, so dropping one revisits only the bodies that named it rather than
    // re-testing every member - a plain alias chain drops one key per sweep otherwise.
    // The nodes naming node `n` are `named_by[first_namer[n]..first_namer[n + 1]]`.
    let mut first_namer = vec![0_u32; graph.len() + 1];
    for edge in &graph.edges {
        first_namer[edge.target as usize + 1] += 1;
    }
    for node in 0..graph.len() {
        first_namer[node + 1] += first_namer[node];
    }
    let mut filled = first_namer.clone();
    let mut named_by = vec![NO_NODE; graph.edges.len()];
    for node in 0..to_id(graph.len()) {
        for edge in graph.edges_of(node) {
            let slot = &mut filled[edge.target as usize];
            named_by[*slot as usize] = node;
            *slot += 1;
        }
    }
    // Terminates because a node is enqueued once at the start and once per removal, and removals
    // are bounded by the member count.
    let mut queue: Vec<u32> = graph.all();
    while let Some(node) = queue.pop() {
        if !members[node as usize] {
            continue;
        }
        if graph.names_only(node, &members, &is_reference_combination) {
            continue;
        }
        members[node as usize] = false;
        queue.extend_from_slice(
            &named_by[first_namer[node as usize] as usize..first_namer[node as usize + 1] as usize],
        );
    }
    graph.keys_of((0..to_id(graph.len())).filter(|node| members[*node as usize]))
}

/// Whether a body on a reference cycle inverts its operand.
fn inverts_on_a_cycle(graph: &ReferenceGraph<'_>, components: &Components) -> bool {
    components
        .iter()
        .filter(|component| graph.is_cyclic(component, Edges::All))
        .flatten()
        .any(|node| inverts(graph.bodies[*node as usize]))
}

fn inverts(schema: &Schema) -> bool {
    Nodes::of(schema).any(|node| match node.kind() {
        SchemaKind::Not(_) | SchemaKind::OneOf(_) => true,
        // `NameFails(S)` is `not(for every key, S(key))`: widening `S` narrows it, whatever `S`
        // holds, so any violation requirement at all inverts, not only one whose own body does.
        SchemaKind::Object(leaf) => !leaf.get().violations.is_empty(),
        SchemaKind::TypedGroup { .. }
        | SchemaKind::AllOf(_)
        | SchemaKind::AnyOf(_)
        | SchemaKind::Array(_)
        | SchemaKind::MultiType(_)
        | SchemaKind::Reference(_)
        | SchemaKind::String(_)
        | SchemaKind::Integer(_)
        | SchemaKind::Number(_)
        | SchemaKind::Const(_)
        | SchemaKind::Enum(_)
        | SchemaKind::True
        | SchemaKind::False
        | SchemaKind::Raw(_) => false,
    })
}

/// Whether `schema` is built solely from references, under `allOf` and `anyOf`.
fn is_reference_combination(schema: &Schema) -> bool {
    match schema.kind() {
        SchemaKind::Reference(_) => true,
        SchemaKind::AllOf(branches) | SchemaKind::AnyOf(branches) => {
            branches.as_slice().iter().all(is_reference_combination)
        }
        // `not` and `oneOf` invert their operand, so a cycle through one has no fixed point at all.
        SchemaKind::Not(_)
        | SchemaKind::OneOf(_)
        | SchemaKind::TypedGroup { .. }
        | SchemaKind::Array(_)
        | SchemaKind::Object(_)
        | SchemaKind::MultiType(_)
        | SchemaKind::String(_)
        | SchemaKind::Integer(_)
        | SchemaKind::Number(_)
        | SchemaKind::Const(_)
        | SchemaKind::Enum(_)
        | SchemaKind::True
        | SchemaKind::False
        | SchemaKind::Raw(_) => false,
    }
}

/// Definitions proven to accept no value, given `parsed` is `value`'s current canonical form.
///
/// Assume every guarded member empty at once, re-parse under that hypothesis, drop the members that
/// did not come back `false`, repeat. Every cycle through a survivor consumes part of the
/// instance, so the assumption is well-founded and the survivors accept no value.
///
/// One parse per round, not one per member: the hypothesis is the same for all of them.
///
/// `proven` holds earlier rounds' results. `parsed` reflects them, `value` does not, so every
/// hypothesis includes `proven` beside the assumptions under test.
fn resolve_empty_definitions<E>(
    parsed: &ParseOutput,
    graph: &ReferenceGraph<'_>,
    components: &Components,
    parse: &impl Fn(&Assumptions, Pruning) -> Result<Option<ParseOutput>, E>,
    proven: &Assumptions,
) -> Result<AHashSet<Arc<str>>, E> {
    let mut assumed = guarded_members_of(graph, components);
    // A target resolved as `true` cannot also be resolved as `false`: `reference_to_definition`
    // reads one set before the other, so an overlap would silently pick a winner.
    assumed.retain(|key| !proven.accepts_all.contains(key));
    let mut assumed = plausible_assumptions(parsed, assumed);
    // Terminates because a continuing round drops at least one assumption.
    while !assumed.is_empty() {
        let hypothesis = Assumptions {
            empty: proven.empty.union(&assumed).cloned().collect(),
            accepts_all: proven.accepts_all.clone(),
            finished: proven.finished.clone(),
        };
        // A hypothesis that keeps the document `Raw` proves nothing; giving up reports less but is
        // safe.
        // Replacing every reference to a key makes its body unreachable, and that body decides
        // whether the assumption held, so it is kept.
        let Some(hypothetical) = parse(&hypothesis, Pruning::Keep)? else {
            return Ok(AHashSet::default());
        };
        let survivors: AHashSet<Arc<str>> = assumed
            .iter()
            .filter(|key| parses_to_false(key, &hypothetical))
            .cloned()
            .collect();
        if survivors.len() == assumed.len() {
            return Ok(assumed);
        }
        assumed = plausible_assumptions(parsed, survivors);
    }
    Ok(assumed)
}

/// Whether substituting `False` for `assumed` could make `schema` itself `False`.
///
/// A necessary condition checked on the built IR, so cycles recursing only through optional
/// positions never pay for a hypothesis parse. Saying yes only costs one; the parse still decides.
fn may_become_false(schema: &Schema, assumed: &AHashSet<Arc<str>>) -> bool {
    match schema.kind() {
        SchemaKind::False => true,
        SchemaKind::Reference(uri) => assumed.contains(uri.as_ref()),
        SchemaKind::TypedGroup { body, .. } => may_become_false(body, assumed),
        // One failing `allOf` branch is enough; a union needs every branch to fail.
        SchemaKind::AllOf(branches) => branches
            .as_slice()
            .iter()
            .any(|b| may_become_false(b, assumed)),
        SchemaKind::AnyOf(branches) => branches
            .as_slice()
            .iter()
            .all(|b| may_become_false(b, assumed)),
        SchemaKind::OneOf(branches) => branches.iter().all(|b| may_become_false(b, assumed)),
        SchemaKind::Array(leaf) => {
            let leaf = leaf.get();
            // An index is required when the minimum length reaches past it.
            let index_required = |index: usize| {
                leaf.lengths.minimum.as_ref().is_some_and(|minimum| {
                    u64::try_from(index)
                        .ok()
                        .and_then(|index| index.checked_add(1))
                        .is_some_and(|reach| *minimum >= BoundCardinality::from(reach))
                })
            };
            let prefix_may_fail =
                leaf.prefix.iter().enumerate().any(|(index, schema)| {
                    index_required(index) && may_become_false(schema, assumed)
                });
            let items_may_fail = leaf.items.as_ref().is_some_and(|schema| {
                index_required(leaf.prefix.len()) && may_become_false(schema, assumed)
            });
            let contains_may_fail = leaf.contains.iter().any(|contains| {
                !contains.effective_minimum().is_zero()
                    && may_become_false(&contains.schema, assumed)
            });
            prefix_may_fail || items_may_fail || contains_may_fail
        }
        SchemaKind::Object(leaf) => {
            let leaf = leaf.get();
            // An object that must have a key, none of which can be named, accepts nothing.
            let requires_a_key = !leaf.required.is_empty()
                || leaf
                    .sizes
                    .minimum
                    .as_ref()
                    .is_some_and(|minimum| !minimum.is_zero());
            let names_may_fail = requires_a_key
                && (leaf
                    .property_names
                    .as_ref()
                    .is_some_and(|schema| may_become_false(schema, assumed))
                    // A violation is a rule some key must break, not a constraint every key must satisfy.
                    || leaf.violations.iter().any(|violation| match violation {
                        ObjectViolation::NameFails(_)
                        | ObjectViolation::UndeclaredValueFails { .. }
                        | ObjectViolation::PatternValueFails { .. } => false,
                    }));
            // With no `required` key and no `properties`, any key `minProperties` asks for falls
            // under `patternProperties` or `additionalProperties`. Deciding which pattern matches a
            // key needs the pattern engine, so any of them counts. Widening this to named
            // properties would send every `required` object with an optional recursive property
            // through a hypothesis parse.
            let catch_all_may_fail = requires_a_key
                && leaf.required.is_empty()
                && leaf.properties.is_empty()
                && (leaf
                    .pattern_properties
                    .values()
                    .any(|schema| may_become_false(schema, assumed))
                    || leaf
                        .additional
                        .as_ref()
                        .is_some_and(|schema| may_become_false(schema, assumed)));
            // A required key must be present; an optional one accepting nothing forbids its key.
            let required_may_fail =
                leaf.required
                    .iter()
                    .any(|key| match leaf.properties.get(key) {
                        Some(schema) => may_become_false(schema, assumed),
                        None => {
                            leaf.pattern_properties
                                .values()
                                .any(|schema| may_become_false(schema, assumed))
                                || leaf
                                    .additional
                                    .as_ref()
                                    .is_some_and(|schema| may_become_false(schema, assumed))
                        }
                    });
            names_may_fail || catch_all_may_fail || required_may_fail
        }
        SchemaKind::Not(_)
        | SchemaKind::MultiType(_)
        | SchemaKind::String(_)
        | SchemaKind::Integer(_)
        | SchemaKind::Number(_)
        | SchemaKind::Const(_)
        | SchemaKind::Enum(_)
        | SchemaKind::True
        | SchemaKind::Raw(_) => false,
    }
}

/// `assumed` grown with every definition, and the document root, that could become `false` once the
/// assumptions hold.
///
/// A cycle can collapse through a definition outside it, so filtering against the bare assumptions
/// would miss those.
fn possibly_false_closure(
    parsed: &ParseOutput,
    assumed: &AHashSet<Arc<str>>,
) -> AHashSet<Arc<str>> {
    let mut candidates = assumed.clone();
    let root = Arc::from(ROOT_DEFINITION_KEY);
    loop {
        let mut grew = false;
        for (key, body) in parsed.definitions.iter().chain([(&root, &parsed.root)]) {
            if !candidates.contains(key) && may_become_false(body, &candidates) {
                candidates.insert(Arc::clone(key));
                grew = true;
            }
        }
        if !grew {
            return candidates;
        }
    }
}

/// Shrink `assumed` to the members that could still become `false`, until the set stops changing.
fn plausible_assumptions(
    parsed: &ParseOutput,
    mut assumed: AHashSet<Arc<str>>,
) -> AHashSet<Arc<str>> {
    // The loop below would sweep every definition to produce a subset of the empty set.
    if assumed.is_empty() {
        return assumed;
    }
    loop {
        let candidates = possibly_false_closure(parsed, &assumed);
        let kept: AHashSet<Arc<str>> = assumed
            .iter()
            .filter(|key| {
                body_of(parsed, key).is_some_and(|body| may_become_false(body, &candidates))
            })
            .cloned()
            .collect();
        if kept.len() == assumed.len() {
            return kept;
        }
        assumed = kept;
    }
}

/// Whether `key`'s body came back `false` from a parse under the round's hypothesis.
fn parses_to_false(key: &Arc<str>, hypothetical: &ParseOutput) -> bool {
    body_of(hypothetical, key).is_some_and(|body| matches!(body.kind(), SchemaKind::False))
}

/// The body a graph node names: [`ROOT_DEFINITION_KEY`] is the parse root, everything else a
/// definition.
fn body_of<'a>(parsed: &'a ParseOutput, key: &str) -> Option<&'a Schema> {
    if key == ROOT_DEFINITION_KEY {
        Some(&parsed.root)
    } else {
        parsed.definitions.get(key)
    }
}

#[cfg(test)]
mod tests {
    use serde_json::{json, Value};
    use test_case::test_case;

    use super::*;

    // The parse output for `schema`, which is what the pass consumes.
    fn parsed_of(schema: &Value) -> ParseOutput {
        let registry = referencing::Registry::new()
            .add(
                "json-schema:///",
                referencing::Draft::Draft202012.create_resource_ref(schema),
            )
            .expect("the fixture is a resource")
            .draft(referencing::Draft::Draft202012)
            .prepare()
            .expect("the registry prepares");
        let resolver = registry
            .resolver(referencing::uri::from_str("json-schema:///").expect("a valid base URI"));
        let ctx = CanonicalizationContext::new(
            referencing::Draft::Draft202012,
            crate::options::PatternEngineOptions::default(),
            false,
        );
        parse::parse(schema, &ctx, &resolver, None)
            .expect("the fixture parses")
            .0
            .expect("the fixture is modeled")
    }

    // The position of `schema`'s single `#` self-reference.
    fn self_reference_position(schema: &Value) -> Position {
        let parsed = parsed_of(schema);
        let mut found = Vec::new();
        collect_classified_references(&parsed.root, Position::InPlace, &mut found);
        let positions: Vec<Position> = found
            .into_iter()
            .filter(|(uri, _)| uri.as_ref() == "#")
            .map(|(_, position)| position)
            .collect();
        assert_eq!(
            positions.len(),
            1,
            "the fixture holds exactly one self-reference, found {positions:?}"
        );
        positions[0]
    }

    #[test_case(&json!({"properties": {"a": {"$ref": "#"}}}), Position::Consuming ; "properties")]
    #[test_case(&json!({"patternProperties": {"^a": {"$ref": "#"}}}), Position::Consuming ; "pattern_properties")]
    #[test_case(&json!({"type": "object", "additionalProperties": {"$ref": "#"}}), Position::Consuming ; "additional_properties")]
    #[test_case(&json!({"type": "object", "propertyNames": {"$ref": "#"}}), Position::Consuming ; "property_names")]
    #[test_case(&json!({"type": "array", "items": {"$ref": "#"}}), Position::Consuming ; "items")]
    #[test_case(&json!({"type": "array", "prefixItems": [{"$ref": "#"}]}), Position::Consuming ; "prefix_items")]
    #[test_case(&json!({"contains": {"$ref": "#"}}), Position::Consuming ; "contains")]
    #[test_case(&json!({"allOf": [{"$ref": "#"}, {"type": "integer"}]}), Position::InPlace ; "all_of")]
    #[test_case(&json!({"anyOf": [{"$ref": "#"}, {"type": "integer"}]}), Position::InPlace ; "any_of")]
    #[test_case(&json!({"not": {"$ref": "#"}}), Position::InPlace ; "not")]
    fn classifies_reference_position(schema: &Value, expected: Position) {
        assert_eq!(self_reference_position(schema), expected);
    }

    #[test]
    fn nesting_below_a_consuming_position_stays_consuming() {
        let schema = json!({"properties": {"a": {"anyOf": [{"$ref": "#"}, {"type": "null"}]}}});
        assert_eq!(self_reference_position(&schema), Position::Consuming);
    }

    // The graph the pass sees, built from the parse rather than the emitted form, so a fixture
    // does not have to be one the pass leaves alone.
    fn guarded(schema: &Value) -> Vec<String> {
        let parsed = parsed_of(schema);
        let graph =
            ReferenceGraph::over(&parsed.root, &parsed.definitions, &KnownTargets::default());
        let mut names: Vec<String> = guarded_members_of(&graph, &graph.components())
            .iter()
            .map(ToString::to_string)
            .collect();
        names.sort();
        names
    }

    #[test]
    fn a_consuming_self_cycle_qualifies() {
        let schema = json!({"type": "object", "properties": {"a": {"$ref": "#"}}});
        assert_eq!(guarded(&schema), vec!["#".to_string()]);
    }

    // The cycle the pass decides. Reachable only because the graph is built from the parse: the
    // emitted form of this document is `false`, with no graph left to inspect.
    #[test]
    fn a_required_consuming_self_cycle_qualifies() {
        let schema =
            json!({"type": "object", "required": ["a"], "properties": {"a": {"$ref": "#"}}});
        assert_eq!(guarded(&schema), vec!["#".to_string()]);
    }

    #[test]
    fn an_in_place_self_cycle_is_excluded() {
        let schema = json!({"$ref": "#/$defs/a", "$defs": {"a": {"allOf": [{"$ref": "#/$defs/a"}, {"type": "integer"}]}}});
        assert_eq!(guarded(&schema), Vec::<String>::new());
    }

    // Every cycle here passes through the consuming edge.
    #[test]
    fn a_mixed_cycle_qualifies() {
        let schema = json!({
            "$ref": "#/$defs/a",
            "$defs": {
                "a": {"allOf": [{"$ref": "#/$defs/b"}, {"type": "object"}]},
                "b": {"type": "object", "properties": {"x": {"$ref": "#/$defs/a"}}}
            }
        });
        assert_eq!(
            guarded(&schema),
            vec!["#/$defs/a".to_string(), "#/$defs/b".to_string()]
        );
    }

    // A member keeping a consuming cycle of its own stays guarded when an ill-founded member
    // shares its component; one whose only cycle ran through the excluded member does not.
    #[test]
    fn only_the_ill_founded_member_is_excluded() {
        let schema = json!({
            "$ref": "#/$defs/a",
            "$defs": {
                "a": {"type": "object", "properties": {
                    "x": {"$ref": "#/$defs/a"},
                    "y": {"$ref": "#/$defs/b"}
                }},
                "b": {"anyOf": [{"$ref": "#/$defs/b"}, {"$ref": "#/$defs/a"}]}
            }
        });
        assert_eq!(guarded(&schema), vec!["#/$defs/a".to_string()]);
    }

    #[test]
    fn an_acyclic_document_has_no_members() {
        let schema = json!({"$ref": "#/$defs/a", "$defs": {"a": {"type": "integer"}}});
        assert_eq!(guarded(&schema), Vec::<String>::new());
    }
}
