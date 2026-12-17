//! Schemas a parse writes out of parts of the document, which stay where the document holds them.

use std::{
    borrow::Cow,
    convert::Infallible,
    marker::PhantomData,
    ops::{ControlFlow, Deref},
    rc::Rc,
};

use jsonschema_value::{cmp, Array, Json, JsonNumber, Node, NodeIdentity, Object};
use serde_json::{Map, Number, Value};

use crate::JsonType;

type InputObject<'a, J> = <<J as Json>::Node<'a> as Node<'a, J>>::Object;
type InputArray<'a, J> = <<J as Json>::Node<'a> as Node<'a, J>>::Array;
type InputNumber<'a, J> = <<J as Json>::Node<'a> as Node<'a, J>>::Number;
type InputMemberName<'a, J> = <InputObject<'a, J> as Object<'a, J>>::MemberName;
type InputMembers<'a, J> = <InputObject<'a, J> as Object<'a, J>>::MembersIter;
type InputElements<'a, J> = <InputArray<'a, J> as Array<'a, J>>::ElementsIter;

/// Whether a parse writes schemas of its own beside the document's nodes.
pub(crate) trait Writes: 'static {
    const WRITES: bool;
    /// What a written node holds, which a parse that writes nothing never has.
    type Kept<T: Clone>: Clone + Deref<Target = T>;

    fn keep<T: Clone>(value: T) -> Self::Kept<T>;
}

/// A parse that writes schemas.
pub(crate) enum Rewriting {}

/// A parse that reads the document's nodes only.
pub(crate) enum Direct {}

#[derive(Clone)]
pub(crate) struct Present<T>(T);

impl<T> Deref for Present<T> {
    type Target = T;

    fn deref(&self) -> &T {
        &self.0
    }
}

/// Nothing: no value of it exists.
pub(crate) enum Absent<T> {
    #[allow(dead_code)] // No value of it is ever built.
    Never(Infallible, PhantomData<T>),
}

impl<T> Clone for Absent<T> {
    fn clone(&self) -> Self {
        match *self {
            Absent::Never(never, _) => match never {},
        }
    }
}

impl<T> Deref for Absent<T> {
    type Target = T;

    fn deref(&self) -> &T {
        match *self {
            Absent::Never(never, _) => match never {},
        }
    }
}

impl Writes for Rewriting {
    const WRITES: bool = true;
    type Kept<T: Clone> = Present<T>;

    fn keep<T: Clone>(value: T) -> Present<T> {
        Present(value)
    }
}

impl Writes for Direct {
    const WRITES: bool = false;
    type Kept<T: Clone> = Absent<T>;

    fn keep<T: Clone>(_: T) -> Absent<T> {
        unreachable!("a parse reading the document's nodes only writes nothing")
    }
}

type Shared<'a, J, M> = <M as Writes>::Kept<Rc<Written<'a, J, M>>>;

/// Nodes of the document in `J` beside schemas written out of them.
pub(crate) struct Built<J, M = Rewriting>(PhantomData<fn() -> (J, M)>);

/// A node of the document, or one a parse wrote.
pub(crate) enum BuiltNode<'a, J: Json, M: Writes = Rewriting> {
    Input(J::Node<'a>),
    Written(Shared<'a, J, M>),
}

/// What a parse wrote: containers of nodes, or a scalar of its own.
pub(crate) enum Written<'a, J: Json, M: Writes = Rewriting> {
    Object(Vec<(Rc<str>, BuiltNode<'a, J, M>)>),
    Array(Vec<BuiltNode<'a, J, M>>),
    Scalar(Value),
}

impl<J: Json, M: Writes> Clone for BuiltNode<'_, J, M> {
    fn clone(&self) -> Self {
        match self {
            BuiltNode::Input(node) => BuiltNode::Input(node.clone()),
            BuiltNode::Written(written) => BuiltNode::Written(written.clone()),
        }
    }
}

impl<'a, J: Json, M: Writes> BuiltNode<'a, J, M> {
    pub(crate) fn array(elements: Vec<BuiltNode<'a, J, M>>) -> Self {
        BuiltNode::Written(M::keep(Rc::new(Written::Array(elements))))
    }

    pub(crate) fn scalar(value: Value) -> Self {
        BuiltNode::Written(M::keep(Rc::new(Written::Scalar(value))))
    }
}

/// Members of an object a parse writes, kept sorted by name as a `serde_json` map keeps them.
pub(crate) struct Members<'a, J: Json, M: Writes = Rewriting>(Vec<(Rc<str>, BuiltNode<'a, J, M>)>);

