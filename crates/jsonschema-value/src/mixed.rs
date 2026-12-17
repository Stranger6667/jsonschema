//! A representation holding nodes of another one beside `serde_json` values.

use std::{borrow::Cow, marker::PhantomData, ops::ControlFlow};

use serde_json::Value;

use crate::{
    types::JsonType, Array, HoldsValues, Json, JsonNumber, LazyInstance, Node, NodeIdentity,
    Object, Reborrow, SerdeJson,
};

type NativeObject<'a, F> = <<F as Json>::Node<'a> as Node<'a, F>>::Object;
type NativeArray<'a, F> = <<F as Json>::Node<'a> as Node<'a, F>>::Array;
type NativeNumber<'a, F> = <<F as Json>::Node<'a> as Node<'a, F>>::Number;
type NativeMemberName<'a, F> = <NativeObject<'a, F> as Object<'a, F>>::MemberName;
type NativeMembers<'a, F> = <NativeObject<'a, F> as Object<'a, F>>::MembersIter;
type NativeElements<'a, F> = <NativeArray<'a, F> as Array<'a, F>>::ElementsIter;
type ValueObject<'a> = <&'a Value as Node<'a, SerdeJson>>::Object;
type ValueArray<'a> = <&'a Value as Node<'a, SerdeJson>>::Array;
type ValueNumber<'a> = <&'a Value as Node<'a, SerdeJson>>::Number;
type ValueMemberName<'a> = <ValueObject<'a> as Object<'a, SerdeJson>>::MemberName;
type ValueMembers<'a> = <ValueObject<'a> as Object<'a, SerdeJson>>::MembersIter;
type ValueElements<'a> = <ValueArray<'a> as Array<'a, SerdeJson>>::ElementsIter;

/// Documents of `F` read together with `serde_json` values, such as those a program builds or
/// retrieves while reading them.
pub struct Mixed<F>(PhantomData<F>);

/// A node of `F` or a `serde_json` value.
pub enum MixedNode<'a, F: Json> {
    Native(F::Node<'a>),
    Value(&'a Value),
}

impl<F: Json> Clone for MixedNode<'_, F> {
    fn clone(&self) -> Self {
        match self {
            MixedNode::Native(node) => MixedNode::Native(node.clone()),
            MixedNode::Value(value) => MixedNode::Value(value),
        }
    }
}

/// A property name prepared for both sides.
pub struct MixedKey<F: Json> {
    native: F::PreparedKey,
    value: <SerdeJson as Json>::PreparedKey,
}

impl<F: Reborrow> Reborrow for Mixed<F> {
    fn reborrow<'short, 'long: 'short>(node: MixedNode<'long, F>) -> MixedNode<'short, F> {
        match node {
            MixedNode::Native(node) => MixedNode::Native(F::reborrow(node)),
            MixedNode::Value(value) => MixedNode::Value(value),
        }
    }
}

impl<F: Reborrow> HoldsValues for Mixed<F> {
    fn value_node(value: &Value) -> MixedNode<'_, F> {
        MixedNode::Value(value)
    }
}

impl<F: Json> Json for Mixed<F> {
    type Node<'a> = MixedNode<'a, F>;
    type PreparedKey = MixedKey<F>;
    type StringBuffer = F::StringBuffer;

    const KEYS_PER_LOOKUP: usize = F::KEYS_PER_LOOKUP;
    const MEMBERS_PER_PROPERTY: usize = F::MEMBERS_PER_PROPERTY;
    const SORTED_MEMBERS: bool = F::SORTED_MEMBERS && SerdeJson::SORTED_MEMBERS;
    // A `serde_json` value never holds a node of `F`, so only `F` can close a cycle.
    const ACYCLIC: bool = F::ACYCLIC;

    fn prepare_key(key: &str) -> MixedKey<F> {
        MixedKey {
            native: F::prepare_key(key),
            value: SerdeJson::prepare_key(key),
        }
    }

