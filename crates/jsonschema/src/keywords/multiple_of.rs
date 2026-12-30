use crate::{
    compiler,
    error::ValidationError,
    keywords::{BuiltinKeyword, CompilationResult},
    numeric,
    paths::{KeywordLocation, LazyLocation, Location, RefTracker},
    types::JsonType,
    validator::{Validate, ValidationContext},
    Json, LazyInstance, Node,
};
#[cfg(feature = "arbitrary-precision")]
use jsonschema_value::JsonNumber;
use serde_json::{Map, Value};
use std::borrow::Cow;

#[cfg(not(feature = "arbitrary-precision"))]
const MAX_SAFE_INTEGER: u64 = 1 << 53;

/// A fractional divisor. With `arbitrary-precision` the division is exact instead.
#[cfg(not(feature = "arbitrary-precision"))]
pub(crate) struct MultipleOfFloatValidator {
    multiple_of: f64,
    location: KeywordLocation,
}

#[cfg(not(feature = "arbitrary-precision"))]
impl MultipleOfFloatValidator {
    #[inline]
    pub(crate) fn compile<'a, F: Json>(
        multiple_of: f64,
        location: KeywordLocation,
    ) -> CompilationResult<'a, F> {
        Ok(Box::new(MultipleOfFloatValidator {
            multiple_of,
            location,
        }))
    }
}

#[cfg(not(feature = "arbitrary-precision"))]
impl<F: Json> Validate<F> for MultipleOfFloatValidator {
    fn is_valid(&self, instance: &F::Node<'_>, _ctx: &mut ValidationContext) -> bool {
        if let Some(item) = instance.as_number() {
            numeric::is_multiple_of_float(&item, self.multiple_of)
        } else {
            true
        }
    }

    fn validate<'i>(
        &self,
        instance: &F::Node<'i>,
        location: &LazyLocation,
        tracker: Option<&RefTracker>,
        ctx: &mut ValidationContext,
    ) -> Result<(), ValidationError<'i>> {
        if !Validate::<F>::is_valid(self, instance, ctx) {
            return Err(ValidationError::multiple_of(
                self.location.clone(),
                crate::paths::capture_evaluation_path(tracker, &self.location),
                location.into(),
                instance.lazy_value(),
                self.multiple_of,
            ));
        }
        Ok(())
    }
}

/// A whole divisor past `2^53`, which `f64` cannot hold exactly.
#[cfg(not(feature = "arbitrary-precision"))]
pub(crate) struct MultipleOfWholeValidator {
    multiple_of: u64,
    // The divisor as `ValidationErrorKind::MultipleOf` reports it.
    reported: f64,
    location: KeywordLocation,
}

#[cfg(not(feature = "arbitrary-precision"))]
impl<F: Json> Validate<F> for MultipleOfWholeValidator {
    fn is_valid(&self, instance: &F::Node<'_>, _ctx: &mut ValidationContext) -> bool {
        instance
            .as_number()
            .is_none_or(|item| numeric::is_multiple_of_whole(&item, self.multiple_of))
    }

    fn validate<'i>(
        &self,
        instance: &F::Node<'i>,
        location: &LazyLocation,
        tracker: Option<&RefTracker>,
        ctx: &mut ValidationContext,
    ) -> Result<(), ValidationError<'i>> {
        if !Validate::<F>::is_valid(self, instance, ctx) {
            return Err(ValidationError::multiple_of(
                self.location.clone(),
                crate::paths::capture_evaluation_path(tracker, &self.location),
                location.into(),
                instance.lazy_value(),
                self.reported,
            ));
        }
        Ok(())
    }
}

pub(crate) struct MultipleOfIntegerValidator {
    multiple_of: f64,
    #[cfg(feature = "arbitrary-precision")]
    original_value: serde_json::Number,
    location: KeywordLocation,
}

impl MultipleOfIntegerValidator {
    #[inline]
    pub(crate) fn compile<'a, F: Json>(
        multiple_of: f64,
        #[cfg(feature = "arbitrary-precision")] original_value: &serde_json::Number,
        location: KeywordLocation,
    ) -> CompilationResult<'a, F> {
        Ok(Box::new(MultipleOfIntegerValidator {
            multiple_of,
            #[cfg(feature = "arbitrary-precision")]
            original_value: original_value.clone(),
            location,
        }))
    }
}

