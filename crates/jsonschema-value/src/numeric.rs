#![allow(
    clippy::cast_possible_truncation,
    clippy::cast_possible_wrap,
    clippy::cast_sign_loss,
    clippy::cast_precision_loss,
    clippy::float_cmp,
    clippy::must_use_candidate
)]

use std::{borrow::Cow, cmp::Ordering};

use num_traits::ToPrimitive;

pub use crate::{decimal::compare as compare_literals, divisor::Divisor};
use crate::{
    decimal::{self, Decimal},
    divisor::whole_divides_float,
    num_cmp::{NumCmp, TWO_POW_63, TWO_POW_64},
    JsonNumber,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum BoundOp {
    Lt,
    Lte,
    Gt,
    Gte,
}

impl BoundOp {
    fn accepts(self, ordering: Ordering) -> bool {
        match self {
            Self::Lt => ordering.is_lt(),
            Self::Lte => ordering.is_le(),
            Self::Gt => ordering.is_gt(),
            Self::Gte => ordering.is_ge(),
        }
    }
}

/// A number in a schema that instances are compared with.
pub trait Limit {
    fn accepts<N: JsonNumber>(&self, op: BoundOp, value: &N) -> bool;
}

impl<T> Limit for T
where
    T: Copy + ToPrimitive,
    u64: NumCmp<T>,
    i64: NumCmp<T>,
    f64: NumCmp<T>,
{
    // Inlined, the match on a constant `op` leaves one comparison.
    #[allow(clippy::inline_always)]
    #[inline(always)]
    fn accepts<N: JsonNumber>(&self, op: BoundOp, value: &N) -> bool {
        match op {
            BoundOp::Lt => lt(value, *self),
            BoundOp::Lte => le(value, *self),
            BoundOp::Gt => gt(value, *self),
            BoundOp::Gte => ge(value, *self),
        }
    }
}

/// A limit that keeps the digits it is written with.
#[derive(Clone, Debug, PartialEq)]
pub struct WrittenLimit {
    text: Box<str>,
    /// Infinite past `f64`.
    rounded: f64,
}

impl WrittenLimit {
    /// `None` when `limit` is held as a float.
    pub fn new(limit: &serde_json::Number) -> Option<Self> {
        let text = limit.written_digits()?;
        Some(Self {
            rounded: rounded(limit),
            text: text.into(),
        })
    }
}

impl Limit for WrittenLimit {
    fn accepts<N: JsonNumber>(&self, op: BoundOp, value: &N) -> bool {
        let integer = value
            .as_u64()
            .map(|value| value as f64)
            .or_else(|| value.as_i64().map(|value| value as f64));
        // Rounding to `f64` keeps the order, so only an integer with the `f64` of the limit needs
        // its digits.
        let ordering = integer
            .and_then(|value| value.partial_cmp(&self.rounded))
            .filter(|ordering| ordering.is_ne())
            .unwrap_or_else(|| compare_to_text(value, &self.text));
        op.accepts(ordering)
    }
}

/// The nearest `f64`, or the infinity of the number's sign past it.
#[inline]
fn rounded<N: JsonNumber>(value: &N) -> f64 {
    value.as_f64().unwrap_or_else(|| {
        if value.as_str().starts_with('-') {
            f64::NEG_INFINITY
        } else {
            f64::INFINITY
        }
    })
}

/// The order of `value` and the number written in `text`.
fn compare_to_text<N: JsonNumber>(value: &N, text: &str) -> Ordering {
    let digits = value
        .written_digits()
        .unwrap_or_else(|| match value.as_f64() {
            Some(float) if float.abs() >= MAX_SAFE_INTEGER as f64 => {
                Cow::Owned(format!("{float:.0}"))
            }
            _ => value.as_str(),
        });
    decimal::compare(&digits, text)
}

/// The order of `value` and `limit` by the digits of `value`, when `f64` does not tell them apart.
/// `None` leaves the caller on `rounded`, the `f64` form of `value`.
///
/// A float limit is a schema number that `f64` has rounded, so `value` is rounded too: a number is
/// then equal to itself in the schema.
#[inline]
fn exact_ordering<N, T>(value: &N, rounded: f64, limit: T) -> Option<Ordering>
where
    N: JsonNumber,
    T: Copy + ToPrimitive,
    f64: NumCmp<T>,
{
    if <f64 as NumCmp<T>>::OTHER_IS_FLOAT || Some(rounded) != limit.to_f64() {
        return None;
    }
    let text = value.written_digits()?;
    Some(compare_to_integer(&text, limit.to_i128()))
}

// Out of line to keep the callers small, because few numbers round to a limit.
#[cold]
#[inline(never)]
fn compare_to_integer(text: &str, limit: Option<i128>) -> Ordering {
    let limit = limit.expect("an integer limit").to_string();
    decimal::compare(text, &limit)
}

/// Whether `value` is within the limit written as `digits`, which rounds to `limit`.
#[inline]
pub fn check_written_bound<N: JsonNumber>(
    value: &N,
    op: BoundOp,
    limit: f64,
    digits: &str,
) -> bool {
    let rounded = rounded(value);
    if rounded != limit {
        // Rounding to `f64` keeps the order.
        return op.accepts(rounded.total_cmp(&limit));
    }
    match value.written_digits() {
        Some(value) => op.accepts(decimal::compare(&value, digits)),
        None => limit.accepts(op, value),
    }
}

/// Whether the number that a JSON literal writes has no fraction.
#[must_use]
pub fn is_whole_literal(literal: &str) -> bool {
    Decimal::parse(literal).is_integer()
}

/// Whether `text` has an exponent and is what `float` prints as.
#[cfg(not(feature = "arbitrary-precision"))]
pub(crate) fn is_printed_float(text: &str, float: Option<f64>) -> bool {
    text.contains(['e', 'E'])
        && float
            .is_some_and(|float| decimal::compare(text, zmij::Buffer::new().format(float)).is_eq())
}

macro_rules! define_num_cmp {
    ($($trait_fn:ident => $fn_name:ident, $accepts:ident),* $(,)?) => {
        $(
            #[inline]
            pub fn $fn_name<N, T>(value: &N, limit: T) -> bool
            where
                N: JsonNumber,
                T: Copy + ToPrimitive,
                u64: NumCmp<T>,
                i64: NumCmp<T>,
                f64: NumCmp<T>,
            {
                if let Some(v) = value.as_u64() {
                    NumCmp::$trait_fn(v, limit)
                } else if let Some(v) = value.as_i64() {
                    NumCmp::$trait_fn(v, limit)
                } else {
                    let rounded = rounded(value);
                    match exact_ordering(value, rounded, limit) {
                        Some(ordering) => ordering.$accepts(),
                        None => NumCmp::$trait_fn(rounded, limit),
                    }
                }
            }
        )*
    };
}

define_num_cmp!(
    num_ge => ge, is_ge,
    num_le => le, is_le,
    num_gt => gt, is_gt,
    num_lt => lt, is_lt,
    num_eq => eq, is_eq,
);

/// Whether `value` equals the schema number `expected`.
#[inline]
pub(crate) fn equals<N: JsonNumber>(value: &N, expected: &serde_json::Number) -> bool {
    if let Some(expected) = expected.as_u64() {
        eq(value, expected)
    } else if let Some(expected) = expected.as_i64() {
        eq(value, expected)
    } else if let Some(text) = expected.written_digits() {
        compare_to_text(value, &text).is_eq()
    } else {
        expected
            .as_f64()
            .is_some_and(|expected| eq(value, expected))
    }
}

/// A limit on the size of a collection, where `u64::MAX` stands for every larger one: no collection
/// is that large. `None` when `limit` is not a non-negative integer.
///
/// `literal` takes only a number written as an integer, not one like `2.0`.
pub fn size_limit(limit: &serde_json::Number, literal: bool) -> Option<u64> {
    if let Some(limit) = limit.as_u64() {
        return Some(limit);
    }
    if literal && !limit.is_written_as_integer() {
        return None;
    }
    let text = JsonNumber::as_str(limit);
    let limit = Decimal::parse(&text);
    (limit.is_integer() && !limit.is_negative()).then(|| limit.integer_part().unwrap_or(u64::MAX))
}

/// The `i64` that `value` equals.
#[inline]
pub fn to_i64<N: JsonNumber>(value: &N) -> Option<i64> {
    if let Some(value) = value.as_i64() {
        Some(value)
    } else if let Some(text) = value.written_digits() {
        let value = Decimal::parse(&text);
        if value.is_integer() {
            signed(value.integer_part()?, value.is_negative())
        } else {
            None
        }
    } else {
        value.as_f64().and_then(float_to_i64)
    }
}

/// The `u64` that `value` equals.
pub fn to_u64<N: JsonNumber>(value: &N) -> Option<u64> {
    if let Some(value) = value.as_u64() {
        Some(value)
    } else if let Some(text) = value.written_digits() {
        let value = Decimal::parse(&text);
        if value.is_integer() && !value.is_negative() {
            value.integer_part()
        } else {
            None
        }
    } else {
        value.as_f64().and_then(float_to_u64)
    }
}

/// The largest integer that is not above `value`, or `None` past `i64`.
pub fn floor_to_i64<N: JsonNumber>(value: &N) -> Option<i64> {
    if let Some(text) = value.written_digits() {
        let value = Decimal::parse(&text);
        let below = value.is_negative() && !value.is_integer();
        let magnitude = value.integer_part()?.checked_add(u64::from(below))?;
        signed(magnitude, value.is_negative())
    } else {
        value.as_f64().map(f64::floor).and_then(float_to_i64)
    }
}

/// The smallest integer that is not below `value`, or `None` past `i64`.
pub fn ceil_to_i64<N: JsonNumber>(value: &N) -> Option<i64> {
    if let Some(text) = value.written_digits() {
        let value = Decimal::parse(&text);
        let above = value.is_positive() && !value.is_integer();
        let magnitude = value.integer_part()?.checked_add(u64::from(above))?;
        signed(magnitude, value.is_negative())
    } else {
        value.as_f64().map(f64::ceil).and_then(float_to_i64)
    }
}

fn signed(magnitude: u64, negative: bool) -> Option<i64> {
    // `checked_sub_unsigned` misses `i64::MIN` on emulated s390x
    let magnitude = i128::from(magnitude);
    i64::try_from(if negative { -magnitude } else { magnitude }).ok()
}

/// The `i64` that `value` holds.
#[inline]
pub fn float_to_i64(value: f64) -> Option<i64> {
    (value.fract() == 0.0 && (-TWO_POW_63..TWO_POW_63).contains(&value)).then_some(value as i64)
}

/// The `u64` that `value` holds.
#[inline]
pub fn float_to_u64(value: f64) -> Option<u64> {
    (value.fract() == 0.0 && (0.0..TWO_POW_64).contains(&value)).then_some(value as u64)
}

/// `multipleOf` with a divisor held as `u64`.
#[inline]
pub fn is_multiple_of_whole<N: JsonNumber>(value: &N, multiple: u64) -> bool {
    if let Some(value) = value.as_u64() {
        return value.checked_rem(multiple) == Some(0);
    }
    if let Some(value) = value.as_i64() {
        return value.unsigned_abs().checked_rem(multiple) == Some(0);
    }
    if let Some(text) = value.written_digits() {
        Divisor::of_integer(multiple).is_some_and(|divisor| divisor.divides_text(&text))
    } else {
        multiple != 0
            && value
                .as_f64()
                .is_some_and(|value| whole_divides_float(multiple, value.abs()))
    }
}

/// `multipleOf` with a divisor held as a float.
pub fn is_multiple_of_float<N: JsonNumber>(value: &N, multiple: f64) -> bool {
    Divisor::of_float(multiple).is_some_and(|divisor| divisor.divides(value))
}

/// `multipleOf` with the divisor written as `digits`, which rounds to `multiple`.
pub fn is_multiple_of_written<N: JsonNumber>(value: &N, multiple: f64, digits: &str) -> bool {
    match value.written_digits() {
        Some(value) => written_divides(digits, &value),
        None => is_multiple_of_float(value, multiple),
    }
}

fn written_divides(divisor: &str, value: &str) -> bool {
    Divisor::of_text(divisor).is_some_and(|divisor| divisor.divides_text(value))
}

/// The maximum integer that can be exactly represented in f64.
/// Beyond this value, f64 loses precision and arithmetic operations become unreliable.
pub(crate) const MAX_SAFE_INTEGER: u64 = 1u64 << 53;

/// A finite `f64` as a JSON number holding the value the float holds.
///
/// From 2^53 up, the shortest text of a whole float can name a neighbouring integer:
/// `22734393525036408.0` prints as `2.273439352503641e16`. Those keep their exact digits.
#[cfg(any(feature = "pyo3", feature = "magnus"))]
pub(crate) fn number_from_f64(value: f64) -> Option<serde_json::Number> {
    if crate::serde_number::KEEPS_TEXT && value.abs() >= MAX_SAFE_INTEGER as f64 {
        return format!("{value:.1}").parse().ok();
    }
    serde_json::Number::from_f64(value)
}

#[cfg(feature = "arbitrary-precision")]
pub mod bignum {
    use super::MAX_SAFE_INTEGER;
    use crate::decimal::Decimal;
    use fraction::BigFraction;
    use num_bigint::{BigInt, BigUint, Sign};
    use serde_json::Number;

    /// The most digits written out for one number, because a short literal like `1e-1000000` takes
    /// a million of them.
    const MAX_DIGITS: u64 = 10_000;

    /// Whether writing out `number` takes more than `MAX_DIGITS` digits.
    fn exceeds(number: &Decimal<'_>) -> bool {
        (number.count() as u64).saturating_add(number.exponent().unsigned_abs()) > MAX_DIGITS
    }

    fn digits(number: &Decimal<'_>) -> BigInt {
        let magnitude = number
            .chunks()
            .fold(BigUint::default(), |magnitude, (scale, chunk)| {
                magnitude * scale + chunk
            });
        let sign = if number.is_positive() {
            Sign::Plus
        } else {
            Sign::Minus
        };
        BigInt::from_biguint(sign, magnitude)
    }

    fn power_of_ten(exponent: i64) -> Option<BigUint> {
        Some(BigUint::from(10_u8).pow(u32::try_from(exponent).ok()?))
    }

    /// An integer past 2^53, or one written with a fraction or an exponent. `None` for every other
    /// number.
    #[must_use]
    pub fn try_parse_bigint(number: &Number) -> Option<BigInt> {
        if number
            .as_i64()
            .is_some_and(|integer| integer.unsigned_abs() <= MAX_SAFE_INTEGER)
        {
            return None;
        }
        let number = Decimal::parse(number.as_str());
        if !number.is_integer() || exceeds(&number) {
            return None;
        }
        Some(digits(&number) * BigInt::from(power_of_ten(number.exponent())?))
    }

    /// A number that is not an integer. `None` for an integer.
    #[must_use]
    pub fn try_parse_bigfraction(number: &Number) -> Option<BigFraction> {
        let number = Decimal::parse(number.as_str());
        if number.is_integer() || exceeds(&number) {
            return None;
        }
        let (sign, numerator) = digits(&number).into_parts();
        let fraction = BigFraction::new(numerator, power_of_ten(-number.exponent())?);
        Some(if sign == Sign::Minus {
            -fraction
        } else {
            fraction
        })
    }
}

#[cfg(test)]
mod tests {
    use super::is_multiple_of_float;
    use serde_json::Number;
    use test_case::test_case;

    // The binary values of these floats are not multiples; the decimals they print as are.
    #[test_case(1_070_468.14, 0.01, true; "large amount of cents")]
    #[test_case(1_070_468.13, 0.01, true; "another large amount of cents")]
    #[test_case(1_070_468.145, 0.01, false; "large amount of half cents")]
    #[test_case(19.99, 0.01, true; "small amount of cents")]
    #[test_case(0.0075, 0.0001, true; "fourth decimal place")]
    #[test_case(5.35, 2.675, true; "fractional divisor")]
    #[test_case(505_661.899_999_999_97, 0.1, false; "seventeen significant digits")]
    fn multiple_of_float_reads_the_printed_decimal(value: f64, multiple: f64, expected: bool) {
        let value = Number::from_f64(value).expect("finite");
        assert_eq!(is_multiple_of_float(&value, multiple), expected);
    }
}

#[cfg(all(test, feature = "arbitrary-precision"))]
mod bignum_tests {
    use crate::numeric::bignum;
    use fraction::BigFraction;
    use num_bigint::BigInt;
    use serde_json::{Number, Value};

    fn number_from_str(raw: &str) -> Number {
        match serde_json::from_str::<Value>(raw).expect("valid JSON number") {
            Value::Number(num) => num,
            _ => unreachable!(),
        }
    }

    #[test]
    fn bigint_parses_scientific_integer() {
        let num = number_from_str("1e19");
        let parsed = bignum::try_parse_bigint(&num).expect("parsed bigint");
        assert_eq!(
            parsed,
            BigInt::parse_bytes(b"10000000000000000000", 10).unwrap()
        );
    }

    #[test]
    fn bigint_rejects_non_integer_scientific() {
        let num = number_from_str("1.25e1");
        assert!(bignum::try_parse_bigint(&num).is_none());
    }

    #[test]
    fn bigfraction_parses_scientific_decimal() {
        let num = number_from_str("1.5e-5");
        let parsed = bignum::try_parse_bigfraction(&num).expect("parsed bigfraction");
        let expected =
            BigFraction::from(BigInt::from(3)) / BigFraction::from(BigInt::from(200_000));
        assert_eq!(parsed, expected);
    }

    #[test]
    fn bigfraction_skips_scientific_integer() {
        let num = number_from_str("3e4");
        assert!(bignum::try_parse_bigfraction(&num).is_none());
    }
}

#[cfg(all(test, feature = "arbitrary-precision"))]
mod exact_multiple_of_tests {
    use super::is_multiple_of_whole;
    use serde_json::{Number, Value};
    use test_case::test_case;

    fn number(raw: &str) -> Number {
        match serde_json::from_str::<Value>(raw).expect("valid JSON number") {
            Value::Number(num) => num,
            _ => unreachable!(),
        }
    }

    // Integers past `u64` still divide exactly; rounding them into `f64` first answers about a
    // different number.
    #[test_case("135107988821114880000000000000", 3, true; "multiple of three")]
    #[test_case("135107988821114880000000000001", 3, false; "one past a multiple of three")]
    #[test_case("135107988821114880000000000002", 3, false; "two past a multiple of three")]
    #[test_case("18446744073709551617", 2, false; "odd just past u64")]
    #[test_case("18446744073709551618", 2, true; "even just past u64")]
    #[test_case("1e30", 3, false; "scientific not a multiple")]
    #[test_case("1e30", 2, true; "scientific is a multiple")]
    fn exact_beyond_u64(value: &str, divisor: u64, expected: bool) {
        assert_eq!(is_multiple_of_whole(&number(value), divisor), expected);
    }
}
