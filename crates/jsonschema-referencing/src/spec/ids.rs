//! Extracting schema ID.
use std::borrow::Cow;

use jsonschema_value::{Json, Node, Object};

use crate::node::{string_member, NodeOf};

pub(crate) fn dollar_id<'a, J: Json>(contents: &NodeOf<'a, J>) -> Option<Cow<'a, str>> {
    string_member::<J>(contents, "$id")
}

pub(crate) fn legacy_dollar_id<'a, J: Json>(contents: &NodeOf<'a, J>) -> Option<Cow<'a, str>> {
    legacy::<J>(contents, "$id")
}

pub(crate) fn legacy_id<'a, J: Json>(contents: &NodeOf<'a, J>) -> Option<Cow<'a, str>> {
    legacy::<J>(contents, "id")
}

/// The identifier under `keyword`, which a sibling `$ref` overrides.
fn legacy<'a, J: Json>(contents: &NodeOf<'a, J>, keyword: &str) -> Option<Cow<'a, str>> {
    let object = contents.as_object()?;
    // Most objects have no identifier, which one lookup tells.
    let id = object.member(keyword)?;
    if object.member("$ref").is_some() {
        return None;
    }
    id.as_string().filter(|id| !id.starts_with('#'))
}