impl<F: Json> Validate<F> for MultipleOfIntegerValidator {
    fn is_valid(&self, instance: &F::Node<'_>, _ctx: &mut ValidationContext) -> bool {
        if let Some(item) = instance.as_number() {
            numeric::is_multiple_of_integer(&item, self.multiple_of)
        } else {
            true
        }
    }

    fn validate<'i>(
        &self,
        instance: &F::Node<'i>,
        location: &LazyLocation,
        tracker: Option<&RefTracker>,
        ctx: &mut ValidationContext,
    ) -> Result<(), ValidationError<'i>> {
        if !Validate::<F>::is_valid(self, instance, ctx) {
            #[cfg(feature = "arbitrary-precision")]
            {
                return Err(ValidationError::multiple_of(
                    self.location.clone(),
                    crate::paths::capture_evaluation_path(tracker, &self.location),
                    location.into(),
                    instance.lazy_value(),
                    Value::Number(self.original_value.clone()),
                ));
            }
            #[cfg(not(feature = "arbitrary-precision"))]
            {
                return Err(ValidationError::multiple_of(
                    self.location.clone(),
                    crate::paths::capture_evaluation_path(tracker, &self.location),
                    location.into(),
                    instance.lazy_value(),
                    self.multiple_of,
                ));
            }
        }
        Ok(())
    }
}

#[cfg(feature = "arbitrary-precision")]
pub(crate) struct MultipleOfBigIntValidator {
    multiple_of: num_bigint::BigInt,
    original_value: serde_json::Number,
    location: KeywordLocation,
}

#[cfg(feature = "arbitrary-precision")]
impl MultipleOfBigIntValidator {
    #[inline]
    pub(crate) fn compile<'a, F: Json>(
        multiple_of: num_bigint::BigInt,
        original_value: &serde_json::Number,
        location: KeywordLocation,
    ) -> CompilationResult<'a, F> {
        Ok(Box::new(MultipleOfBigIntValidator {
            multiple_of,
            original_value: original_value.clone(),
            location,
        }))
    }
}

#[cfg(feature = "arbitrary-precision")]
impl<F: Json> Validate<F> for MultipleOfBigIntValidator {
    fn is_valid(&self, instance: &F::Node<'_>, _ctx: &mut ValidationContext) -> bool {
        use num_bigint::BigInt;
        if let Some(item) = instance.as_number() {
            if let Some(instance) = numeric::bignum::past_digit_budget(&item.as_str()) {
                return instance
                    .is_multiple_of(&numeric::bignum::Decimal::of_integer(&self.multiple_of));
            }
            if let Some(instance_bigint) = numeric::bignum::try_parse_bigint(&item.to_number()) {
                numeric::bignum::is_multiple_of_bigint(&instance_bigint, &self.multiple_of)
            } else if let Some(v) = item.as_u64() {
                let v_bigint = BigInt::from(v);
                numeric::bignum::is_multiple_of_bigint(&v_bigint, &self.multiple_of)
            } else if let Some(v) = item.as_i64() {
                let v_bigint = BigInt::from(v);
                numeric::bignum::is_multiple_of_bigint(&v_bigint, &self.multiple_of)
            } else {
                // Any other number has a fractional part, so no integer divides it.
                false
            }
        } else {
            true
        }
    }

    fn validate<'i>(
        &self,
        instance: &F::Node<'i>,
        location: &LazyLocation,
        tracker: Option<&RefTracker>,
        ctx: &mut ValidationContext,
    ) -> Result<(), ValidationError<'i>> {
        if !Validate::<F>::is_valid(self, instance, ctx) {
            return Err(ValidationError::multiple_of(
                self.location.clone(),
                crate::paths::capture_evaluation_path(tracker, &self.location),
                location.into(),
                instance.lazy_value(),
                Value::Number(self.original_value.clone()),
            ));
        }
        Ok(())
    }
}

#[cfg(feature = "arbitrary-precision")]
pub(crate) struct MultipleOfBigFracValidator {
    multiple_of: fraction::BigFraction,
    original_value: serde_json::Number,
    location: KeywordLocation,
}

