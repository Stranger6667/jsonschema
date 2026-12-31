use crate::{
    cmp,
    decimal::{hash_short, Decimal},
    JsonNumber,
};
use ahash::{AHashSet, AHasher};
use serde_json::{map, Map, Number, Value};
use std::{
    borrow::Borrow,
    hash::{Hash, Hasher},
    slice,
};

// Based on implementation proposed by Sven Marnach:
// https://stackoverflow.com/questions/60882381/what-is-the-fastest-correct-way-to-detect-that-there-are-no-duplicates-in-a-json
pub(crate) struct HashedValue<'a>(&'a Value);

impl PartialEq for HashedValue<'_> {
    fn eq(&self, other: &Self) -> bool {
        cmp::equal(self.0, other.0)
    }
}

impl Eq for HashedValue<'_> {}

impl Hash for HashedValue<'_> {
    fn hash<H: Hasher>(&self, state: &mut H) {
        hash_nested(self.0, state, 0);
    }
}

fn hash_nested<H: Hasher>(value: &Value, state: &mut H, depth: u32) {
    match value {
        Value::Null => state.write_u32(3_221_225_473), // chosen randomly
        Value::Bool(item) => item.hash(state),
        Value::Number(item) => hash_number(item, state),
        Value::String(item) => item.hash(state),
        Value::Array(items) => {
            if depth == cmp::RECURSION_DEPTH {
                state.write_u64(hash_on_heap(Hashing::items(items)));
            } else {
                for item in items {
                    hash_nested(item, state, depth + 1);
                }
            }
        }
        Value::Object(members) => {
            if depth == cmp::RECURSION_DEPTH {
                state.write_u64(hash_on_heap(Hashing::members(members)));
            } else {
                let mut hash = 0;
                for (key, value) in members {
                    // We have no way of building a new hasher of type `H`, so we
                    // hardcode using the default hasher of a hash map.
                    let mut item_hasher = AHasher::default();
                    key.hash(&mut item_hasher);
                    hash_nested(value, &mut item_hasher, depth + 1);
                    hash ^= item_hasher.finish();
                }
                state.write_u64(hash);
            }
        }
    }
}

/// Normal floats tell apart all numbers of up to this many significant digits.
const F64_DIGITS: usize = 15;
/// The first integer with more digits than that.
const F64_DIGITS_END: u64 = 1_000_000_000_000_000;

fn normal_f64(text: &str) -> Option<f64> {
    text.parse().ok().filter(|float: &f64| float.is_normal())
}

pub(crate) fn hash_number<H: Hasher>(number: &Number, state: &mut H) {
    if let Some(text) = number.written_digits() {
        if text.len() > F64_DIGITS {
            hash_long_number(number, &text, state);
        } else if let Some(float) = normal_f64(&text) {
            float.to_bits().hash(state);
        } else {
            Decimal::parse(&text).hash(state);
        }
    } else {
        let float = number
            .as_f64()
            .expect("a number without text is held as a float");
        number_bits(float).hash(state);
    }
}

// Many numbers with more digits can share one `f64`. Equal numbers have the same count of digits,
// so `1` and `1.00000000000000000` hash alike.
#[inline(never)]
fn hash_long_number<H: Hasher>(number: &Number, text: &str, state: &mut H) {
    // An integer has its digits without another walk over the text.
    let integer = number
        .as_i64()
        .map(|integer| (integer.unsigned_abs(), integer < 0))
        .or_else(|| number.as_u64().map(|integer| (integer, false)));
    if let Some((mut digits, negative)) = integer.filter(|(digits, _)| *digits >= F64_DIGITS_END) {
        let mut exponent = 0;
        while digits % 10 == 0 {
            digits /= 10;
            exponent += 1;
        }
        if digits >= F64_DIGITS_END {
            return hash_short(digits, exponent, negative, state);
        }
    }
    let decimal = Decimal::parse(text);
    if decimal.count() <= F64_DIGITS {
        if let Some(float) = normal_f64(text) {
            return float.to_bits().hash(state);
        }
    }
    decimal.hash(state);
}

/// A container being hashed, with the members still to visit.
enum Hashing<'a> {
    Items(slice::Iter<'a, Value>, AHasher),
    /// Member hashes combine with `^`, so key order does not matter.
    Members {
        members: map::Iter<'a>,
        combined: u64,
        /// Hasher of the member whose value is the container being hashed next.
        member: Option<AHasher>,
    },
}

