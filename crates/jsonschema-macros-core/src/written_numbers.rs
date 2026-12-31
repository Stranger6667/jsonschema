//! Digits of schema numbers that `f64` does not hold.

use std::{borrow::Cow, collections::HashMap, ops::Range};

use jsonschema_value::numeric;
use serde_json::{Number, Value};

/// The digits of the numbers that print differently once `f64` holds them.
///
/// The application can keep the digits of its numbers when the macro does not: Cargo selects the
/// features of their `serde_json` separately. A float of its own stands for each such number in the
/// parsed documents, so parts of a schema can be copied and compared.
#[derive(Default)]
pub(crate) struct WrittenNumbers {
    /// By the bits of a float: the digits of the number it stands for, `None` for its own number.
    /// Empty when `f64` holds every number.
    floats: HashMap<u64, Option<String>>,
}

impl WrittenNumbers {
    /// Collects the numbers of `documents`, which are valid JSON.
    pub(crate) fn new<'a>(documents: impl Iterator<Item = &'a str>) -> Self {
        let mut numbers = Self::default();
        if cfg!(feature = "arbitrary-precision") {
            return numbers;
        }
        let (held, rounded): (Vec<_>, Vec<_>) = documents
            .flat_map(|document| number_literals(document).map(|range| &document[range]))
            .filter(|literal| !is_integer_type(literal))
            .filter_map(|literal| Some((literal, nearest_float(literal)?)))
            .partition(|(literal, float)| {
                numeric::compare_literals(&format!("{float:e}"), literal).is_eq()
            });
        if rounded.is_empty() {
            return numbers;
        }
        numbers.floats = held
            .into_iter()
            .map(|(_, float)| (float.to_bits(), None))
            .collect();
        for (literal, float) in rounded {
            if numbers.stand_in(literal).is_none() {
                let vacant = candidates(float)
                    .find(|bits| !numbers.floats.contains_key(bits))
                    .expect("documents have fewer numbers than `f64`");
                numbers.floats.insert(vacant, Some(literal.to_string()));
            }
        }
        numbers
    }

    /// `document` with the floats that stand for its numbers.
    pub(crate) fn replace_in<'a>(&self, document: &'a str) -> Cow<'a, str> {
        if self.floats.is_empty() {
            return Cow::Borrowed(document);
        }
        Cow::Owned(replace_numbers(document, |literal| {
            self.stand_in(literal)
                .filter(|_| !is_integer_type(literal))
                .map(|float| format!("{float:e}"))
        }))
    }

    fn stand_in(&self, literal: &str) -> Option<f64> {
        candidates(nearest_float(literal)?)
            .map_while(|bits| Some((bits, self.floats.get(&bits)?)))
            .find(|(_, digits)| {
                digits
                    .as_ref()
                    .is_some_and(|digits| numeric::compare_literals(digits, literal).is_eq())
            })
            .map(|(bits, _)| f64::from_bits(bits))
    }

    /// The digits of `number`, if `f64` does not hold it.
    pub(crate) fn digits(&self, number: &Number) -> Option<&str> {
        if self.floats.is_empty() || number.is_u64() || number.is_i64() {
            return None;
        }
        self.floats.get(&number.as_f64()?.to_bits())?.as_deref()
    }

    /// The float nearest to `number`.
    pub(crate) fn float(&self, number: &Number) -> Option<f64> {
        match self.digits(number) {
            Some(digits) => nearest_float(digits),
            None => number.as_f64(),
        }
    }

    /// The digits that the schema has for `number`, or others that write the same number.
    pub(crate) fn text(&self, number: &Number) -> String {
        self.digits(number)
            .map_or_else(|| number.to_string(), str::to_string)
    }

    /// `value` as JSON, its numbers as the schema has them.
    pub(crate) fn to_json(&self, value: &Value) -> String {
        let json = value.to_string();
        if self.floats.is_empty() {
            return json;
        }
        replace_numbers(&json, |literal| {
            let float = nearest_float(literal).filter(|_| !is_integer_type(literal))?;
            self.floats.get(&float.to_bits())?.clone()
        })
    }
}

/// `document` with the text that `replacement` has for its numbers.
fn replace_numbers(document: &str, replacement: impl Fn(&str) -> Option<String>) -> String {
    let mut replaced = String::with_capacity(document.len());
    let mut copied = 0;
    for range in number_literals(document) {
        if let Some(number) = replacement(&document[range.clone()]) {
            replaced.push_str(&document[copied..range.start]);
            replaced.push_str(&number);
            copied = range.end;
        }
    }
    replaced.push_str(&document[copied..]);
    replaced
}

/// `None` past `f64`.
fn nearest_float(literal: &str) -> Option<f64> {
    literal.parse().ok().filter(|float: &f64| float.is_finite())
}

/// Floats to stand for a number that rounds to `float`, the nearest first.
fn candidates(float: f64) -> impl Iterator<Item = u64> {
    let bits = float.to_bits();
    (0..)
        .flat_map(move |distance| [bits.wrapping_add(distance), bits.wrapping_sub(distance)])
        .filter(|bits| f64::from_bits(*bits).is_finite())
}

/// Whether the parsed number is a `u64` or an `i64`.
fn is_integer_type(literal: &str) -> bool {
    // `serde_json` holds `-0` as a float.
    serde_json::from_str(literal).is_ok_and(|number: Number| number.is_u64() || number.is_i64())
}

/// Where the numbers of `document`, which is valid JSON, are.
fn number_literals(document: &str) -> impl Iterator<Item = Range<usize>> + '_ {
    let bytes = document.as_bytes();
    let mut at = 0;
    std::iter::from_fn(move || {
        while let Some(byte) = bytes.get(at) {
            let start = at;
            at += 1;
            match byte {
                b'"' => {
                    while bytes[at] != b'"' {
                        at += if bytes[at] == b'\\' { 2 } else { 1 };
                    }
                    at += 1;
                }
                b'-' | b'0'..=b'9' => {
                    at += bytes[at..]
                        .iter()
                        .take_while(|byte| {
                            matches!(byte, b'0'..=b'9' | b'.' | b'e' | b'E' | b'+' | b'-')
                        })
                        .count();
                    return Some(start..at);
                }
                _ => {}
            }
        }
        None
    })
}
