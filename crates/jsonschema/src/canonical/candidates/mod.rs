//! Instances worth trying against a node, for the questions a form alone cannot decide.
use std::{
    cell::{Cell, RefCell},
    ops::ControlFlow,
    ptr,
};

use ahash::AHashMap;
use serde_json::Value;

use crate::{
    canonical::{
        context::CanonicalizationContext,
        ir::{BoundCardinality, Schema, SchemaKind},
    },
    JsonType,
};

mod array;
mod number;
mod object;
mod string;

/// How far a candidate walks into a node before giving up.
pub(crate) const DEPTH: u32 = 6;

/// References and combinators a walk reads through on one value before giving up. They go no
/// level down into the candidate, so they are counted apart from [`DEPTH`].
const IN_PLACE_STEPS: u32 = 8;

/// The longest instance worth building; past it the result is left undecided instead of
/// allocating what a keyword asks for.
const CANDIDATE_LENGTH: u64 = 64;

/// Nodes one walk may visit. Depth and width bound a candidate on their own, but a node wide at
/// every level multiplies them, so the walk also spends from one count and gives up where it runs
/// out.
pub(crate) const NODES: u32 = 4_096;

/// The length a leaf requires, or `None` where no instance that long is worth building.
fn required_length(minimum: Option<&BoundCardinality>) -> Option<usize> {
    let Some(minimum) = minimum else {
        return Some(0);
    };
    minimum
        .to_usize()
        .filter(|length| *length as u64 <= CANDIDATE_LENGTH)
}

/// Where a candidate goes: the consumer breaks once it has what it asked for, and no later
/// candidate is built.
pub(crate) type Visit<'v> = dyn FnMut(Value) -> ControlFlow<()> + 'v;

/// Offer each instance worth trying against `node` to `visit` until it breaks. A candidate proves
/// nothing on its own - `algebra::accepts_value` decides - so the sequence only has to be short.
/// A search started while another runs offers nothing.
pub(crate) fn search<'a>(
    node: &'a Schema,
    target: &dyn Fn(&str) -> Option<&'a Schema>,
    depth: u32,
    keys: Keys,
    budget: &Cell<u32>,
    ctx: &CanonicalizationContext,
    visit: &mut Visit<'_>,
) -> ControlFlow<()> {
    ctx.outermost_candidate_search(|| {
        search_on_one_value(
            node,
            target,
            depth,
            IN_PLACE_STEPS,
            keys,
            budget,
            &FirstInstances::default(),
            ctx,
            visit,
        )
    })
    .unwrap_or(ControlFlow::Continue(()))
}

/// The first instance built for a schema at a depth, by the address of the schema: a schema that
/// holds itself under several keys is asked for one at every key of every level.
type FirstInstances = RefCell<AHashMap<(*const Schema, u32), Option<Value>>>;

/// Which keys a candidate object holds.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Keys {
    /// The keys its schema requires.
    Required,
    /// Those, then one key the schema declares without requiring it, each in turn.
    WithOptional,
}

/// [`search`] with `in_place` references and combinators left to read through on this value.
fn search_on_one_value<'a>(
    node: &'a Schema,
    target: &dyn Fn(&str) -> Option<&'a Schema>,
    depth: u32,
    in_place: u32,
    keys: Keys,
    budget: &Cell<u32>,
    first: &FirstInstances,
    ctx: &CanonicalizationContext,
    visit: &mut Visit<'_>,
) -> ControlFlow<()> {
    if depth == 0 || budget.get() == 0 {
        return ControlFlow::Continue(());
    }
    budget.set(budget.get() - 1);
    let walk = Walk {
        target,
        depth,
        in_place,
        keys,
        budget,
        first,
        ctx,
    };
    match node.kind() {
        // A pointer accepts what its target does, so the instances worth trying are the target's.
        SchemaKind::Reference(uri) => match target(uri) {
            Some(named) => walk.same_value(named, visit),
            None => ControlFlow::Continue(()),
        },
        SchemaKind::True => visit(Value::Null),
        SchemaKind::Const(value) => visit(value.as_value().clone()),
        SchemaKind::Enum(values) => values
            .as_slice()
            .iter()
            .try_for_each(|value| visit(value.as_value().clone())),
        SchemaKind::MultiType(set) => set.iter().try_for_each(|ty| visit(shortest_instance(ty))),
        SchemaKind::TypedGroup { body, .. } => walk.same_value(body, visit),
        SchemaKind::String(leaf) => string::string(leaf.get(), ctx)
            .into_iter()
            .try_for_each(visit),
        SchemaKind::Integer(leaf) => number::integer(leaf.get(), visit),
        SchemaKind::Number(leaf) => number::number(leaf.get(), visit),
        SchemaKind::Array(leaf) => array::array(leaf.get(), &walk, visit),
        SchemaKind::Object(leaf) => object::object(leaf.get(), &walk, visit),
        // A branch's values are worth trying against the whole: `accepts_value` decides.
        SchemaKind::AllOf(branches) => branches
            .as_slice()
            .iter()
            .try_for_each(|branch| walk.same_value(branch, visit)),
        SchemaKind::AnyOf(branches) => walk.each_alternative(branches.as_slice(), visit),
        SchemaKind::OneOf(branches) => walk.each_alternative(branches, visit),
        SchemaKind::False | SchemaKind::Not(_) | SchemaKind::Raw(_) => ControlFlow::Continue(()),
    }
}