impl<'a> Hashing<'a> {
    fn items(items: &'a [Value]) -> Self {
        Hashing::Items(items.iter(), AHasher::default())
    }

    fn members(members: &'a Map<String, Value>) -> Self {
        Hashing::Members {
            members: members.iter(),
            combined: 0,
            member: None,
        }
    }

    fn container(value: &'a Value) -> Option<Self> {
        match value {
            Value::Array(items) => Some(Hashing::items(items)),
            Value::Object(members) => Some(Hashing::members(members)),
            _ => None,
        }
    }
}

// One entry per open container, so memory grows with nesting and the call stack does not.
#[cold]
#[inline(never)]
fn hash_on_heap(container: Hashing<'_>) -> u64 {
    let mut open = vec![container];
    loop {
        let nested = match open.last_mut().expect("an open container") {
            Hashing::Items(items, hasher) => items.next().map(|item| {
                let nested = Hashing::container(item);
                if nested.is_none() {
                    hash_nested(item, hasher, 0);
                }
                nested
            }),
            Hashing::Members {
                members,
                combined,
                member,
            } => members.next().map(|(key, value)| {
                let mut hasher = AHasher::default();
                key.hash(&mut hasher);
                let nested = Hashing::container(value);
                if nested.is_some() {
                    *member = Some(hasher);
                } else {
                    hash_nested(value, &mut hasher, 0);
                    *combined ^= hasher.finish();
                }
                nested
            }),
        };
        match nested {
            Some(Some(container)) => open.push(container),
            Some(None) => {}
            None => {
                let finished = match open.pop().expect("an open container") {
                    Hashing::Items(_, hasher) => hasher.finish(),
                    Hashing::Members { combined, .. } => combined,
                };
                match open.last_mut() {
                    None => return finished,
                    Some(Hashing::Items(_, hasher)) => hasher.write_u64(finished),
                    Some(Hashing::Members {
                        combined, member, ..
                    }) => {
                        let mut hasher = member.take().expect("a member being hashed");
                        hasher.write_u64(finished);
                        *combined ^= hasher.finish();
                    }
                }
            }
        }
    }
}

// `0` and `-0.0` are equal numbers, so they must hash alike.
fn number_bits(number: f64) -> u64 {
    if number == 0.0 {
        0
    } else {
        number.to_bits()
    }
}

// Empirically calculated threshold after which the validator resorts to hashing.
// Calculated for an array of mixed types, large homogeneous arrays of primitive values might be
// processed faster with different thresholds, but this one gives a good baseline for the common
// case.
pub(crate) const ITEMS_SIZE_THRESHOLD: usize = 15;

// Generic over `Borrow<Value>` so both borrowed `serde_json` slices and the `Cow<Value>` handles
// materialized from other representations run the same duplicate-detection algorithm.
#[inline]
#[must_use]
pub fn is_unique<T: Borrow<Value>>(items: &[T]) -> bool {
    let size = items.len();
    if size <= 1 {
        // Empty arrays and one-element arrays always contain unique elements
        true
    } else if let [first, second] = items {
        !cmp::equal(first.borrow(), second.borrow())
    } else if let [first, second, third] = items {
        !cmp::equal(first.borrow(), second.borrow())
            && !cmp::equal(first.borrow(), third.borrow())
            && !cmp::equal(second.borrow(), third.borrow())
    } else if size <= ITEMS_SIZE_THRESHOLD {
        // If the array size is small enough we can compare all elements pairwise, which will
        // be faster than calculating hashes for each element, even if the algorithm is O(N^2)
        let mut idx = 0_usize;
        while idx < items.len() {
            let mut inner_idx = idx + 1;
            while inner_idx < items.len() {
                if cmp::equal(items[idx].borrow(), items[inner_idx].borrow()) {
                    return false;
                }
                inner_idx += 1;
            }
            idx += 1;
        }
        true
    } else {
        let mut seen = AHashSet::with_capacity(size);
        items
            .iter()
            .map(|item| HashedValue(item.borrow()))
            .all(move |x| seen.insert(x))
    }
}

#[cfg(test)]
mod tests {
    use super::{is_unique, ITEMS_SIZE_THRESHOLD};
    use serde_json::{json, Value};
    use test_case::test_case;

