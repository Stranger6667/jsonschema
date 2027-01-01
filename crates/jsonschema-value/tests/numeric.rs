use std::{borrow::Cow, cmp::Ordering};

#[cfg(feature = "arbitrary-precision")]
use jsonschema_value::numeric::Divisor;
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
    fn written_digits(&self) -> Option<Cow<'_, str>> {
        Some(self.as_str())
    }
    fn to_number(&self) -> Cow<'_, Number> {
        Cow::Owned(self.0.parse().expect("literal parses as a JSON number"))
    }
}

// A representation that inherits `written_digits`.
struct Inherited {
    text: &'static str,
    number: Number,
}

impl JsonNumber for Inherited {
    fn as_u64(&self) -> Option<u64> {
        self.text.parse().ok()
    }
    fn as_i64(&self) -> Option<i64> {
        self.text.parse().ok()
    }
    fn as_f64(&self) -> Option<f64> {
        self.text.parse().ok()
    }
    fn as_str(&self) -> Cow<'_, str> {
        Cow::Borrowed(self.text)
    }
    fn to_number(&self) -> Cow<'_, Number> {
        Cow::Borrowed(&self.number)
    }
}

// The floats nearest to 1e23 and 1e24 are not multiples of five.
#[test_case("1e23", cfg!(feature = "arbitrary-precision"); "text that the float prints as")]
#[test_case("1.00000000000000001e23", true; "text that the float does not print as")]
#[test_case("1000000000000000000000000", true; "text without an exponent")]
fn inherited_written_digits(text: &'static str, expected: bool) {
    let number = text.parse().expect("a JSON number");
    let value = Inherited { text, number };
    assert_eq!(numeric::is_multiple_of_whole(&value, 5), expected);
}

// A representation that holds floats whatever the features are.
#[cfg(feature = "arbitrary-precision")]
struct Float(f64);

#[cfg(feature = "arbitrary-precision")]
impl JsonNumber for Float {
    fn as_u64(&self) -> Option<u64> {
        None
    }
    fn as_i64(&self) -> Option<i64> {
        None
    }
    fn as_f64(&self) -> Option<f64> {
        Some(self.0)
    }
    fn as_str(&self) -> Cow<'_, str> {
        Cow::Owned(self.0.to_string())
    }
    fn written_digits(&self) -> Option<Cow<'_, str>> {
        None
    }
    fn to_number(&self) -> Cow<'_, Number> {
        Cow::Owned(Number::from_f64(self.0).expect("finite"))
    }
}

// The float nearest to 3e23 is 300000000000000008388608.
#[cfg(feature = "arbitrary-precision")]
#[test_case("300000000000000008388608", 3e23, true; "the integer the float holds")]
#[test_case("1e23", 3e23, false; "a divisor of the decimal the float prints as")]
#[test_case("1e20", 2f64.powi(70), false; "a fraction of the divisor")]
fn a_divisor_past_u64_over_a_float(divisor: &str, value: f64, expected: bool) {
    let divisor = Divisor::new(&divisor.parse().expect("a JSON number")).expect("above zero");
    assert_eq!(divisor.divides(&Float(value)), expected);
}

