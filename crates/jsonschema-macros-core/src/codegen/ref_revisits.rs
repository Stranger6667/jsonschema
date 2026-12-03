//! The `$ref` cycles that one validation can take through the same instance more than once.
//!
//! A cycle reached from two keywords that apply to one instance validates that instance once per
//! path to it, so the work doubles at every level of the cycle. Only those cycles keep the
//! results of their calls for the run.
//!
//! A cycle that comes back to the instance it holds would never end; the runtime stops a target
//! re-entered on one instance, wherever a `$ref` in a cycle passed that instance to it first.

use std::{
    collections::{HashMap, HashSet, VecDeque},
    sync::Arc,
};

use jsonschema_graph::{ComponentId, Components, Edge, Keyword, NodeId, Position, SchemaGraph};
use serde_json::Value;

use super::{
    emit::ValueEmitter,
    keywords::one_of::{branch_discriminators, DiscriminatorLiteral},
    refs::{resolve_lone_top_level_ref, resolve_ref},
    CompileContext,
};

/// The `$ref` targets of the schema's cycles that one validation reaches more than once on one
/// instance.
pub(crate) struct RefCycles {
    /// Targets in cycles that one validation can take through the same instance more than once.
    pub(crate) revisited: HashSet<String>,
    /// Targets in cycles that come back to the instance they hold.
    pub(crate) same_instance: HashSet<String>,
    /// The schema has `$recursiveRef` or `$dynamicRef`, so a target's result can depend on the
    /// dynamic scope it runs in.
    pub(crate) through_scope: bool,
}

pub(crate) fn ref_cycles<E: ValueEmitter>(ctx: &mut CompileContext<'_, E>) -> RefCycles {
    let base_uri = ctx.current_base_uri.clone();
    let draft = ctx.draft;
    let config = ctx.config;
    let root = config
        .registry
        .resolver((*base_uri).clone())
        .lookup("")
        .expect("the root schema is in the registry");
    // A reference that does not resolve fails when its code compiles, with an error naming it.
    let Ok(graph) = SchemaGraph::build(root) else {
        return RefCycles {
            revisited: HashSet::new(),
            same_instance: HashSet::new(),
            through_scope: false,
        };
    };
    let analysis = Analysis::new(&graph);
    let revisited = analysis.revisited(ctx);
    let same_instance = analysis.same_instance_cycles();
    let cycles = RefCycles {
        revisited: analysis.locations(ctx, &revisited),
        same_instance: analysis.locations(ctx, &same_instance),
        through_scope: graph
            .nodes()
            .flat_map(|node| graph.edges(node))
            .any(|edge| matches!(edge.keyword, Keyword::DynamicRef | Keyword::RecursiveRef)),
    };
    ctx.current_base_uri = base_uri;
    ctx.draft = draft;
    cycles
}

/// Where a subschema applies, relative to the instance of the schema that holds it.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Step {
    Same,
    Property(usize),
    AnyProperty,
    Item,
}

impl Step {
    /// Whether both can lead to the same instance.
    fn overlaps(self, other: Self) -> bool {
        match (self, other) {
            (Step::Property(first), Step::Property(second)) => first == second,
            (Step::Same, Step::Same)
            | (Step::Property(_) | Step::AnyProperty, Step::AnyProperty)
            | (Step::AnyProperty, Step::Property(_))
            | (Step::Item, Step::Item) => true,
            _ => false,
        }
    }
}

/// The keyword position a subschema holds in its schema.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Slot {
    Same,
    Then,
    Else,
    Property(usize),
    PatternProperty,
    AdditionalProperty,
    UnevaluatedProperty,
    PrefixItem(usize),
    RestItem,
    Contains,
    UnevaluatedItem,
}

impl Slot {
    fn step(self) -> Step {
        match self {
            Slot::Same | Slot::Then | Slot::Else => Step::Same,
            Slot::Property(name) => Step::Property(name),
            Slot::PatternProperty | Slot::AdditionalProperty | Slot::UnevaluatedProperty => {
                Step::AnyProperty
            }
            Slot::PrefixItem(_) | Slot::RestItem | Slot::Contains | Slot::UnevaluatedItem => {
                Step::Item
            }
        }
    }

