//! `$ref` targets one validation can reach more than once on one instance, from the subschemas
//! the compiler records as it compiles them.
use jsonschema_graph::{
    memo_points, AppliedEdge, EdgeKind, ExclusiveEdges, FoldedEdges, InstanceTypes, Keyword,
    MemoNodes, NodeId, Position, RepeatedEdges, SharedInstances,
};

use crate::{keywords::BuiltinKeyword, node::SchemaNode, Json};

/// The subschemas compiled so far, by the order they started compiling in, and the keywords that
/// apply them.
#[derive(Default)]
pub(crate) struct Recording {
    nodes: u32,
    /// The subschema compiling on the call stack, innermost last.
    stack: Vec<u32>,
    edges: Vec<AppliedEdge>,
    /// Edges in `edges` whose kind only the locations of both subschemas tell.
    unclassified: Vec<usize>,
    /// The keyword of the reference whose target compiles next.
    reference: Option<Keyword>,
    /// The node the next subschema compiles as, when its references were recorded before.
    preassigned: Option<u32>,
    /// Whether an `unevaluatedProperties` or `unevaluatedItems` compiled. Those run every `oneOf`
    /// and `anyOf` branch, whatever the discriminator picks.
    unevaluated: bool,
    /// Whether a reference edge was recorded. Without one, no subschema is a reference target.
    references: bool,
}

/// How far a location sits below the location of a recorded subschema.
#[derive(Clone, Copy)]
pub(crate) struct LocationBelowNode {
    /// The recorded subschema, or `u32::MAX` when the location is not known to be below one.
    node: u32,
    /// Length of the subschema's location.
    node_end: usize,
    /// Length of the location through its first segment below the subschema's.
    keyword_end: usize,
    /// Segments below the subschema's location, counted up to three.
    segments: u8,
}

impl LocationBelowNode {
    pub(crate) const UNKNOWN: LocationBelowNode = LocationBelowNode {
        node: u32::MAX,
        node_end: 0,
        keyword_end: 0,
        segments: 0,
    };

    /// `location` is where `node` compiles.
    pub(crate) fn at(node: u32, location: &str) -> LocationBelowNode {
        LocationBelowNode {
            node,
            node_end: location.len(),
            keyword_end: 0,
            segments: 0,
        }
    }