impl<J: Json, M: Writes> Clone for Members<'_, J, M> {
    fn clone(&self) -> Self {
        Members(self.0.clone())
    }
}

impl<J: Json, M: Writes> Default for Members<'_, J, M> {
    fn default() -> Self {
        Members(Vec::new())
    }
}

impl<'a, J: Json, M: Writes> Members<'a, J, M> {
    pub(crate) fn of(object: &BuiltObject<'a, J, M>) -> Self {
        let mut members: Vec<(Rc<str>, BuiltNode<'a, J, M>)> = match object {
            BuiltObject::Written(written) => written_members(written).to_vec(),
            BuiltObject::Input(_) => object
                .members()
                .map(|(name, node)| (Rc::from(name.as_ref()), node))
                .collect(),
        };
        if !J::SORTED_MEMBERS {
            members.sort_by(|left, right| left.0.cmp(&right.0));
        }
        Members(members)
    }

    fn position(&self, name: &str) -> Result<usize, usize> {
        self.0.binary_search_by(|(member, _)| (**member).cmp(name))
    }

    pub(crate) fn get(&self, name: &str) -> Option<&BuiltNode<'a, J, M>> {
        self.position(name).ok().map(|index| &self.0[index].1)
    }

    pub(crate) fn contains_key(&self, name: &str) -> bool {
        self.position(name).is_ok()
    }

    pub(crate) fn len(&self) -> usize {
        self.0.len()
    }

    /// Put `node` under `name`, replacing what was there.
    pub(crate) fn insert(&mut self, name: &str, node: BuiltNode<'a, J, M>) {
        match self.position(name) {
            Ok(index) => self.0[index].1 = node,
            Err(index) => self.0.insert(index, (Rc::from(name), node)),
        }
    }

    pub(crate) fn remove(&mut self, name: &str) -> Option<BuiltNode<'a, J, M>> {
        self.position(name).ok().map(|index| self.0.remove(index).1)
    }

    pub(crate) fn into_node(self) -> BuiltNode<'a, J, M> {
        BuiltNode::Written(M::keep(Rc::new(Written::Object(self.0))))
    }
}

/// What [`built!`] takes as a value.
pub(crate) trait IntoBuilt<'a, J: Json, M: Writes> {
    fn into_built(self) -> BuiltNode<'a, J, M>;
}

impl<'a, J: Json, M: Writes> IntoBuilt<'a, J, M> for BuiltNode<'a, J, M> {
    fn into_built(self) -> BuiltNode<'a, J, M> {
        self
    }
}

impl<'a, J: Json, M: Writes> IntoBuilt<'a, J, M> for &BuiltNode<'a, J, M> {
    fn into_built(self) -> BuiltNode<'a, J, M> {
        self.clone()
    }
}

impl<'a, J: Json, M: Writes> IntoBuilt<'a, J, M> for Members<'a, J, M> {
    fn into_built(self) -> BuiltNode<'a, J, M> {
        self.into_node()
    }
}

impl<'a, J: Json, M: Writes> IntoBuilt<'a, J, M> for Vec<BuiltNode<'a, J, M>> {
    fn into_built(self) -> BuiltNode<'a, J, M> {
        BuiltNode::array(self)
    }
}

impl<'a, J: Json, M: Writes> IntoBuilt<'a, J, M> for &str {
    fn into_built(self) -> BuiltNode<'a, J, M> {
        BuiltNode::scalar(Value::String(self.to_owned()))
    }
}

impl<'a, J: Json, M: Writes> IntoBuilt<'a, J, M> for &Rc<str> {
    fn into_built(self) -> BuiltNode<'a, J, M> {
        BuiltNode::scalar(Value::String(self.to_string()))
    }
}

impl<'a, J: Json, M: Writes> IntoBuilt<'a, J, M> for bool {
    fn into_built(self) -> BuiltNode<'a, J, M> {
        BuiltNode::scalar(Value::Bool(self))
    }
}

