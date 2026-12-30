//! Subschemas one validation can reach more than once on one instance, from the subschemas
//! the compiler records as it compiles them.
use std::sync::Arc;

use jsonschema_graph::{
    memo_points, nodes_between, AppliedEdge, EdgeKind, ExclusiveEdges, Keyword, MemoNode,
    MemoNodes, MergedEdges, Position, RepeatedEdges, SameInstanceCycle, SharedInstances,
};

use crate::{
    cycle_results::Cycle,
    keywords::BuiltinKeyword,
    node::{KeptResults, SchemaNode},
    types::JsonTypeSet,
    Json,
};

/// The subschemas compiled so far, by the order they started compiling in, and the keywords that
/// apply them.
#[derive(Default)]
pub(crate) struct Recording {
    nodes: u32,
    /// The subschema compiling on the call stack, innermost last.
    stack: Vec<MemoNode>,
    edges: Vec<AppliedEdge>,
    /// Edges in `edges` whose kind only the locations of both subschemas tell.
    unclassified: Vec<usize>,
    /// Edges to `if` subschemas without `then` and `else`. Only `evaluate` and the keywords in
    /// `unevaluated` run those.
    lone_conditions: Vec<AppliedEdge>,
    /// The subschemas with `unevaluatedProperties` or `unevaluatedItems`. Those run every `oneOf`
    /// and `anyOf` branch, whatever the discriminator picks.
    unevaluated: Vec<MemoNode>,
    /// Whether a reference edge was recorded. Without one, no subschema is a reference target.
    references: bool,
}

/// A point in a [`Recording`].
pub(crate) struct RecordingMark {
    nodes: u32,
    edges: usize,
    unclassified: usize,
    lone_conditions: usize,
    unevaluated: usize,
}

/// How the subschema compiling next is reached.
#[derive(Clone, Copy)]
pub(crate) enum Incoming {
    /// It is written in the subschema compiling now.
    Written,
    /// It is the target of a reference keyword of the subschema compiling now.
    Reference(Keyword),
    /// It is recorded already, with the edges leading to it: the root or a deferred `$ref` target.
    Recorded(MemoNode),
}

/// How far a location sits below the location of a recorded subschema.
#[derive(Clone, Copy)]
pub(crate) struct LocationBelowNode {
    /// The recorded subschema, if the location is known to be below one.
    node: Option<MemoNode>,
    /// Length of the subschema's location.
    node_end: usize,
    /// Length of the location through its first segment below the subschema's.
    keyword_end: usize,
    /// Segments below the subschema's location, counted up to three.
    segments: u8,
}

impl LocationBelowNode {
    pub(crate) const UNKNOWN: LocationBelowNode = LocationBelowNode {
        node: None,
        node_end: 0,
        keyword_end: 0,
        segments: 0,
    };

    /// `location` is where `node` compiles.
    pub(crate) fn at(node: MemoNode, location: &str) -> LocationBelowNode {
        LocationBelowNode {
            node: Some(node),
            node_end: location.len(),
            keyword_end: 0,
            segments: 0,
        }
    }

    /// `location` is this one with a segment appended.
    #[inline]
    pub(crate) fn with_segment(self, location: &str) -> LocationBelowNode {
        LocationBelowNode {
            keyword_end: if self.segments == 0 {
                location.len()
            } else {
                self.keyword_end
            },
            segments: (self.segments + 1).min(3),
            ..self
        }
    }
}

impl Recording {
    /// A recording with room for the edges of `subschemas` subschemas: one to each, and one
    /// reference from each.
    pub(crate) fn with_capacity(subschemas: usize) -> Recording {
        Recording {
            edges: Vec::with_capacity(subschemas.saturating_mul(2)),
            ..Recording::default()
        }
    }

    pub(crate) fn new_node(&mut self) -> MemoNode {
        let node = MemoNode::new(self.nodes);
        self.nodes += 1;
        node
    }

    /// The edge to `to`, which compiles at `location` and is reached as `incoming` says.
    #[allow(clippy::inline_always)]
    #[inline(always)]
    pub(crate) fn edge(
        &mut self,
        to: MemoNode,
        incoming: Incoming,
        location: &str,
        below: &LocationBelowNode,
    ) {
        match incoming {
            Incoming::Written => {}
            Incoming::Reference(keyword) => return self.reference(to, keyword),
            Incoming::Recorded(alias) => return self.alias(alias, to),
        }
        let Some(&from) = self.stack.last() else {
            return;
        };
        let kind = if below.node == Some(from) {
            match below.segments {
                0 => edge!(AllOf, Position::Instance),
                1 => written_edge(location, below.node_end, 0),
                2 => written_edge(location, below.node_end, below.keyword_end),
                // Deeper than the keywords of the subschema compiling now
                _ => return,
            }
        } else {
            self.unclassified.push(self.edges.len());
            edge!(AllOf, Position::Instance)
        };
        self.edges.push(AppliedEdge { from, to, kind });
    }