    /// `location` is this one with a segment appended.
    #[inline]
    pub(crate) fn joined(self, location: &str) -> LocationBelowNode {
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

    pub(crate) fn new_node(&mut self) -> u32 {
        let node = self.nodes;
        self.nodes += 1;
        node
    }

    /// The node the next subschema compiles as, and whether its incoming edges are recorded.
    pub(crate) fn start(&mut self) -> (Option<u32>, Option<Keyword>) {
        (self.preassigned.take(), self.reference.take())
    }

    /// An edge from the subschema compiling now to `to`, which compiles at `location`: the
    /// target of `reference`, or a subschema written in the schema.
    #[allow(clippy::inline_always)]
    #[inline(always)]
    pub(crate) fn edge(
        &mut self,
        to: u32,
        reference: Option<Keyword>,
        location: &str,
        below: &LocationBelowNode,
    ) {
        if let Some(keyword) = reference {
            return self.reference(to, keyword);
        }
        let Some(&from) = self.stack.last() else {
            return;
        };
        let kind = if below.node == from {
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
    pub(crate) fn reference(&mut self, to: u32, keyword: Keyword) {
        self.references = true;
        if let Some(&from) = self.stack.last() {
            self.edges.push(AppliedEdge {
                from,
                to,
                kind: reference_edge(keyword),
            });
        }
    }

    /// `alias` stands for `node`, compiled before.
    pub(crate) fn alias(&mut self, alias: u32, node: u32) {
        self.references = true;
        self.edges.push(AppliedEdge {
            from: alias,
            to: node,
            kind: edge!(Ref, Position::Instance),
        });
    }

    pub(crate) fn enter(&mut self, node: u32) {
        self.stack.push(node);
    }

    pub(crate) fn leave(&mut self) {
        self.stack.pop();
    }

    /// The next subschema compiles as the target of `keyword`.
    pub(crate) fn expect_reference(&mut self, keyword: Keyword) {
        self.reference = Some(keyword);
    }

    pub(crate) fn unevaluated(&mut self) {
        self.unevaluated = true;
    }

    /// The next subschema compiles as `node`.
    pub(crate) fn preassign(&mut self, node: u32) {
        self.preassigned = Some(node);
    }

    /// Gives the edges in `unclassified` the kind the locations of their subschemas tell, and
    /// drops those to a subschema deeper than the keywords of the one they start from.
    fn classify<F: Json>(&mut self, nodes: &[Option<&SchemaNode<F>>]) {
        let mut deeper = false;
        for index in self.unclassified.drain(..) {
            let edge = &mut self.edges[index];
            let (Some(parent), Some(child)) = (nodes[edge.from as usize], nodes[edge.to as usize])
            else {
                continue;
            };
            if let Some(kind) = inline_edge(parent.location().as_str(), child.location().as_str()) {
                edge.kind = kind;
            } else {
                edge.from = u32::MAX;
                deeper = true;
            }
        }
        if deeper {
            self.edges.retain(|edge| edge.from != u32::MAX);
        }
    }

    /// Keeps the results of the compiled nodes one validation can reach more than once on one
    /// instance, given each compiled node.
    pub(crate) fn memoize<'r, F: Json>(
        &mut self,
        compiled: impl Iterator<Item = (u32, &'r SchemaNode<F>)>,
    ) {
        if !self.references {
            return;
        }
        let count = self.nodes as usize;
        let mut nodes = vec![None; count];
        // Nodes a later compilation of the same recorded node replaced
        let mut replaced = Vec::new();
        for (id, node) in compiled {
            if let Some(previous) = nodes[id as usize].replace(node) {
                replaced.push((id, previous));
            }
        }
        self.classify(&nodes);
        let edges = FoldedEdges::new(count, &self.edges, RepeatedEdges::Merged);
        let graph = RecordedGraph {
            nodes: &nodes,
            edges: &edges,
        };
        let points = memo_points(&edges, &graph, |node| {
            if self.unevaluated {
                Vec::new()
            } else {
                graph.exclusive_edges(node)
            }
        });
        if points.is_empty() {
            return;
        }
        let mut reached = vec![false; count];
        for point in points {
            reached[point.index()] = true;
            if let Some(node) = nodes[point.index()] {
                node.memoize();
            }
        }
        for (id, node) in replaced {
            if reached[id as usize] {
                node.memoize();
            }
        }
    }
}

struct RecordedGraph<'g, 'r, F: Json> {
    nodes: &'g [Option<&'r SchemaNode<F>>],
    edges: &'g FoldedEdges,
}

impl<F: Json> RecordedGraph<'_, '_, F> {
    /// For an object, `oneOf` and `anyOf` run only the branches their discriminator names.
    fn exclusive_edges(&self, node: NodeId) -> Vec<ExclusiveEdges> {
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
            let lists = compiled.keyword_validator(&builtin)?.object_candidates()?;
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
                        .copied()
                        .filter(|&branch| branch < positions.len())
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
}

impl<F: Json> MemoNodes for RecordedGraph<'_, '_, F> {
    fn accepted_types(&self, node: NodeId) -> InstanceTypes {
        self.nodes[node.index()].map_or(InstanceTypes::ALL, SchemaNode::accepted_instance_types)
    }

    fn property_name(&self, node: NodeId, position: usize) -> &str {
        let target = self.edges.target(node, position);
        // A property's subschema sits at `.../properties/<name>`
        let location = self.nodes[target.index()].map_or("", |node| node.location().as_str());
        let start = last_slash(location.as_bytes()).map_or(0, |slash| slash + 1);
        &location[start..]
    }
}

/// The kind of the edges a keyword applies, computed at compile time.
macro_rules! edge {
    ($keyword:ident, $position:expr) => {
        const { EdgeKind::new(Keyword::$keyword, $position) }
    };
}
use edge;

fn reference_edge(keyword: Keyword) -> EdgeKind {
    match keyword {
        Keyword::Ref => edge!(Ref, Position::Instance),
        Keyword::DynamicRef => edge!(DynamicRef, Position::Instance),
        Keyword::RecursiveRef => edge!(RecursiveRef, Position::Instance),
        _ => EdgeKind::new(keyword, Position::Instance),
    }
}

/// The kind of the edge to a subschema at `child`, written directly in the schema at `parent`.
/// `None` for one deeper in it.
fn inline_edge(parent: &str, child: &str) -> Option<EdgeKind> {
    let Some(suffix) = child
        .strip_prefix(parent)
        .and_then(|suffix| suffix.strip_prefix('/'))
    else {
        return Some(edge!(AllOf, Position::Instance));
    };
    let slash = |text: &str| first_slash(text.as_bytes());
    let (keyword, argument) = match slash(suffix) {
        None => (suffix, None),
        Some(end) => {
            let argument = &suffix[end + 1..];
            if slash(argument).is_some() {
                return None;
            }
            (&suffix[..end], Some(argument))
        }
    };
    let keyword = keyword.as_bytes();
    Some(keyword_edge(keyword, argument))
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

const LOW_SEVEN: u64 = 0x7f7f_7f7f_7f7f_7f7f;
const SLASHES: u64 = 0x2f2f_2f2f_2f2f_2f2f;

/// High bit set in each byte of `word` that is `/`.
#[inline]
fn slash_mask(word: u64) -> u64 {
    let other = word ^ SLASHES;
    !((other & LOW_SEVEN).wrapping_add(LOW_SEVEN) | other | LOW_SEVEN)
}

/// Position of the first `/`, eight bytes per step.
fn first_slash(bytes: &[u8]) -> Option<usize> {
    let mut offset = 0;
    let mut rest = bytes;
    while let Some((word, tail)) = rest.split_first_chunk::<8>() {
        let mask = slash_mask(u64::from_le_bytes(*word));
        if mask != 0 {
            return Some(offset + (mask.trailing_zeros() / 8) as usize);
        }
        offset += 8;
        rest = tail;
    }
    rest.iter()
        .position(|&byte| byte == b'/')
        .map(|index| offset + index)
}

/// Position of the last `/`, eight bytes per step.
fn last_slash(bytes: &[u8]) -> Option<usize> {
    let mut rest = bytes;
    while let Some((head, word)) = rest.split_last_chunk::<8>() {
        let mask = slash_mask(u64::from_le_bytes(*word));
        if mask != 0 {
            return Some(head.len() + 7 - (mask.leading_zeros() / 8) as usize);
        }
        rest = head;
    }
    rest.iter().rposition(|&byte| byte == b'/')
}