/// A schema written as with `json!`, whose values may be nodes.
macro_rules! built {
    ({ $($key:tt : $value:tt),* $(,)? }) => {{
        let mut members = $crate::canonical::built::Members::default();
        $( members.insert(
            ::core::convert::AsRef::<str>::as_ref(&$key),
            $crate::canonical::built::built!($value),
        ); )*
        members.into_node()
    }};
    ([ $($value:tt),* $(,)? ]) => {
        $crate::canonical::built::BuiltNode::array(vec![$($crate::canonical::built::built!($value)),*])
    };
    ($value:expr) => {
        $crate::canonical::built::IntoBuilt::into_built($value)
    };
}
pub(crate) use built;

/// Whether `left` and `right` hold the same JSON, numbers told apart as `serde_json` does.
pub(crate) fn equal<'a, J: Json, M: Writes>(
    left: &BuiltNode<'a, J, M>,
    right: &BuiltNode<'a, J, M>,
) -> bool {
    if left.identity().is_some() && left.identity() == right.identity() {
        return true;
    }
    if let (Some(left), Some(right)) = (left.as_object(), right.as_object()) {
        return left.len() == right.len()
            && left.members().all(|(name, node)| {
                right
                    .member(name.as_ref())
                    .is_some_and(|other| equal(&node, &other))
            });
    }
    if let (Some(left), Some(right)) = (left.as_array(), right.as_array()) {
        return left.len() == right.len()
            && left
                .elements()
                .zip(right.elements())
                .all(|(left, right)| equal(&left, &right));
    }
    if let (Some(left), Some(right)) = (left.as_number(), right.as_number()) {
        return left.to_number() == right.to_number();
    }
    if let (Some(left), Some(right)) = (left.as_string(), right.as_string()) {
        return left == right;
    }
    if let (Some(left), Some(right)) = (left.as_boolean(), right.as_boolean()) {
        return left == right;
    }
    left.is_null() && right.is_null()
}

/// A property name prepared for both sides.
pub(crate) struct BuiltKey<J: Json, M: Writes = Rewriting> {
    input: J::PreparedKey,
    /// Kept only where a parse writes objects, which have no prepared lookup.
    name: Option<Box<str>>,
    mode: PhantomData<fn() -> M>,
}

impl<J: Json, M: Writes> Json for Built<J, M> {
    type Node<'a> = BuiltNode<'a, J, M>;
    type PreparedKey = BuiltKey<J, M>;
    type StringBuffer = J::StringBuffer;

    const KEYS_PER_LOOKUP: usize = J::KEYS_PER_LOOKUP;
    const MEMBERS_PER_PROPERTY: usize = J::MEMBERS_PER_PROPERTY;
    const ACYCLIC: bool = J::ACYCLIC;

    fn prepare_key(key: &str) -> BuiltKey<J, M> {
        BuiltKey {
            input: J::prepare_key(key),
            name: M::WRITES.then(|| key.into()),
            mode: PhantomData,
        }
    }

    fn with_string_node<T>(
        buffer: &mut J::StringBuffer,
        string: &str,
        f: impl FnOnce(BuiltNode<'_, J, M>) -> T,
    ) -> T {
        J::with_string_node(buffer, string, |node| f(BuiltNode::Input(node)))
    }
}

/// An object of either side.
pub(crate) enum BuiltObject<'a, J: Json, M: Writes = Rewriting> {
    Input(InputObject<'a, J>),
    Written(Shared<'a, J, M>),
}

/// An array of either side.
pub(crate) enum BuiltArray<'a, J: Json, M: Writes = Rewriting> {
    Input(InputArray<'a, J>),
    Written(Shared<'a, J, M>),
}

/// A number of either side.
pub(crate) enum BuiltNumber<'a, J: Json, M: Writes = Rewriting> {
    Input(InputNumber<'a, J>),
    Written(M::Kept<Number>),
}

/// A member name of either side.
pub(crate) enum BuiltMemberName<'a, J: Json, M: Writes = Rewriting> {
    Input(InputMemberName<'a, J>),
    Written(M::Kept<Rc<str>>),
}

impl<J: Json, M: Writes> AsRef<str> for BuiltMemberName<'_, J, M> {
    fn as_ref(&self) -> &str {
        match self {
            BuiltMemberName::Input(name) => name.as_ref(),
            BuiltMemberName::Written(name) => name,
        }
    }
}

impl<'a, J: Json, M: Writes> From<BuiltMemberName<'a, J, M>> for Cow<'a, str> {
    fn from(name: BuiltMemberName<'a, J, M>) -> Self {
        match name {
            BuiltMemberName::Input(name) => name.into(),
            BuiltMemberName::Written(name) => Cow::Owned(name.to_string()),
        }
    }
}

/// The members of an object of either side.
pub(crate) enum BuiltMembers<'a, J: Json, M: Writes = Rewriting> {
    Input(InputMembers<'a, J>),
    Written {
        object: Shared<'a, J, M>,
        next: usize,
    },
}

impl<'a, J: Json, M: Writes> Iterator for BuiltMembers<'a, J, M> {
    type Item = (BuiltMemberName<'a, J, M>, BuiltNode<'a, J, M>);

