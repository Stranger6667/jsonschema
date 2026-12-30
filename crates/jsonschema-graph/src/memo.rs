//! Subschemas one validation can reach more than once on one instance.
use std::{cmp::Ordering, collections::VecDeque};

use ahash::RandomState;
use jsonschema_value::types::{JsonType, JsonTypeSet};
use serde_json::Value;

use crate::{Keyword, NodeId, Position, SchemaGraph};

/// The instances on which two subschemas of one schema can both run.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SharedInstances {
    All,
    /// Every instance but objects: the schema picks at most one of them for an object.
    NonObjects,
    None,
}

impl SharedInstances {
    fn types(self) -> JsonTypeSet {
        match self {
            SharedInstances::All => JsonTypeSet::all(),
            SharedInstances::NonObjects => JsonTypeSet::all().remove(JsonType::Object),
            SharedInstances::None => JsonTypeSet::empty(),
        }
    }
}

/// Edges of one keyword of a node that run together on an object only when one list holds both,
/// as when a discriminator picks the `oneOf` or `anyOf` branches that run.
pub struct ExclusiveEdges {
    /// The positions of the edges among the node's edges.
    pub positions: Vec<usize>,
    /// Edges that can run together on one object, by their positions among the node's edges;
    /// each of them is in `positions`.
    pub lists: Vec<Vec<usize>>,
    /// The instances two of the edges both run on when no list holds both.
    pub apart: SharedInstances,
}

/// A subschema in the edges given to [`memo_points`], numbered by the caller.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct MemoNode(u32);

impl MemoNode {
    #[must_use]
    pub const fn new(index: u32) -> MemoNode {
        MemoNode(index)
    }

    #[must_use]
    pub fn index(self) -> usize {
        self.0 as usize
    }
}

/// What a memo analysis reads about subschemas besides their edges.
pub trait MemoNodes {
    /// The types the subschema accepts; a schema holding only a `$ref` accepts those of its target.
    fn accepted_types(&self, node: MemoNode) -> JsonTypeSet;
    /// The name of the property that the edge of `node` at `position` applies its subschema to.
    fn property_name(&self, node: MemoNode, position: usize) -> &str;
    /// Groups of `node`'s edges that run together only on some instances.
    fn exclusive_edges(&mut self, node: MemoNode) -> Vec<ExclusiveEdges>;
}

/// A graph's nodes as the memo analysis numbers them: by [`NodeId`].
struct GraphNodes<'g, 'r, E> {
    graph: &'g SchemaGraph<'r>,
    exclusive: E,
}

impl<E: FnMut(NodeId) -> Vec<ExclusiveEdges>> MemoNodes for GraphNodes<'_, '_, E> {
    fn accepted_types(&self, node: MemoNode) -> JsonTypeSet {
        accepted_types(self.graph.through_lone_references(NodeId(node.0)))
    }

    fn property_name(&self, node: MemoNode, position: usize) -> &str {
        match self.graph.edges(NodeId(node.0))[position].position {
            Position::Member(name) => name,
            _ => unreachable!("a property edge holds its name"),
        }
    }

    fn exclusive_edges(&mut self, node: MemoNode) -> Vec<ExclusiveEdges> {
        (self.exclusive)(NodeId(node.0))
    }
}

impl SchemaGraph<'_> {
    /// Reference targets whose results one validation keeps, so that no chain of schemas
    /// multiplies the work on one instance. See [`memo_points`].
    ///
    /// # Panics
    ///
    /// If the graph has 2^32 edges or more.
    #[must_use]
    pub fn memo_points(&self, exclusive: impl FnMut(NodeId) -> Vec<ExclusiveEdges>) -> Vec<NodeId> {
        let edges = MergedEdges::new(self.nodes.len(), &self.applied_edges(), RepeatedEdges::Kept);
        let mut nodes = GraphNodes {
            graph: self,
            exclusive,
        };
        memo_points(&edges, &mut nodes)
            .into_iter()
            .map(|node| NodeId(node.0))
            .collect()
    }

    /// The nodes on a path that leads from one of `ends` to another. See [`nodes_between`].
    #[must_use]
    pub fn nodes_between(&self, ends: impl IntoIterator<Item = NodeId>) -> Vec<NodeId> {
        let ends: Vec<MemoNode> = ends.into_iter().map(|node| MemoNode(node.0)).collect();
        nodes_between(self.nodes.len(), &self.applied_edges(), &ends)
            .into_iter()
            .map(|node| NodeId(node.0))
            .collect()
    }

    fn applied_edges(&self) -> Vec<AppliedEdge> {
        self.nodes()
            .flat_map(|node| {
                SchemaGraph::edges(self, node)
                    .iter()
                    .map(move |edge| AppliedEdge {
                        from: MemoNode(node.0),
                        to: MemoNode(edge.target.0),
                        kind: EdgeKind::new(edge.keyword, edge.position),
                    })
            })
            .collect()
    }

    /// The schema a chain of schemas holding only `$ref` leads to.
    fn through_lone_references(&self, start: NodeId) -> &Value {
        let mut node = start;
        for _ in 0..self.nodes.len() {
            let current = &self.nodes[node.index()];
            let Value::Object(object) = current.contents else {
                break;
            };
            let siblings_ignored = matches!(
                current.draft,
                referencing::Draft::Draft4
                    | referencing::Draft::Draft6
                    | referencing::Draft::Draft7
            );
            if !object.contains_key("$ref") || !(siblings_ignored || object.len() == 1) {
                break;
            }
            let Some(edge) = SchemaGraph::edges(self, node)
                .iter()
                .find(|edge| edge.keyword == Keyword::Ref)
            else {
                break;
            };
            node = edge.target;
        }
        self.nodes[node.index()].contents
    }
}

/// Reference targets whose results one validation keeps, so that no chain of schemas multiplies
/// the work on one instance.
///
/// Two subschemas of one schema may lead to a target along paths that reach the same instance,
/// so it runs once per path. Inside a cycle, that repeats at every turn of it. Outside, it
/// multiplies only when the schema where the paths split runs more than once itself.
/// `nodes` tells which edges of a node run together only on some instances.
pub fn memo_points(merged_edges: &MergedEdges, nodes: &mut impl MemoNodes) -> Vec<MemoNode> {
    let edges = &merged_edges.edges;
    let references = References::count(edges);
    // A member name is a new instance on every run
    let components = Components::compute(edges);
    let reached_twice = components_reached_twice(&components, &references);
    if !reached_twice.contains(&true) {
        return Vec::new();
    }
    let mut found = TwiceReached {
        memoized: vec![false; components.len()],
        twice_from: Vec::new(),
    };
    let mut reaches = Reaches::new(edges, &components, &reached_twice, &references);
    // A set of components fits one word, so they are checked 64 at a time
    for batch in 0..reaches.targets.len().div_ceil(64) {
        reaches.compute(batch * 64);
        reached_twice_on_one_instance(nodes, merged_edges, &components, &reaches, &mut found);
    }
    let TwiceReached {
        mut memoized,
        mut twice_from,
    } = found;
    if !twice_from.is_empty() {
        twice_from.sort_unstable();
        twice_from.dedup();
        let again = running_again(edges, &components, &twice_from);
        for (component, node) in twice_from {
            if again[node] {
                memoized[component as usize] = true;
            }
        }
    }
    if !memoized.contains(&true) {
        return Vec::new();
    }
    let leads = leads_into_memoized(edges, &components, &memoized);
    (0..edges.node_count())
        .filter(|&node| {
            let component = components.of[node] as usize;
            references.is_referenced(node) && memoized[component] && leads[component]
        })
        .map(|node| MemoNode(merged_edges.original[node]))
        .collect()
}

