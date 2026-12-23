use std::{borrow::Cow, cmp::Ordering};

use jsonschema_value::{
    cmp, numeric,
    numeric_check::{check_bound, compile_bound, BoundOp},
    JsonNumber,
};
use serde_json::Number;
use test_case::test_case;

// A representation keeping the decimal literal, so a number past `f64` still has its digits.
struct Literal(&'static str);

impl JsonNumber for Literal {
    fn as_u64(&self) -> Option<u64> {
        self.0.parse().ok()
    }
    fn as_i64(&self) -> Option<i64> {
        self.0.parse().ok()
    }
    fn as_f64(&self) -> Option<f64> {
        self.0.parse().ok().filter(|value: &f64| value.is_finite())
    }
    fn as_str(&self) -> Cow<'_, str> {
        Cow::Borrowed(self.0)
    }
    fn to_number(&self) -> Cow<'_, Number> {
        Cow::Owned(self.0.parse().expect("literal parses as a JSON number"))
    }
}

#[test_case("1e400", true; "positive past f64 sits above every limit")]
#[test_case("-1e400", false; "negative past f64 sits below every limit")]
fn a_number_past_f64_compares_as_an_infinity_of_its_sign(text: &'static str, above: bool) {
    let value = Literal(text);
    assert_eq!(numeric::ge(&value, 5u64), above);
    assert_eq!(numeric::gt(&value, 5u64), above);
    assert_eq!(numeric::le(&value, 5u64), !above);
    assert_eq!(numeric::lt(&value, 5u64), !above);
}

#[cfg(feature = "macros")]
#[test]
fn a_number_past_f64_equals_no_limit() {
    assert!(!numeric::eq(&Literal("1e400"), 5u64));
}

#[test]
fn a_number_past_f64_equals_no_literal() {
    assert!(!cmp::equal_numbers(&Literal("1e400"), &Number::from(1)));
}

#[test_case("1000000000000000000000000", 3.0, false; "past u64, the digits say no where f64 rounds to yes")]
#[test_case("1.5e21", 4.0, true; "exponent form with a point is left to f64")]
#[test_case("9007199254740993.0", 3.0, true; "zero fraction past 2^53 stays whole")]
#[test_case("9007199254740993.5", 4.0, false; "fraction past 2^53 is not whole")]
#[test_case("1000000000000000000000000000000", 1e20, true; "a multiple of a divisor past 2^53")]
#[test_case("-1000000000000000000000000000000.0", 1e20, true; "a negative multiple written with a zero fraction")]
#[test_case("1000000000000000000000000000000.5", 1e20, false; "a fraction past a divisor past 2^53")]
#[test_case("1000000000050000000000", 1e20, false; "short of a factor of two the divisor has")]
#[test_case("1606938044258990275541962092341162602522202993782792835301376", 2f64.powi(200), true; "a power of two over itself")]
#[test_case("1606938044258990275541962092341162602522202993782792835301377", 2f64.powi(200), false; "one past a power of two, where f64 rounds to yes")]
#[test_case("803469022129495137770981046170581301261101496891396417650688", 2f64.powi(200), false; "half a power of two")]
#[test_case("1e-400", 2.0, false; "below the smallest subnormal is not zero")]
#[test_case("1e-400", 4_611_686_018_427_387_904.0, false; "below the smallest subnormal over a divisor past 2^53")]
fn multiple_of_integer_reads_the_digits(text: &'static str, divisor: f64, expected: bool) {
    assert_eq!(
        numeric::is_multiple_of_integer(&Literal(text), divisor),
        expected
    );
}

#[test_case("1e400", 2.0, true; "even divisor")]
#[test_case("1e400", 1e20, true; "divisor past 2^53")]
#[test_case("1e400", 3e20, false; "divisor past 2^53 with a factor of three")]
#[test_case("1e99999999999999999999", 1e20, true; "exponent past i64 over a divisor past 2^53")]
#[test_case("15e-1", 1e20, false; "fraction over a divisor past 2^53")]
#[test_case("1e400", 3.0, false; "divisor sharing no factor with ten")]
#[test_case("1e400", 300.0, false; "divisor with trailing zeros and a factor of three")]
#[test_case("1e400", 100.0, true; "divisor with trailing zeros")]
#[test_case("1e99999999999999999999", 7.0, false; "exponent past i64")]
#[test_case("7e99999999999999999999", 7.0, true; "multiple with an exponent past i64")]
fn multiple_of_integer_reads_an_exponent_form_past_f64(
    text: &'static str,
    multiple: f64,
    expected: bool,
) {
    assert_eq!(
        numeric::is_multiple_of_integer(&Literal(text), multiple),
        expected
    );
}