#[cfg(feature = "arbitrary-precision")]
impl MultipleOfBigFracValidator {
    #[inline]
    pub(crate) fn compile<'a, F: Json>(
        multiple_of: fraction::BigFraction,
        original_value: &serde_json::Number,
        location: KeywordLocation,
    ) -> CompilationResult<'a, F> {
        Ok(Box::new(MultipleOfBigFracValidator {
            multiple_of,
            original_value: original_value.clone(),
            location,
        }))
    }
}

#[cfg(feature = "arbitrary-precision")]
impl<F: Json> Validate<F> for MultipleOfBigFracValidator {
    fn is_valid(&self, instance: &F::Node<'_>, _ctx: &mut ValidationContext) -> bool {
        use num_traits::ToPrimitive;
        if let Some(item) = instance.as_number() {
            if let Some(instance) = numeric::bignum::past_digit_budget(&item.as_str()) {
                if let Some(multiple) = numeric::bignum::Decimal::of_fraction(&self.multiple_of) {
                    return instance.is_multiple_of(&multiple);
                }
            }
            // Try to parse instance as BigFraction for exact precision
            if let Some(instance_bigfrac) =
                numeric::bignum::try_parse_bigfraction(&item.to_number())
            {
                numeric::bignum::is_multiple_of_bigfrac(&instance_bigfrac, &self.multiple_of)
            } else if let Some(instance_bigint) =
                numeric::bignum::try_parse_bigint(&item.to_number())
            {
                let value_frac = numeric::bignum::whole(instance_bigint);
                numeric::bignum::is_multiple_of_bigfrac(&value_frac, &self.multiple_of)
            } else if let Some(v) = item.as_u64() {
                let v_frac = fraction::BigFraction::from(v);
                numeric::bignum::is_multiple_of_bigfrac(&v_frac, &self.multiple_of)
            } else if let Some(v) = item.as_i64() {
                let v_frac = fraction::BigFraction::from(v);
                numeric::bignum::is_multiple_of_bigfrac(&v_frac, &self.multiple_of)
            } else {
                // Fall back to the regular float-based validation since precision is already lost
                let multiple_f64 = self.multiple_of.to_f64().unwrap_or(f64::INFINITY);
                numeric::is_multiple_of_float(&item, multiple_f64)
            }
        } else {
            true
        }
    }

    fn validate<'i>(
        &self,
        instance: &F::Node<'i>,
        location: &LazyLocation,
        tracker: Option<&RefTracker>,
        ctx: &mut ValidationContext,
    ) -> Result<(), ValidationError<'i>> {
        if !Validate::<F>::is_valid(self, instance, ctx) {
            return Err(ValidationError::multiple_of(
                self.location.clone(),
                crate::paths::capture_evaluation_path(tracker, &self.location),
                location.into(),
                instance.lazy_value(),
                Value::Number(self.original_value.clone()),
            ));
        }
        Ok(())
    }
}

/// A divisor with more digits than exact arithmetic takes on.
#[cfg(feature = "arbitrary-precision")]
pub(crate) struct MultipleOfDecimalValidator {
    multiple_of: numeric::bignum::Decimal,
    original_value: serde_json::Number,
    location: KeywordLocation,
}

#[cfg(feature = "arbitrary-precision")]
impl<F: Json> Validate<F> for MultipleOfDecimalValidator {
    fn is_valid(&self, instance: &F::Node<'_>, _ctx: &mut ValidationContext) -> bool {
        instance.as_number().is_none_or(|item| {
            numeric::bignum::Decimal::parse(&item.as_str()).is_multiple_of(&self.multiple_of)
        })
    }

    fn validate<'i>(
        &self,
        instance: &F::Node<'i>,
        location: &LazyLocation,
        tracker: Option<&RefTracker>,
        ctx: &mut ValidationContext,
    ) -> Result<(), ValidationError<'i>> {
        if !Validate::<F>::is_valid(self, instance, ctx) {
            return Err(ValidationError::multiple_of(
                self.location.clone(),
                crate::paths::capture_evaluation_path(tracker, &self.location),
                location.into(),
                instance.lazy_value(),
                Value::Number(self.original_value.clone()),
            ));
        }
        Ok(())
    }
}

