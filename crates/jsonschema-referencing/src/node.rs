//! Schema documents held in any JSON representation.
use std::borrow::Cow;

use jsonschema_value::{
    Array, HoldsValues, Json, Mixed, MixedNode, Node, NodeIdentity, Object, Reborrow, SerdeJson,
};
use serde_json::Value;

/// A node of a document a [`Registry`](crate::Registry) borrows, readable at any lifetime it
/// outlives.
pub trait DocumentNode: Clone {
    /// The representation the node is read in.
    type Json: HoldsValues;

    fn read<'r>(&self) -> <Self::Json as Json>::Node<'r>
    where
        Self: 'r;
}

impl DocumentNode for &Value {
    type Json = SerdeJson;

    #[inline]
    fn read<'r>(&self) -> &'r Value
    where
        Self: 'r,
    {
        self
    }
}

impl<F: Reborrow> DocumentNode for MixedNode<'_, F> {
    type Json = Mixed<F>;

    #[inline]
    fn read<'r>(&self) -> MixedNode<'r, F>
    where
        Self: 'r,
    {
        Mixed::<F>::reborrow(self.clone())
    }
}

/// A node of `J` at lifetime `'a`.
pub(crate) type NodeOf<'a, J> = <J as Json>::Node<'a>;
/// An object node of `J` at lifetime `'a`.
pub(crate) type ObjectOf<'a, J> = <NodeOf<'a, J> as Node<'a, J>>::Object;

#[inline]
pub(crate) fn member<'a, J: Json>(node: &NodeOf<'a, J>, name: &str) -> Option<NodeOf<'a, J>> {
    node.as_object()?.member(name)
}

#[inline]
pub(crate) fn string_member<'a, J: Json>(node: &NodeOf<'a, J>, name: &str) -> Option<Cow<'a, str>> {
    object_string_member::<J>(&node.as_object()?, name)
}

#[inline]
pub(crate) fn object_string_member<'a, J: Json>(
    object: &ObjectOf<'a, J>,
    name: &str,
) -> Option<Cow<'a, str>> {
    object.member(name)?.as_string()
}

#[inline]
pub(crate) fn has_member<J: Json>(node: &NodeOf<'_, J>, name: &str) -> bool {
    member::<J>(node, name).is_some()
}

#[inline]
pub(crate) fn element<'a, J: Json>(node: &NodeOf<'a, J>, index: usize) -> Option<NodeOf<'a, J>> {
    node.as_array()?.elements().nth(index)
}

/// The identity a registry keys `node` by, for an object or an array.
///
/// Scalars are left out: a representation may share one scalar between many places, as Python
/// shares `True`.
#[inline]
pub(crate) fn identity<J: Json>(node: &NodeOf<'_, J>) -> Option<NodeIdentity> {
    node.container_identity()
}

/// The identity of a `serde_json` value, as [`identity`] gives it.
#[inline]
pub(crate) fn value_identity(value: &Value) -> Option<NodeIdentity> {
    identity::<SerdeJson>(&value)
}