    /// An edge from the subschema compiling now to `to`, the target of `keyword`.
    pub(crate) fn reference(&mut self, to: MemoNode, keyword: Keyword) {
        self.references = true;
        if let Some(&from) = self.stack.last() {
            self.edges.push(AppliedEdge {
                from,
                to,
                kind: EdgeKind::new(keyword, Position::Instance),
            });
        }
    }

    /// A new node for the `if` subschema of the one compiling now, which has no `then` and `else`.
    pub(crate) fn lone_condition(&mut self) -> MemoNode {
        let to = self.new_node();
        self.lone_conditions
            .extend(self.stack.last().map(|&from| AppliedEdge {
                from,
                to,
                kind: edge!(If, Position::Instance),
            }));
        to
    }

    /// `alias` stands for `node`, compiled before.
    fn alias(&mut self, alias: MemoNode, node: MemoNode) {
        self.references = true;
        self.edges.push(AppliedEdge {
            from: alias,
            to: node,
            kind: edge!(Ref, Position::Instance),
        });
    }

    pub(crate) fn enter(&mut self, node: MemoNode) {
        self.stack.push(node);
    }

    pub(crate) fn leave(&mut self) {
        self.stack.pop();
    }

    /// The subschema compiling now has `unevaluatedProperties` or `unevaluatedItems`.
    pub(crate) fn mark_unevaluated(&mut self) {
        self.unevaluated.extend(self.stack.last());
    }

    /// Whether one `unevaluatedProperties` or `unevaluatedItems` may run inside another, where
    /// each validates the subschemas below it again to see what they evaluate.
    pub(crate) fn may_nest_unevaluated(&self) -> bool {
        self.unevaluated.len() > 1
    }

    /// Where the recording stands, for `truncate`.
    pub(crate) fn mark(&self) -> RecordingMark {
        RecordingMark {
            nodes: self.nodes,
            edges: self.edges.len(),
            unclassified: self.unclassified.len(),
            lone_conditions: self.lone_conditions.len(),
            unevaluated: self.unevaluated.len(),
        }
    }

    /// Forget the subschemas and edges recorded since `mark`.
    pub(crate) fn truncate(&mut self, mark: &RecordingMark) {
        self.nodes = mark.nodes;
        self.edges.truncate(mark.edges);
        self.unclassified.truncate(mark.unclassified);
        self.lone_conditions.truncate(mark.lone_conditions);
        self.unevaluated.truncate(mark.unevaluated);
        self.stack.clear();
    }

    /// Gives the edges in `unclassified` the kind the locations of their subschemas tell, and
    /// drops those to a subschema deeper than the keywords of the one they start from. Returns
    /// the subschemas with an edge whose locations do not tell its keyword.
    fn classify<F: Json>(&mut self, nodes: &[Option<&SchemaNode<F>>]) -> Vec<MemoNode> {
        let mut unknown = Vec::new();
        // Ascending, as `unclassified` is
        let mut deeper = Vec::new();
        for index in self.unclassified.drain(..) {
            let edge = &mut self.edges[index];
            let ends = nodes[edge.from.index()].zip(nodes[edge.to.index()]);
            let Some(suffix) = ends.and_then(|(parent, child)| {
                let suffix = child
                    .location()
                    .as_str()
                    .strip_prefix(parent.location().as_str())?;
                suffix.strip_prefix('/')
            }) else {
                unknown.push(edge.from);
                continue;
            };
            if let Some(kind) = inline_edge(suffix) {
                edge.kind = kind;
            } else {
                deeper.push(index);
            }
        }
        if !deeper.is_empty() {
            let mut deeper = deeper.into_iter().peekable();
            let mut index = 0;
            self.edges.retain(|_| {
                let dropped = deeper.next_if_eq(&index).is_some();
                index += 1;
                !dropped
            });
        }
        unknown
    }