#[inline]
pub(crate) fn compile<'a, F: Json>(
    ctx: &compiler::Context<F>,
    _: &'a Map<String, Value>,
    schema: &'a Value,
) -> Option<CompilationResult<'a, F>> {
    if let Value::Number(multiple_of) = schema {
        let location = ctx.keyword_location(BuiltinKeyword::MultipleOf);

        #[cfg(feature = "arbitrary-precision")]
        {
            if let Some(decimal) = numeric::bignum::past_digit_budget(multiple_of.as_str()) {
                return Some(Ok(Box::new(MultipleOfDecimalValidator {
                    multiple_of: decimal,
                    original_value: multiple_of.clone(),
                    location,
                })));
            }
            // Try BigInt first for large integers
            if let Some(bigint_multiple) = numeric::bignum::try_parse_bigint(multiple_of) {
                return Some(MultipleOfBigIntValidator::compile(
                    bigint_multiple,
                    multiple_of,
                    location,
                ));
            }
            // Then try BigFraction for exact decimal precision
            if let Some(bigfrac_multiple) = numeric::bignum::try_parse_bigfraction(multiple_of) {
                return Some(MultipleOfBigFracValidator::compile(
                    bigfrac_multiple,
                    multiple_of,
                    location,
                ));
            }
        }

        // A number with no `f64` form that no exact validator took: the keyword is dropped.
        let f64_value = multiple_of.as_f64()?;
        #[cfg(feature = "arbitrary-precision")]
        {
            // The exact validators take every fraction, so the divisor is a whole number.
            Some(MultipleOfIntegerValidator::compile(
                f64_value,
                multiple_of,
                location,
            ))
        }
        #[cfg(not(feature = "arbitrary-precision"))]
        {
            if let Some(multiple_of) = multiple_of
                .as_u64()
                .filter(|value| *value > MAX_SAFE_INTEGER)
            {
                Some(Ok(Box::new(MultipleOfWholeValidator {
                    multiple_of,
                    reported: f64_value,
                    location,
                })))
            } else if f64_value.fract() == 0. {
                Some(MultipleOfIntegerValidator::compile(f64_value, location))
            } else {
                Some(MultipleOfFloatValidator::compile(f64_value, location))
            }
        }
    } else {
        let location = ctx.location().join("multipleOf");
        Some(Err(ValidationError::single_type_error(
            location.clone(),
            location,
            Location::new(),
            LazyInstance::Ready(Cow::Borrowed(schema)),
            JsonType::Number,
        )))
    }
}

#[cfg(test)]
mod tests {
    use crate::tests_util;
    use serde_json::{json, Value};
    use test_case::test_case;

    #[test_case(&json!({"multipleOf": 0.0001}), &json!(47.498))]
    #[test_case(&json!({"multipleOf": 0.1}), &json!(1.1))]
    #[test_case(&json!({"multipleOf": 0.5}), &json!(-6))]
    fn multiple_of_is_valid(schema: &Value, instance: &Value) {
        tests_util::is_valid(schema, instance);
    }

    #[test_case(&json!({"multipleOf": 1.3}), &json!(1.3e-16))]
    fn multiple_of_is_not_valid(schema: &Value, instance: &Value) {
        tests_util::is_not_valid(schema, instance);
    }

    // Integers above 2^53 must use exact integer arithmetic; as_f64() rounds them and gives
    // wrong verdicts in both directions even on the default (non arbitrary-precision) build.
    #[test_case(&json!({"multipleOf": 4}), &json!(9_223_372_036_854_775_806_u64), false; "2^63-2 not multiple of 4")]
    #[test_case(&json!({"multipleOf": 4}), &json!(18_446_744_073_709_551_615_u64), false; "u64 max not multiple of 4")]
    #[test_case(&json!({"multipleOf": 3}), &json!(9_223_372_036_854_775_806_u64), true; "2^63-2 is multiple of 3")]
    fn multiple_of_large_integers(schema: &Value, instance: &Value, expected: bool) {
        tests_util::assert_validity(schema, instance, expected);
    }

    // Integers stay exact, whichever arithmetic the divisor compiles to.
    #[test_case(r#"{"multipleOf": 9007199254740993}"#, "9007199254740993", true; "divisor past 2^53 divides itself")]
    fn multiple_of_reads_numbers_exactly(schema: &str, instance: &str, expected: bool) {
        let schema: Value = serde_json::from_str(schema).expect("valid schema");
        let instance: Value = serde_json::from_str(instance).expect("valid instance");
        tests_util::assert_validity(&schema, &instance, expected);
    }

