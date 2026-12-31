//! The values a keyword takes. A subschema behind a `$ref` is not always checked against the
//! meta-schema, so its keywords reject anything else themselves.
use jsonschema_value::types::{JsonType, JsonTypeSet};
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
    if keyword == "multipleOf" && !is_positive(number) {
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
    const U64_UPPER_EXCLUSIVE_F64: f64 = 18_446_744_073_709_551_616.0;

    if let Some(size) = value.as_u64() {
        return Ok(size);
    }
    let Value::Number(number) = value else {
        return Err(wrong_type(value, JsonType::Integer));
    };
    match number.as_i64() {
        // Written as `-0`.
        Some(0) => return Ok(0),
        Some(_) => return Err(InvalidKeywordValue::BelowZero(value)),
        None => {}
    }
    let literal = number.to_string();
    if literal.bytes().all(|byte| byte.is_ascii_digit()) {
        return Ok(u64::MAX);
    }
    // Every `f64` this large is an integer.
    let past_u64 = number
        .as_f64()
        .is_some_and(|size| size >= U64_UPPER_EXCLUSIVE_F64);
    if draft == Draft::Draft4 {
        // Without `arbitrary-precision` the written form is lost.
        return if past_u64 && !cfg!(feature = "arbitrary-precision") {
            Ok(u64::MAX)
        } else {
            Err(wrong_type(value, JsonType::Integer))
        };
    }
    if let Some(size) = whole_number(&literal) {
        Ok(size)
    } else if past_u64 {
        Ok(u64::MAX)
    } else if number
        .as_f64()
        .is_some_and(|size| size < 0.0 && size.fract() == 0.0)
    {
        Err(InvalidKeywordValue::BelowZero(value))
    } else {
        Err(wrong_type(value, JsonType::Integer))
    }
}

/// The non-negative integer written in `literal`, such as `2.0` or `1e2`, when it fits `u64`.
fn whole_number(literal: &str) -> Option<u64> {
    let (is_negative, literal) = match literal.strip_prefix('-') {
        Some(rest) => (true, rest),
        None => (false, literal),
    };
    let (mantissa, exponent) = match literal.split_once(['e', 'E']) {
        Some((mantissa, exponent)) => (mantissa, exponent.parse::<i32>().ok()?),
        None => (literal, 0),
    };
    let (integer, fraction) = mantissa.split_once('.').unwrap_or((mantissa, ""));
    let digits = [integer, fraction].concat();
    let digits = digits.trim_start_matches('0');
    if digits.is_empty() {
        return Some(0);
    }
    if is_negative {
        return None;
    }
    let digits = digits.parse::<u128>().ok()?;
    let scale = i32::try_from(fraction.len()).ok()?.checked_sub(exponent)?;
    let power = 10_u128.checked_pow(scale.unsigned_abs())?;
    let value = if scale <= 0 {
        digits.checked_mul(power)?
    } else if digits % power == 0 {
        digits / power
    } else {
        return None;
    };
    u64::try_from(value).ok()
}

fn is_positive(number: &Number) -> bool {
    if let Some(unsigned) = number.as_u64() {
        return unsigned > 0;
    }
    if number.is_i64() {
        return false;
    }
    // The written digits, not `as_f64`: a tiny positive number reads as `0.0` there.
    let literal = number.to_string();
    !literal.starts_with('-')
        && literal
            .split(['e', 'E'])
            .next()
            .is_some_and(|mantissa| mantissa.bytes().any(|byte| matches!(byte, b'1'..=b'9')))
}
