//! Walking the nodes of a schema. One node can sit under many parents, so the paths through a
//! schema can outnumber its nodes exponentially.

use std::{
    cell::{Cell, RefCell},
    marker::PhantomData,
    sync::{Arc, Weak},
};

use ahash::{AHashMap, AHashSet};

use super::{ObjectViolation, Schema, SchemaData, SchemaKind};

impl SchemaKind {
    /// Hand `visit` each subschema this node holds, in the order emitting it places them.
    pub(crate) fn each_subschema<'a>(&'a self, mut visit: impl FnMut(&'a Schema)) {
        match self {
            SchemaKind::True
            | SchemaKind::False
            | SchemaKind::Const(_)
            | SchemaKind::Enum(_)
            | SchemaKind::String(_)
            | SchemaKind::Integer(_)
            | SchemaKind::Number(_)
            | SchemaKind::MultiType(_)
            | SchemaKind::Reference(_)
            | SchemaKind::Raw(_) => {}
            SchemaKind::TypedGroup { body, .. } => visit(body),
            SchemaKind::Not(schema) => visit(schema),
            SchemaKind::AllOf(branches) | SchemaKind::AnyOf(branches) => {
                branches.as_slice().iter().for_each(visit);
            }
            SchemaKind::OneOf(branches) => branches.iter().for_each(visit),
            SchemaKind::Array(leaf) => {
                let leaf = leaf.get();
                leaf.prefix
                    .iter()
                    .chain(&leaf.items)
                    .chain(leaf.contains.iter().map(|entry| &entry.schema))
                    .for_each(visit);
            }
            SchemaKind::Object(leaf) => {
                let leaf = leaf.get();
                leaf.property_names
                    .iter()
                    .chain(leaf.properties.values())
                    .chain(leaf.pattern_properties.values())
                    .chain(&leaf.additional)
                    .chain(leaf.violations.iter().map(|violation| match violation {
                        ObjectViolation::NameFails(schema)
                        | ObjectViolation::UndeclaredValueFails {
                            additional: schema, ..
                        }
                        | ObjectViolation::PatternValueFails { schema, .. } => schema,
                    }))
                    .for_each(visit);
            }
        }
    }

    /// Whether equality reads everything this node holds outside its subschemas.
    pub(super) fn compares_own_keywords_whole(&self) -> bool {
        match self {
            SchemaKind::Integer(leaf) => leaf.get().multiple_of.compares_whole(),
            SchemaKind::Number(leaf) => leaf.get().multiple_of.compares_whole(),
            SchemaKind::Raw(_) => false,
            SchemaKind::TypedGroup { .. }
            | SchemaKind::Not(_)
            | SchemaKind::AllOf(_)
            | SchemaKind::AnyOf(_)
            | SchemaKind::OneOf(_)
            | SchemaKind::Array(_)
            | SchemaKind::Object(_)
            | SchemaKind::True
            | SchemaKind::False
            | SchemaKind::Const(_)
            | SchemaKind::Enum(_)
            | SchemaKind::String(_)
            | SchemaKind::MultiType(_)
            | SchemaKind::Reference(_) => true,
        }
    }

    /// How many schemas, values and names this node lists itself, not counting what is below them.
    pub(crate) fn own_entries(&self) -> usize {
        match self {
            SchemaKind::Object(leaf) => {
                let leaf = leaf.get();
                leaf.required.len()
                    + leaf.properties.len()
                    + leaf.pattern_properties.len()
                    + leaf.violations.len()
            }
            SchemaKind::Array(leaf) => {
                let leaf = leaf.get();
                leaf.prefix.len() + leaf.contains.len()
            }
            SchemaKind::AllOf(branches) | SchemaKind::AnyOf(branches) => branches.as_slice().len(),
            SchemaKind::OneOf(branches) => branches.len(),
            SchemaKind::Enum(values) => values.as_slice().len(),
            SchemaKind::String(leaf) => {
                let leaf = leaf.get();
                leaf.patterns.len() + leaf.excluded_patterns.len()
            }
            SchemaKind::Integer(_)
            | SchemaKind::Number(_)
            | SchemaKind::TypedGroup { .. }
            | SchemaKind::Not(_)
            | SchemaKind::True
            | SchemaKind::False
            | SchemaKind::Const(_)
            | SchemaKind::MultiType(_)
            | SchemaKind::Reference(_)
            | SchemaKind::Raw(_) => 0,
        }
    }