    // A float past 2^53 is the integer it holds, as `const` and the numeric bounds read it.
    #[cfg(not(feature = "arbitrary-precision"))]
    #[test_case(&json!({"multipleOf": 4}), &json!(36_028_797_018_963_968_f64), true; "whole float instance")]
    #[test_case(&json!({"multipleOf": 4_611_686_018_427_387_904_f64}), &json!(4_611_686_018_427_387_904_u64), true; "whole float divisor over the integer it holds")]
    #[test_case(&json!({"multipleOf": 4_611_686_018_427_387_904_f64}), &json!(4_611_686_018_427_387_905_u64), false; "whole float divisor over its neighbour")]
    #[test_case(&json!({"multipleOf": 4_611_686_018_427_387_904_f64}), &json!(9_223_372_036_854_775_808_f64), true; "whole float divisor over a float multiple")]
    #[test_case(&json!({"multipleOf": 9_007_199_254_740_993_u64}), &json!(36_028_797_018_963_968_f64), false; "divisor past 2^53 over a whole float")]
    #[test_case(&json!({"multipleOf": 1e300}), &json!(0), true; "whole float divisor past u128 over zero")]
    fn multiple_of_whole_floats_past_2_53(schema: &Value, instance: &Value, expected: bool) {
        tests_util::assert_validity(schema, instance, expected);
    }

    #[cfg(feature = "arbitrary-precision")]
    mod arbitrary_precision {
        use crate::tests_util::{self, parse_json};

        use test_case::test_case;

