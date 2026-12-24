//! Extracting schema ID.
use serde_json::Value;

pub(crate) fn dollar_id(contents: &Value) -> Option<&str> {
    contents
        .as_object()
        .and_then(|obj| obj.get("$id"))
        .and_then(|id| id.as_str())
}

pub(crate) fn legacy_dollar_id(contents: &Value) -> Option<&str> {
    legacy(contents, "$id")
}

pub(crate) fn legacy_id(contents: &Value) -> Option<&str> {
    legacy(contents, "id")
}

/// Splits an identifier before Draft 2019-09 into the URI of the schema and its anchor there.
pub(crate) fn split_legacy(id: &str) -> (Option<&str>, Option<&str>) {
    match id.split_once('#') {
        Some(("", anchor)) => (None, Some(anchor)),
        Some((uri, "")) => (Some(uri), None),
        Some((uri, anchor)) => (Some(uri), Some(anchor)),
        None => (Some(id), None),
    }
}

/// The URI in the identifier under `keyword`, which a sibling `$ref` overrides.
fn legacy<'a>(contents: &'a Value, keyword: &str) -> Option<&'a str> {
    let object = contents.as_object()?;
    // Most objects have no identifier, which one lookup tells.
    let id = object.get(keyword)?;
    if object.contains_key("$ref") {
        return None;
    }
    split_legacy(id.as_str()?).0
}
