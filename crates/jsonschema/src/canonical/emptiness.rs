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
    ir::{BoundCardinality, ObjectViolation, Schema, SchemaKind},
    parse::{self, Assumptions, ParseOutput, Pruning},
    schema::DefinitionMap,
    CanonicalizationError, ROOT_DEFINITION_KEY,
};

/// Where a reference sits relative to the instance being validated.
///
/// A purely [`Position::InPlace`] cycle is ill-founded: what it accepts depends on the validator,
/// so it must never be assumed empty.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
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
/// [`Position::Consuming`].
pub(crate) fn collect_classified_references<'a>(
    schema: &'a Schema,
    position: Position,
    out: &mut Vec<(&'a Arc<str>, Position)>,
) {
    match schema.kind() {
        SchemaKind::Reference(uri) => out.push((uri, position)),
        SchemaKind::Not(inner) | SchemaKind::TypedGroup { body: inner, .. } => {
            collect_classified_references(inner, position, out);
        }
        SchemaKind::AllOf(branches) | SchemaKind::AnyOf(branches) => {
            for branch in branches.as_slice() {
                collect_classified_references(branch, position, out);
            }
        }
        SchemaKind::OneOf(branches) => {
            for branch in branches {
                collect_classified_references(branch, position, out);
            }
        }
        SchemaKind::Array(leaf) => {
            let leaf = leaf.get();
            for schema in &leaf.prefix {
                collect_classified_references(schema, Position::Consuming, out);
            }
            if let Some(schema) = &leaf.items {
                collect_classified_references(schema, Position::Consuming, out);
            }
            for contains in &leaf.contains {
                collect_classified_references(&contains.schema, Position::Consuming, out);
            }
        }
        SchemaKind::Object(leaf) => {
            let leaf = leaf.get();
            // A property name is smaller than the object holding it, so it consumes structure.
            if let Some(schema) = &leaf.property_names {
                collect_classified_references(schema, Position::Consuming, out);
            }
            for schema in leaf.properties.values() {
                collect_classified_references(schema, Position::Consuming, out);
            }
            for schema in leaf.pattern_properties.values() {
                collect_classified_references(schema, Position::Consuming, out);
            }
            if let Some(schema) = &leaf.additional {
                collect_classified_references(schema, Position::Consuming, out);
            }
            for violation in &leaf.violations {
                match violation {
                    ObjectViolation::NameFails(schema)
                    | ObjectViolation::PatternValueFails { schema, .. } => {
                        collect_classified_references(schema, Position::Consuming, out);
                    }
                    ObjectViolation::UndeclaredValueFails { additional, .. } => {
                        collect_classified_references(additional, Position::Consuming, out);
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

/// The reference graph: each definition key mapped to the targets it reaches and how.
pub(crate) type ReferenceEdges = AHashMap<Arc<str>, Targets>;

/// The targets one body reaches and how, shared between the graphs that hold the body.
pub(crate) type Targets = Arc<[(Arc<str>, Position)]>;

/// Build the reference graph over the root and every definition.
///
/// The root is the node [`ROOT_DEFINITION_KEY`], since the definition map holds no entry for it.
pub(crate) fn reference_edges(root: &Schema, definitions: &DefinitionMap) -> ReferenceEdges {
    let mut edges = ReferenceEdges::default();
    edges.insert(Arc::from(ROOT_DEFINITION_KEY), targets_of(root));
    for (uri, body) in definitions {
        edges.insert(Arc::clone(uri), targets_of(body));
    }
    edges
}

/// [`reference_edges`] restricted to the root and the definitions it reaches.
///
/// `known` holds the targets of bodies walked before.
pub(crate) fn reachable_reference_edges(
    root: &Schema,
    definitions: &DefinitionMap,
    known: &KnownTargets,
) -> ReferenceEdges {
    let mut edges = ReferenceEdges::default();
    let root_targets = known.get_or_walk(root);
    let mut pending: Vec<Arc<str>> = root_targets
        .iter()
        .map(|(uri, _)| Arc::clone(uri))
        .collect();
    edges.insert(Arc::from(ROOT_DEFINITION_KEY), root_targets);
    while let Some(uri) = pending.pop() {
        if edges.contains_key(&uri) {
            continue;
        }
        let Some(body) = definitions.get(&uri) else {
            continue;
        };
        let targets = known.get_or_walk(body);
        pending.extend(targets.iter().map(|(target, _)| Arc::clone(target)));
        edges.insert(uri, targets);
    }
    edges
}

/// [`reference_edges`] over `parsed`, reading the targets its parse already walked.
pub(crate) fn reference_edges_of(parsed: &ParseOutput) -> ReferenceEdges {
    let known = &parsed.known_targets;
    let mut edges = ReferenceEdges::default();
    edges.insert(
        Arc::from(ROOT_DEFINITION_KEY),
        known.get_or_walk(&parsed.root),
    );
    for (uri, body) in &parsed.definitions {
        edges.insert(Arc::clone(uri), known.get_or_walk(body));
    }
    edges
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
/// Built on the same [`strongly_connected`] pass the emptiness proofs use, so the keys found do not
/// depend on visit order.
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
    let edges = reference_edges(&Schema::truthy(), &reachable);
    strongly_connected(&edges)
        .into_iter()
        .filter(|component| is_cyclic(component, &edges))
        .flatten()
        .filter(|key| key.as_ref() != ROOT_DEFINITION_KEY)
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
    let edges = reference_edges(root, definitions);
    order_of(strongly_connected(&edges), &edges, definitions)
}

/// [`dependency_order`] from the components [`strongly_connected`] found in `edges`.
fn order_of(
    components: Vec<Vec<Arc<str>>>,
    edges: &ReferenceEdges,
    definitions: &DefinitionMap,
) -> DependencyOrder {
    let mut keys = Vec::with_capacity(definitions.len());
    let mut cyclic = BTreeSet::new();
    let mut has_cycles = false;
    // Tarjan hands a component back once everything it reaches is out, so targets come first.
    for component in components {
        let is_on_cycle = is_cyclic(&component, edges);
        has_cycles |= is_on_cycle;
        // The graph holds the root and every definition, and nothing else.
        for key in component {
            if key.as_ref() == ROOT_DEFINITION_KEY {
                continue;
            }
            debug_assert!(
                definitions.contains_key(&key),
                "a component holds only nodes of the graph"
            );
            if is_on_cycle {
                cyclic.insert(Arc::clone(&key));
            }
            keys.push(key);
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
    let edges = reference_edges(root, definitions);
    strongly_connected(&edges)
        .into_iter()
        .filter(|component| is_cyclic(component, &edges))
        .map(|component| {
            component
                .into_iter()
                .filter(|key| key.as_ref() != ROOT_DEFINITION_KEY)
                .collect::<Vec<_>>()
        })
        .filter(|cycle| !cycle.is_empty())
        .collect()
}

/// Every definition key, ordered so a body comes after every body it reads. Only the bodies on one
/// cycle have no such order among themselves.
pub(crate) fn targets_first(definitions: &DefinitionMap) -> Vec<Arc<str>> {
    strongly_connected(&reference_edges(&Schema::truthy(), definitions))
        .into_iter()
        .flatten()
        .filter(|key| definitions.contains_key(key))
        .collect()
}

/// Every member of a cyclic component whose internal cycles all pass through a
/// [`Position::Consuming`] edge. The rest keep their references symbolic.
///
/// Flat, not grouped: one hypothesis covers every member at once, so the grouping the SCC pass
/// produces has no consumer.
pub(crate) fn guarded_members(edges: &ReferenceEdges) -> AHashSet<Arc<str>> {
    guarded_members_of(edges, &strongly_connected(edges))
}

/// [`guarded_members`] over the components [`strongly_connected`] found in `edges`.
fn guarded_members_of(edges: &ReferenceEdges, components: &[Vec<Arc<str>>]) -> AHashSet<Arc<str>> {
    components
        .iter()
        .filter(|component| is_cyclic(component, edges))
        .filter_map(|component| {
            let unguarded = in_place_cycle_members(component, edges);
            let guarded: Vec<Arc<str>> = component
                .iter()
                .filter(|key| !unguarded.contains(*key))
                .cloned()
                .collect();
            // Filtering can leave nothing to prove, which ordinary simplification already handles.
            let remaining = restrict(&guarded, edges, Edges::All);
            strongly_connected(&remaining)
                .iter()
                .any(|inner| is_cyclic(inner, &remaining))
                .then_some(guarded)
        })
        .flatten()
        .collect()
}

/// Members lying on a cycle made only of in-place edges, which no assumption may include.
///
/// Excluding just these keeps a well-founded member provable when an ill-founded one shares its
/// component; dropping them can only destroy cycles among the rest.
fn in_place_cycle_members(component: &[Arc<str>], edges: &ReferenceEdges) -> AHashSet<Arc<str>> {
    let restricted = restrict(component, edges, Edges::InPlaceOnly);
    strongly_connected(&restricted)
        .into_iter()
        .filter(|inner| is_cyclic(inner, &restricted))
        .flatten()
        .collect()
}

/// Definition keys on a cycle whose every edge is in place.
pub(crate) fn in_place_cycle_keys(
    root: &Schema,
    definitions: &DefinitionMap,
) -> AHashSet<Arc<str>> {
    // A cycle through a key the root reaches holds only keys the root reaches.
    let edges = reachable_reference_edges(root, definitions, &KnownTargets::default());
    strongly_connected(&edges)
        .into_iter()
        .filter(|component| is_cyclic(component, &edges))
        .flat_map(|component| in_place_cycle_members(&component, &edges))
        .collect()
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
    let edges = reference_edges(root, &bodies);
    let nodes: Vec<Arc<str>> = edges.keys().cloned().collect();
    let in_place = restrict(&nodes, &edges, Edges::InPlaceOnly);
    strongly_connected(&in_place)
        .into_iter()
        .find(|component| {
            component
                .iter()
                .any(|key| key.as_ref() == ROOT_DEFINITION_KEY)
        })
        .is_some_and(|component| {
            is_cyclic(&component, &in_place)
                && component.iter().any(|key| {
                    // The graph's nodes are the root and the bodies it was built over.
                    let body = if key.as_ref() == ROOT_DEFINITION_KEY {
                        root
                    } else {
                        &bodies[key]
                    };
                    inverts(body)
                })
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

/// Which edges a restricted subgraph keeps.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Edges {
    All,
    InPlaceOnly,
}

/// `component`'s own subgraph, dropping edges to non-members and, for [`Edges::InPlaceOnly`],
/// consuming ones.
fn restrict(component: &[Arc<str>], edges: &ReferenceEdges, keep: Edges) -> ReferenceEdges {
    let members: AHashSet<&Arc<str>> = component.iter().collect();
    component
        .iter()
        .map(|key| {
            let targets = edges
                .get(key)
                .map(|targets| {
                    targets
                        .iter()
                        .filter(|(target, position)| {
                            members.contains(target)
                                && (keep == Edges::All || *position == Position::InPlace)
                        })
                        .cloned()
                        .collect()
                })
                .unwrap_or_default();
            (Arc::clone(key), targets)
        })
        .collect()
}

/// Whether `component` contains a cycle.
fn is_cyclic(component: &[Arc<str>], edges: &ReferenceEdges) -> bool {
    match component {
        [only] => edges
            .get(only)
            .is_some_and(|targets| targets.iter().any(|(target, _)| target == only)),
        _ => component.len() > 1,
    }
}

/// Tarjan's strongly connected components, iterative so a deep graph cannot overflow the stack.
///
/// Components come out in reverse topological order of the condensation.
fn strongly_connected(edges: &ReferenceEdges) -> Vec<Vec<Arc<str>>> {
    // Walked over positions in the sorted key list, so each edge is hashed once.
    let mut nodes: Vec<_> = edges.iter().collect();
    nodes.sort_unstable_by_key(|(key, _)| *key);
    let mut position: AHashMap<&str, usize> = AHashMap::with_capacity(nodes.len());
    for (index, (key, _)) in nodes.iter().enumerate() {
        position.insert(key.as_ref(), index);
    }
    // The targets of node `n` are `targets[first_target[n]..first_target[n + 1]]`.
    let mut first_target: Vec<usize> = Vec::with_capacity(nodes.len() + 1);
    let mut targets: Vec<usize> = Vec::new();
    for (_, out) in &nodes {
        first_target.push(targets.len());
        targets.extend(
            out.iter()
                .filter_map(|(target, _)| position.get(target.as_ref()).copied()),
        );
    }
    first_target.push(targets.len());
    let keys: Vec<&Arc<str>> = nodes.into_iter().map(|(key, _)| key).collect();

    let mut index_of: Vec<Option<usize>> = vec![None; keys.len()];
    let mut low_of: Vec<usize> = vec![0; keys.len()];
    let mut on_stack: Vec<bool> = vec![false; keys.len()];
    let mut stack: Vec<usize> = Vec::new();
    let mut components = Vec::new();
    let mut next_index = 0;

    for root in 0..keys.len() {
        if index_of[root].is_some() {
            continue;
        }
        // Each frame is a node plus how many of its targets have been visited.
        let mut frames: Vec<(usize, usize)> = vec![(root, 0)];
        index_of[root] = Some(next_index);
        low_of[root] = next_index;
        next_index += 1;
        stack.push(root);
        on_stack[root] = true;

        while let Some((node, cursor)) = frames.pop() {
            let next = first_target[node] + cursor;
            if next < first_target[node + 1] {
                let target = targets[next];
                frames.push((node, cursor + 1));
                if let Some(target_index) = index_of[target] {
                    if on_stack[target] {
                        low_of[node] = low_of[node].min(target_index);
                    }
                } else {
                    index_of[target] = Some(next_index);
                    low_of[target] = next_index;
                    next_index += 1;
                    stack.push(target);
                    on_stack[target] = true;
                    frames.push((target, 0));
                }
                continue;
            }

            // Every target visited: close the node and propagate its low-link to the caller.
            if Some(low_of[node]) == index_of[node] {
                let mut component = Vec::new();
                while let Some(member) = stack.pop() {
                    on_stack[member] = false;
                    component.push(Arc::clone(keys[member]));
                    if member == node {
                        break;
                    }
                }
                components.push(component);
            }
            if let Some(&(parent, _)) = frames.last() {
                low_of[parent] = low_of[parent].min(low_of[node]);
            }
        }
    }
    components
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
        let edges = reference_edges_of(parsed);
        // Without a reference there is no cycle to find.
        let components = if parsed.has_references {
            strongly_connected(&edges)
        } else {
            Vec::new()
        };
        // Proving a target empty can leave a cycle with nothing on it, and removing one can
        // leave a target provably empty, so neither order is enough - only running both to a fixed
        // point is.
        // An inversion cannot appear on a cycle over a round that already resolved a target as
        // `true`: that only ever replaces a reference with `true`, which neither closes a cycle nor,
        // under `allOf` or `anyOf` - the only operators a qualifying body is built from - puts an
        // inversion anywhere.
        debug_assert!(
            !inverts_on_a_cycle(parsed, &edges, &components) || assumptions.accepts_all.is_empty(),
            "resolving a target as `true` never puts an inversion over a later round"
        );
        for uri in unconstrained_members(parsed, &edges, &components) {
            grew |= assumptions.accepts_all.insert(uri);
        }
        for uri in resolve_empty_definitions(parsed, &edges, &components, &parse, &assumptions)? {
            grew |= assumptions.empty.insert(uri);
        }
        if !grew {
            let order = parsed
                .has_references
                .then(|| order_of(components, &edges, &parsed.definitions));
            return Ok(Resolved { simplified, order });
        }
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
    let edges = reference_edges_of(parsed);
    let keys: AHashSet<Arc<str>> = edges.keys().cloned().collect();
    // Bodies that accept every value through a cycle name nothing but references, and the cycle
    // passes through at least one of them.
    let may_accept_all = cyclic
        .iter()
        .map(AsRef::as_ref)
        .chain(iter::once(ROOT_DEFINITION_KEY))
        .any(|key| body_of(parsed, key).is_some_and(|body| names_only(body, &keys)));
    let components = strongly_connected(&edges);
    (may_accept_all && !unconstrained_members(parsed, &edges, &components).is_empty())
        || !plausible_assumptions(parsed, guarded_members_of(&edges, &components)).is_empty()
}

/// Keys whose body names nothing but other such keys.
///
/// Closed under the reference edges and free of assertions, so every walk out of a member stays
/// inside the set forever without reaching one.
///
/// `components` are the ones [`strongly_connected`] found in `edges`.
fn unconstrained_members(
    parsed: &ParseOutput,
    edges: &ReferenceEdges,
    components: &[Vec<Arc<str>>],
) -> AHashSet<Arc<str>> {
    // `reference_to_definition` is the only producer of `Reference`, so without one no body
    // qualifies. A member accepts every value wherever it is named, `not` and `oneOf` included. A
    // cycle through `not` or `oneOf` is another matter: it has no fixed point, so what it accepts
    // depends on the validator, and resolving a member it reads changes that result.
    // Both gates read the current IR, so a later round still resolves what an earlier one declined.
    //
    // e.g.  {"$defs": {"a": {"$ref": "#/$defs/a"}}, "not": {"$ref": "#/$defs/a"}}  =>  false
    if !parsed.has_references || inverts_on_a_cycle(parsed, edges, components) {
        return AHashSet::default();
    }
    let mut members: AHashSet<Arc<str>> = edges.keys().cloned().collect();
    // Who names each key, so dropping one revisits only the bodies that named it rather than
    // re-testing every member - a plain alias chain drops one key per sweep otherwise.
    let mut named_by: AHashMap<Arc<str>, Vec<Arc<str>>> = AHashMap::default();
    for (key, targets) in edges {
        for (target, _) in targets.iter() {
            named_by
                .entry(Arc::clone(target))
                .or_default()
                .push(Arc::clone(key));
        }
    }
    // Terminates because a key is enqueued once at the start and once per removal, and removals
    // are bounded by the member count.
    let mut queue: Vec<Arc<str>> = members.iter().map(Arc::clone).collect();
    while let Some(key) = queue.pop() {
        if !members.contains(&key) {
            continue;
        }
        if body_of(parsed, &key).is_some_and(|body| names_only(body, &members)) {
            continue;
        }
        members.remove(&key);
        if let Some(dependents) = named_by.get(&key) {
            queue.extend(dependents.iter().map(Arc::clone));
        }
    }
    members
}

/// Whether a body on a reference cycle inverts its operand.
fn inverts_on_a_cycle(
    parsed: &ParseOutput,
    edges: &ReferenceEdges,
    components: &[Vec<Arc<str>>],
) -> bool {
    components
        .iter()
        .filter(|component| is_cyclic(component, edges))
        .flatten()
        .any(|key| body_of(parsed, key).is_some_and(inverts))
}

fn inverts(schema: &Schema) -> bool {
    match schema.kind() {
        SchemaKind::Not(_) | SchemaKind::OneOf(_) => true,
        SchemaKind::TypedGroup { body, .. } => inverts(body),
        SchemaKind::AllOf(branches) | SchemaKind::AnyOf(branches) => {
            branches.as_slice().iter().any(inverts)
        }
        SchemaKind::Array(leaf) => {
            let leaf = leaf.get();
            leaf.prefix.iter().any(inverts)
                || leaf.items.as_ref().is_some_and(inverts)
                || leaf
                    .contains
                    .iter()
                    .any(|contains| inverts(&contains.schema))
        }
        SchemaKind::Object(leaf) => {
            let leaf = leaf.get();
            // `NameFails(S)` is `not(for every key, S(key))`: widening `S` narrows it, whatever
            // `S` holds, so any violation requirement at all inverts, not only one whose own body
            // does.
            leaf.property_names.as_ref().is_some_and(inverts)
                || leaf.properties.values().any(inverts)
                || leaf.pattern_properties.values().any(inverts)
                || leaf.additional.as_ref().is_some_and(inverts)
                || !leaf.violations.is_empty()
        }
        SchemaKind::Reference(_)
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

/// Whether `schema` is built solely from references into `members`.
fn names_only(schema: &Schema, members: &AHashSet<Arc<str>>) -> bool {
    match schema.kind() {
        SchemaKind::Reference(uri) => members.contains(uri.as_ref()),
        SchemaKind::AllOf(branches) | SchemaKind::AnyOf(branches) => branches
            .as_slice()
            .iter()
            .all(|branch| names_only(branch, members)),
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
    edges: &ReferenceEdges,
    components: &[Vec<Arc<str>>],
    parse: &impl Fn(&Assumptions, Pruning) -> Result<Option<ParseOutput>, E>,
    proven: &Assumptions,
) -> Result<AHashSet<Arc<str>>, E> {
    // `reference_to_definition` is the only producer of `Reference`, so without one there is no
    // graph, no cycle, and nothing to prove.
    if !parsed.has_references {
        return Ok(AHashSet::default());
    }
    let mut assumed = guarded_members_of(edges, components);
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
    fn edges_of(schema: &Value) -> ReferenceEdges {
        let parsed = parsed_of(schema);
        reference_edges(&parsed.root, &parsed.definitions)
    }

    fn guarded(schema: &Value) -> Vec<String> {
        let mut names: Vec<String> = guarded_members(&edges_of(schema))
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