/// The nodes, out of `node_count`, on a path of `edges` that leads from one of `ends` to another,
/// on one instance or down to the values in it. The first end is not on it, unless another path
/// leads there.
#[must_use]
pub fn nodes_between(node_count: usize, edges: &[AppliedEdge], ends: &[MemoNode]) -> Vec<MemoNode> {
    if ends.len() < 2 {
        return Vec::new();
    }
    let below = led_to(node_count, edges, ends, |edge| (edge.from, edge.to));
    if !ends.iter().any(|end| below[end.index()]) {
        return Vec::new();
    }
    let mut above = led_to(node_count, edges, ends, |edge| (edge.to, edge.from));
    for end in ends {
        above[end.index()] = true;
    }
    (0..to_u32(node_count))
        .map(MemoNode)
        .filter(|node| below[node.index()] && above[node.index()])
        .collect()
}

/// Whether `edges` lead from one of `starts` to each node, taken in the direction `ends_of` gives
/// them. A member name is a new instance on every run, so those to its subschemas do not count.
fn led_to(
    node_count: usize,
    edges: &[AppliedEdge],
    starts: &[MemoNode],
    ends_of: impl Fn(&AppliedEdge) -> (MemoNode, MemoNode),
) -> Vec<bool> {
    const LAST: usize = usize::MAX;
    // Each node's edges as a list: its first edge, and the one after each edge
    let mut first = vec![LAST; node_count];
    let mut following = vec![LAST; edges.len()];
    for (index, edge) in edges.iter().enumerate() {
        if step(edge.kind.bits) != 0 {
            following[index] = std::mem::replace(&mut first[ends_of(edge).0.index()], index);
        }
    }
    let mut reached = vec![false; node_count];
    let mut pending = starts.to_vec();
    while let Some(node) = pending.pop() {
        let mut index = first[node.index()];
        while index != LAST {
            let (_, target) = ends_of(&edges[index]);
            if !std::mem::replace(&mut reached[target.index()], true) {
                pending.push(target);
            }
            index = following[index];
        }
    }
    reached
}

/// Whether each component leads into a memoized component other than itself, or is a memoized
/// cycle. A memoized target that does neither runs a bounded number of times on an instance once
/// the targets leading to it keep their results, so keeping its own costs more than it saves.
fn leads_into_memoized(edges: &EdgeList, components: &Components, memoized: &[bool]) -> Vec<bool> {
    let mut leads = vec![false; components.len()];
    // Components come in an order where each one follows those it reaches
    for component in 0..components.len() {
        let mut found = components.cyclic[component] && memoized[component];
        for &member in components.members(component) {
            if found {
                break;
            }
            found = edges.edges(member as usize).0.iter().any(|&target| {
                let inner = components.of[target as usize] as usize;
                inner != component && (memoized[inner] || leads[inner])
            });
        }
        leads[component] = found;
    }
    leads
}

/// An edge from the subschema `from` to the subschema `to` a keyword of it applies.
#[derive(Clone, Copy, Debug)]
pub struct AppliedEdge {
    pub from: MemoNode,
    pub to: MemoNode,
    pub kind: EdgeKind,
}

/// What to do with an edge that has the target and kind of an earlier edge of the same node.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RepeatedEdges {
    /// Every edge counts.
    Kept,
    /// Only the first counts: the subschema was compiled again from the same schema.
    Merged,
}

/// Every node's edges, with each subschema that holds only a reference, and that no reference
/// leads to, merged into the edges leading to it: those lead to the reference target instead.
/// Such a subschema runs exactly where its target does, so the analysis gives the same result on
/// fewer nodes.
pub struct MergedEdges {
    /// Edges between the nodes left, numbered anew. A node's edges keep their positions.
    edges: EdgeList,
    /// The node each new number stands for.
    original: Vec<u32>,
    /// What the edges tell about each node, by its number before merging.
    nodes: Vec<NodeSummary>,
    /// The target before merging of each edge.
    targets_before_merge: Vec<u32>,
    /// The keyword of each edge.
    keywords: Vec<Keyword>,
}

#[derive(Clone, Copy)]
struct NodeSummary {
    /// The target of the node's first edge.
    target: u32,
    edges: u32,
    /// The node's new number, or `MERGED_AWAY`.
    renumbered: u32,
    /// The node whose edges led to this one last, plus one.
    seen_from: u32,
    /// The kind of the node's first edge.
    kind: EdgeKind,
    /// Whether an edge of the node differs from its first.
    varied: bool,
    /// Whether a reference leads to the node.
    referenced: bool,
}

const MERGED_AWAY: u32 = u32::MAX;

impl MergedEdges {
    /// The edges of `node_count` nodes from `edges` in any order; a node's edges keep the order
    /// they come in.
    ///
    /// # Panics
    ///
    /// If there are 2^32 edges or more.
    #[must_use]
    pub fn new(node_count: usize, edges: &[AppliedEdge], repeated: RepeatedEdges) -> MergedEdges {
        let mut nodes = vec![
            NodeSummary {
                target: 0,
                edges: 0,
                renumbered: 0,
                seen_from: 0,
                kind: EdgeKind::new(Keyword::AllOf, Position::Instance),
                varied: false,
                referenced: false,
            };
            node_count
        ];
        for edge in edges {
            let from = &mut nodes[edge.from.index()];
            if from.edges == 0 {
                from.target = edge.to.0;
                from.kind = edge.kind;
            } else if from.target != edge.to.0 || from.kind != edge.kind {
                from.varied = true;
            }
            from.edges = from.edges.checked_add(1).expect("fewer than 2^32 edges");
            nodes[edge.to.index()].referenced |= edge.kind.bits & REFERENCE != 0;
        }
        // Each node left starts at `starts[number + 1]`, which moves past its edges as they are
        // placed and ends where the next node starts
        let mut starts = Vec::with_capacity(node_count + 1);
        starts.push(0);
        let mut original = Vec::with_capacity(node_count);
        let mut total = 0u32;
        for (node, node_id) in nodes.iter_mut().zip(0u32..) {
            let single = match repeated {
                RepeatedEdges::Kept => node.edges == 1,
                RepeatedEdges::Merged => node.edges > 0 && !node.varied,
            };
            if single
                && node.kind.bits & REFERENCE != 0
                && node.kind.bits & SLOT == SAME_SLOT
                && node.target != node_id
                && !node.referenced
            {
                node.renumbered = MERGED_AWAY;
            } else {
                node.renumbered = to_u32(original.len());
                original.push(node_id);
                starts.push(total);
                total = total
                    .checked_add(node.edges)
                    .expect("fewer than 2^32 edges");
            }
        }
        let count = total as usize;
        let mut targets = vec![0u32; count];
        let mut kinds = vec![0u8; count];
        let mut targets_before_merge = vec![0u32; count];
        let mut keywords = vec![Keyword::AllOf; count];
        for edge in edges {
            let from = nodes[edge.from.index()].renumbered;
            if from == MERGED_AWAY {
                continue;
            }
            let start = &mut starts[from as usize + 1];
            let index = *start as usize;
            *start += 1;
            let to = nodes[edge.to.index()];
            (targets[index], kinds[index]) = if to.renumbered == MERGED_AWAY {
                (
                    nodes[to.target as usize].renumbered,
                    edge.kind.bits | REFERENCE,
                )
            } else {
                (to.renumbered, edge.kind.bits)
            };
            targets_before_merge[index] = edge.to.0;
            keywords[index] = edge.kind.keyword;
        }
        let mut merged_edges = MergedEdges {
            edges: EdgeList {
                starts,
                targets,
                kinds,
            },
            original,
            nodes,
            targets_before_merge,
            keywords,
        };
        if repeated == RepeatedEdges::Merged {
            merged_edges.merge_repeated();
        }
        merged_edges
    }