    fn with_string_node<T>(
        buffer: &mut F::StringBuffer,
        string: &str,
        f: impl FnOnce(MixedNode<'_, F>) -> T,
    ) -> T {
        F::with_string_node(buffer, string, |node| f(MixedNode::Native(node)))
    }
}

/// An object of either side.
pub enum MixedObject<'a, F: Json> {
    Native(NativeObject<'a, F>),
    Value(ValueObject<'a>),
}

/// An array of either side.
pub enum MixedArray<'a, F: Json> {
    Native(NativeArray<'a, F>),
    Value(ValueArray<'a>),
}

/// A number of either side.
pub enum MixedNumber<'a, F: Json> {
    Native(NativeNumber<'a, F>),
    Value(ValueNumber<'a>),
}

/// A member name of either side.
pub enum MixedMemberName<'a, F: Json> {
    Native(NativeMemberName<'a, F>),
    Value(ValueMemberName<'a>),
}

impl<F: Json> AsRef<str> for MixedMemberName<'_, F> {
    fn as_ref(&self) -> &str {
        match self {
            MixedMemberName::Native(name) => name.as_ref(),
            MixedMemberName::Value(name) => name,
        }
    }
}

impl<'a, F: Json> From<MixedMemberName<'a, F>> for Cow<'a, str> {
    fn from(name: MixedMemberName<'a, F>) -> Self {
        match name {
            MixedMemberName::Native(name) => name.into(),
            MixedMemberName::Value(name) => name.into(),
        }
    }
}

/// The members of an object of either side.
pub enum MixedMembers<'a, F: Json> {
    Native(NativeMembers<'a, F>),
    Value(ValueMembers<'a>),
}

impl<'a, F: Json> Iterator for MixedMembers<'a, F> {
    type Item = (MixedMemberName<'a, F>, MixedNode<'a, F>);

    fn next(&mut self) -> Option<Self::Item> {
        match self {
            MixedMembers::Native(members) => members
                .next()
                .map(|(name, node)| (MixedMemberName::Native(name), MixedNode::Native(node))),
            MixedMembers::Value(members) => members
                .next()
                .map(|(name, value)| (MixedMemberName::Value(name), MixedNode::Value(value))),
        }
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        match self {
            MixedMembers::Native(members) => members.size_hint(),
            MixedMembers::Value(members) => members.size_hint(),
        }
    }
}

/// An iterator over nodes of either side.
enum Side<N, V> {
    Native(N),
    Value(V),
}

impl<N: Iterator, V: Iterator<Item = N::Item>> Iterator for Side<N, V> {
    type Item = N::Item;

    fn next(&mut self) -> Option<N::Item> {
        match self {
            Side::Native(nodes) => nodes.next(),
            Side::Value(nodes) => nodes.next(),
        }
    }
}

/// The elements of an array of either side.
pub enum MixedElements<'a, F: Json> {
    Native(NativeElements<'a, F>),
    Value(ValueElements<'a>),
}

impl<'a, F: Json> Iterator for MixedElements<'a, F> {
    type Item = MixedNode<'a, F>;

    fn all<P: FnMut(Self::Item) -> bool>(&mut self, mut predicate: P) -> bool {
        match self {
            MixedElements::Native(elements) => {
                elements.all(|node| predicate(MixedNode::Native(node)))
            }
            MixedElements::Value(elements) => {
                elements.all(|value| predicate(MixedNode::Value(value)))
            }
        }
    }

    fn any<P: FnMut(Self::Item) -> bool>(&mut self, mut predicate: P) -> bool {
        match self {
            MixedElements::Native(elements) => {
                elements.any(|node| predicate(MixedNode::Native(node)))
            }
            MixedElements::Value(elements) => {
                elements.any(|value| predicate(MixedNode::Value(value)))
            }
        }
    }

    fn fold<B, G: FnMut(B, Self::Item) -> B>(self, init: B, mut fold: G) -> B {
        match self {
            MixedElements::Native(elements) => {
                elements.fold(init, |acc, node| fold(acc, MixedNode::Native(node)))
            }
            MixedElements::Value(elements) => {
                elements.fold(init, |acc, value| fold(acc, MixedNode::Value(value)))
            }
        }
    }

    fn next(&mut self) -> Option<Self::Item> {
        match self {
            MixedElements::Native(elements) => elements.next().map(MixedNode::Native),
            MixedElements::Value(elements) => elements.next().map(MixedNode::Value),
        }
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        match self {
            MixedElements::Native(elements) => elements.size_hint(),
            MixedElements::Value(elements) => elements.size_hint(),
        }
    }
}

impl<'a, F: Json> Node<'a, Mixed<F>> for MixedNode<'a, F> {
    type Object = MixedObject<'a, F>;
    type Array = MixedArray<'a, F>;
    type Number = MixedNumber<'a, F>;

    fn as_object(&self) -> Option<MixedObject<'a, F>> {
        match self {
            MixedNode::Native(node) => node.as_object().map(MixedObject::Native),
            MixedNode::Value(value) => Node::<SerdeJson>::as_object(value).map(MixedObject::Value),
        }
    }

    fn as_array(&self) -> Option<MixedArray<'a, F>> {
        match self {
            MixedNode::Native(node) => node.as_array().map(MixedArray::Native),
            MixedNode::Value(value) => Node::<SerdeJson>::as_array(value).map(MixedArray::Value),
        }
    }

    fn as_string(&self) -> Option<Cow<'a, str>> {
        match self {
            MixedNode::Native(node) => node.as_string(),
            MixedNode::Value(value) => Node::<SerdeJson>::as_string(value),
        }
    }

    fn as_number(&self) -> Option<MixedNumber<'a, F>> {
        match self {
            MixedNode::Native(node) => node.as_number().map(MixedNumber::Native),
            MixedNode::Value(value) => Node::<SerdeJson>::as_number(value).map(MixedNumber::Value),
        }
    }