    #[test_case(&[] => true; "empty array")]
    #[test_case(&[json!(1)] => true; "one element array")]
    #[test_case(&[json!(1), json!(2)] => true; "two unique elements")]
    #[test_case(&[json!(1), json!(1)] => false; "two non-unique elements")]
    #[test_case(&[json!(1), json!(2), json!(3)] => true; "three unique elements")]
    #[test_case(&[json!(1), json!(2), json!(1)] => false; "three non-unique elements")]
    #[test_case(&[json!(1), json!(2), json!(3), json!(4), json!(5), json!(6), json!(7), json!(8), json!(9), json!(10), json!(11), json!(12), json!(13), json!(14), json!(15), json!(1.0)] => false; "positive numbers with fractions")]
    #[test_case(&[json!(-1), json!(-2), json!(-3), json!(-4), json!(-5), json!(-6), json!(-7), json!(-8), json!(-9), json!(-10), json!(-11), json!(-12), json!(-13), json!(-14), json!(-15), json!(-1.0)] => false; "negative numbers with fractions")]
    #[test_case(&[json!(1), json!("string"), json!(true), json!(null), json!({"key": "value"}), json!([1, 2, 3])] => true; "mixed types")]
    #[test_case(&[json!({"a": 1, "b": 1}), json!({"a": 1, "b": 2}), json!({"a": 1, "b": 3})] => true; "complex objects unique")]
    #[test_case(&[json!({"a": 1, "b": 2}), json!({"b": 2, "a": 1}), json!({"a": 1, "b": 2})] => false; "complex objects non-unique")]
    #[test_case(&[json!(0), json!(1), json!(2), json!(-0.0)] => false; "zero and negative zero")]
    #[test_case(&[json!(0), json!(1), json!(2), json!(3), json!(4), json!(5), json!(6), json!(7), json!(8), json!(9), json!(10), json!(11), json!(12), json!(13), json!(14), json!(15), json!(-0.0)] => false; "zero and negative zero beyond the pairwise threshold")]
    #[test_case(&[json!({"a": 0}), json!({"a": 1}), json!({"a": 2}), json!({"a": 3}), json!({"a": 4}), json!({"a": 5}), json!({"a": 6}), json!({"a": 7}), json!({"a": 8}), json!({"a": 9}), json!({"a": 10}), json!({"a": 11}), json!({"a": 12}), json!({"a": 13}), json!({"a": 14}), json!({"a": 15}), json!({"a": -0.0})] => false; "zero and negative zero inside objects beyond the pairwise threshold")]
    fn test_is_unique(items: &[Value]) -> bool {
        is_unique(items)
    }

    #[cfg(feature = "arbitrary-precision")]
    #[test_case("1e400", "10e399" => false; "one value written two ways")]
    #[test_case("77", "77.0000000000000000" => false; "few digits and a long text")]
    #[test_case("1000000000000000", "1e15" => false; "integer past fifteen digits that ends in zeros")]
    #[test_case("12345678901234567800", "123456789012345678e2" => false; "integer past fifteen digits")]
    #[test_case("-1234567890123456789", "-1234567890123456789.0" => false; "negative integer past fifteen digits")]
    #[test_case("123456789012345678901234567890", "12345678901234567890123456789e1" => false; "more digits than an integer type holds")]
    #[test_case("1e400", "2e400" => true; "different values")]
    #[test_case("1e99999999999999999999", "0.1e100000000000000000000" => false; "one value with an exponent past i64")]
    fn numbers_past_f64_beyond_the_pairwise_threshold(first: &str, second: &str) -> bool {
        let mut items: Vec<Value> = (0..=ITEMS_SIZE_THRESHOLD).map(|i| json!(i)).collect();
        items.extend(
            [first, second].map(|text| Value::Number(text.parse().expect("a JSON number"))),
        );
        is_unique(&items)
    }

    #[test_case(ITEMS_SIZE_THRESHOLD => true; "small array unique")]
    #[test_case(ITEMS_SIZE_THRESHOLD + 1 => true; "large array unique")]
    fn test_unique_arrays(size: usize) -> bool {
        let arr = (1..=size).map(|i| json!(i)).collect::<Vec<_>>();
        is_unique(&arr)
    }

    #[test_case(ITEMS_SIZE_THRESHOLD => false; "small array non-unique")]
    #[test_case(ITEMS_SIZE_THRESHOLD + 1 => false; "large array non-unique")]
    fn test_non_unique_arrays(size: usize) -> bool {
        let mut arr = (1..=size).map(|i| json!(i)).collect::<Vec<_>>();
        arr[size - 1] = json!(1);
        is_unique(&arr)
    }
}
