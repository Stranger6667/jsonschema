//! What `unevaluatedProperties` and `unevaluatedItems` share: a subschema that fails evaluates
//! nothing.
use std::{
    any::Any,
    cell::RefCell,
    ops::Deref,
    sync::{Arc, OnceLock, Weak},
};

use serde_json::{Map, Value};

use crate::{compiler, node::SchemaNode, validator::ValidationContext, Json, ValidationError};

use super::{get_for_draft, ref_, BuiltinKeyword};

/// Which result the marks feed. A failing `allOf` branch, `$ref` or taken `then`/`else` evaluates
/// nothing but fails the schema, so the true/false result may count it.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Marking {
    /// The true/false result: every subschema counts.
    Verdict,
    /// Members as errors and `evaluate()` report them: a subschema counts only where it validates.
    Report,
    /// Below a subschema that validates, so every one it applies in place validates too.
    Validated,
    /// Through a reference back to a schema that is marking, which may still fail.
    Cycle,
}

impl Marking {
    /// For a subschema that validates if its caller does: a reference target, a taken `then` or
    /// `else`, or a `dependentSchemas` entry. A report checked it already.
    pub(crate) fn below(self) -> Marking {
        match self {
            Marking::Report => Marking::Validated,
            Marking::Verdict | Marking::Validated | Marking::Cycle => self,
        }
    }
}

/// Whether a schema with `unevaluated`, its own `unevaluatedProperties` or `unevaluatedItems`,
/// evaluates every member of the instance `marking` applies it to: the keyword accepts whatever
/// the others leave.
///
/// `false` where validating the schema may have come back to it on this instance, as it then
/// accepts what it did not check.
pub(crate) fn evaluates_every_member<F: Json>(
    unevaluated: &SchemaNode<F>,
    marking: Marking,
    ctx: &ValidationContext,
) -> bool {
    let validates = match marking {
        Marking::Validated => true,
        // A subschema that fails fails the schema too, whatever it evaluates. Where the instance
        // contains itself, it may be assumed to be valid instead.
        Marking::Verdict => ctx.is_on_tree::<F>(),
        Marking::Report | Marking::Cycle => false,
    };
    validates && !unevaluated.is_reached_from_cycle() && !ctx.assumed_validity()
}

/// The validators of a subschema applied in place, shared by the schemas around it.
pub(crate) struct Subschema<V>(Arc<OnceLock<V>>);

impl<V> Subschema<V> {
    pub(crate) fn new(validators: Arc<OnceLock<V>>) -> Self {
        Subschema(validators)
    }
}

impl<V> Clone for Subschema<V> {
    fn clone(&self) -> Self {
        Subschema(Arc::clone(&self.0))
    }
}

impl<V> Deref for Subschema<V> {
    type Target = V;

    fn deref(&self) -> &V {
        expect_initialized(&self.0)
    }
}

/// The validators a reference target compiles to.
pub(crate) enum ReferenceTarget<V> {
    Owned(Arc<OnceLock<V>>),
    /// A target still compiling when referenced, which owns this reference: owning it back would
    /// close an `Arc` cycle that is never freed.
    Cycle(Weak<OnceLock<V>>),
}

std::thread_local! {
    /// Targets waiting for the outermost drop on this thread; `None` while none runs.
    static DROPPING: RefCell<Option<Vec<Box<dyn Any>>>> = const { RefCell::new(None) };
}

/// Drop `references`, leaving each target they own last to the outermost drop on this thread.
///
/// The last owner of a target in a long `$ref` chain would otherwise drop the rest of the chain
/// inside its own drop.
pub(crate) fn drop_references<F: Json, V: 'static>(
    references: impl IntoIterator<Item = Option<Checked<F, ReferenceTarget<V>>>>,
) {
    for reference in references.into_iter().flatten() {
        if let ReferenceTarget::Owned(cell) = &reference.validators {
            if Arc::strong_count(cell) == 1 {
                drop_in_turn(Box::new(reference));
            }
        }
    }
}

/// Drop `target` after the targets the outermost drop on this thread already holds, one at a
/// time at its frame.
fn drop_in_turn(target: Box<dyn Any>) {
    let Ok(outermost) = DROPPING.try_with(|dropping| {
        let mut dropping = dropping.borrow_mut();
        let outermost = dropping.is_none();
        dropping.get_or_insert_with(Vec::new).push(target);
        outermost
    }) else {
        // Thread-local storage is gone at thread exit; `target` drops here
        return;
    };
    if !outermost {
        return;
    }
    while let Some(next) = DROPPING.with_borrow_mut(|dropping| dropping.as_mut().and_then(Vec::pop))
    {
        drop(next);
    }
    DROPPING.set(None);
}

impl<V> Clone for ReferenceTarget<V> {
    fn clone(&self) -> Self {
        match self {
            ReferenceTarget::Owned(cell) => ReferenceTarget::Owned(Arc::clone(cell)),
            ReferenceTarget::Cycle(cell) => ReferenceTarget::Cycle(Weak::clone(cell)),
        }
    }
}