/// One step of a candidate walk: what a kind needs to build instances of the schemas below it.
pub(super) struct Walk<'a, 'c> {
    target: &'c dyn Fn(&str) -> Option<&'a Schema>,
    depth: u32,
    in_place: u32,
    keys: Keys,
    budget: &'c Cell<u32>,
    first: &'c FirstInstances,
    ctx: &'c CanonicalizationContext,
}

impl<'a> Walk<'a, '_> {
    /// Offer the instances worth trying against `schema`, which applies to the value this walk is
    /// at as a whole.
    fn same_value(&self, schema: &'a Schema, visit: &mut Visit<'_>) -> ControlFlow<()> {
        let Some(in_place) = self.in_place.checked_sub(1) else {
            return ControlFlow::Continue(());
        };
        search_on_one_value(
            schema,
            self.target,
            self.depth,
            in_place,
            self.keys,
            self.budget,
            self.first,
            self.ctx,
            visit,
        )
    }

    /// Offer the instances worth trying against each of `alternatives`, which apply to the value
    /// this walk is at as a whole: the first one of every alternative, then the rest of each. An
    /// alternative with many instances would otherwise spend the walk before a later one is read.
    fn each_alternative(
        &self,
        alternatives: &'a [Schema],
        visit: &mut Visit<'_>,
    ) -> ControlFlow<()> {
        let mut firsts = Vec::with_capacity(alternatives.len());
        for alternative in alternatives {
            let mut found = None;
            let _ = self.same_value(alternative, &mut keep_first(&mut found));
            if let Some(first) = &found {
                visit(first.clone())?;
            }
            firsts.push(found);
        }
        for (alternative, first) in alternatives.iter().zip(firsts) {
            let mut skipped = false;
            self.same_value(alternative, &mut |value| {
                if !skipped && first.as_ref() == Some(&value) {
                    skipped = true;
                    return ControlFlow::Continue(());
                }
                visit(value)
            })?;
        }
        ControlFlow::Continue(())
    }

    /// Offer the instances worth trying against `schema`, one level down, to `visit`.
    pub(super) fn each(&self, schema: &'a Schema, visit: &mut Visit<'_>) -> ControlFlow<()> {
        search_on_one_value(
            schema,
            self.target,
            self.depth - 1,
            IN_PLACE_STEPS,
            self.keys,
            self.budget,
            self.first,
            self.ctx,
            visit,
        )
    }

    /// Offer the instances worth trying against `schema`, a schema built during the walk, one level
    /// down, to `visit`.
    pub(super) fn each_owned(&self, schema: &Schema, visit: &mut Visit<'_>) -> ControlFlow<()> {
        let target = |uri: &str| -> Option<&Schema> { (self.target)(uri) };
        search_on_one_value(
            schema,
            &target,
            self.depth - 1,
            IN_PLACE_STEPS,
            self.keys,
            self.budget,
            // The schema lives no longer than this call, and neither may what is remembered by its
            // address.
            &FirstInstances::default(),
            self.ctx,
            visit,
        )
    }

    /// The first instance worth trying against `schema`, one level down. Only that one is built, so
    /// a wide schema leaves the walk's node count to the schemas after it.
    pub(super) fn first(&self, schema: &'a Schema) -> Option<Value> {
        let asked = (ptr::from_ref(schema), self.depth);
        if let Some(found) = self.first.borrow().get(&asked) {
            return found.clone();
        }
        let mut found = None;
        let _ = self.each(schema, &mut keep_first(&mut found));
        // A walk out of nodes built nothing it would have built with more of them.
        if found.is_some() || self.budget.get() > 0 {
            self.first.borrow_mut().insert(asked, found.clone());
        }
        found
    }

    pub(super) fn ctx(&self) -> &CanonicalizationContext {
        self.ctx
    }

    pub(super) fn keys(&self) -> Keys {
        self.keys
    }
}

/// Whether a check the walk makes to build a candidate holds. The walk only suggests values, so what
/// such a check approximates must not mark the run it serves; an approximated result is `false`.
pub(super) fn holds(ctx: &CanonicalizationContext, check: impl FnOnce() -> bool) -> bool {
    let (result, inexact) = ctx.probe(check);
    result && !inexact
}

/// A visitor keeping the first candidate it is offered.
fn keep_first(found: &mut Option<Value>) -> impl FnMut(Value) -> ControlFlow<()> + '_ {
    |value| {
        *found = Some(value);
        ControlFlow::Break(())
    }
}

/// A visitor keeping the first candidate `accept` takes, giving up after `attempts` candidates.
pub(super) fn keep_accepted<'f>(
    found: &'f mut Option<Value>,
    mut attempts: usize,
    mut accept: impl FnMut(&Value) -> bool + 'f,
) -> impl FnMut(Value) -> ControlFlow<()> + 'f {
    debug_assert!(attempts > 0, "a search tries at least one candidate");
    move |value| {
        if accept(&value) {
            *found = Some(value);
            return ControlFlow::Break(());
        }
        attempts -= 1;
        if attempts == 0 {
            return ControlFlow::Break(());
        }
        ControlFlow::Continue(())
    }
}

/// The shortest instance of a type.
fn shortest_instance(ty: JsonType) -> Value {
    match ty {
        JsonType::Null => Value::Null,
        JsonType::Boolean => Value::Bool(false),
        JsonType::String => Value::String(String::new()),
        JsonType::Integer | JsonType::Number => Value::Number(0.into()),
        JsonType::Array => Value::Array(Vec::new()),
        JsonType::Object => Value::Object(serde_json::Map::new()),
    }
}