    /// Drops every edge that has the target before merging and the kind of an earlier edge of
    /// the same node. Edges with other kinds to the same subschema are separate paths.
    fn merge_repeated(&mut self) {
        let EdgeList {
            starts,
            targets,
            kinds,
        } = &mut self.edges;
        let (nodes, targets_before_merge, keywords) = (
            &mut self.nodes,
            &mut self.targets_before_merge,
            &mut self.keywords,
        );
        let count = starts.len() - 1;
        let repeated = (0..count).zip(1u32..).any(|(node, mark)| {
            targets_before_merge[starts[node] as usize..starts[node + 1] as usize]
                .iter()
                .any(|&target| {
                    std::mem::replace(&mut nodes[target as usize].seen_from, mark) == mark
                })
        });
        if !repeated {
            return;
        }
        for node in nodes.iter_mut() {
            node.seen_from = 0;
        }
        // Where the first edge to each target sits among the node's edges kept
        let mut first_kept = vec![0u32; nodes.len()];
        let mut kept = 0;
        for (node, mark) in (0..count).zip(1u32..) {
            let (start, end) = (starts[node] as usize, starts[node + 1] as usize);
            starts[node] = to_u32(kept);
            for read in start..end {
                let (target, kind, keyword) =
                    (targets_before_merge[read], kinds[read], keywords[read]);
                let seen = &mut nodes[target as usize].seen_from;
                if *seen != mark {
                    *seen = mark;
                    first_kept[target as usize] = to_u32(kept);
                } else if (first_kept[target as usize] as usize..kept).any(|index| {
                    targets_before_merge[index] == target
                        && kinds[index] == kind
                        && keywords[index] == keyword
                }) {
                    continue;
                }
                targets[kept] = targets[read];
                targets_before_merge[kept] = target;
                kinds[kept] = kind;
                keywords[kept] = keyword;
                kept += 1;
            }
        }
        starts[count] = to_u32(kept);
        targets.truncate(kept);
        targets_before_merge.truncate(kept);
        kinds.truncate(kept);
        keywords.truncate(kept);
    }

    /// The keywords of `node`'s edges, in the order of its edges. Empty for a node merged away.
    #[must_use]
    pub fn keywords(&self, node: MemoNode) -> &[Keyword] {
        match self.nodes[node.index()].renumbered {
            MERGED_AWAY => &[],
            number => {
                let number = number as usize;
                let (start, end) = (self.edges.starts[number], self.edges.starts[number + 1]);
                &self.keywords[start as usize..end as usize]
            }
        }
    }

    /// The target before merging of the edge of `node` at `position`.
    ///
    /// # Panics
    ///
    /// If `node` was merged away or has no edge at `position`.
    #[must_use]
    pub fn target(&self, node: MemoNode, position: usize) -> MemoNode {
        let number = self.nodes[node.index()].renumbered as usize;
        MemoNode(self.targets_before_merge[self.edges.starts[number] as usize + position])
    }

    /// The cycles of subschemas applying to one instance. `unknown` lists nodes with an edge whose
    /// keyword is not certain.
    #[must_use]
    pub fn same_instance_cycles(&self, unknown: &[MemoNode]) -> SameInstanceCycles {
        let mut same = EdgeList {
            starts: Vec::with_capacity(self.edges.starts.len()),
            targets: Vec::new(),
            kinds: Vec::new(),
        };
        // The keyword of each edge in `same`
        let mut keywords = Vec::new();
        same.starts.push(0);
        for node in 0..self.edges.node_count() {
            for edge in self.edges.starts[node] as usize..self.edges.starts[node + 1] as usize {
                if step(self.edges.kinds[edge]) == SAME {
                    same.targets.push(self.edges.targets[edge]);
                    same.kinds.push(self.edges.kinds[edge]);
                    keywords.push(self.keywords[edge]);
                }
            }
            same.starts.push(to_u32(same.targets.len()));
        }
        let components = Components::compute(&same);
        let mut cycles = vec![SameInstanceCycle::None; self.nodes.len()];
        if !components.cyclic.contains(&true) {
            return SameInstanceCycles {
                of: cycles,
                members: Vec::new(),
            };
        }
        let mut found: Vec<SameInstanceCycle> = components
            .cyclic
            .iter()
            .map(|&cyclic| {
                if cyclic {
                    SameInstanceCycle::Positive
                } else {
                    SameInstanceCycle::None
                }
            })
            .collect();
        for node in 0..same.node_count() {
            let component = components.of[node];
            if found[component as usize] != SameInstanceCycle::Positive {
                continue;
            }
            let inverting =
                (same.starts[node] as usize..same.starts[node + 1] as usize).any(|edge| {
                    components.of[same.targets[edge] as usize] == component
                        && matches!(keywords[edge], Keyword::Not | Keyword::OneOf | Keyword::If)
                });
            if inverting {
                found[component as usize] = SameInstanceCycle::Inverting;
            }
        }
        for node in unknown {
            let number = self.nodes[node.index()].renumbered;
            if number != MERGED_AWAY {
                let cycle = &mut found[components.of[number as usize] as usize];
                if *cycle == SameInstanceCycle::Positive {
                    *cycle = SameInstanceCycle::Inverting;
                }
            }
        }
        for (component, cycle) in found.iter_mut().enumerate() {
            if *cycle == SameInstanceCycle::Positive {
                let referenced = components
                    .members(component)
                    .iter()
                    .filter(|&&node| self.nodes[self.original[node as usize] as usize].referenced)
                    .count();
                if referenced == 1 {
                    *cycle = SameInstanceCycle::SingleTarget;
                }
            }
        }
        for (&node, &component) in self.original.iter().zip(&components.of) {
            cycles[node as usize] = found[component as usize];
        }
        let members = found
            .iter()
            .enumerate()
            .filter(|(_, cycle)| {
                matches!(
                    cycle,
                    SameInstanceCycle::Positive | SameInstanceCycle::Inverting
                )
            })
            .map(|(component, _)| {
                components
                    .members(component)
                    .iter()
                    .map(|&node| MemoNode(self.original[node as usize]))
                    .collect()
            })
            .collect();
        SameInstanceCycles {
            of: cycles,
            members,
        }
    }

    /// The target before merging of the edge at `position` of the node numbered `node`, which
    /// tells the types it accepts.
    fn target_before_merge(&self, node: usize, position: usize) -> MemoNode {
        MemoNode(self.targets_before_merge[self.edges.starts[node] as usize + position])
    }
}

/// The cycles of subschemas that apply to one instance.
pub struct SameInstanceCycles {
    /// The cycle each node is on, by [`MemoNode::index`].
    pub of: Vec<SameInstanceCycle>,
    /// The nodes of each [`SameInstanceCycle::Positive`] and [`SameInstanceCycle::Inverting`]
    /// cycle.
    pub members: Vec<Vec<MemoNode>>,
}

/// A cycle of subschemas that apply to one instance.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SameInstanceCycle {
    /// The subschema is on no such cycle.
    None,
    /// [`Self::Positive`], with a single reference target: accepting where the target comes back
    /// to itself does not change its result.
    SingleTarget,
    /// Accepting more in one subschema of the cycle never makes another accept less.
    Positive,
    /// A subschema of the cycle can accept because another one rejects, as through `not`.
    Inverting,
}

/// Every node's edges, as their targets and kinds.
struct EdgeList {
    /// Where each node's edges start.
    starts: Vec<u32>,
    targets: Vec<u32>,
    /// See [`EdgeKind`].
    kinds: Vec<u8>,
}

/// What an edge's subschema applies to: its slot, whether it is a reference, and the types of
/// the holding instance it descends from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct EdgeKind {
    bits: u8,
    keyword: Keyword,
}

/// Slots, in the low bits of a kind. A member name is never followed: it is a new instance on
/// every run.
const MEMBER_NAME: u8 = 0;
const SAME_SLOT: u8 = 1;
const THEN: u8 = 2;
const ELSE: u8 = 3;
const PROPERTY_SLOT: u8 = 4;
const PATTERN_PROPERTY: u8 = 5;
const ADDITIONAL_PROPERTY: u8 = 6;
const UNEVALUATED_PROPERTY: u8 = 7;
const PREFIX_ITEM: u8 = 8;
const REST_ITEM: u8 = 9;
const CONTAINS: u8 = 10;
const UNEVALUATED_ITEM: u8 = 11;
const SLOT: u8 = 0b1111;
const REFERENCE: u8 = 1 << 4;
/// The types of the holding instance from which an edge's subschema can descend further.
const FROM_OBJECT: u8 = 0;
const FROM_ARRAY: u8 = 1 << 5;
const FROM_ANY: u8 = 2 << 5;
const FROM_TARGET_TYPES: u8 = 3 << 5;
const FROM: u8 = 3 << 5;