impl<V> ReferenceTarget<V> {
    pub(crate) fn get(&self) -> TargetValidators<'_, V> {
        match self {
            ReferenceTarget::Owned(cell) => TargetValidators::Borrowed(expect_initialized(cell)),
            ReferenceTarget::Cycle(cell) => TargetValidators::Upgraded(
                cell.upgrade()
                    .expect("a schema outlives the references back into it"),
            ),
        }
    }

    /// How to mark what the target evaluates when `marking` applies to the reference.
    pub(crate) fn marking(&self, marking: Marking) -> Marking {
        match self {
            ReferenceTarget::Owned(_) => marking.below(),
            ReferenceTarget::Cycle(_) => Marking::Cycle,
        }
    }

    /// Whether other references reach the same validators.
    pub(crate) fn is_shared(&self) -> bool {
        match self {
            ReferenceTarget::Owned(cell) => Arc::strong_count(cell) + Arc::weak_count(cell) > 1,
            ReferenceTarget::Cycle(_) => true,
        }
    }
}

pub(crate) enum TargetValidators<'a, V> {
    Borrowed(&'a V),
    Upgraded(Arc<OnceLock<V>>),
}

impl<V> Deref for TargetValidators<'_, V> {
    type Target = V;

    fn deref(&self) -> &V {
        match self {
            TargetValidators::Borrowed(validators) => validators,
            TargetValidators::Upgraded(cell) => expect_initialized(cell),
        }
    }
}

/// Every cell is initialized before compilation returns, so validation never sees an empty one.
pub(crate) fn expect_initialized<V>(cell: &OnceLock<V>) -> &V {
    cell.get()
        .expect("pending node is initialized before validation")
}

/// Members a subschema evaluates, and what must validate for them to count when reporting.
pub(crate) struct Checked<F: Json, V> {
    /// `None` where nothing compiles to check, as for a reference to the schema it sits in.
    check: Option<SchemaNode<F>>,
    pub(crate) validators: V,
}

impl<F: Json, V: Clone> Clone for Checked<F, V> {
    fn clone(&self) -> Self {
        Checked {
            check: self.check.clone(),
            validators: self.validators.clone(),
        }
    }
}

impl<F: Json, V> Checked<F, V> {
    pub(crate) fn new(check: Option<SchemaNode<F>>, validators: V) -> Self {
        Checked { check, validators }
    }

    pub(crate) fn check(&self) -> Option<&SchemaNode<F>> {
        self.check.as_ref()
    }

    /// Whether the members count for `instance`.
    #[inline]
    pub(crate) fn counts(
        &self,
        instance: &F::Node<'_>,
        ctx: &mut ValidationContext,
        marking: Marking,
    ) -> bool {
        marking != Marking::Report
            || self
                .check
                .as_ref()
                .is_none_or(|node| node.is_valid_while_marking(instance, ctx))
    }
}

/// The value of `keyword` in `parent`, unless the draft or vocabularies of `parent` ignore it. An
/// ignored keyword evaluates nothing.
pub(crate) fn keyword<'a, F: Json>(
    ctx: &compiler::Context<'_, F>,
    parent: &'a Map<String, Value>,
    keyword: &str,
) -> Option<&'a Value> {
    let value = parent.get(keyword)?;
    // Drafts 4-7 ignore every keyword beside `$ref`
    if keyword != "$ref" && !ctx.supports_adjacent_validation() && parent.contains_key("$ref") {
        return None;
    }
    get_for_draft(ctx, parent, keyword).map(|_| value)
}

/// A missing target contributes no evaluated members. The reference validator reports
/// the error when the branch runs.
pub(crate) fn target<'a, F: Json>(
    ctx: &compiler::Context<'a, F>,
    result: Result<referencing::Resolved<'a>, referencing::Error>,
) -> Result<Option<referencing::Resolved<'a>>, ValidationError<'static>> {
    match result {
        Ok(target) => Ok(Some(target)),
        Err(referencing::Error::Unretrievable { .. })
            if ctx.config().missing_reference().is_some() =>
        {
            Ok(None)
        }
        Err(error) => Err(ValidationError::from(error)),
    }
}

/// The reference keyword `keyword` of `parent` alone, which validates its target.
pub(crate) fn reference<'a, F: Json>(
    ctx: &compiler::Context<'_, F>,
    parent: &'a Map<String, Value>,
    keyword: &str,
) -> Result<Option<SchemaNode<F>>, ValidationError<'a>> {
    let Some(value) = parent.get(keyword) else {
        return Ok(None);
    };
    let (builtin, compiled) = match keyword {
        "$recursiveRef" => (
            BuiltinKeyword::RecursiveRef,
            ref_::compile_recursive_ref(ctx, parent, value),
        ),
        "$dynamicRef" => (
            BuiltinKeyword::DynamicRef,
            ref_::compile_dynamic_ref(ctx, parent, value),
        ),
        _ => (BuiltinKeyword::Ref, ref_::compile_ref(ctx, parent, value)),
    };
    let Some(validator) = compiled.transpose()? else {
        return Ok(None);
    };
    Ok(Some(SchemaNode::from_keywords(
        ctx,
        vec![(builtin.into(), validator)],
        None,
        Vec::new(),
        None,
    )))
}

/// The subschema `value` at `ctx`.
pub(crate) fn subschema<'a, F: Json>(
    ctx: &compiler::Context<'_, F>,
    value: &'a Value,
) -> Result<SchemaNode<F>, ValidationError<'a>> {
    compiler::compile(ctx, ctx.as_resource_ref(value))
}
