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

/// The identifier under `keyword`, which a sibling `$ref` overrides.
fn legacy<'a>(contents: &'a Value, keyword: &str) -> Option<&'a str> {
    let object = contents.as_object()?;
    // Most objects have no identifier, which one lookup tells.
    let id = object.get(keyword)?;
    if object.contains_key("$ref") {
        return None;
    }
    id.as_str().filter(|id| !id.starts_with('#'))
}