    fn next(&mut self) -> Option<Self::Item> {
        match self {
            BuiltMembers::Input(members) => members
                .next()
                .map(|(name, node)| (BuiltMemberName::Input(name), BuiltNode::Input(node))),
            BuiltMembers::Written { object, next } => {
                let (name, node) = written_members(object).get(*next)?;
                *next += 1;
                Some((
                    BuiltMemberName::Written(M::keep(Rc::clone(name))),
                    node.clone(),
                ))
            }
        }
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        match self {
            BuiltMembers::Input(members) => members.size_hint(),
            BuiltMembers::Written { object, next } => {
                let left = written_members(object).len() - *next;
                (left, Some(left))
            }
        }
    }
}

/// The elements of an array of either side.
pub(crate) enum BuiltElements<'a, J: Json, M: Writes = Rewriting> {
    Input(InputElements<'a, J>),
    Written {
        array: Shared<'a, J, M>,
        next: usize,
    },
}

impl<'a, J: Json, M: Writes> Iterator for BuiltElements<'a, J, M> {
    type Item = BuiltNode<'a, J, M>;

    fn next(&mut self) -> Option<Self::Item> {
        match self {
            BuiltElements::Input(elements) => elements.next().map(BuiltNode::Input),
            BuiltElements::Written { array, next } => {
                let node = written_elements(array).get(*next)?;
                *next += 1;
                Some(node.clone())
            }
        }
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        match self {
            BuiltElements::Input(elements) => elements.size_hint(),
            BuiltElements::Written { array, next } => {
                let left = written_elements(array).len() - *next;
                (left, Some(left))
            }
        }
    }
}

fn written_members<'w, 'a, J: Json, M: Writes>(
    written: &'w Written<'a, J, M>,
) -> &'w [(Rc<str>, BuiltNode<'a, J, M>)] {
    match written {
        Written::Object(members) => members,
        Written::Array(_) | Written::Scalar(_) => &[],
    }
}

fn written_elements<'w, 'a, J: Json, M: Writes>(
    written: &'w Written<'a, J, M>,
) -> &'w [BuiltNode<'a, J, M>] {
    match written {
        Written::Array(elements) => elements,
        Written::Object(_) | Written::Scalar(_) => &[],
    }
}

impl<J: Json, M: Writes> Written<'_, J, M> {
    fn to_value(&self) -> Value {
        match self {
            Written::Object(members) => Value::Object(
                members
                    .iter()
                    .map(|(name, node)| (name.to_string(), node.to_value().into_owned()))
                    .collect::<Map<String, Value>>(),
            ),
            Written::Array(elements) => Value::Array(
                elements
                    .iter()
                    .map(|node| node.to_value().into_owned())
                    .collect(),
            ),
            Written::Scalar(value) => value.clone(),
        }
    }
}