    fn as_boolean(&self) -> Option<bool> {
        match self {
            MixedNode::Native(node) => node.as_boolean(),
            MixedNode::Value(value) => Node::<SerdeJson>::as_boolean(value),
        }
    }

    fn is_null(&self) -> bool {
        match self {
            MixedNode::Native(node) => node.is_null(),
            MixedNode::Value(value) => Node::<SerdeJson>::is_null(value),
        }
    }

    fn is_number(&self) -> bool {
        match self {
            MixedNode::Native(node) => node.is_number(),
            MixedNode::Value(value) => Node::<SerdeJson>::is_number(value),
        }
    }

    fn is_string(&self) -> bool {
        match self {
            MixedNode::Native(node) => node.is_string(),
            MixedNode::Value(value) => Node::<SerdeJson>::is_string(value),
        }
    }

    fn json_type(&self) -> JsonType {
        match self {
            MixedNode::Native(node) => node.json_type(),
            MixedNode::Value(value) => Node::<SerdeJson>::json_type(value),
        }
    }

    fn string_length(&self) -> Option<u64> {
        match self {
            MixedNode::Native(node) => node.string_length(),
            MixedNode::Value(value) => Node::<SerdeJson>::string_length(value),
        }
    }

    fn string_length_within(&self, min: u64, max: u64) -> Option<bool> {
        match self {
            MixedNode::Native(node) => node.string_length_within(min, max),
            MixedNode::Value(value) => Node::<SerdeJson>::string_length_within(value, min, max),
        }
    }

    fn equals_value(&self, expected: &Value) -> bool {
        match self {
            MixedNode::Native(node) => node.equals_value(expected),
            MixedNode::Value(value) => Node::<SerdeJson>::equals_value(value, expected),
        }
    }

    fn to_value(&self) -> Cow<'a, Value> {
        match self {
            MixedNode::Native(node) => node.to_value(),
            MixedNode::Value(value) => Node::<SerdeJson>::to_value(value),
        }
    }

    fn lazy_value(&self) -> LazyInstance<'a> {
        match self {
            MixedNode::Native(node) => node.lazy_value(),
            MixedNode::Value(value) => Node::<SerdeJson>::lazy_value(value),
        }
    }

    // Live nodes of the two sides sit in separate allocations, so their identities never meet.
    fn identity(&self) -> Option<NodeIdentity> {
        match self {
            MixedNode::Native(node) => node.identity(),
            MixedNode::Value(value) => Node::<SerdeJson>::identity(value),
        }
    }

    fn container_identity(&self) -> Option<NodeIdentity> {
        match self {
            MixedNode::Native(node) => node.container_identity(),
            MixedNode::Value(value) => Node::<SerdeJson>::container_identity(value),
        }
    }
}

