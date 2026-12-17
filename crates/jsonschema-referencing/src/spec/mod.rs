//! Types used by the schema traversal machinery during registry building.
//!
//! Each schema object yields an [`ObjectAnalysis`] and its subschema positions ([`Children`]).
//!
//! The sub-modules contain draft-specific scanning logic.

pub(crate) mod draft201909;
pub(crate) mod draft202012;
pub(crate) mod draft4;
pub(crate) mod draft6;
pub(crate) mod draft7;
pub(crate) mod ids;
pub(crate) mod openapi;

use std::borrow::Cow;

use jsonschema_value::{types::JsonType, Array, Json, Node, Object};

use crate::{
    draft::Draft,
    node::{has_member, object_string_member, NodeOf, ObjectOf},
    path::JsonPointerSegment,
    Error,
};

/// How a keyword's value holds subschemas.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Children {
    None,
    /// The value itself is a subschema.
    Single,
    /// Every item of an array value is a subschema.
    Array,
    /// Every member of an object value is a subschema.
    Object,
    /// Every object-valued member of an object value is a subschema.
    ObjectOfObjects,
    /// Every item of an array value is a subschema; any other value is one itself.
    ArrayOrSingle,
    /// An object value is a subschema.
    SingleIfObject,
}

impl Children {
    /// How a value of `value_type` holds subschemas.
    #[inline]
    pub(crate) fn of(self, value_type: JsonType) -> Children {
        match self {
            Children::ArrayOrSingle if value_type == JsonType::Array => Children::Array,
            Children::ArrayOrSingle => Children::Single,
            Children::SingleIfObject if value_type == JsonType::Object => Children::Single,
            Children::SingleIfObject => Children::None,
            other => other,
        }
    }
}

/// A conditional branch is ignored unless its schema also has an `if` keyword.
pub(crate) fn is_ignored_conditional_branch<J: Json>(schema: &NodeOf<'_, J>, key: &str) -> bool {
    matches!(key, "then" | "else") && !has_member::<J>(schema, "if")
}

/// Call `f` for every subschema of `schema`, passing `draft` through unchanged.
#[inline]
pub(crate) fn walk_children<'a, J: Json>(
    schema: &ObjectOf<'a, J>,
    draft: Draft,
    children: fn(&str) -> Children,
    f: &mut impl FnMut(&str, Option<JsonPointerSegment<'_>>, NodeOf<'a, J>, Draft) -> Result<(), Error>,
) -> Result<(), Error> {
    for (key, value) in schema.members() {
        let key = key.as_ref();
        let mut kind = children(key);
        if matches!(kind, Children::ArrayOrSingle | Children::SingleIfObject) {
            kind = kind.of(value.json_type());
        }
        match kind {
            Children::None => {}
            Children::Single => f(key, None, value, draft)?,
            Children::Array => {
                if let Some(items) = value.as_array() {
                    for (index, item) in items.elements().enumerate() {
                        f(key, Some(index.into()), item, draft)?;
                    }
                }
            }
            Children::Object => {
                if let Some(members) = value.as_object() {
                    for (member_key, member) in members.members() {
                        f(key, Some(member_key.as_ref().into()), member, draft)?;
                    }
                }
            }
            Children::ObjectOfObjects => {
                if let Some(members) = value.as_object() {
                    for (member_key, member) in members.members() {
                        if member.json_type() == JsonType::Object {
                            f(key, Some(member_key.as_ref().into()), member, draft)?;
                        }
                    }
                }
            }
            Children::ArrayOrSingle | Children::SingleIfObject => {
                unreachable!("resolved by the value type above")
            }
        }
    }
    Ok(())
}

/// What the crawl reads from one schema object.
pub(crate) struct ObjectAnalysis<'a> {
    pub(crate) id: Option<Cow<'a, str>>,
    pub(crate) has_anchor: bool,
    pub(crate) dollar_ref: Option<Cow<'a, str>>,
    pub(crate) meta_schema: Option<Cow<'a, str>>,
}

/// `analyze_object` implementation for drafts 2019-09 and 2020-12.
///
/// In these drafts anchors are a first-class `"$anchor"` keyword. Draft 2020-12 also has
/// `$dynamicAnchor`; pass `dynamic_anchor: true` for it.
pub(crate) fn analyze_object_modern<'a, J: Json>(
    schema: &ObjectOf<'a, J>,
    dynamic_anchor: bool,
) -> ObjectAnalysis<'a> {
    let probes = if dynamic_anchor { 5 } else { 4 };
    if schema.len() > probes * J::MEMBERS_PER_PROPERTY {
        let is_string = |name| schema.member(name).is_some_and(|value| value.is_string());
        return ObjectAnalysis {
            id: object_string_member::<J>(schema, "$id"),
            has_anchor: is_string("$anchor") || (dynamic_anchor && is_string("$dynamicAnchor")),
            dollar_ref: object_string_member::<J>(schema, "$ref"),
            meta_schema: object_string_member::<J>(schema, "$schema"),
        };
    }
    let mut id = None;
    let mut has_anchor = false;
    let mut dollar_ref = None;
    let mut meta_schema = None;

    for (key, value) in schema.members() {
        match key.as_ref() {
            "$id" => id = value.as_string(),
            "$anchor" => has_anchor |= value.is_string(),
            "$dynamicAnchor" if dynamic_anchor => has_anchor |= value.is_string(),
            "$ref" => dollar_ref = value.as_string(),
            "$schema" => meta_schema = value.as_string(),
            _ => {}
        }
    }

    ObjectAnalysis {
        id,
        has_anchor,
        dollar_ref,
        meta_schema,
    }
}

/// `analyze_object` implementation for drafts 4, 6, and 7.
///
/// In these drafts anchors are encoded as a bare-fragment ID (`"#name"`), the
/// ID key differs between draft 4 (`"id"`) and drafts 6/7 (`"$id"`), and
/// `$ref` suppresses the ID.
pub(crate) fn analyze_object_classic<'a, J: Json>(
    schema: &ObjectOf<'a, J>,
    id_key: &str,
) -> ObjectAnalysis<'a> {
    let mut raw_id = None;
    let mut dollar_ref = None;
    let mut meta_schema = None;

    if schema.len() > 3 * J::MEMBERS_PER_PROPERTY {
        raw_id = object_string_member::<J>(schema, id_key);
        dollar_ref = object_string_member::<J>(schema, "$ref");
        meta_schema = object_string_member::<J>(schema, "$schema");
    } else {
        for (key, value) in schema.members() {
            let k = key.as_ref();
            if k == id_key {
                raw_id = value.as_string();
            } else if k == "$ref" {
                dollar_ref = value.as_string();
            } else if k == "$schema" {
                meta_schema = value.as_string();
            }
        }
    }

    let has_anchor = raw_id.as_ref().is_some_and(|id| id.starts_with('#'));
    let id = match raw_id {
        Some(id) if !has_anchor && dollar_ref.is_none() => Some(id),
        _ => None,
    };

    ObjectAnalysis {
        id,
        has_anchor,
        dollar_ref,
        meta_schema,
    }
}
