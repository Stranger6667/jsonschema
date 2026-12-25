//! Whether two documents under one URI make a difference to a reference that names it.
use serde_json::{Map, Number, Value};

use crate::{spec::Children, Draft, ResourceRef};

/// Whether two documents with one base URI accept the same values because they differ only in how
/// they are written: in the `$id`, in the form of a number, or in what describes a schema.
///
/// Iterative, as documents can be nested too deeply for `==`.
pub(super) fn are_equivalent(left: ResourceRef<'_>, right: ResourceRef<'_>) -> bool {
    let draft = left.draft();
    if draft != right.draft() || !has_same_anchors(draft, left.contents(), right.contents()) {
        return false;
    }
    if std::ptr::eq(left.contents(), right.contents()) {
        return true;
    }
    let mut id_keyword = Some(draft.id_keyword());
    let mut pending = vec![(left.contents(), right.contents(), draft, Children::Single)];
    while let Some((left, right, draft, holds)) = pending.pop() {
        // Only the `$id` of the document is known to lead to the same URI
        let ignored_id = id_keyword.take();
        match (left, right) {
            (Value::Object(left), Value::Object(right)) => {
                let is_schema = holds == Children::Single;
                let decides = |(key, value): &(&String, &Value)| {
                    Some(key.as_str()) != ignored_id && !(is_schema && is_description(key, value))
                };
                if count(left, decides) != count(right, decides) {
                    return false;
                }
                for (key, value) in left.iter().filter(decides) {
                    let Some(other) = right.get(key) else {
                        return false;
                    };
                    let holds = match holds {
                        Children::Single => draft.children(key, value),
                        Children::Object => Children::Single,
                        Children::ObjectOfObjects if value.is_object() => Children::Single,
                        _ => Children::None,
                    };
                    let draft = if holds == Children::Single {
                        draft.detect(value)
                    } else {
                        draft
                    };
                    pending.push((value, other, draft, holds));
                }
            }
            (Value::Array(left), Value::Array(right)) => {
                if left.len() != right.len() {
                    return false;
                }
                pending.extend(left.iter().zip(right).map(|(left, right)| {
                    if holds == Children::Array {
                        (left, right, draft.detect(left), Children::Single)
                    } else {
                        (left, right, draft, Children::None)
                    }
                }));
            }
            (Value::Number(left), Value::Number(right)) => {
                if !are_equal_numbers(left, right) {
                    return false;
                }
            }
            (left, right) => {
                if left != right {
                    return false;
                }
            }
        }
    }
    true
}

/// An `$id` may hold an anchor before Draft 2019-09.
fn has_same_anchors(draft: Draft, left: &Value, right: &Value) -> bool {
    draft
        .anchors(left)
        .map(|anchor| anchor.name())
        .eq(draft.anchors(right).map(|anchor| anchor.name()))
}

/// Whether `key` only describes the schema it is in. No reference leads to its value, as a string
/// is not a schema.
fn is_description(key: &str, value: &Value) -> bool {
    matches!(key, "title" | "description" | "$comment") && value.is_string()
}

fn count(object: &Map<String, Value>, decides: impl FnMut(&(&String, &Value)) -> bool) -> usize {
    object.iter().filter(decides).count()
}

/// Whether two numbers are equal, one of which may have a zero fraction.
fn are_equal_numbers(left: &Number, right: &Number) -> bool {
    left == right
        || without_zero_fraction(&left.to_string()) == without_zero_fraction(&right.to_string())
}

fn without_zero_fraction(number: &str) -> &str {
    match number.split_once('.') {
        Some((integer, fraction)) if fraction.bytes().all(|digit| digit == b'0') => integer,
        _ => number,
    }
}