/// The first step from the schema's instance, by slot.
const STEP_OF: [u8; 16] = [
    0,
    SAME,
    SAME,
    SAME,
    PROPERTY,
    ANY_PROPERTY,
    ANY_PROPERTY,
    ANY_PROPERTY,
    ITEM,
    ITEM,
    ITEM,
    ITEM,
    0,
    0,
    0,
    0,
];

impl EdgeKind {
    #[must_use]
    pub const fn new(keyword: Keyword, position: Position<'_>) -> EdgeKind {
        let slot = match (keyword, position) {
            (_, Position::MemberName) => MEMBER_NAME,
            (Keyword::Then, _) => THEN,
            (Keyword::Else, _) => ELSE,
            (_, Position::Member(_)) => PROPERTY_SLOT,
            (Keyword::PatternProperties, _) => PATTERN_PROPERTY,
            (Keyword::AdditionalProperties, _) => ADDITIONAL_PROPERTY,
            (Keyword::UnevaluatedProperties, _) => UNEVALUATED_PROPERTY,
            (_, Position::Item(_)) => PREFIX_ITEM,
            (Keyword::Items | Keyword::AdditionalItems, _) => REST_ITEM,
            (Keyword::Contains, _) => CONTAINS,
            (Keyword::UnevaluatedItems, _) => UNEVALUATED_ITEM,
            _ => SAME_SLOT,
        };
        let reference = matches!(
            keyword,
            Keyword::Ref | Keyword::DynamicRef | Keyword::RecursiveRef
        );
        let from = match position {
            Position::Member(_) | Position::AnyMember | Position::MemberName => FROM_OBJECT,
            Position::Item(_) | Position::AnyItem => FROM_ARRAY,
            Position::Instance if reference => FROM_ANY,
            Position::Instance => FROM_TARGET_TYPES,
        };
        EdgeKind {
            bits: slot | if reference { REFERENCE } else { 0 } | from,
            keyword,
        }
    }

    /// The keyword the edge belongs to.
    #[must_use]
    pub const fn keyword(self) -> Keyword {
        self.keyword
    }
}

fn step(kind: u8) -> u8 {
    STEP_OF[usize::from(kind & SLOT)]
}

// How edges lead to a node, as bits of `References::flags`
/// A reference leads to the node.
const BY_REFERENCE: u8 = 1;
/// The node is written inside the schema of an edge leading to it.
const WRITTEN_INSIDE: u8 = 1 << 1;
/// An edge leads to the node.
const LED_TO: u8 = 1 << 2;
/// More than one edge leads to the node.
const LED_TO_TWICE: u8 = 1 << 3;
/// The node runs once per edge leading to it or to a node it is written inside.
const RUNS_AGAIN: u8 = 1 << 4;
/// A reference leads to the node from one that runs again.
const BY_REFERENCE_FROM_RERUN: u8 = 1 << 5;

/// The nodes references lead to, and how often each node runs.
struct References {
    /// How edges lead to each node, by node.
    flags: Vec<u8>,
}

impl References {
    fn count(edges: &EdgeList) -> References {
        let count = edges.node_count();
        let mut flags = vec![0u8; count];
        for (&target, &kind) in edges.targets.iter().zip(&edges.kinds) {
            let flag = &mut flags[target as usize];
            let how = if kind & REFERENCE != 0 {
                BY_REFERENCE
            } else {
                WRITTEN_INSIDE
            };
            *flag |= ((*flag & LED_TO) << 1) | LED_TO | how;
        }
        // Only a reference checks the results kept for its target. A node also written inside a
        // schema runs again on every other edge, and so do the subschemas written inside it.
        let rerun = WRITTEN_INSIDE | LED_TO_TWICE;
        let mut unkept: Vec<usize> = (0..count)
            .filter(|&node| flags[node] & rerun == rerun)
            .collect();
        while let Some(node) = unkept.pop() {
            if flags[node] & RUNS_AGAIN != 0 {
                continue;
            }
            flags[node] |= RUNS_AGAIN;
            let (targets, kinds) = edges.edges(node);
            for (&target, &kind) in targets.iter().zip(kinds) {
                let target = target as usize;
                if kind & REFERENCE != 0 {
                    flags[target] |= BY_REFERENCE_FROM_RERUN;
                } else if flags[target] & RUNS_AGAIN == 0 {
                    unkept.push(target);
                }
            }
        }
        References { flags }
    }

    fn is_referenced(&self, node: usize) -> bool {
        self.flags[node] & BY_REFERENCE != 0
    }
}

impl EdgeList {
    fn node_count(&self) -> usize {
        self.starts.len() - 1
    }

    /// The targets and kinds of a node's edges.
    fn edges(&self, node: usize) -> (&[u32], &[u8]) {
        let range = self.starts[node] as usize..self.starts[node + 1] as usize;
        (&self.targets[range.clone()], &self.kinds[range])
    }
}

/// Components a validation may reach twice: those with a reference target that is shared or on a
/// cycle.
fn components_reached_twice(components: &Components, references: &References) -> Vec<bool> {
    let mut referenced = vec![false; components.len()];
    let mut shared = components.cyclic.clone();
    for (node, &component) in components.of.iter().enumerate() {
        let component = component as usize;
        let flags = references.flags[node];
        referenced[component] |= flags & BY_REFERENCE != 0;
        shared[component] |= flags & (LED_TO_TWICE | BY_REFERENCE_FROM_RERUN) != 0;
    }
    for (shared, referenced) in shared.iter_mut().zip(referenced) {
        *shared &= referenced;
    }
    shared
}

/// Components two edges of one node reach on the same instance.
struct TwiceReached {
    /// Components a cycle revisits, by component.
    memoized: Vec<bool>,
    /// Components two edges of a node reach on the same instance, with the node.
    twice_from: Vec<(u32, usize)>,
}

