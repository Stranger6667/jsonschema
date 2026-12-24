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

use serde_json::{Map, Value};

use crate::{draft::Draft, path::JsonPointerSegment, Error};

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
}

/// A conditional branch is ignored unless its schema also has an `if` keyword.
pub(crate) fn is_ignored_conditional_branch(schema: &Map<String, Value>, key: &str) -> bool {
    matches!(key, "then" | "else") && !schema.contains_key("if")
}

/// Call `f` for every subschema of `schema`, passing `draft` through unchanged.
#[inline]
pub(crate) fn walk_children<'a>(
    schema: &'a Map<String, Value>,
    draft: Draft,
    children: fn(&str, &Value) -> Children,
    f: &mut impl FnMut(&'a str, Option<JsonPointerSegment<'a>>, &'a Value, Draft) -> Result<(), Error>,
) -> Result<(), Error> {
    for (key, value) in schema {
        match children(key, value) {
            Children::None => {}
            Children::Single => f(key, None, value, draft)?,
            Children::Array => {
                if let Some(items) = value.as_array() {
                    for (index, item) in items.iter().enumerate() {
                        f(key, Some(index.into()), item, draft)?;
                    }
                }
            }
            Children::Object => {
                if let Some(members) = value.as_object() {
                    for (member_key, member) in members {
                        f(key, Some(member_key.as_str().into()), member, draft)?;
                    }
                }
            }
            Children::ObjectOfObjects => {
                if let Some(members) = value.as_object() {
                    for (member_key, member) in members {
                        if member.is_object() {
                            f(key, Some(member_key.as_str().into()), member, draft)?;
                        }
                    }
                }
            }
        }
    }
    Ok(())
}

/// What the crawl reads from one schema object.
pub(crate) struct ObjectAnalysis<'a> {
    pub(crate) id: Option<&'a str>,
    pub(crate) has_anchor: bool,
    pub(crate) dollar_ref: Option<&'a str>,
    pub(crate) dynamic_ref: Option<&'a str>,
    pub(crate) meta_schema: Option<&'a str>,
}

/// `analyze_object` implementation for drafts 2019-09 and 2020-12.
///
/// In these drafts anchors are a first-class `"$anchor"` keyword. Draft 2020-12 also has
/// `$dynamicAnchor` and `$dynamicRef`; pass `dynamic_keywords: true` for them.
pub(crate) fn analyze_object_modern(
    schema: &Map<String, Value>,
    dynamic_keywords: bool,
) -> ObjectAnalysis<'_> {
    let mut id = None;
    let mut has_anchor = false;
    let mut dollar_ref = None;
    let mut dynamic_ref = None;
    let mut meta_schema = None;

    for (key, value) in schema {
        match key.as_str() {
            "$id" => id = value.as_str(),
            "$anchor" => has_anchor |= value.as_str().is_some(),
            "$dynamicAnchor" if dynamic_keywords => has_anchor |= value.as_str().is_some(),
            "$ref" => dollar_ref = value.as_str(),
            "$dynamicRef" if dynamic_keywords => dynamic_ref = value.as_str(),
            "$schema" => meta_schema = value.as_str(),
            _ => {}
        }
    }

    ObjectAnalysis {
        id,
        has_anchor,
        dollar_ref,
        dynamic_ref,
        meta_schema,
    }
}

/// `analyze_object` implementation for drafts 4, 6, and 7.
///
/// In these drafts anchors are encoded as the fragment of an ID (`"#name"`), the
/// ID key differs between draft 4 (`"id"`) and drafts 6/7 (`"$id"`), and
/// `$ref` suppresses the ID.
pub(crate) fn analyze_object_classic<'a>(
    schema: &'a Map<String, Value>,
    id_key: &str,
) -> ObjectAnalysis<'a> {
    let mut raw_id = None;
    let mut dollar_ref = None;
    let mut meta_schema = None;

    for (key, value) in schema {
        let k = key.as_str();
        if k == id_key {
            raw_id = value.as_str();
        } else if k == "$ref" {
            dollar_ref = value.as_str();
        } else if k == "$schema" {
            meta_schema = value.as_str();
        }
    }

    let (uri, anchor) = raw_id.map_or((None, None), ids::split_legacy);
    let id = uri.filter(|_| dollar_ref.is_none());
    // A `$ref` overrides the URI the anchor would belong to
    let has_anchor = anchor.is_some() && (uri.is_none() || dollar_ref.is_none());

    ObjectAnalysis {
        id,
        has_anchor,
        dollar_ref,
        dynamic_ref: None,
        meta_schema,
    }
}