impl<'a, J: Json, M: Writes> Node<'a, Built<J, M>> for BuiltNode<'a, J, M> {
    type Object = BuiltObject<'a, J, M>;
    type Array = BuiltArray<'a, J, M>;
    type Number = BuiltNumber<'a, J, M>;

    fn as_object(&self) -> Option<BuiltObject<'a, J, M>> {
        match self {
            BuiltNode::Input(node) => node.as_object().map(BuiltObject::Input),
            BuiltNode::Written(written) => matches!(***written, Written::Object(_))
                .then(|| BuiltObject::Written(written.clone())),
        }
    }

    fn as_array(&self) -> Option<BuiltArray<'a, J, M>> {
        match self {
            BuiltNode::Input(node) => node.as_array().map(BuiltArray::Input),
            BuiltNode::Written(written) => matches!(***written, Written::Array(_))
                .then(|| BuiltArray::Written(written.clone())),
        }
    }

    fn as_string(&self) -> Option<Cow<'a, str>> {
        match self {
            BuiltNode::Input(node) => node.as_string(),
            BuiltNode::Written(written) => match &***written {
                Written::Scalar(Value::String(string)) => Some(Cow::Owned(string.clone())),
                Written::Object(_) | Written::Array(_) | Written::Scalar(_) => None,
            },
        }
    }

    fn as_number(&self) -> Option<BuiltNumber<'a, J, M>> {
        match self {
            BuiltNode::Input(node) => node.as_number().map(BuiltNumber::Input),
            BuiltNode::Written(written) => match &***written {
                Written::Scalar(Value::Number(number)) => {
                    Some(BuiltNumber::Written(M::keep(number.clone())))
                }
                Written::Object(_) | Written::Array(_) | Written::Scalar(_) => None,
            },
        }
    }

    fn as_boolean(&self) -> Option<bool> {
        match self {
            BuiltNode::Input(node) => node.as_boolean(),
            BuiltNode::Written(written) => match &***written {
                Written::Scalar(Value::Bool(boolean)) => Some(*boolean),
                Written::Object(_) | Written::Array(_) | Written::Scalar(_) => None,
            },
        }
    }

    fn is_null(&self) -> bool {
        match self {
            BuiltNode::Input(node) => node.is_null(),
            BuiltNode::Written(written) => matches!(***written, Written::Scalar(Value::Null)),
        }
    }

    fn json_type(&self) -> JsonType {
        match self {
            BuiltNode::Input(node) => node.json_type(),
            BuiltNode::Written(written) => match &***written {
                Written::Object(_) | Written::Scalar(Value::Object(_)) => JsonType::Object,
                Written::Array(_) | Written::Scalar(Value::Array(_)) => JsonType::Array,
                Written::Scalar(Value::Null) => JsonType::Null,
                Written::Scalar(Value::Bool(_)) => JsonType::Boolean,
                Written::Scalar(Value::String(_)) => JsonType::String,
                Written::Scalar(Value::Number(number)) => {
                    if number.is_f64() {
                        JsonType::Number
                    } else {
                        JsonType::Integer
                    }
                }
            },
        }
    }

    fn equals_value(&self, expected: &Value) -> bool {
        match self {
            BuiltNode::Input(node) => node.equals_value(expected),
            BuiltNode::Written(_) => cmp::equal(&self.to_value(), expected),
        }
    }

    fn to_value(&self) -> Cow<'a, Value> {
        match self {
            BuiltNode::Input(node) => node.to_value(),
            BuiltNode::Written(written) => Cow::Owned(written.to_value()),
        }
    }

    // A written schema is kept for the whole parse, so its address is never another node's.
    fn identity(&self) -> Option<NodeIdentity> {
        match self {
            BuiltNode::Input(node) => node.identity(),
            BuiltNode::Written(written) => Some(NodeIdentity::new(Rc::as_ptr(&**written) as usize)),
        }
    }

    fn container_identity(&self) -> Option<NodeIdentity> {
        match self {
            BuiltNode::Input(node) => node.container_identity(),
            BuiltNode::Written(written) => match ***written {
                Written::Object(_) | Written::Array(_) => self.identity(),
                Written::Scalar(_) => None,
            },
        }
    }
}

/// An iterator over input or written nodes.
enum Origin<I, W> {
    Input(I),
    Written(W),
}

impl<I: Iterator, W: Iterator<Item = I::Item>> Iterator for Origin<I, W> {
    type Item = I::Item;

    fn next(&mut self) -> Option<I::Item> {
        match self {
            Origin::Input(nodes) => nodes.next(),
            Origin::Written(nodes) => nodes.next(),
        }
    }
}