    fn holds_subschemas(&self) -> bool {
        match self {
            SchemaKind::TypedGroup { .. }
            | SchemaKind::Not(_)
            | SchemaKind::AllOf(_)
            | SchemaKind::AnyOf(_)
            | SchemaKind::OneOf(_)
            | SchemaKind::Array(_)
            | SchemaKind::Object(_) => true,
            SchemaKind::True
            | SchemaKind::False
            | SchemaKind::Const(_)
            | SchemaKind::Enum(_)
            | SchemaKind::String(_)
            | SchemaKind::Integer(_)
            | SchemaKind::Number(_)
            | SchemaKind::MultiType(_)
            | SchemaKind::Reference(_)
            | SchemaKind::Raw(_) => false,
        }
    }
}

impl Schema {
    /// Whether a walk can come to this node by a second path and find subschemas under it, so its
    /// result here is worth remembering. A node with one holder has one path from that holder.
    #[inline]
    #[must_use]
    pub(crate) fn recurs(&self) -> bool {
        self.holders() > 1 && self.kind().holds_subschemas()
    }
}

/// The nodes at and below a schema, each one once.
pub(crate) struct Nodes<'a> {
    /// The node the walk starts at, not looked up: only a followed reference leads back to it, and
    /// then it is walked once more.
    start: Option<&'a Schema>,
    pending: Vec<&'a Schema>,
    /// The nodes handed out that the walk can come to again.
    seen: Option<AHashSet<usize>>,
}

impl<'a> Nodes<'a> {
    pub(crate) fn of(schema: &'a Schema) -> Self {
        Self {
            start: Some(schema),
            pending: Vec::new(),
            seen: None,
        }
    }

    /// Walk the target of a reference too, once however many references name it.
    pub(crate) fn follow(&mut self, target: &'a Schema) {
        // A target with one holder can still be named many times.
        if target.recurs() || self.is_first_visit(target) {
            self.pending.push(target);
        }
    }

    fn is_first_visit(&mut self, schema: &Schema) -> bool {
        self.seen
            .get_or_insert_with(AHashSet::new)
            .insert(schema.address())
    }
}

impl<'a> Iterator for Nodes<'a> {
    type Item = &'a Schema;

    fn next(&mut self) -> Option<&'a Schema> {
        let schema = match self.start.take() {
            Some(start) => start,
            None => loop {
                let schema = self.pending.pop()?;
                if !schema.recurs() || self.is_first_visit(schema) {
                    break schema;
                }
            },
        };
        schema
            .kind()
            .each_subschema(|subschema| self.pending.push(subschema));
        Some(schema)
    }
}

/// Schemas built while one of these lives share a node where they are equal, so a walk comes to
/// every copy of a schema as one node. Every canonicalization context holds one.
#[derive(Debug)]
pub(crate) struct NodeSharing {
    /// The nodes belong to the thread, so this must be dropped on the thread it was created on.
    _thread_bound: PhantomData<*const ()>,
}

/// What a walk computed for each node it can come to again. An equal node elsewhere is another
/// entry, since equality does not read everything a node holds.
pub(crate) struct NodeResults<T> {
    results: Option<AHashMap<usize, NodeResult<T>>>,
}

struct NodeResult<T> {
    /// Held so that no other node takes its address.
    _node: Schema,
    result: T,
}

impl<T> NodeResults<T> {
    pub(crate) fn new() -> Self {
        Self { results: None }
    }

    pub(crate) fn get(&self, node: &Schema) -> Option<&T> {
        let known = self.results.as_ref()?.get(&node.address())?;
        Some(&known.result)
    }

