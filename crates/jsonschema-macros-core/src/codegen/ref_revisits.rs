//! The `$ref` targets that one validation can reach more than once on one instance.
//!
//! A target reached from two keywords that apply to one instance validates that instance once per
//! path to it, so the work doubles at every level of a chain of such targets. Only those targets
//! keep the results of their calls for the run.
//!
//! A cycle that comes back to the instance it holds would never end; the runtime stops a target
//! re-entered on one instance, wherever a `$ref` in a cycle passed that instance to it first.

use std::{
    collections::{BTreeMap, HashMap, HashSet},
    sync::Arc,
};

use jsonschema_graph::{
    Edge, ExclusiveEdges, Keyword, NodeId, Position, SchemaGraph, SharedInstances,
};
use referencing::uri::pointer_reference;
use serde_json::Value;

use super::{
    emit::ValueEmitter,
    keywords::one_of::{branch_discriminators, DiscriminatorLiteral},
    refs::resolve_ref,
    CompileContext,
};

/// The `$ref` targets of the schema that one validation reaches more than once on one instance.
pub(crate) struct RefCycles {
    /// Targets one validation can reach more than once on one instance.
    pub(crate) revisited: HashSet<String>,
    /// Targets in cycles that come back to the instance they hold.
    pub(crate) same_instance: HashSet<String>,
    /// Targets in cycles that some value never ends: those of `same_instance`, and every cycle
    /// when a value can contain itself.
    pub(crate) endless: HashSet<String>,
    /// The schema has `$recursiveRef` or `$dynamicRef`, so a target's result can depend on the
    /// dynamic scope it runs in.
    pub(crate) through_scope: bool,
}

pub(crate) fn ref_cycles<E: ValueEmitter>(ctx: &mut CompileContext<'_, E>) -> RefCycles {
    let base_uri = ctx.current_base_uri.clone();
    let draft = ctx.draft;
    let config = ctx.config;
    let reference = config.pointer.as_deref().map(pointer_reference);
    let root = config
        .registry
        .resolver((*base_uri).clone())
        .lookup(reference.as_deref().unwrap_or(""))
        .expect("the root schema is in the registry");
    // A pointer to a value that is not a schema fails when its code compiles, and so does a
    // reference that does not resolve, with an error naming it.
    let is_schema =
        config.pointer.is_none() || matches!(root.contents(), Value::Object(_) | Value::Bool(_));
    let Some(graph) = is_schema.then(|| SchemaGraph::build(root).ok()).flatten() else {
        return RefCycles {
            revisited: HashSet::new(),
            same_instance: HashSet::new(),
            endless: HashSet::new(),
            through_scope: false,
        };
    };
    let mut discriminators = HashMap::new();
    let mut revisited =
        graph.memo_points(|node| exclusive_branches(ctx, &graph, node, &mut discriminators));
    let same_instance = nodes_in_cycles(&graph, |edge| {
        edge.position == Position::Instance && edge.keyword != Keyword::PropertyNames
    });
    let endless = if E::SELF_CONTAINING {
        nodes_in_cycles(&graph, |edge| edge.keyword != Keyword::PropertyNames)
    } else {
        same_instance.clone()
    };
    if same_instance.is_empty() {
        // `unevaluatedProperties` and `unevaluatedItems` validate the subschemas beside them again
        // to see what those evaluate. On a cycle that stays on the instance, that depends on where
        // it was entered.
        revisited.extend(graph.nodes_between(graph.nodes().filter(|&node| {
            graph.edges(node).iter().any(|edge| {
                matches!(
                    edge.keyword,
                    Keyword::UnevaluatedProperties | Keyword::UnevaluatedItems
                )
            })
        })));
    }
    let result = RefCycles {
        revisited: locations(ctx, &graph, &revisited),
        same_instance: locations(ctx, &graph, &same_instance),
        endless: locations(ctx, &graph, &endless),
        through_scope: graph
            .nodes()
            .flat_map(|node| graph.edges(node))
            .any(|edge| matches!(edge.keyword, Keyword::DynamicRef | Keyword::RecursiveRef)),
    };
    ctx.current_base_uri = base_uri;
    ctx.draft = draft;
    result
}

/// The nodes in cycles of the edges `follow` picks.
fn nodes_in_cycles(graph: &SchemaGraph<'_>, follow: impl Fn(&Edge<'_>) -> bool) -> Vec<NodeId> {
    let cycles = graph.components_by(follow);
    graph
        .nodes()
        .filter(|&node| cycles.is_cyclic(cycles.of(node)))
        .collect()
}

/// Makes the context resolve references the way a node's own keywords do.
fn enter<E: ValueEmitter>(ctx: &mut CompileContext<'_, E>, graph: &SchemaGraph<'_>, node: NodeId) {
    let node = graph.node(node);
    ctx.current_base_uri = Arc::new(node.resource().clone());
    ctx.draft = node.draft();
}

/// Generated code runs a `oneOf` branch with discriminator values only for an object holding one
/// of them, and never for other instances.
fn exclusive_branches<E: ValueEmitter>(
    ctx: &mut CompileContext<'_, E>,
    graph: &SchemaGraph<'_>,
    node: NodeId,
    discriminators: &mut HashMap<NodeId, Vec<Option<Vec<DiscriminatorLiteral>>>>,
) -> Vec<ExclusiveEdges> {
    // A node's `oneOf` branches are its `oneOf` edges, in order
    let branch_positions: Vec<usize> = graph
        .edges(node)
        .iter()
        .enumerate()
        .filter(|(_, edge)| edge.keyword == Keyword::OneOf)
        .map(|(position, _)| position)
        .collect();
    if branch_positions.len() < 2 {
        return Vec::new();
    }
    let values = discriminators.entry(node).or_insert_with(|| {
        enter(ctx, graph, node);
        let branches = graph.node(node).contents()["oneOf"]
            .as_array()
            .expect("a node with `oneOf` branches holds them in an array");
        branch_discriminators(ctx, branches)
    });
    let mut positions = Vec::new();
    let mut lists: BTreeMap<&DiscriminatorLiteral, Vec<usize>> = BTreeMap::new();
    for (&position, value) in branch_positions.iter().zip(values.iter()) {
        let Some(literals) = value else {
            continue;
        };
        positions.push(position);
        for literal in literals {
            let list = lists.entry(literal).or_default();
            if list.last() != Some(&position) {
                list.push(position);
            }
        }
    }
    vec![ExclusiveEdges {
        positions,
        lists: lists.into_values().collect(),
        apart: SharedInstances::None,
    }]
}

/// The location strings the macro's code names `targets` by: one per reference to each.
fn locations<E: ValueEmitter>(
    ctx: &mut CompileContext<'_, E>,
    graph: &SchemaGraph<'_>,
    targets: &[NodeId],
) -> HashSet<String> {
    let targets: HashSet<NodeId> = targets.iter().copied().collect();
    let mut locations = HashSet::new();
    for node in graph.nodes() {
        for edge in graph.edges(node) {
            let keyword = match edge.keyword {
                Keyword::Ref => "$ref",
                Keyword::DynamicRef => "$dynamicRef",
                Keyword::RecursiveRef => "$recursiveRef",
                _ => continue,
            };
            if !targets.contains(&edge.target) {
                continue;
            }
            let Some(reference) = graph.node(node).contents()[keyword].as_str() else {
                continue;
            };
            enter(ctx, graph, node);
            if let Ok(resolved) = resolve_ref(ctx, reference) {
                locations.insert(resolved.location);
            }
        }
    }
    locations
}