    /// Keeps the results of the compiled nodes one validation can reach more than once on one
    /// instance, given each compiled node.
    pub(crate) fn memoize<'r, F: Json>(
        &mut self,
        compiled: impl Iterator<Item = (MemoNode, &'r SchemaNode<F>)>,
    ) {
        if !self.references && !self.may_nest_unevaluated() {
            return;
        }
        let unevaluated = !self.unevaluated.is_empty();
        if unevaluated {
            self.edges.append(&mut self.lone_conditions);
        }
        let count = self.nodes as usize;
        let mut nodes = vec![None; count];
        for (id, node) in compiled {
            let previous = nodes[id.index()].replace(node);
            debug_assert!(previous.is_none(), "a recorded node compiles once");
        }
        let unknown = self.classify(&nodes);
        let edges = MergedEdges::new(count, &self.edges, RepeatedEdges::Merged);
        let mut kept = vec![KeptResults::None; count];
        // The cycle guard cuts short a walk that comes back to a node on its instance, so through a
        // cycle that stays on one instance, a walk's result depends on where it entered the cycle
        let cycles = edges.same_instance_cycles(&unknown);
        if unevaluated
            && cycles
                .of
                .iter()
                .any(|&cycle| cycle != SameInstanceCycle::None)
        {
            // Collecting evaluated members follows the cycle too, from schemas that are not on it
            kept.fill(KeptResults::EvaluatingCycle);
        } else {
            for node in nodes_between(count, &self.edges, &self.unevaluated) {
                kept[node.index()] = KeptResults::ForMarking;
            }
            let mut graph = RecordedGraph {
                nodes: &nodes,
                edges: &edges,
                unevaluated,
            };
            for point in memo_points(&edges, &mut graph) {
                kept[point.index()] = KeptResults::ForRun;
            }
            for (kept, cycle) in kept.iter_mut().zip(cycles.of) {
                match cycle {
                    SameInstanceCycle::None | SameInstanceCycle::SingleTarget => {}
                    SameInstanceCycle::Positive => *kept = KeptResults::PositiveCycle,
                    SameInstanceCycle::Inverting => *kept = KeptResults::InvertingCycle,
                }
            }
            // A value that contains itself brings validation back to a cycle it left
            if F::ACYCLIC {
                for members in cycles.members {
                    let targets = || members.iter().filter_map(|member| nodes[member.index()]);
                    let cycle = Arc::new(Cycle::new(targets().map(SchemaNode::node_id)));
                    for target in targets() {
                        target.set_cycle(Arc::clone(&cycle));
                    }
                }
            }
        }
        for (node, &kept) in nodes.iter().zip(&kept) {
            if let Some(node) = node {
                node.keep_results(kept);
            }
        }
    }
}

struct RecordedGraph<'g, 'r, F: Json> {
    nodes: &'g [Option<&'r SchemaNode<F>>],
    edges: &'g MergedEdges,
    /// Whether the schema has `unevaluatedProperties` or `unevaluatedItems`.
    unevaluated: bool,
}

impl<F: Json> MemoNodes for RecordedGraph<'_, '_, F> {
    /// For an object, `oneOf` and `anyOf` run only the branches their discriminator names.
    fn exclusive_edges(&mut self, node: MemoNode) -> Vec<ExclusiveEdges> {
        if self.unevaluated {
            return Vec::new();
        }
        let keywords = self.edges.keywords(node);
        let Some(compiled) = self.nodes[node.index()].filter(|_| {
            keywords
                .iter()
                .any(|&keyword| matches!(keyword, Keyword::OneOf | Keyword::AnyOf))
        }) else {
            return Vec::new();
        };
        [
            (Keyword::OneOf, BuiltinKeyword::OneOf),
            (Keyword::AnyOf, BuiltinKeyword::AnyOf),
        ]
        .into_iter()
        .filter_map(|(keyword, builtin)| {
            let lists = compiled.keyword_validator(builtin)?.object_candidates()?;
            // A node's branches are its edges of that keyword, in order
            let positions: Vec<usize> = keywords
                .iter()
                .enumerate()
                .filter(|&(_, &edge)| edge == keyword)
                .map(|(position, _)| position)
                .collect();
            let lists = lists
                .into_iter()
                .map(|branches| {
                    branches
                        .iter()
                        .filter_map(|&branch| {
                            debug_assert!(
                                branch < positions.len(),
                                "every `{keyword:?}` branch has a recorded edge"
                            );
                            positions.get(branch).copied()
                        })
                        .collect()
                })
                .collect();
            Some(ExclusiveEdges {
                positions,
                lists,
                apart: SharedInstances::NonObjects,
            })
        })
        .collect()
    }