    /// Whether two positions in one schema can apply their subschemas to the same instance. A
    /// failing subschema ends the schema's validation before its `unevaluated*` keyword runs.
    fn overlaps(self, other: Self) -> bool {
        match (self, other) {
            (Slot::Then, Slot::Else) | (Slot::Else, Slot::Then) => false,
            (Slot::Same | Slot::Then | Slot::Else, _)
            | (_, Slot::Same | Slot::Then | Slot::Else)
            | (Slot::Property(_), Slot::PatternProperty)
            | (Slot::PatternProperty, Slot::Property(_) | Slot::PatternProperty)
            | (
                Slot::Contains,
                Slot::PrefixItem(_) | Slot::RestItem | Slot::UnevaluatedItem | Slot::Contains,
            )
            | (Slot::PrefixItem(_) | Slot::RestItem | Slot::UnevaluatedItem, Slot::Contains) => {
                true
            }
            _ => false,
        }
    }
}

const NULL: u8 = 1;
const BOOLEAN: u8 = 1 << 1;
const OBJECT: u8 = 1 << 2;
const ARRAY: u8 = 1 << 3;
const NUMBER: u8 = 1 << 4;
const STRING: u8 = 1 << 5;
const ANY_TYPE: u8 = NULL | BOOLEAN | OBJECT | ARRAY | NUMBER | STRING;

/// The instance types a schema can accept. Its `type` check runs before its subschemas, so a
/// schema never descends into an instance of another type.
fn accepted_types(schema: &Value) -> u8 {
    let type_bit = |name: &str| match name {
        "null" => NULL,
        "boolean" => BOOLEAN,
        "object" => OBJECT,
        "array" => ARRAY,
        "number" | "integer" => NUMBER,
        "string" => STRING,
        _ => ANY_TYPE,
    };
    match schema {
        Value::Bool(false) => 0,
        Value::Object(object) => match object.get("type") {
            Some(Value::String(name)) => type_bit(name),
            Some(Value::Array(names)) => names
                .iter()
                .map(|name| name.as_str().map_or(ANY_TYPE, type_bit))
                .fold(0, |types, bit| types | bit),
            _ => ANY_TYPE,
        },
        _ => ANY_TYPE,
    }
}

/// A subschema, or a `$ref` target, a schema applies.
#[derive(Clone, Copy)]
enum Applied {
    Node(usize),
    Target(usize),
}

struct Child<'r> {
    slot: Slot,
    applied: Applied,
    /// The subschema, or the reference naming the target.
    schema: &'r Value,
    /// The `oneOf` the subschema is a branch of, by the node holding it, and its position there.
    one_of_branch: Option<usize>,
}

/// The `$ref` targets of the schema graph, the root first, with the subschemas each one's code
/// applies in place.
struct Analysis<'g, 'r> {
    graph: &'g SchemaGraph<'r>,
    nodes: Vec<NodeId>,
    /// Each node's subschemas, in the terms of the macro's walk.
    children: Vec<Vec<Child<'r>>>,
    /// Graph node of each target.
    targets: Vec<NodeId>,
    /// The nodes each target's code walks in place, every one after the node applying it.
    spans: Vec<Vec<usize>>,
    /// The `$ref` cycles, without `propertyNames`, whose member names are fresh instances.
    components: Components,
}