/// Checks every pair of edges of one node whose subschemas can run on the same instance, as
/// `nodes` tells by the node, for the components in the batch.
fn reached_twice_on_one_instance(
    nodes: &mut impl MemoNodes,
    merged_edges: &MergedEdges,
    components: &Components,
    reaches: &Reaches<'_>,
    found: &mut TwiceReached,
) {
    let mut positions = Positions::default();
    let mut types_at = Vec::new();
    // Each edge's reach by first steps, by position
    let mut rows: Vec<Row> = Vec::new();
    // Each edge's reach whatever the first steps, by position
    let mut reach_at: Vec<u64> = Vec::new();
    let mut groups = Groups::default();
    // The properties each edge applies to its instance, with their subschemas, by position
    let mut properties: Vec<Option<Vec<(u64, usize)>>> = Vec::new();
    // The nodes each edge runs on its instance, by position
    let mut same_instance: Vec<Option<Vec<u32>>> = Vec::new();
    let edges = &merged_edges.edges;
    let mut visited = vec![false; edges.node_count()];
    // Nodes an edge of the node at hand runs on its instance
    let mut reached = vec![false; edges.node_count()];
    let mut reached_nodes: Vec<u32> = Vec::new();
    let mut walk = SameInstanceWalk::default();
    // Whether `properties` or `same_instance` hold lists of an earlier node
    let mut lists_kept = false;
    for node in 0..edges.node_count() {
        let (targets, kinds) = edges.edges(node);
        // A node's row holds what its edges' rows hold
        if targets.len() < 2 || reaches.rows[node] == [0; FIRST_STEPS] {
            continue;
        }
        if rows.len() < targets.len() {
            rows.resize(targets.len(), [0; FIRST_STEPS]);
            reach_at.resize(targets.len(), 0);
            types_at.resize(targets.len(), JsonTypeSet::empty());
            properties.resize(targets.len(), None);
            same_instance.resize(targets.len(), None);
        }
        let mut same_count = 0;
        for (position, (&target, &kind)) in targets.iter().zip(kinds).enumerate() {
            let mut row = [0; FIRST_STEPS];
            reaches.add_edge(&mut row, kind, target as usize);
            rows[position] = row;
            reach_at[position] = row.iter().fold(0, |reach, bits| reach | bits);
            same_count += usize::from(reach_at[position] != 0 && class(kind & SLOT) == Class::Same);
        }
        groups.clear(targets.len());
        if same_count > 1 {
            groups.fill(nodes.exclusive_edges(MemoNode(merged_edges.original[node])));
        }
        // Only components two edges can both lead into on one instance can be recorded
        let mut suspect = suspects(kinds, &reach_at[..targets.len()], &rows, &groups);
        if suspect == 0 {
            continue;
        }
        if lists_kept {
            properties.fill(None);
            same_instance.fill(None);
            lists_kept = false;
        }
        // Two edges revisit a cycle on one instance only through a node both run on it
        let same_step = step_index(SAME);
        let mut same = ReachedBits::default();
        for row in &rows[..targets.len()] {
            same.add(row[same_step] & suspect);
        }
        let revisited = same.twice & reaches.cyclic;
        if revisited != 0 {
            let mut shared = 0;
            for (position, row) in rows[..targets.len()].iter().enumerate() {
                if row[same_step] & revisited == 0 {
                    continue;
                }
                walk.run(merged_edges, node, position, &mut visited);
                for &member in &walk.seen {
                    let bit = reaches.component_bit(components.of[member as usize]) & revisited;
                    if bit == 0 {
                        continue;
                    }
                    if std::mem::replace(&mut reached[member as usize], true) {
                        shared |= bit;
                    } else {
                        reached_nodes.push(member);
                    }
                }
            }
            for member in reached_nodes.drain(..) {
                reached[member as usize] = false;
            }
            let apart = revisited & !shared;
            if apart != 0 {
                for (row, reach) in rows[..targets.len()].iter_mut().zip(&mut reach_at) {
                    row[same_step] &= !apart;
                    *reach = row.iter().fold(0, |reach, bits| reach | bits);
                }
                suspect = suspects(kinds, &reach_at[..targets.len()], &rows, &groups);
                if suspect == 0 {
                    continue;
                }
            }
        }
        positions.clear();
        let mut reaching = 0;
        for (position, &kind) in kinds.iter().enumerate() {
            let reach = reach_at[position] & suspect;
            reach_at[position] = reach;
            if reach == 0 {
                continue;
            }
            for bits in &mut rows[position] {
                *bits &= suspect;
            }
            positions.add(position, kind & SLOT);
            types_at[position] = match kind & FROM {
                FROM_OBJECT => JsonTypeSet::from(JsonType::Object),
                FROM_ARRAY => JsonTypeSet::from(JsonType::Array),
                FROM_ANY => JsonTypeSet::all(),
                _ => with_integers(
                    nodes.accepted_types(merged_edges.target_before_merge(node, position)),
                ),
            };
            reaching += 1;
        }
        if reaching < 2 {
            continue;
        }
        let own = components.of[node];
        // Components recorded for the node; recording one again changes nothing
        let mut recorded = 0u64;
        for (first, second) in positions.overlapping_pairs() {
            if recorded == suspect {
                break;
            }
            if reach_at[first] & reach_at[second] & !recorded == 0 {
                continue;
            }
            if matches!(
                (kinds[first] & SLOT, kinds[second] & SLOT),
                (THEN, ELSE) | (ELSE, THEN)
            ) {
                continue;
            }
            let types = types_at[first]
                .intersect(types_at[second])
                .intersect(groups.shared_instances(first, second).types());
            if types.is_empty() {
                continue;
            }
            let possible = possible_steps(types);
            let (one, other) = (&rows[first], &rows[second]);
            let reach = |row: &Row| {
                (0..FIRST_STEPS)
                    .filter(|&step_index| possible & 1 << step_index != 0)
                    .fold(0, |reach, step_index| reach | row[step_index])
            };
            let first_steps = |row: &Row, bit: u64| {
                (0..FIRST_STEPS)
                    .filter(|&step_index| {
                        possible & 1 << step_index != 0 && row[step_index] & bit != 0
                    })
                    .fold(0, |steps, step_index| steps | 1 << step_index)
            };
            // Components both edges lead into through properties of one name
            let mut by_name: Option<u64> = None;
            let mut both = reach(one) & reach(other) & !recorded;
            while both != 0 {
                let bit = both & both.wrapping_neg();
                both &= both - 1;
                let (mut one_steps, mut other_steps) =
                    (first_steps(one, bit), first_steps(other, bit));
                let component = reaches.component(bit);
                if one_steps & other_steps & SAME != 0 && components.cyclic[component as usize] {
                    for position in [first, second] {
                        if same_instance[position].is_none() {
                            walk.run(merged_edges, node, position, &mut visited);
                            walk.seen.sort_unstable();
                            same_instance[position] = Some(walk.seen.clone());
                        }
                    }
                    lists_kept = true;
                    let members = same_instance[first].as_deref().unwrap_or_default();
                    let other_members = same_instance[second].as_deref().unwrap_or_default();
                    let shared = members.iter().any(|member| {
                        components.of[*member as usize] == component
                            && other_members.binary_search(member).is_ok()
                    });
                    if !shared {
                        one_steps &= !SAME;
                        other_steps &= !SAME;
                    }
                }
                if !overlaps(one_steps, other_steps) {
                    if one_steps & other_steps & PROPERTY == 0 {
                        continue;
                    }
                    let by_name = *by_name.get_or_insert_with(|| {
                        for position in [first, second] {
                            if properties[position].is_none() {
                                let mut applied = properties_applied(
                                    nodes,
                                    merged_edges,
                                    node,
                                    position,
                                    &mut visited,
                                );
                                applied.sort_unstable();
                                properties[position] = Some(applied);
                            }
                        }
                        lists_kept = true;
                        reaches.through_same_names(
                            properties[first].as_deref().unwrap_or_default(),
                            properties[second].as_deref().unwrap_or_default(),
                        )
                    });
                    if by_name & bit == 0 {
                        continue;
                    }
                }
                recorded |= bit;
                if component == own {
                    found.memoized[component as usize] = true;
                } else {
                    found.twice_from.push((component, node));
                }
            }
        }
    }
}

/// Slots by the slots they overlap: two edges can reach one instance only from overlapping slots.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Class {
    /// The instance itself: overlaps every other slot.
    Same,
    Property,
    Pattern,
    Contains,
    /// `prefixItems`, `items` and `unevaluatedItems`.
    Items,
    /// Slots that overlap only the instance itself.
    Others,
}

fn class(slot: u8) -> Class {
    match slot {
        SAME_SLOT | THEN | ELSE => Class::Same,
        PROPERTY_SLOT => Class::Property,
        PATTERN_PROPERTY => Class::Pattern,
        CONTAINS => Class::Contains,
        PREFIX_ITEM | REST_ITEM | UNEVALUATED_ITEM => Class::Items,
        _ => Class::Others,
    }
}

/// Bits reached by at least one, and by at least two, of the reaches added.
#[derive(Clone, Copy, Default)]
struct ReachedBits {
    once: u64,
    twice: u64,
}

impl ReachedBits {
    fn add(&mut self, reach: u64) {
        self.twice |= self.once & reach;
        self.once |= reach;
    }
}

/// The exclusive edges of one node, by position.
#[derive(Default)]
struct Groups {
    /// The group of each position, `u32::MAX` for edges outside every group.
    group_at: Vec<u32>,
    /// The lists holding each position, ascending.
    lists_at: Vec<Vec<u32>>,
    edges: Vec<ExclusiveEdges>,
}

const NO_GROUP: u32 = u32::MAX;

impl Groups {
    fn clear(&mut self, count: usize) {
        self.edges.clear();
        self.group_at.clear();
        self.group_at.resize(count, NO_GROUP);
    }