    fn accepted_types(&self, node: MemoNode) -> JsonTypeSet {
        self.nodes[node.index()].map_or(JsonTypeSet::all(), SchemaNode::accepted_instance_types)
    }

    fn property_name(&self, node: MemoNode, position: usize) -> &str {
        let target = self.edges.target(node, position);
        // A property's subschema sits at `.../properties/<name>`
        let location = self.nodes[target.index()].map_or("", |node| node.location().as_str());
        location.rsplit_once('/').map_or(location, |(_, name)| name)
    }
}

/// The kind of the edges a keyword applies, computed at compile time.
macro_rules! edge {
    ($keyword:ident, $position:expr) => {
        const { EdgeKind::new(Keyword::$keyword, $position) }
    };
}
use edge;

/// The kind of the edge to a subschema at `suffix` below the schema it is written directly in.
/// `None` for one deeper in it.
fn inline_edge(suffix: &str) -> Option<EdgeKind> {
    let (keyword, argument) = match suffix.split_once('/') {
        None => (suffix, None),
        Some((_, argument)) if argument.contains('/') => return None,
        Some((keyword, argument)) => (keyword, Some(argument)),
    };
    Some(keyword_edge(keyword.as_bytes(), argument))
}

/// The kind of the edge to a subschema at `location`, written in a schema whose location is
/// `node_end` long. The keyword ends at `keyword_end`, or ends the location when that is 0.
#[inline]
fn written_edge(location: &str, node_end: usize, keyword_end: usize) -> EdgeKind {
    let keyword_start = node_end + 1;
    if keyword_end == 0 {
        keyword_edge(&location.as_bytes()[keyword_start..], None)
    } else {
        keyword_edge(
            &location.as_bytes()[keyword_start..keyword_end],
            Some(&location[keyword_end + 1..]),
        )
    }
}

/// The kind of the edge `keyword` applies: the first location segment below a schema, with the
/// segment after it.
fn keyword_edge(keyword: &[u8], argument: Option<&str>) -> EdgeKind {
    let item = |keyword, index: &str| match (keyword, index.parse::<usize>().is_ok()) {
        (Keyword::PrefixItems, true) => edge!(PrefixItems, Position::Item(0)),
        (Keyword::PrefixItems, false) => edge!(PrefixItems, Position::AnyItem),
        (_, true) => edge!(Items, Position::Item(0)),
        (_, false) => edge!(Items, Position::AnyItem),
    };
    // The length picks the keywords to compare with
    match (keyword.len(), argument) {
        (2, None) if keyword == b"if" => edge!(If, Position::Instance),
        (3, None) if keyword == b"not" => edge!(Not, Position::Instance),
        (4, None) if keyword == b"then" => edge!(Then, Position::Instance),
        (4, None) if keyword == b"else" => edge!(Else, Position::Instance),
        (5, Some(_)) if keyword == b"anyOf" => edge!(AnyOf, Position::Instance),
        (5, Some(_)) if keyword == b"oneOf" => edge!(OneOf, Position::Instance),
        (5, Some(index)) if keyword == b"items" => item(Keyword::Items, index),
        (5, None) if keyword == b"items" => edge!(Items, Position::AnyItem),
        (8, None) if keyword == b"contains" => edge!(Contains, Position::AnyItem),
        (10, Some(_)) if keyword == b"properties" => edge!(Properties, Position::Member("")),
        (11, Some(index)) if keyword == b"prefixItems" => item(Keyword::PrefixItems, index),
        (12, Some(_)) if keyword == b"dependencies" => edge!(Dependencies, Position::Instance),
        (13, None) if keyword == b"propertyNames" => edge!(PropertyNames, Position::MemberName),
        (15, None) if keyword == b"additionalItems" => edge!(AdditionalItems, Position::AnyItem),
        (16, Some(_)) if keyword == b"dependentSchemas" => {
            edge!(DependentSchemas, Position::Instance)
        }
        (16, None) if keyword == b"unevaluatedItems" => {
            edge!(UnevaluatedItems, Position::AnyItem)
        }
        (17, Some(_)) if keyword == b"patternProperties" => {
            edge!(PatternProperties, Position::AnyMember)
        }
        (20, None) if keyword == b"additionalProperties" => {
            edge!(AdditionalProperties, Position::AnyMember)
        }
        (21, None) if keyword == b"unevaluatedProperties" => {
            edge!(UnevaluatedProperties, Position::AnyMember)
        }
        // `allOf` and keywords that run their subschema on the same instance
        _ => edge!(AllOf, Position::Instance),
    }
}