impl<'g, 'r> Analysis<'g, 'r> {
    fn new(graph: &'g SchemaGraph<'r>) -> Self {
        let is_reference = |edge: &Edge<'_>| {
            matches!(
                edge.keyword,
                Keyword::Ref | Keyword::DynamicRef | Keyword::RecursiveRef
            )
        };
        let mut target_of = vec![None; graph.nodes().count()];
        let mut targets = vec![graph.root()];
        target_of[graph.root().index()] = Some(0);
        for edge in graph.nodes().flat_map(|node| graph.edges(node)) {
            if is_reference(edge) && target_of[edge.target.index()].is_none() {
                target_of[edge.target.index()] = Some(targets.len());
                targets.push(edge.target);
            }
        }
        let mut names: HashMap<&'r str, usize> = HashMap::new();
        let children = graph
            .nodes()
            .map(|node| {
                let mut one_of_position = 0;
                graph
                    .edges(node)
                    .iter()
                    .filter_map(|edge| {
                        let slot = slot(edge, &mut names)?;
                        let target = graph.node(edge.target).contents();
                        let (applied, schema) = if is_reference(edge) {
                            let keyword = match edge.keyword {
                                Keyword::Ref => "$ref",
                                Keyword::DynamicRef => "$dynamicRef",
                                _ => "$recursiveRef",
                            };
                            let target = target_of[edge.target.index()]
                                .expect("every reference leads to a target");
                            (
                                Applied::Target(target),
                                &graph.node(node).contents()[keyword],
                            )
                        } else {
                            (Applied::Node(edge.target.index()), target)
                        };
                        let one_of_branch = (edge.keyword == Keyword::OneOf).then(|| {
                            one_of_position += 1;
                            one_of_position - 1
                        });
                        Some(Child {
                            slot,
                            applied,
                            schema,
                            one_of_branch,
                        })
                    })
                    .collect()
            })
            .collect::<Vec<Vec<_>>>();
        let spans =
            targets
                .iter()
                .map(|target| {
                    let mut span = Vec::new();
                    let mut pending = vec![target.index()];
                    while let Some(node) = pending.pop() {
                        span.push(node);
                        pending.extend(children[node].iter().filter_map(
                            |child| match child.applied {
                                Applied::Node(nested) => Some(nested),
                                Applied::Target(_) => None,
                            },
                        ));
                    }
                    span
                })
                .collect();
        Analysis {
            graph,
            nodes: graph.nodes().collect(),
            children,
            targets,
            spans,
            components: graph.components_by(|edge| edge.keyword != Keyword::PropertyNames),
        }
    }

    /// The location strings the macro's code names each target in `targets` by: one per
    /// reference to it.
    fn locations<E: ValueEmitter>(
        &self,
        ctx: &mut CompileContext<'_, E>,
        targets: &HashSet<usize>,
    ) -> HashSet<String> {
        let mut locations = HashSet::new();
        for node in self.graph.nodes() {
            for child in &self.children[node.index()] {
                let Applied::Target(target) = child.applied else {
                    continue;
                };
                if !targets.contains(&target) {
                    continue;
                }
                let Some(reference) = child.schema.as_str() else {
                    continue;
                };
                self.enter(ctx, node.index());
                if let Ok(resolved) = resolve_ref(ctx, reference) {
                    locations.insert(resolved.location);
                }
            }
        }
        locations
    }

    /// Makes the context resolve references the way a node's own keywords do.
    fn enter<E: ValueEmitter>(&self, ctx: &mut CompileContext<'_, E>, node: usize) {
        let node = self.graph.node(self.nodes[node]);
        ctx.current_base_uri = Arc::new(node.resource().clone());
        ctx.draft = node.draft();
    }

    fn component_of(&self, target: usize) -> ComponentId {
        self.components.of(self.targets[target])
    }

    /// The targets each target's code applies directly.
    fn targets_applied(&self, target: usize) -> impl Iterator<Item = usize> + '_ {
        self.spans[target]
            .iter()
            .flat_map(|&node| &self.children[node])
            .filter_map(|child| match child.applied {
                Applied::Target(target) => Some(target),
                Applied::Node(_) => None,
            })
    }

    fn revisited<E: ValueEmitter>(&self, ctx: &mut CompileContext<'r, E>) -> HashSet<usize> {
        let count = self.targets.len();
        let cyclic = |target: usize| self.components.is_cyclic(self.component_of(target));
        if !(0..count).any(cyclic) {
            return HashSet::new();
        }
        // Targets by component, components in the order that puts every one after those it
        // reaches.
        let mut by_component: Vec<(ComponentId, Vec<usize>)> = Vec::new();
        let mut order: Vec<usize> = (0..count).collect();
        order.sort_by_key(|&target| self.component_of(target));
        for target in order {
            let component = self.component_of(target);
            match by_component.last_mut() {
                Some((last, members)) if *last == component => members.push(target),
                _ => by_component.push((component, vec![target])),
            }
        }
        // Whether each target, then each node, leads into a cycle; dependencies come first.
        let mut leads = vec![false; count];
        for (component, members) in &by_component {
            let value = self.components.is_cyclic(*component)
                || members
                    .iter()
                    .flat_map(|&member| self.targets_applied(member))
                    .any(|applied| leads[applied]);
            for &member in members {
                leads[member] = value;
            }
        }
        let mut node_leads = vec![false; self.children.len()];
        for span in &self.spans {
            for &node in span.iter().rev() {
                node_leads[node] = self.children[node].iter().any(|child| match child.applied {
                    Applied::Node(nested) => node_leads[nested],
                    Applied::Target(target) => leads[target],
                });
            }
        }
        let candidates = self.candidates(ctx, &leads, &node_leads);
        if candidates.is_empty() {
            return HashSet::new();
        }
        let mut reaches = Reaches {
            analysis: self,
            target: vec![Vec::new(); count],
            node: vec![Vec::new(); self.children.len()],
        };
        let mut dependents = vec![Vec::new(); count];
        for target in 0..count {
            for applied in self.targets_applied(target) {
                dependents[applied].push(target);
            }
        }
        // Components come dependencies first, so each converges on its own, re-walking only the
        // members that apply a target whose reach grew.
        let mut queued = vec![false; count];
        for (component, members) in &by_component {
            let mut queue: VecDeque<usize> = members.iter().copied().collect();
            for &member in members {
                queued[member] = true;
            }
            while let Some(member) = queue.pop_front() {
                queued[member] = false;
                reaches.walk(member);
                let root = self.targets[member].index();
                if reaches.node[root] != reaches.target[member] {
                    reaches.target[member].clone_from(&reaches.node[root]);
                    for &dependent in &dependents[member] {
                        if self.component_of(dependent) == *component && !queued[dependent] {
                            queued[dependent] = true;
                            queue.push_back(dependent);
                        }
                    }
                }
            }
        }
        let mut by_node: HashMap<usize, Vec<&Candidate>> = HashMap::new();
        for candidate in &candidates {
            by_node.entry(candidate.node).or_default().push(candidate);
        }
        // A subschema in the code of several targets leads into the cycle of each of them.
        let mut revisited: HashSet<ComponentId> = HashSet::new();
        for (target, span) in self.spans.iter().enumerate() {
            let component = self.component_of(target);
            for node in span {
                let children = &self.children[*node];
                let overlapping = by_node.get(node).is_some_and(|candidates| {
                    candidates.iter().any(|candidate| {
                        reaches.overlap_into(
                            &children[candidate.first],
                            &children[candidate.second],
                            component,
                        )
                    })
                });
                if overlapping {
                    revisited.insert(component);
                }
            }
        }
        (0..count)
            .filter(|&target| revisited.contains(&self.component_of(target)))
            .collect()
    }

    /// The pairs of subschemas of one schema that both lead into a cycle and can both run on the
    /// same instance.
    fn candidates<E: ValueEmitter>(
        &self,
        ctx: &mut CompileContext<'r, E>,
        leads: &[bool],
        node_leads: &[bool],
    ) -> Vec<Candidate> {
        let mut candidates = Vec::new();
        let mut discriminators = HashMap::new();
        let mut accepted = Vec::new();
        let mut leading = Vec::new();
        for (index, children) in self.children.iter().enumerate() {
            leading.clear();
            leading.extend(
                children
                    .iter()
                    .enumerate()
                    .filter(|(_, child)| match child.applied {
                        Applied::Node(nested) => node_leads[nested],
                        Applied::Target(target) => leads[target],
                    })
                    .map(|(position, _)| position),
            );
            if leading.len() < 2 {
                continue;
            }
            accepted.clear();
            accepted.resize(children.len(), None);
            for (offset, &first) in leading.iter().enumerate() {
                for &second in &leading[offset + 1..] {
                    if children[first].slot.overlaps(children[second].slot)
                        && !self.discriminated(
                            ctx,
                            index,
                            &children[first],
                            &children[second],
                            &mut discriminators,
                        )
                        && self.accepted(ctx, index, &mut accepted, first)
                            & self.accepted(ctx, index, &mut accepted, second)
                            != 0
                    {
                        candidates.push(Candidate {
                            node: index,
                            first,
                            second,
                        });
                    }
                }
            }
        }
        candidates
    }

    /// Whether two `oneOf` branches run for disjoint discriminator values.
    fn discriminated<E: ValueEmitter>(
        &self,
        ctx: &mut CompileContext<'r, E>,
        node: usize,
        one: &Child<'r>,
        other: &Child<'r>,
        discriminators: &mut HashMap<usize, Vec<Option<Vec<DiscriminatorLiteral>>>>,
    ) -> bool {
        let (Some(one), Some(other)) = (one.one_of_branch, other.one_of_branch) else {
            return false;
        };
        let values = discriminators.entry(node).or_insert_with(|| {
            self.enter(ctx, node);
            let branches = self.graph.node(self.nodes[node]).contents()["oneOf"]
                .as_array()
                .expect("a node with `oneOf` branches holds them in an array");
            branch_discriminators(ctx, branches)
        });
        match (&values[one], &values[other]) {
            (Some(one), Some(other)) => one.iter().all(|value| !other.contains(value)),
            _ => false,
        }
    }

    /// The types of the holding instance from which a child can descend further, computed once.
    fn accepted<E: ValueEmitter>(
        &self,
        ctx: &mut CompileContext<'r, E>,
        node: usize,
        accepted: &mut [Option<u8>],
        position: usize,
    ) -> u8 {
        if let Some(types) = accepted[position] {
            return types;
        }
        let child = &self.children[node][position];
        let types = match (child.slot.step(), child.applied) {
            (Step::Same, Applied::Node(_)) => {
                self.enter(ctx, node);
                accepted_types(resolve_lone_top_level_ref(ctx, child.schema))
            }
            (Step::Same, Applied::Target(_)) => ANY_TYPE,
            (Step::Property(_) | Step::AnyProperty, _) => OBJECT,
            (Step::Item, _) => ARRAY,
        };
        accepted[position] = Some(types);
        types
    }

    /// The targets on cycles of subschemas that apply to the instance of the schema holding them.
    fn same_instance_cycles(&self) -> HashSet<usize> {
        let components = self.graph.components_by(|edge| {
            edge.position == Position::Instance && edge.keyword != Keyword::PropertyNames
        });
        (0..self.targets.len())
            .filter(|&target| components.is_cyclic(components.of(self.targets[target])))
            .collect()
    }
}