    fn fill(&mut self, edges: Vec<ExclusiveEdges>) {
        if self.lists_at.len() < self.group_at.len() {
            self.lists_at.resize(self.group_at.len(), Vec::new());
        }
        for (group, exclusive) in edges.iter().enumerate() {
            for &position in &exclusive.positions {
                self.group_at[position] = to_u32(group);
                self.lists_at[position].clear();
            }
            for (list, positions) in exclusive.lists.iter().enumerate() {
                for &position in positions {
                    self.lists_at[position].push(to_u32(list));
                }
            }
        }
        self.edges = edges;
    }

    /// The instances on which the edges at `first` and `second` both run.
    fn shared_instances(&self, first: usize, second: usize) -> SharedInstances {
        let group = self.group_at[first];
        if group == NO_GROUP || group != self.group_at[second] {
            return SharedInstances::All;
        }
        let other = &self.lists_at[second];
        if self.lists_at[first]
            .iter()
            .any(|list| other.binary_search(list).is_ok())
        {
            SharedInstances::All
        } else {
            self.edges[group as usize].apart
        }
    }
}

/// Components that two edges of a node, with overlapping slots and running together on some
/// instance, both lead into. Exact for slots; instance types and property names are left to the
/// pair check.
fn suspects(kinds: &[u8], reach_at: &[u64], rows: &[Row], groups: &Groups) -> u64 {
    let mut same = ReachedBits::default();
    let mut grouped = 0;
    let (mut property, mut items, mut others) = (0, 0, 0);
    let (mut pattern, mut contains) = (ReachedBits::default(), ReachedBits::default());
    for (position, (&kind, &reach)) in kinds.iter().zip(reach_at).enumerate() {
        match class(kind & SLOT) {
            Class::Same if groups.group_at[position] == NO_GROUP => same.add(reach),
            Class::Same => grouped |= reach,
            Class::Property => property |= reach,
            Class::Pattern => pattern.add(reach),
            Class::Contains => contains.add(reach),
            Class::Items => items |= reach,
            Class::Others => others |= reach,
        }
    }
    let same_all = same.once | grouped;
    let mut suspect = same_all & (property | pattern.once | contains.once | items | others)
        | pattern.once & property
        | pattern.twice
        | contains.twice
        | contains.once & items
        | same.twice
        | same.once & grouped;
    // Edges of different groups run together, edges of one group as its lists and `apart` say
    let mut across = ReachedBits::default();
    for exclusive in &groups.edges {
        let mut all = 0;
        for &position in &exclusive.positions {
            all |= reach_at[position];
        }
        across.add(all);
        for list in &exclusive.lists {
            let mut within = ReachedBits::default();
            for &position in list {
                within.add(reach_at[position]);
            }
            suspect |= within.twice;
        }
        if exclusive.apart != SharedInstances::None {
            // Apart, edges run together only on what is not an object
            let mut within = ReachedBits::default();
            for &position in &exclusive.positions {
                let row = &rows[position];
                within.add(if exclusive.apart == SharedInstances::All {
                    reach_at[position]
                } else {
                    row[step_index(SAME)] | row[step_index(ITEM)]
                });
            }
            suspect |= within.twice;
        }
    }
    suspect | across.twice
}

/// Nodes that run more than once on one instance: those under a component two edges of one node
/// reach on it.
fn running_again(
    edges: &EdgeList,
    components: &Components,
    twice_from: &[(u32, usize)],
) -> Vec<bool> {
    let mut again = vec![false; edges.node_count()];
    let mut pending: Vec<usize> = Vec::new();
    for (index, &(component, _)) in twice_from.iter().enumerate() {
        if index == 0 || twice_from[index - 1].0 != component {
            pending.extend(
                components
                    .members(component as usize)
                    .iter()
                    .map(|&node| node as usize),
            );
        }
    }
    while let Some(node) = pending.pop() {
        if std::mem::replace(&mut again[node], true) {
            continue;
        }
        pending.extend(
            edges
                .edges(node)
                .0
                .iter()
                .map(|&target| target as usize)
                .filter(|&target| !again[target]),
        );
    }
    again
}

/// The instance types a schema can accept. Its `type` check runs before its subschemas, so a
/// schema never descends into an instance of another type.
fn accepted_types(schema: &Value) -> JsonTypeSet {
    let named = |name: &Value| {
        name.as_str()
            .and_then(|name| name.parse::<JsonType>().ok())
            .map_or(JsonTypeSet::all(), JsonTypeSet::from)
    };
    match schema {
        Value::Bool(false) => JsonTypeSet::empty(),
        Value::Object(object) => match object.get("type") {
            Some(Value::Array(names)) => names
                .iter()
                .map(named)
                .fold(JsonTypeSet::empty(), JsonTypeSet::union),
            Some(name) => named(name),
            None => JsonTypeSet::all(),
        },
        _ => JsonTypeSet::all(),
    }
}

/// `types` with integers added where it holds numbers: an integer is a number, so subschemas
/// accepting `number` and `integer` can both run on one instance.
fn with_integers(types: JsonTypeSet) -> JsonTypeSet {
    if types.contains(JsonType::Number) {
        types.insert(JsonType::Integer)
    } else {
        types
    }
}

/// The first steps possible from an instance of one of `types`.
fn possible_steps(types: JsonTypeSet) -> u8 {
    SAME | if types.contains(JsonType::Array) {
        ITEM
    } else {
        0
    } | if types.contains(JsonType::Object) {
        ANY_PROPERTY | PROPERTY
    } else {
        0
    }
}

/// First steps into a component, as a bit set.
const SAME: u8 = 1;
const ITEM: u8 = 1 << 1;
const ANY_PROPERTY: u8 = 1 << 2;
/// A property by name; which names, [`properties_applied`] tells.
const PROPERTY: u8 = 1 << 3;
/// Kinds of first steps.
const FIRST_STEPS: usize = 4;

/// Position of a single first step among [`FIRST_STEPS`].
fn step_index(step: u8) -> usize {
    step.trailing_zeros() as usize
}

/// Positions of a node's edges, by the slots that overlap.
#[derive(Default)]
struct Positions {
    /// The instance itself: overlaps every other slot.
    same: Vec<usize>,
    property: Vec<usize>,
    pattern: Vec<usize>,
    contains: Vec<usize>,
    /// `prefixItems`, `items` and `unevaluatedItems`.
    items: Vec<usize>,
    /// Slots that overlap only the instance itself.
    others: Vec<usize>,
}

impl Positions {
    fn clear(&mut self) {
        for positions in [
            &mut self.same,
            &mut self.property,
            &mut self.pattern,
            &mut self.contains,
            &mut self.items,
            &mut self.others,
        ] {
            positions.clear();
        }
    }

    fn add(&mut self, position: usize, slot: u8) {
        match class(slot) {
            Class::Same => self.same.push(position),
            Class::Property => self.property.push(position),
            Class::Pattern => self.pattern.push(position),
            Class::Contains => self.contains.push(position),
            Class::Items => self.items.push(position),
            Class::Others => self.others.push(position),
        }
    }

    /// Pairs of positions whose slots overlap, the lower first, `then` with `else` included.
    fn overlapping_pairs(&self) -> impl Iterator<Item = (usize, usize)> + '_ {
        [
            (&self.same, &self.same),
            (&self.same, &self.property),
            (&self.same, &self.pattern),
            (&self.same, &self.contains),
            (&self.same, &self.items),
            (&self.same, &self.others),
            (&self.pattern, &self.property),
            (&self.pattern, &self.pattern),
            (&self.contains, &self.contains),
            (&self.contains, &self.items),
        ]
        .into_iter()
        .flat_map(|(firsts, seconds)| {
            let same_list = std::ptr::eq(firsts, seconds);
            firsts.iter().enumerate().flat_map(move |(index, &first)| {
                let start = if same_list { index + 1 } else { 0 };
                seconds[start..]
                    .iter()
                    .map(move |&second| (first.min(second), first.max(second)))
            })
        })
    }
}

/// The sets of nodes that reach each other, numbered so that a component comes after every
/// component it reaches. Edges to a member name do not count.
struct Components {
    of: Vec<u32>,
    /// Members of each component, one run per component in `members`.
    starts: Vec<u32>,
    members: Vec<u32>,
    cyclic: Vec<bool>,
}