#[test]
fn multiple_of_integer_divides_a_number_past_f64() {
    let text: &'static str = format!("1{}", "0".repeat(400)).leak();
    assert!(numeric::is_multiple_of_integer(&Literal(text), 4.0));
    assert!(!numeric::is_multiple_of_integer(&Literal(text), 3.0));
}

// Operands whose decimal quotient leaves `i128` once both are scaled to whole numbers.
#[test_case("1e300", 0.01, true; "huge value over cents")]
#[test_case("7e300", 0.7, true; "huge value over a fractional divisor")]
#[test_case("1e300", 0.7, false; "huge value not over a fractional divisor")]
#[test_case("1e40", 0.3, false; "value past i128 over thirds")]
#[test_case("3e300", 3e-300, true; "huge value over a tiny divisor")]
#[test_case("1e300", 3e-300, false; "huge value not over a tiny divisor")]
#[test_case("1e-300", 0.01, false; "tiny value over cents")]
#[test_case("1.5e-290", 5e-291, true; "tiny value over a tinier divisor")]
#[test_case("1e30", 1e-20, true; "value over a divisor far below it")]
#[test_case("5e20000", 0.5, true; "exponent past ten thousand over a half")]
#[test_case("1e20000", 0.3, false; "exponent past ten thousand over thirds")]
#[test_case("1e-20000", 0.5, false; "exponent below minus ten thousand over a half")]
#[test_case("123456789012345678901e-3", 0.001, true; "negative exponent past 2^53 over its last place")]
#[test_case("123456789012345678901e-3", 0.002, false; "negative exponent past 2^53 with an odd last digit")]
fn multiple_of_float_far_apart_operands(text: &'static str, multiple: f64, expected: bool) {
    assert_eq!(
        numeric::is_multiple_of_float(&Literal(text), multiple),
        expected
    );
}

#[test_case("1e-400", false; "below the smallest subnormal is not zero")]
#[test_case("0e5", true; "zero mantissa is zero")]
#[test_case("-0.0", true; "negative zero is zero")]
fn multiple_of_float_reads_zero_from_the_digits(text: &'static str, expected: bool) {
    assert_eq!(numeric::is_multiple_of_float(&Literal(text), 0.5), expected);
}

// As `f64`, every instance here from 2^64 - 2 up equals the limit.
#[test_case("18446744073709551616", Ordering::Greater; "one above")]
#[test_case("18446744073709551615", Ordering::Equal; "equal")]
#[test_case("18446744073709551614", Ordering::Less; "one below")]
#[test_case("1.5", Ordering::Less; "fraction")]
#[test_case("-1", Ordering::Less; "negative")]
fn bound_at_the_largest_u64_is_exact(instance: &str, ordering: Ordering) {
    let limit = Number::from(u64::MAX);
    let instance: Number = instance.parse().expect("a JSON number");
    let accepts = |op| check_bound(&compile_bound(op, &limit), &instance);
    assert_eq!(accepts(BoundOp::Lt), ordering.is_lt());
    assert_eq!(accepts(BoundOp::Lte), ordering.is_le());
    assert_eq!(accepts(BoundOp::Gt), ordering.is_gt());
    assert_eq!(accepts(BoundOp::Gte), ordering.is_ge());
}

// `serde_json` keeps the literal only with `arbitrary-precision`; without it `1e-400` is `0.0`
// before validation starts.
#[cfg(feature = "arbitrary-precision")]
#[test]
fn serde_json_tiny_literal_is_not_a_multiple() {
    let number: Number = serde_json::from_str("1e-400").expect("parses");
    assert!(!numeric::is_multiple_of_float(&number, 0.5));
}