/// The keyword position an edge applies its subschema from; `None` for `propertyNames`.
fn slot<'r>(edge: &Edge<'r>, names: &mut HashMap<&'r str, usize>) -> Option<Slot> {
    Some(match (edge.keyword, edge.position) {
        (Keyword::Then, _) => Slot::Then,
        (Keyword::Else, _) => Slot::Else,
        (Keyword::PropertyNames, _) => return None,
        (Keyword::Properties, Position::Member(name)) => {
            let next = names.len();
            Slot::Property(*names.entry(name).or_insert(next))
        }
        (Keyword::PatternProperties, _) => Slot::PatternProperty,
        (Keyword::AdditionalProperties, _) => Slot::AdditionalProperty,
        (Keyword::UnevaluatedProperties, _) => Slot::UnevaluatedProperty,
        (Keyword::PrefixItems | Keyword::Items, Position::Item(position)) => {
            Slot::PrefixItem(position)
        }
        (Keyword::Items | Keyword::AdditionalItems, _) => Slot::RestItem,
        (Keyword::Contains, _) => Slot::Contains,
        (Keyword::UnevaluatedItems, _) => Slot::UnevaluatedItem,
        _ => Slot::Same,
    })
}

/// The cycles each schema leads to, and the first step it takes to get there.
struct Reaches<'a, 'g, 'r> {
    analysis: &'a Analysis<'g, 'r>,
    target: Vec<Vec<(ComponentId, Step)>>,
    node: Vec<Vec<(ComponentId, Step)>>,
}