impl Components {
    fn len(&self) -> usize {
        self.cyclic.len()
    }

    fn members(&self, component: usize) -> &[u32] {
        &self.members[self.starts[component] as usize..self.starts[component + 1] as usize]
    }

    fn compute(edges: &EdgeList) -> Components {
        const UNVISITED: u32 = u32::MAX;
        let count = edges.node_count();
        let mut order = vec![UNVISITED; count];
        let mut lowest = vec![0; count];
        // Whether the node applies itself
        let mut self_applied = vec![false; count];
        let mut stack = Vec::new();
        // The nodes on the way to the one visited, each with the next and the end of its edges
        let mut visiting: Vec<(u32, u32, u32)> = Vec::new();
        let mut next_order = 0;
        let mut components = Components {
            // A visited node without a component is on the stack
            of: vec![UNVISITED; count],
            starts: vec![0],
            members: Vec::with_capacity(count),
            cyclic: Vec::new(),
        };
        let (starts, targets, kinds) = (&edges.starts, &edges.targets, &edges.kinds);
        let (mut component_count, mut member_count) = (0u32, 0u32);
        for (start, start_id) in (0..count).zip(0u32..) {
            if order[start] != UNVISITED {
                continue;
            }
            order[start] = next_order;
            lowest[start] = next_order;
            next_order += 1;
            stack.push(start_id);
            let mut node = start;
            let (mut next, mut end) = (starts[start], starts[start + 1]);
            loop {
                while next < end {
                    let edge = next as usize;
                    next += 1;
                    if kinds[edge] & SLOT == MEMBER_NAME {
                        continue;
                    }
                    let target_id = targets[edge];
                    let target = target_id as usize;
                    if order[target] == UNVISITED {
                        order[target] = next_order;
                        next_order += 1;
                        let (target_next, target_end) = (starts[target], starts[target + 1]);
                        if target_next == target_end {
                            // A node without edges is a component of its own
                            components.of[target] = component_count;
                            components.members.push(target_id);
                            components.cyclic.push(false);
                            component_count += 1;
                            member_count += 1;
                            components.starts.push(member_count);
                            continue;
                        }
                        lowest[target] = order[target];
                        stack.push(target_id);
                        visiting.push((to_u32(node), next, end));
                        node = target;
                        (next, end) = (target_next, target_end);
                    } else if components.of[target] == UNVISITED {
                        lowest[node] = lowest[node].min(order[target]);
                        self_applied[node] |= target == node;
                    }
                }
                if lowest[node] == order[node] {
                    let first = member_count;
                    while let Some(member) = stack.pop() {
                        components.of[member as usize] = component_count;
                        components.members.push(member);
                        member_count += 1;
                        if member as usize == node {
                            break;
                        }
                    }
                    components
                        .cyclic
                        .push(member_count - first > 1 || self_applied[node]);
                    component_count += 1;
                    components.starts.push(member_count);
                }
                let Some((parent, parent_next, parent_end)) = visiting.pop() else {
                    break;
                };
                let parent = parent as usize;
                lowest[parent] = lowest[parent].min(lowest[node]);
                node = parent;
                (next, end) = (parent_next, parent_end);
            }
        }
        components
    }
}

/// One node's reach by the first step paths take from its instance: a set per first step, see
/// [`step_index`].
type Row = [u64; FIRST_STEPS];

/// The components a validation may reach twice that each component and node leads to, for a
/// batch of 64 of them.
struct Reaches<'g> {
    edges: &'g EdgeList,
    components: &'g Components,
    references: &'g References,
    /// Components a validation may reach twice, numbered in order.
    targets: Vec<u32>,
    /// Number among `targets`, by component; `u32::MAX` for others.
    target_index: Vec<u32>,
    /// The first number among `targets` in the batch.
    batch: usize,
    /// The bits of the cyclic components in the batch.
    cyclic: u64,
    /// The components each node leads into, its own included, as bits over numbers in the batch.
    led_into: Vec<u64>,
    /// Each node's row.
    rows: Vec<Row>,
    /// The bit of each node's component, when the node is a reference target there in the
    /// batch.
    own_bits: Vec<u64>,
    cycle_walk: CycleWalk,
}

impl<'g> Reaches<'g> {
    fn new(
        edges: &'g EdgeList,
        components: &'g Components,
        reached_twice: &[bool],
        references: &'g References,
    ) -> Self {
        let mut target_index = vec![u32::MAX; components.len()];
        let mut targets = Vec::new();
        for (component, &twice) in reached_twice.iter().enumerate() {
            if twice {
                target_index[component] = to_u32(targets.len());
                targets.push(to_u32(component));
            }
        }
        Reaches {
            edges,
            components,
            references,
            targets,
            target_index,
            batch: 0,
            cyclic: 0,
            led_into: vec![0; edges.node_count()],
            rows: vec![[0; FIRST_STEPS]; edges.node_count()],
            own_bits: vec![0; edges.node_count()],
            cycle_walk: CycleWalk::default(),
        }
    }

    /// Computes the reaches for the batch of `targets` numbers starting at `batch`.
    fn compute(&mut self, batch: usize) {
        // The first batch starts from the zeroed rows `new` allocates
        if batch > 0 {
            self.rows.fill([0; FIRST_STEPS]);
        }
        self.batch = batch;
        self.cyclic = self.targets[batch..]
            .iter()
            .take(64)
            .enumerate()
            .filter(|&(_, &component)| self.components.cyclic[component as usize])
            .fold(0, |bits, (bit, _)| bits | 1 << bit);
        for (node, own) in self.own_bits.iter_mut().enumerate() {
            let index = self.target_index[self.components.of[node] as usize];
            *own = match (index as usize).checked_sub(batch) {
                Some(bit)
                    if bit < 64 && index != u32::MAX && self.references.is_referenced(node) =>
                {
                    1 << bit
                }
                _ => 0,
            };
        }
        let (edges, components) = (self.edges, self.components);
        let mut cycle_walk = std::mem::take(&mut self.cycle_walk);
        // Components come in an order where each one follows those it reaches
        for component in 0..components.len() {
            let members = components.members(component);
            if !components.cyclic[component] {
                // Without a cycle, a component leads where its one node's row does
                let node = members[0] as usize;
                if edges.starts[node] == edges.starts[node + 1] {
                    self.led_into[node] = self.own_bits[node];
                    continue;
                }
                let row = self.edges_row(node, [0; FIRST_STEPS]);
                self.rows[node] = row;
                self.led_into[node] = row.iter().fold(self.own_bits[node], |set, bits| set | bits);
                continue;
            }
            let mut set = 0;
            for &member in members {
                let (targets, kinds) = edges.edges(member as usize);
                for (&target, &kind) in targets.iter().zip(kinds) {
                    if kind & SLOT == MEMBER_NAME {
                        continue;
                    }
                    let target = target as usize;
                    set |= if components.of[target] as usize == component {
                        self.own_bits[target]
                    } else {
                        self.led_into[target]
                    };
                }
            }
            // Every member leads into all the others
            for &member in members {
                self.led_into[member as usize] = set | self.own_bits[member as usize];
            }
            if set != 0 {
                cycle_walk.walk(edges, members, |node| self.walk_row(node));
            }
        }
        self.cycle_walk = cycle_walk;
    }

    /// The component a bit stands for.
    fn component(&self, bit: u64) -> u32 {
        self.targets[self.batch + bit.trailing_zeros() as usize]
    }

    /// The bit of a component, zero outside the batch.
    fn component_bit(&self, component: u32) -> u64 {
        let index = self.target_index[component as usize];
        match (index as usize).checked_sub(self.batch) {
            Some(bit) if bit < 64 && index != u32::MAX => 1 << bit,
            _ => 0,
        }
    }

    /// Adds to a node's row where its edges lead; whether the row grew.
    fn walk_row(&mut self, node: usize) -> bool {
        let row = self.edges_row(node, self.rows[node]);
        let grew = self.rows[node] != row;
        self.rows[node] = row;
        grew
    }