impl<'a, J: Json, M: Writes> Object<'a, Built<J, M>> for BuiltObject<'a, J, M> {
    type Node = BuiltNode<'a, J, M>;
    type MemberName = BuiltMemberName<'a, J, M>;
    type MembersIter = BuiltMembers<'a, J, M>;

    fn len(&self) -> usize {
        match self {
            BuiltObject::Input(object) => object.len(),
            BuiltObject::Written(written) => written_members(written).len(),
        }
    }

    fn get(&self, key: &BuiltKey<J, M>) -> Option<BuiltNode<'a, J, M>> {
        match self {
            BuiltObject::Input(object) => object.get(&key.input).map(BuiltNode::Input),
            BuiltObject::Written(_) => self.member(
                key.name
                    .as_deref()
                    .expect("a written object is read only where a parse writes"),
            ),
        }
    }

    fn member(&self, name: &str) -> Option<BuiltNode<'a, J, M>> {
        match self {
            BuiltObject::Input(object) => object.member(name).map(BuiltNode::Input),
            BuiltObject::Written(written) => written_members(written)
                .iter()
                .find(|(member, _)| &**member == name)
                .map(|(_, node)| node.clone()),
        }
    }

    fn members(&self) -> BuiltMembers<'a, J, M> {
        match self {
            BuiltObject::Input(object) => BuiltMembers::Input(object.members()),
            BuiltObject::Written(written) => BuiltMembers::Written {
                object: written.clone(),
                next: 0,
            },
        }
    }

    fn values(&self) -> impl Iterator<Item = BuiltNode<'a, J, M>> {
        match self {
            BuiltObject::Input(object) => Origin::Input(object.values().map(BuiltNode::Input)),
            BuiltObject::Written(_) => Origin::Written(self.members().map(|(_, node)| node)),
        }
    }

    fn try_for_each_name_node<B>(
        &self,
        buffer: &mut J::StringBuffer,
        mut f: impl FnMut(BuiltNode<'_, J, M>) -> ControlFlow<B>,
    ) -> ControlFlow<B> {
        match self {
            BuiltObject::Input(object) => {
                object.try_for_each_name_node(buffer, |node| f(BuiltNode::Input(node)))
            }
            BuiltObject::Written(written) => {
                for (name, _) in written_members(written) {
                    J::with_string_node(buffer, name, |node| f(BuiltNode::Input(node)))?;
                }
                ControlFlow::Continue(())
            }
        }
    }
}

impl<'a, J: Json, M: Writes> Array<'a, Built<J, M>> for BuiltArray<'a, J, M> {
    type Node = BuiltNode<'a, J, M>;
    type ElementsIter = BuiltElements<'a, J, M>;

    fn len(&self) -> usize {
        match self {
            BuiltArray::Input(array) => array.len(),
            BuiltArray::Written(written) => written_elements(written).len(),
        }
    }

    fn elements(&self) -> BuiltElements<'a, J, M> {
        match self {
            BuiltArray::Input(array) => BuiltElements::Input(array.elements()),
            BuiltArray::Written(written) => BuiltElements::Written {
                array: written.clone(),
                next: 0,
            },
        }
    }
}

impl<J: Json, M: Writes> JsonNumber for BuiltNumber<'_, J, M> {
    fn as_u64(&self) -> Option<u64> {
        match self {
            BuiltNumber::Input(number) => number.as_u64(),
            BuiltNumber::Written(number) => number.as_u64(),
        }
    }

    fn as_i64(&self) -> Option<i64> {
        match self {
            BuiltNumber::Input(number) => number.as_i64(),
            BuiltNumber::Written(number) => number.as_i64(),
        }
    }

    fn as_f64(&self) -> Option<f64> {
        match self {
            BuiltNumber::Input(number) => number.as_f64(),
            BuiltNumber::Written(number) => number.as_f64(),
        }
    }

    fn as_str(&self) -> Cow<'_, str> {
        match self {
            BuiltNumber::Input(number) => number.as_str(),
            BuiltNumber::Written(number) => JsonNumber::as_str(&**number),
        }
    }

    fn to_number(&self) -> Cow<'_, Number> {
        match self {
            BuiltNumber::Input(number) => number.to_number(),
            BuiltNumber::Written(number) => Cow::Borrowed(&**number),
        }
    }

    fn is_integer(&self) -> bool {
        match self {
            BuiltNumber::Input(number) => number.is_integer(),
            BuiltNumber::Written(number) => JsonNumber::is_integer(&**number),
        }
    }

    fn is_written_as_integer(&self) -> bool {
        match self {
            BuiltNumber::Input(number) => number.is_written_as_integer(),
            BuiltNumber::Written(number) => JsonNumber::is_written_as_integer(&**number),
        }
    }
}