impl Reaches<'_, '_, '_> {
    /// Recomputes the reach of each node of a target's schema, innermost first.
    fn walk(&mut self, target: usize) {
        for &node in self.analysis.spans[target].iter().rev() {
            let children = &self.analysis.children[node];
            let size = children
                .iter()
                .map(|child| {
                    let (inner, own) = self.inner(child);
                    inner.len() + usize::from(own.is_some())
                })
                .sum();
            if size == 0 {
                self.node[node] = Vec::new();
                continue;
            }
            let mut reach = Vec::with_capacity(size);
            for child in children {
                self.extend(child, &mut reach);
            }
            // Each child adds a sorted run, which a stable sort merges.
            if !reach.is_sorted() {
                reach.sort();
            }
            reach.dedup();
            self.node[node] = reach;
        }
    }

    /// Where the subschema itself leads, and the cycle of the target it is, if any.
    fn inner(&self, child: &Child<'_>) -> (&[(ComponentId, Step)], Option<ComponentId>) {
        match child.applied {
            Applied::Node(node) => (&self.node[node], None),
            Applied::Target(target) => {
                let component = self.analysis.component_of(target);
                (
                    &self.target[target],
                    self.analysis
                        .components
                        .is_cyclic(component)
                        .then_some(component),
                )
            }
        }
    }

    /// Adds where a child leads, relative to the instance of the schema that holds it.
    fn extend(&self, child: &Child<'_>, reach: &mut Vec<(ComponentId, Step)>) {
        let (inner, own) = self.inner(child);
        match child.slot.step() {
            Step::Same => reach.extend_from_slice(inner),
            step => {
                let mut previous = None;
                for &(component, _) in inner {
                    if previous != Some(component) {
                        reach.push((component, step));
                        previous = Some(component);
                    }
                }
            }
        }
        if let Some(component) = own {
            reach.push((component, child.slot.step()));
        }
    }

    /// Whether two subschemas of one schema both lead into `component` through the same instance.
    fn overlap_into(&self, first: &Child<'_>, second: &Child<'_>, component: ComponentId) -> bool {
        match (
            self.steps_into(first, component),
            self.steps_into(second, component),
        ) {
            (Some(first), Some(second)) => first.overlaps(&second),
            _ => false,
        }
    }

    /// The first steps a child takes on its way into `component`, if it gets there.
    fn steps_into<'s>(&'s self, child: &Child<'_>, component: ComponentId) -> Option<Steps<'s>> {
        let (inner, own) = self.inner(child);
        let start = inner.partition_point(|&(reached, _)| reached < component);
        let end = start + inner[start..].partition_point(|&(reached, _)| reached == component);
        let step = child.slot.step();
        let steps = match step {
            // The subschema applies to the same instance, so its own first steps are the child's.
            Step::Same => Steps {
                inner: &inner[start..end],
                own: (own == Some(component)).then_some(step),
            },
            step => Steps {
                inner: &[],
                own: (start < end || own == Some(component)).then_some(step),
            },
        };
        (!steps.inner.is_empty() || steps.own.is_some()).then_some(steps)
    }
}

/// Two subschemas of one schema that can both run on the same instance.
struct Candidate {
    node: usize,
    first: usize,
    second: usize,
}

/// The first steps a subschema takes into a cycle.
struct Steps<'a> {
    /// Entries of the cycle, when the subschema applies to the same instance.
    inner: &'a [(ComponentId, Step)],
    own: Option<Step>,
}

impl Steps<'_> {
    fn iter(&self) -> impl Iterator<Item = Step> + '_ {
        self.inner.iter().map(|&(_, step)| step).chain(self.own)
    }

    fn overlaps(&self, other: &Steps<'_>) -> bool {
        self.iter()
            .any(|step| other.iter().any(|other| step.overlaps(other)))
    }
}
