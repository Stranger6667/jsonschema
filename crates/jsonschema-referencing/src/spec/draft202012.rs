use core::slice;
use std::iter::FlatMap;

use serde_json::Value;

use crate::{segments::Segment, Segments};

use super::Children;

pub(crate) fn children(key: &str, _value: &Value) -> Children {
    match key {
        "additionalProperties"
        | "contains"
        | "contentSchema"
        | "else"
        | "if"
        | "items"
        | "not"
        | "propertyNames"
        | "then"
        | "unevaluatedItems"
        | "unevaluatedProperties" => Children::Single,
        "allOf" | "anyOf" | "oneOf" | "prefixItems" => Children::Array,
        "$defs" | "definitions" | "dependentSchemas" | "patternProperties" | "properties" => {
            Children::Object
        }
        "dependencies" => Children::ObjectOfObjects,
        _ => Children::None,
    }
}

type ObjectChildIter<'a> = FlatMap<
    serde_json::map::Iter<'a>,
    ChildIterInner<'a>,
    fn((&'a std::string::String, &'a Value)) -> ChildIterInner<'a>,
>;

/// Subschemas of a schema object, or none. `Object` stays unboxed: boxing it slows iteration.
#[allow(clippy::large_enum_variant)]
pub(crate) enum ChildIter<'a> {
    Object(ObjectChildIter<'a>),
    Empty,
}

impl<'a> Iterator for ChildIter<'a> {
    type Item = &'a Value;
    fn next(&mut self) -> Option<Self::Item> {
        match self {
            ChildIter::Object(iter) => iter.next(),
            ChildIter::Empty => None,
        }
    }
}

pub(crate) enum ChildIterInner<'a> {
    Once(&'a Value),
    Array(slice::Iter<'a, Value>),
    Object(serde_json::map::Values<'a>),
    FilteredObject(serde_json::map::Values<'a>),
    Empty,
}

impl<'a> Iterator for ChildIterInner<'a> {
    type Item = &'a Value;
    fn next(&mut self) -> Option<Self::Item> {
        match self {
            ChildIterInner::Once(value) => {
                let value = *value;
                *self = ChildIterInner::Empty;
                Some(value)
            }
            ChildIterInner::Array(iter) => iter.next(),
            ChildIterInner::Object(iter) => iter.next(),
            ChildIterInner::FilteredObject(iter) => {
                for next in iter.by_ref() {
                    if !next.is_object() {
                        continue;
                    }
                    return Some(next);
                }
                None
            }
            ChildIterInner::Empty => None,
        }
    }
}

pub(crate) fn object_iter<'a>((key, value): (&'a String, &'a Value)) -> ChildIterInner<'a> {
    match key.as_str() {
        "additionalProperties"
        | "contains"
        | "contentSchema"
        | "else"
        | "if"
        | "items"
        | "not"
        | "propertyNames"
        | "then"
        | "unevaluatedItems"
        | "unevaluatedProperties" => ChildIterInner::Once(value),
        "allOf" | "anyOf" | "oneOf" | "prefixItems" => {
            if let Some(arr) = value.as_array() {
                ChildIterInner::Array(arr.iter())
            } else {
                ChildIterInner::Empty
            }
        }
        "$defs" | "definitions" | "dependentSchemas" | "patternProperties" | "properties" => {
            if let Some(obj) = value.as_object() {
                ChildIterInner::Object(obj.values())
            } else {
                ChildIterInner::Empty
            }
        }
        "dependencies" => {
            if let Some(obj) = value.as_object() {
                ChildIterInner::FilteredObject(obj.values())
            } else {
                ChildIterInner::Empty
            }
        }
        _ => ChildIterInner::Empty,
    }
}

pub(crate) fn is_subschema(segments: &Segments) -> bool {
    const IN_VALUE: &[&str] = &[
        "additionalProperties",
        "contains",
        "contentSchema",
        "else",
        "if",
        "items",
        "not",
        "propertyNames",
        "then",
        "unevaluatedItems",
        "unevaluatedProperties",
    ];
    const IN_CHILD: &[&str] = &[
        "allOf",
        "anyOf",
        "oneOf",
        "prefixItems",
        "$defs",
        "definitions",
        "dependencies",
        "dependentSchemas",
        "patternProperties",
        "properties",
    ];

    leads_to_subschema(segments, IN_VALUE, IN_CHILD)
}

/// Whether every step of `segments` enters a subschema. The value of an `in_value` keyword is a
/// schema or an array of schemas; an `in_child` keyword holds schemas under names or indexes.
#[inline]
pub(crate) fn leads_to_subschema(
    segments: &Segments,
    in_value: &[&str],
    in_child: &[&str],
) -> bool {
    let mut iter = segments.iter();
    while let Some(segment) = iter.next() {
        if let Segment::Key(key) = segment {
            if !in_value.contains(&key.as_ref())
                && (!in_child.contains(&key.as_ref()) || iter.next().is_none())
            {
                return false;
            }
        }
    }
    true
}
