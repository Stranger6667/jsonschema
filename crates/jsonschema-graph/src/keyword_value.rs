//! The values a keyword takes. A subschema behind a `$ref` is not always checked against the
//! meta-schema, so its keywords reject anything else themselves.
use jsonschema_value::{
    numeric,
    types::{number_is_integer, JsonType, JsonTypeSet},
    JsonNumber,
};
use referencing::Draft;
use serde_json::{Map, Number, Value};

/// Why a keyword does not take a value.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum InvalidKeywordValue<'a> {
    Type {
        value: &'a Value,
        expected: JsonTypeSet,
    },
    /// A string that names no type, as `type` or its only item.
    UnknownTypeName(&'a Value),
    /// The same among several items.
    UnknownListedTypeName(&'a Value),
    EmptyArray(&'a Value),
    BelowZero(&'a Value),
    ZeroOrBelow(&'a Value),
}

fn wrong_type(value: &Value, expected: impl Into<JsonTypeSet>) -> InvalidKeywordValue<'_> {
    InvalidKeywordValue::Type {
        value,
        expected: expected.into(),
    }
}

/// # Errors
///
/// `value` is not an array, or is empty where `keyword` needs an item.
pub fn array<'a>(
    keyword: &str,
    value: &'a Value,
) -> Result<&'a Vec<Value>, InvalidKeywordValue<'a>> {
    let Value::Array(items) = value else {
        return Err(wrong_type(value, JsonType::Array));
    };
    if items.is_empty() && matches!(keyword, "allOf" | "anyOf" | "oneOf") {
        return Err(InvalidKeywordValue::EmptyArray(value));
    }
    Ok(items)
}

/// # Errors
///
/// `value` is not an object.
pub fn object(value: &Value) -> Result<&Map<String, Value>, InvalidKeywordValue<'_>> {
    value
        .as_object()
        .ok_or_else(|| wrong_type(value, JsonType::Object))
}

/// # Errors
///
/// `value` is not a string.
pub fn string(value: &Value) -> Result<&String, InvalidKeywordValue<'_>> {
    match value {
        Value::String(string) => Ok(string),
        _ => Err(wrong_type(value, JsonType::String)),
    }
}

/// # Errors
///
/// `value` is not a boolean.
pub fn boolean(value: &Value) -> Result<bool, InvalidKeywordValue<'_>> {
    value
        .as_bool()
        .ok_or_else(|| wrong_type(value, JsonType::Boolean))
}

/// # Errors
///
/// `value` is not a number, or is one `keyword` cannot divide by.
pub fn number<'a>(keyword: &str, value: &'a Value) -> Result<&'a Number, InvalidKeywordValue<'a>> {
    let Value::Number(number) = value else {
        return Err(wrong_type(value, JsonType::Number));
    };
    if keyword == "multipleOf" && numeric::le(number, 0_u64) {
        return Err(InvalidKeywordValue::ZeroOrBelow(value));
    }
    Ok(number)
}

/// The names in `required`, or in one entry of `dependencies` or `dependentRequired`.
///
/// # Errors
///
/// `value` is not an array of strings.
pub fn property_names(value: &Value) -> Result<Vec<&str>, InvalidKeywordValue<'_>> {
    let Value::Array(names) = value else {
        return Err(wrong_type(value, JsonType::Array));
    };
    names
        .iter()
        .map(|name| string(name).map(String::as_str))
        .collect()
}

/// The types in `type`.
///
/// # Errors
///
/// `value` is neither the name of a type nor a non-empty array of them.
pub fn types(value: &Value) -> Result<JsonTypeSet, InvalidKeywordValue<'_>> {
    fn named(name: &Value) -> Result<JsonType, InvalidKeywordValue<'_>> {
        string(name)?
            .parse()
            .map_err(|()| InvalidKeywordValue::UnknownTypeName(name))
    }
    match value {
        Value::String(_) => named(value).map(JsonTypeSet::from),
        Value::Array(names) if names.is_empty() => Err(InvalidKeywordValue::EmptyArray(value)),
        Value::Array(names) => names.iter().try_fold(JsonTypeSet::empty(), |types, name| {
            named(name)
                .map(|ty| types.insert(ty))
                .map_err(|error| match error {
                    InvalidKeywordValue::UnknownTypeName(name) if names.len() > 1 => {
                        InvalidKeywordValue::UnknownListedTypeName(name)
                    }
                    error => error,
                })
        }),
        _ => Err(wrong_type(value, JsonType::String | JsonType::Array)),
    }
}

/// A bound on the size of a collection or a string.
///
/// No size reaches `u64::MAX`, so a larger bound reads as that and still accepts or rejects the
/// same values.
///
/// # Errors
///
/// `value` is not a non-negative integer. Draft 4 reads `2.0` as a non-integer.
pub fn size(draft: Draft, value: &Value) -> Result<u64, InvalidKeywordValue<'_>> {
    let Value::Number(number) = value else {
        return Err(wrong_type(value, JsonType::Integer));
    };
    let literal = draft == Draft::Draft4;
    if let Some(size) = numeric::size_limit(number, literal) {
        return Ok(size);
    }
    let is_integer = if literal {
        number.is_written_as_integer()
    } else {
        number_is_integer(number)
    };
    Err(if is_integer {
        InvalidKeywordValue::BelowZero(value)
    } else {
        wrong_type(value, JsonType::Integer)
    })
}