    /// `row` with where a node's edges lead added.
    fn edges_row(&self, node: usize, mut row: Row) -> Row {
        let (targets, kinds) = self.edges.edges(node);
        for (&target, &kind) in targets.iter().zip(kinds) {
            self.add_edge(&mut row, kind, target as usize);
        }
        row
    }

    /// Adds to `row` where an edge of `kind` to `target` leads, by the first step paths take
    /// through it.
    #[inline]
    fn add_edge(&self, row: &mut Row, kind: u8, target: usize) {
        let step = step(kind);
        if step == 0 {
            return;
        }
        if step == SAME {
            // The subschema applies to the same instance, so its own first steps are the edge's
            for (own, inner) in row.iter_mut().zip(&self.rows[target]) {
                *own |= inner;
            }
            row[step_index(step)] |= self.own_bits[target];
        } else {
            row[step_index(step)] |= self.led_into[target];
        }
    }

    /// The components that subschemas of same-named properties in both lists lead into. Both
    /// lists are sorted by name.
    fn through_same_names(&self, one: &[(u64, usize)], other: &[(u64, usize)]) -> u64 {
        let mut found = 0;
        let (mut left, mut right) = (0, 0);
        while left < one.len() && right < other.len() {
            let name = one[left].0;
            match name.cmp(&other[right].0) {
                Ordering::Less => left += 1,
                Ordering::Greater => right += 1,
                Ordering::Equal => {
                    let one_end = left + one[left..].iter().take_while(|p| p.0 == name).count();
                    let other_end =
                        right + other[right..].iter().take_while(|p| p.0 == name).count();
                    for &(_, first) in &one[left..one_end] {
                        for &(_, second) in &other[right..other_end] {
                            found |= self.led_into[first] & self.led_into[second];
                        }
                    }
                    left = one_end;
                    right = other_end;
                }
            }
        }
        found
    }
}

/// Whether paths taking first steps `one` and `other` reach the same instance, regardless of
/// property names.
fn overlaps(one: u8, other: u8) -> bool {
    one & other & (SAME | ITEM | ANY_PROPERTY) != 0
        || (one & ANY_PROPERTY != 0 && other & PROPERTY != 0)
        || (one & PROPERTY != 0 && other & ANY_PROPERTY != 0)
}

/// The properties the subschema of `node`'s edge at `position` applies to its instance, directly
/// or through subschemas applying to the same instance, each with the property's subschema.
/// Names are hashed: two names with one hash count as the same, which only adds memo points.
/// `visited` is all `false` before and after.
fn properties_applied(
    nodes: &impl MemoNodes,
    merged_edges: &MergedEdges,
    node: usize,
    position: usize,
    visited: &mut [bool],
) -> Vec<(u64, usize)> {
    let hasher = RandomState::with_seeds(0, 0, 0, 0);
    let name = |node: usize, position: usize| {
        hasher.hash_one(nodes.property_name(MemoNode(merged_edges.original[node]), position))
    };
    let edges = &merged_edges.edges;
    let mut properties = Vec::new();
    let (targets, kinds) = edges.edges(node);
    let start = targets[position] as usize;
    if kinds[position] & SLOT == PROPERTY_SLOT {
        properties.push((name(node, position), start));
        return properties;
    }
    let mut seen = vec![start];
    visited[start] = true;
    let mut pending = vec![start];
    while let Some(current) = pending.pop() {
        let (targets, kinds) = edges.edges(current);
        for (position, (&target, &kind)) in targets.iter().zip(kinds).enumerate() {
            let target = target as usize;
            match kind & SLOT {
                PROPERTY_SLOT => properties.push((name(current, position), target)),
                SAME_SLOT | THEN | ELSE if !visited[target] => {
                    visited[target] = true;
                    seen.push(target);
                    pending.push(target);
                }
                _ => {}
            }
        }
    }
    for node in seen {
        visited[node] = false;
    }
    properties
}

/// Scratch space for finding the nodes an edge's subschema runs on its instance.
#[derive(Default)]
struct SameInstanceWalk {
    /// The nodes found by the last run.
    seen: Vec<u32>,
    pending: Vec<u32>,
}

impl SameInstanceWalk {
    /// Finds the nodes the subschema of `node`'s edge at `position` runs on its instance, itself
    /// included. `visited` is all `false` before and after.
    fn run(
        &mut self,
        merged_edges: &MergedEdges,
        node: usize,
        position: usize,
        visited: &mut [bool],
    ) {
        self.seen.clear();
        let edges = &merged_edges.edges;
        let (targets, kinds) = edges.edges(node);
        if step(kinds[position]) != SAME {
            return;
        }
        let start = targets[position];
        self.seen.push(start);
        visited[start as usize] = true;
        self.pending.push(start);
        while let Some(current) = self.pending.pop() {
            let (targets, kinds) = edges.edges(current as usize);
            for (&target, &kind) in targets.iter().zip(kinds) {
                if step(kind) == SAME && !visited[target as usize] {
                    visited[target as usize] = true;
                    self.seen.push(target);
                    self.pending.push(target);
                }
            }
        }
        for &node in &self.seen {
            visited[node as usize] = false;
        }
    }
}

/// Scratch space for walking the nodes of a cycle until their rows stop growing.
#[derive(Default)]
struct CycleWalk {
    /// Index among the cycle's nodes, by node; `u32::MAX` for others.
    local: Vec<u32>,
    /// The nodes applying each node to the same instance, as runs in `appliers` starting at
    /// `applied_from`.
    applied_from: Vec<u32>,
    appliers: Vec<u32>,
    queued: Vec<bool>,
    queue: VecDeque<usize>,
}

impl CycleWalk {
    /// Walks every node of a cycle, and again whenever one it applies to the same instance grows.
    /// `walk` tells whether the node's row grew.
    fn walk(&mut self, edges: &EdgeList, members: &[u32], mut walk: impl FnMut(usize) -> bool) {
        self.local.resize(edges.node_count(), u32::MAX);
        for (index, &node) in members.iter().enumerate() {
            self.local[node as usize] = to_u32(index);
        }
        // Other edges read sets of other components, which no longer change
        let same_instance = |node: u32| {
            let (targets, kinds) = edges.edges(node as usize);
            targets
                .iter()
                .zip(kinds)
                .filter(|&(_, &kind)| step(kind) == SAME)
                .map(|(&target, _)| target as usize)
        };
        self.applied_from.clear();
        self.applied_from.resize(members.len() + 1, 0);
        for &node in members {
            for target in same_instance(node) {
                let target = self.local[target];
                if target != u32::MAX {
                    self.applied_from[target as usize + 1] += 1;
                }
            }
        }
        for index in 0..members.len() {
            self.applied_from[index + 1] += self.applied_from[index];
        }
        self.appliers.clear();
        self.appliers
            .resize(self.applied_from[members.len()] as usize, 0);
        let mut next = self.applied_from.clone();
        for (index, &node) in members.iter().enumerate() {
            for target in same_instance(node) {
                let target = self.local[target];
                if target != u32::MAX {
                    let slot = &mut next[target as usize];
                    self.appliers[*slot as usize] = to_u32(index);
                    *slot += 1;
                }
            }
        }
        self.queued.clear();
        self.queued.resize(members.len(), true);
        self.queue.extend(0..members.len());
        while let Some(index) = self.queue.pop_front() {
            self.queued[index] = false;
            if walk(members[index] as usize) {
                let appliers =
                    self.applied_from[index] as usize..self.applied_from[index + 1] as usize;
                for &applier in &self.appliers[appliers] {
                    let applier = applier as usize;
                    if !std::mem::replace(&mut self.queued[applier], true) {
                        self.queue.push_back(applier);
                    }
                }
            }
        }
        for &node in members {
            self.local[node as usize] = u32::MAX;
        }
    }
}

/// Node, edge and component counts fit `u32`.
fn to_u32(index: usize) -> u32 {
    u32::try_from(index).expect("fewer than 2^32 nodes and edges")
}