    pub(crate) fn remember(&mut self, node: &Schema, result: T) {
        self.results.get_or_insert_with(AHashMap::new).insert(
            node.address(),
            NodeResult {
                _node: node.clone(),
                result,
            },
        );
    }
}

/// The pairs of nodes the comparison in progress found equal, by address. The comparison borrows
/// both sides, so no address is reused before it ends.
#[derive(Default)]
struct EqualPairs {
    /// Comparisons of recurring nodes the current one is inside of.
    depth: usize,
    pairs: AHashSet<(usize, usize)>,
}

/// The nodes built while nodes are shared, each until its last holder drops it.
#[derive(Default)]
struct SharedNodes {
    /// By the node's hash and the generation it is normal in.
    nodes: AHashMap<(u64, u64), Weak<SchemaData>>,
    /// How many entries were in use after the last sweep.
    in_use: usize,
}

impl SharedNodes {
    /// Entries a table may hold before its first sweep.
    const UNSWEPT: usize = 256;

    fn get(&self, key: (u64, u64)) -> Option<Schema> {
        self.nodes.get(&key)?.upgrade().map(Schema)
    }

    fn insert(&mut self, key: (u64, u64), node: &Schema) {
        // Sweeping each time the table doubles costs a constant share of the insertions.
        if self.nodes.len() >= Self::UNSWEPT.max(self.in_use * 2) {
            self.nodes.retain(|_, node| node.strong_count() > 0);
            self.in_use = self.nodes.len();
        }
        self.nodes.insert(key, Arc::downgrade(&node.0));
    }
}

thread_local! {
    /// How many [`NodeSharing`]s live on this thread.
    static SHARING: Cell<usize> = const { Cell::new(0) };
    static SHARED_NODES: RefCell<SharedNodes> = RefCell::default();
    static EQUAL_PAIRS: RefCell<EqualPairs> = RefCell::default();
}

impl NodeSharing {
    pub(crate) fn start() -> Self {
        SHARING.set(SHARING.get() + 1);
        Self {
            _thread_bound: PhantomData,
        }
    }
}

impl Drop for NodeSharing {
    fn drop(&mut self) {
        SHARING.set(SHARING.get() - 1);
        if SHARING.get() == 0 {
            // A thread that is ending may have dropped the nodes already.
            let _ = SHARED_NODES.try_with(RefCell::take);
        }
    }
}

/// The node for `data`: an equal one built earlier where nodes are shared, or a new one.
pub(super) fn node_for(data: SchemaData) -> Schema {
    if SHARING.get() == 0 || !data.compares_whole {
        return Schema(Arc::new(data));
    }
    let key = (data.hash, data.normal_in);
    let known = SHARED_NODES.try_with(|nodes| nodes.borrow().get(key));
    match known {
        Ok(Some(known)) if *known.kind() == data.kind => known,
        Ok(None) => {
            let node = Schema(Arc::new(data));
            SHARED_NODES.with_borrow_mut(|nodes| nodes.insert(key, &node));
            node
        }
        // Another schema with the same hash, or a thread that is ending.
        Ok(Some(_)) | Err(_) => Schema(Arc::new(data)),
    }
}

/// Whether two nodes hold equal keywords and subschemas, comparing each pair of nodes below them
/// once.
pub(super) fn equal_below(left: &Schema, right: &Schema) -> bool {
    if !left.recurs() || !right.recurs() {
        return left.kind() == right.kind();
    }
    let pair = (left.address(), right.address());
    let known = EQUAL_PAIRS.with_borrow_mut(|equal| {
        let known = equal.pairs.contains(&pair);
        if !known {
            equal.depth += 1;
        }
        known
    });
    if known {
        return true;
    }
    let same = left.kind() == right.kind();
    EQUAL_PAIRS.with_borrow_mut(|equal| {
        equal.depth -= 1;
        if equal.depth == 0 {
            equal.pairs.clear();
        } else if same {
            equal.pairs.insert(pair);
        }
    });
    same
}