impl<'a, F: Json> Object<'a, Mixed<F>> for MixedObject<'a, F> {
    type Node = MixedNode<'a, F>;
    type MemberName = MixedMemberName<'a, F>;
    type MembersIter = MixedMembers<'a, F>;

    fn len(&self) -> usize {
        match self {
            MixedObject::Native(object) => object.len(),
            MixedObject::Value(object) => object.len(),
        }
    }

    fn is_empty(&self) -> bool {
        match self {
            MixedObject::Native(object) => object.is_empty(),
            MixedObject::Value(object) => object.is_empty(),
        }
    }

    fn get(&self, key: &MixedKey<F>) -> Option<MixedNode<'a, F>> {
        match self {
            MixedObject::Native(object) => object.get(&key.native).map(MixedNode::Native),
            MixedObject::Value(object) => {
                Object::<SerdeJson>::get(object, &key.value).map(MixedNode::Value)
            }
        }
    }

    fn member(&self, name: &str) -> Option<MixedNode<'a, F>> {
        match self {
            MixedObject::Native(object) => object.member(name).map(MixedNode::Native),
            MixedObject::Value(object) => {
                Object::<SerdeJson>::member(object, name).map(MixedNode::Value)
            }
        }
    }

    fn members(&self) -> MixedMembers<'a, F> {
        match self {
            MixedObject::Native(object) => MixedMembers::Native(object.members()),
            MixedObject::Value(object) => MixedMembers::Value(Object::<SerdeJson>::members(object)),
        }
    }

    fn values(&self) -> impl Iterator<Item = MixedNode<'a, F>> {
        match self {
            MixedObject::Native(object) => Side::Native(object.values().map(MixedNode::Native)),
            MixedObject::Value(object) => {
                Side::Value(Object::<SerdeJson>::values(object).map(MixedNode::Value))
            }
        }
    }

    // Names of a `serde_json` object go through `F`'s string nodes, as every other name does.
    fn try_for_each_name_node<B>(
        &self,
        buffer: &mut F::StringBuffer,
        mut f: impl FnMut(MixedNode<'_, F>) -> ControlFlow<B>,
    ) -> ControlFlow<B> {
        match self {
            MixedObject::Native(object) => {
                object.try_for_each_name_node(buffer, |node| f(MixedNode::Native(node)))
            }
            MixedObject::Value(object) => {
                for (name, _) in Object::<SerdeJson>::members(object) {
                    F::with_string_node(buffer, name, |node| f(MixedNode::Native(node)))?;
                }
                ControlFlow::Continue(())
            }
        }
    }
}

impl<'a, F: Json> Array<'a, Mixed<F>> for MixedArray<'a, F> {
    type Node = MixedNode<'a, F>;
    type ElementsIter = MixedElements<'a, F>;

    fn len(&self) -> usize {
        match self {
            MixedArray::Native(array) => array.len(),
            MixedArray::Value(array) => Array::<SerdeJson>::len(array),
        }
    }

    fn elements(&self) -> MixedElements<'a, F> {
        match self {
            MixedArray::Native(array) => MixedElements::Native(array.elements()),
            MixedArray::Value(array) => MixedElements::Value(Array::<SerdeJson>::elements(array)),
        }
    }

    fn is_unique(&self) -> bool {
        match self {
            MixedArray::Native(array) => array.is_unique(),
            MixedArray::Value(array) => Array::<SerdeJson>::is_unique(array),
        }
    }
}

impl<F: Json> JsonNumber for MixedNumber<'_, F> {
    fn as_u64(&self) -> Option<u64> {
        match self {
            MixedNumber::Native(number) => number.as_u64(),
            MixedNumber::Value(number) => JsonNumber::as_u64(number),
        }
    }

    fn as_i64(&self) -> Option<i64> {
        match self {
            MixedNumber::Native(number) => number.as_i64(),
            MixedNumber::Value(number) => JsonNumber::as_i64(number),
        }
    }

    fn as_f64(&self) -> Option<f64> {
        match self {
            MixedNumber::Native(number) => number.as_f64(),
            MixedNumber::Value(number) => JsonNumber::as_f64(number),
        }
    }

    fn as_str(&self) -> Cow<'_, str> {
        match self {
            MixedNumber::Native(number) => number.as_str(),
            MixedNumber::Value(number) => JsonNumber::as_str(number),
        }
    }

    fn to_number(&self) -> Cow<'_, serde_json::Number> {
        match self {
            MixedNumber::Native(number) => number.to_number(),
            MixedNumber::Value(number) => JsonNumber::to_number(number),
        }
    }

    fn is_integer(&self) -> bool {
        match self {
            MixedNumber::Native(number) => number.is_integer(),
            MixedNumber::Value(number) => JsonNumber::is_integer(number),
        }
    }

    fn is_written_as_integer(&self) -> bool {
        match self {
            MixedNumber::Native(number) => number.is_written_as_integer(),
            MixedNumber::Value(number) => JsonNumber::is_written_as_integer(number),
        }
    }
}