#[cfg(feature = "arbitrary-precision")]
#[test_case(2f64.powi(64), "18446744073709551616"; "the integer it holds from 2^53 up")]
#[test_case(0.1, "0.1"; "the decimal it prints as below 2^53")]
fn a_float_equals_written_digits(value: f64, digits: &str) {
    let digits = digits.parse().expect("a JSON number");
    assert!(cmp::equal_numbers(&Float(value), &digits));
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

#[test_case("1000000000000000000000000", 3, false; "past u64, the digits say no where f64 rounds to yes")]
#[test_case("1.5e21", 4, true; "exponent form with a point")]
#[test_case("9007199254740993.0", 3, true; "zero fraction past 2^53 stays whole")]
#[test_case("9007199254740993.5", 4, false; "fraction past 2^53 is not whole")]
#[test_case("1e-400", 2, false; "below the smallest subnormal is not zero")]
fn multiple_of_whole_reads_the_digits(text: &'static str, divisor: u64, expected: bool) {
    assert_eq!(
        numeric::is_multiple_of_whole(&Literal(text), divisor),
        expected
    );
}

#[test_case("1000000000000000000000000000000", 1e20, true; "a multiple of a divisor past 2^53")]
#[test_case("-1000000000000000000000000000000.0", 1e20, true; "a negative multiple written with a zero fraction")]
#[test_case("1000000000000000000000000000000.5", 1e20, false; "a fraction past a divisor past 2^53")]
#[test_case("1000000000050000000000", 1e20, false; "short of a factor of two the divisor has")]
#[test_case("1606938044258990275541962092341162602522202993782792835301376", 2f64.powi(200), true; "a power of two over itself")]
#[test_case("1606938044258990275541962092341162602522202993782792835301377", 2f64.powi(200), false; "one past a power of two, where f64 rounds to yes")]
#[test_case("803469022129495137770981046170581301261101496891396417650688", 2f64.powi(200), false; "half a power of two")]
#[test_case("1e-400", 4_611_686_018_427_387_904.0, false; "below the smallest subnormal over a divisor past 2^53")]
#[test_case("1e400", 1e20, true; "divisor past 2^53")]
#[test_case("1e400", 3e20, false; "divisor past 2^53 with a factor of three")]
#[test_case("1e99999999999999999999", 1e20, true; "exponent past i64 over a divisor past 2^53")]
#[test_case("15e-1", 1e20, false; "fraction over a divisor past 2^53")]
fn multiple_of_float_past_2_to_53_reads_the_digits(
    text: &'static str,
    divisor: f64,
    expected: bool,
) {
    assert_eq!(
        numeric::is_multiple_of_float(&Literal(text), divisor),
        expected
    );
}

#[test_case("1e400", 2, true; "even divisor")]
#[test_case("1e400", 3, false; "divisor sharing no factor with ten")]
#[test_case("1e400", 300, false; "divisor with trailing zeros and a factor of three")]
#[test_case("1e400", 100, true; "divisor with trailing zeros")]
#[test_case("1e99999999999999999999", 7, false; "exponent past i64")]
#[test_case("7e99999999999999999999", 7, true; "multiple with an exponent past i64")]
fn multiple_of_whole_reads_an_exponent_form_past_f64(
    text: &'static str,
    divisor: u64,
    expected: bool,
) {
    assert_eq!(
        numeric::is_multiple_of_whole(&Literal(text), divisor),
        expected
    );
}

#[test]
fn multiple_of_whole_divides_a_number_past_f64() {
    let text: &'static str = format!("1{}", "0".repeat(400)).leak();
    assert!(numeric::is_multiple_of_whole(&Literal(text), 4));
    assert!(!numeric::is_multiple_of_whole(&Literal(text), 3));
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

#[test_case("0"; "zero")]
#[test_case("1.5"; "fraction")]
fn no_number_is_a_multiple_of_zero(text: &'static str) {
    assert!(!numeric::is_multiple_of_float(&Literal(text), 0.0));
}

#[test_case("1e2", Some(100); "exponent")]
#[test_case("18446744073709551615.0", Some(u64::MAX); "largest")]
#[test_case("18446744073709551616", None; "past u64")]
#[test_case("9007199254740993.0", Some(9_007_199_254_740_993); "rounds to another integer")]
#[test_case("1.00000000000000000000001", None; "rounds to an integer")]
#[test_case("-0.0", Some(0); "negative zero")]
#[test_case("-1.0", None; "negative")]
fn to_u64_is_exact(text: &'static str, expected: Option<u64>) {
    assert_eq!(numeric::to_u64(&Literal(text)), expected);
}

#[test_case("-1e2", Some(-100); "exponent")]
#[test_case("-9223372036854775808.0", Some(i64::MIN); "smallest")]
#[test_case("-9223372036854775809.0", None; "below i64")]
#[test_case("9223372036854775807.0", Some(i64::MAX); "largest")]
#[test_case("9223372036854775808.0", None; "past i64")]
#[test_case("0.99999999999999999999999", None; "rounds to an integer")]
fn to_i64_is_exact(text: &'static str, expected: Option<i64>) {
    assert_eq!(numeric::to_i64(&Literal(text)), expected);
}

#[test_case("-9223372036854775808.5", None, Some(i64::MIN); "crosses the smallest")]
#[test_case("9223372036854775807.5", Some(i64::MAX), None; "crosses the largest")]
#[test_case("-1e-400", Some(-1), Some(0); "just below zero")]
#[test_case("1e-400", Some(0), Some(1); "just above zero")]
#[test_case("1e400", None, None; "past f64")]
fn rounding_to_i64_is_exact(text: &'static str, floor: Option<i64>, ceil: Option<i64>) {
    assert_eq!(numeric::floor_to_i64(&Literal(text)), floor);
    assert_eq!(numeric::ceil_to_i64(&Literal(text)), ceil);
}

#[test_case("2.0", false, Some(2); "whole")]
#[test_case("2.0", true, None; "not written as an integer")]
#[test_case("2.5", false, None; "fraction")]
#[test_case("-2.0", false, None; "negative")]
#[test_case("1e300", false, Some(u64::MAX); "past u64")]
fn size_limit_is_a_non_negative_integer(text: &str, literal: bool, expected: Option<u64>) {
    let limit = text.parse().expect("a JSON number");
    assert_eq!(numeric::size_limit(&limit, literal), expected);
}

#[test_case("9007199254740993.0", BoundOp::Lte, true; "equal and included")]
#[test_case("9007199254740993.0", BoundOp::Lt, false; "equal and not included")]
#[test_case("9007199254740993.5", BoundOp::Gt, true; "above")]
#[test_case("9007199254740992.75", BoundOp::Gte, false; "below")]
#[test_case("5", BoundOp::Gte, false; "f64 tells them apart")]
fn written_bound_reads_the_digits(text: &'static str, op: BoundOp, expected: bool) {
    let limit = 9_007_199_254_740_992.0;
    assert_eq!(
        numeric::check_written_bound(&Literal(text), op, limit, "9007199254740993.0"),
        expected
    );
}

#[test_case("100000000000000000001", 1e20, "1e20", Ordering::Greater; "just above")]
#[test_case("0.09999999999999999999999", 0.1, "0.1", Ordering::Less; "just below")]
#[test_case("10e-2", 0.1, "0.1", Ordering::Equal; "equal")]
#[test_case("0.2", 0.1, "0.1", Ordering::Greater; "f64 tells them apart")]
#[test_case("1e401", f64::INFINITY, "1e400", Ordering::Greater; "both past f64")]
#[test_case("-1e401", f64::INFINITY, "1e400", Ordering::Less; "past f64 on the other side")]
fn written_bound_is_exact(text: &'static str, limit: f64, digits: &str, ordering: Ordering) {
    let accepts = |op| numeric::check_written_bound(&Literal(text), op, limit, digits);
    assert_eq!(accepts(BoundOp::Lt), ordering.is_lt());
    assert_eq!(accepts(BoundOp::Lte), ordering.is_le());
    assert_eq!(accepts(BoundOp::Gt), ordering.is_gt());
    assert_eq!(accepts(BoundOp::Gte), ordering.is_ge());
}

#[test_case("18014398509481986", true; "twice the divisor")]
#[test_case("18014398509481984", false; "twice the rounded divisor")]
fn multiple_of_written_reads_the_digits(text: &'static str, expected: bool) {
    let divisor = 9_007_199_254_740_992.0;
    assert_eq!(
        numeric::is_multiple_of_written(&Literal(text), divisor, "9007199254740993.0"),
        expected
    );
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