        // Negative values with absolute value > 2^53 (these fit in i64 but lose f64 precision):
        #[test_case(r#"{"multipleOf": 100}"#, "-9223372036854775800", true; "negative near i64 min multiple of 100")]
        #[test_case(r#"{"multipleOf": 100}"#, "-9223372036854775801", false; "negative near i64 min not multiple of 100")]
        #[test_case(r#"{"multipleOf": 9007199254740992}"#, "18014398509481985", false; "divisor at 2^53 with non-multiple")]
        #[test_case(r#"{"multipleOf": 9007199254740993}"#, "9007199254740993", true; "divisor beyond 2^53 with equal value")]
        #[test_case(r#"{"multipleOf": 18446744073709551616}"#, "-100", false; "negative small int not multiple")]
        #[test_case(r#"{"multipleOf": 18446744073709551616}"#, "0", true; "zero is multiple of large bigint")]
        #[test_case(r#"{"exclusiveMaximum": 18446744073709551616}"#, "1e10", true; "bigint exclusive max")]
        #[test_case(r#"{"minimum": 18446744073709551616}"#, "100", false; "small number below bigint min")]
        #[test_case(r#"{"maximum": 18446744073709551616}"#, "99999999999999999999", false; "large number above bigint max")]
        #[test_case(r#"{"multipleOf": 1e-400}"#, "1e-400", true; "underflowing divisor divides itself")]
        #[test_case(r#"{"multipleOf": 18446744073709551616}"#, "0.0", true; "safe_float_zero_multiple")]
        #[test_case(r#"{"multipleOf": 9007199254740993}"#, "1e-400", false; "underflowing_instance_rejected_above_safe_range")]
        #[test_case(r#"{"minimum": 18446744073709551616}"#, "18446744073709551616", true; "bigint min u64 exact")]
        #[test_case(r#"{"maximum": 18446744073709551616}"#, "0", true; "bigint max small i64")]
        #[test_case(r#"{"minimum": 0.1}"#, "18446744073709551616", true; "bigfrac schema large int")]
        #[test_case(r#"{"minimum": 0.1}"#, "0.09999999999999999", false; "below 0.1")]
        #[test_case(r#"{"maximum": 0.1}"#, "0.10000000000000001", false; "above 0.1")]
        #[test_case(r#"{"minimum": 1.0}"#, "1", true; "decimal min int equal")]
        #[test_case(r#"{"minimum": 1.5}"#, "1", false; "decimal min int below")]
        #[test_case(r#"{"minimum": 1.5}"#, "2", true; "decimal min int above")]
        #[test_case(r#"{"maximum": 2.5}"#, "2", true; "decimal max int below")]
        #[test_case(r#"{"maximum": 2.5}"#, "3", false; "decimal max int above")]
        #[test_case(r#"{"minimum": -18446744073709551616}"#, "0", true; "zero above neg min")]
        #[test_case(r#"{"maximum": -9223372036854775808}"#, "-9223372036854775808", true; "i64_min equal")]
        #[test_case(r#"{"exclusiveMinimum": 99999999999999999999}"#, "99999999999999999999", false; "exmin equal")]
        #[test_case(r#"{"exclusiveMaximum": 99999999999999999999}"#, "99999999999999999998", true; "exmax less")]
        #[test_case(r#"{"maximum": 0.5}"#, "0.5", true; "frac max equal")]
        #[test_case(r#"{"maximum": 0.5}"#, "0.6", false; "frac max greater")]
        // An integer past the f64 range against a fractional bound.
        #[test_case(r#"{"maximum": 0.5}"#, "1e400", false; "frac max vs past range")]
        #[test_case(r#"{"exclusiveMaximum": 0.5}"#, "1e400", false; "frac exmax vs past range")]
        #[test_case(r#"{"exclusiveMinimum": 0.5}"#, "-1e400", false; "frac exmin vs past range")]
        #[test_case(r#"{"const": 18446744073709551616}"#, "18446744073709551616.5", false; "bigint against a fraction above it")]
        #[test_case(r#"{"minimum": 0}"#, HUGE_POSITIVE, true ; "huge_positive_vs_minimum_0")]
        #[test_case(r#"{"maximum": 0}"#, HUGE_NEGATIVE, true ; "huge_negative_vs_maximum_0")]
        #[test_case(r#"{"exclusiveMinimum": 0}"#, HUGE_POSITIVE, true ; "huge_positive_vs_exclusive_minimum_0")]
        #[test_case(r#"{"exclusiveMinimum": 0}"#, HUGE_NEGATIVE, false ; "huge_negative_vs_exclusive_minimum_0")]
        #[test_case(r#"{"exclusiveMaximum": 1000}"#, HUGE_POSITIVE, false ; "huge_positive_vs_exclusive_maximum_1000")]
        #[test_case(r#"{"exclusiveMaximum": 0}"#, HUGE_NEGATIVE, true ; "huge_negative_vs_exclusive_maximum_0")]
        #[test_case(r#"{"minimum": -1000, "maximum": 1000}"#, HUGE_POSITIVE, false ; "huge_positive_outside_range")]
        #[test_case(r#"{"minimum": -1000, "maximum": 1000}"#, HUGE_NEGATIVE, false ; "huge_negative_outside_range")]
        // Integers past `u64` divide exactly, so a divisor `f64` holds must not decide them by
        // rounding the instance first.
        #[test_case(r#"{"multipleOf": 2}"#, "18446744073709551617", false ; "past_u64_odd_not_multiple_of_2")]
        #[test_case(r#"{"multipleOf": 2}"#, "18446744073709551618", true ; "past_u64_even_multiple_of_2")]
        #[test_case(r#"{"multipleOf": 18446744073709551616}"#, "1e-1000001", false; "bigint divisor past digit budget 1e-1000001")]
        // Test non-number instances with BigInt/BigFrac validators (via JSON parsing)
        #[test_case(r#"{"multipleOf": 18446744073709551616}"#, r#""string""#, true; "bigint string")]
        fn arbitrary_precision_validation(schema_json: &str, instance_json: &str, expected: bool) {
            let schema = parse_json(schema_json);
            let instance = parse_json(instance_json);
            tests_util::assert_validity(&schema, &instance, expected);
        }

        #[test]
        fn bigint_validator_accepts_bigfraction_integer_instances() {
            let schema = parse_json(r#"{"multipleOf": 18446744073709551616}"#);
            let mut huge = "18446744073709551616".to_owned();
            huge.push_str(&"0".repeat(400));
            huge.push_str(".0");
            let instance = parse_json(&huge);
            tests_util::is_valid(&schema, &instance);
        }

        const HUGE_POSITIVE: &str = "99999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999.5";
        const HUGE_NEGATIVE: &str = "-99999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999.5";
    }

    #[test]
    fn malformed() {
        tests_util::assert_compile_error(
            &json!({"multipleOf": "a"}),
            "\"a\" is not of type \"number\"",
            "/multipleOf",
        );
    }
}
