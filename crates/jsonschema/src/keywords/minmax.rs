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
use jsonschema_value::num_cmp::NumCmp;
use serde_json::{Map, Value};
use std::borrow::Cow;

macro_rules! define_numeric_keywords {
    ($($struct_name:ident => $fn_name:path => $error_fn_name:ident),* $(,)?) => {
        $(
            #[derive(Debug)]
            pub(crate) struct $struct_name<T> {
                pub(super) limit: T,
                limit_val: Value,
                location: KeywordLocation,
            }

            impl<T> From<(T, Value, KeywordLocation)> for $struct_name<T> {
                fn from((limit, limit_val, location): (T, Value, KeywordLocation)) -> Self {
                    Self { limit, limit_val, location }
                }
            }

            impl<T, F> Validate<F> for $struct_name<T>
            where
                T: Copy + Send + Sync + num_traits::ToPrimitive,
                u64: NumCmp<T>,
                i64: NumCmp<T>,
                f64: NumCmp<T>,
                F: Json,
            {
                fn validate<'i>(
                    &self,
                    instance: &F::Node<'i>,
                    location: &LazyLocation,
                    tracker: Option<&RefTracker>,
                    ctx: &mut ValidationContext,
                ) -> Result<(), ValidationError<'i>> {
                    if Validate::<F>::is_valid(self, instance, ctx) {
                        Ok(())
                    } else {
                        Err(ValidationError::$error_fn_name(
                            self.location.clone(),
                            crate::paths::capture_evaluation_path(tracker, &self.location),
                            location.into(),
                            instance.lazy_value(),
                            self.limit_val.clone(),
                        ))
                    }
                }

                fn is_valid(&self, instance: &F::Node<'_>, _ctx: &mut ValidationContext) -> bool {
                    if let Some(item) = instance.as_number() {
                        $fn_name(&item, self.limit)
                    } else {
                        true
                    }
                }
            }
        )*
    };
}

define_numeric_keywords!(
    Minimum => numeric::ge => minimum,
    Maximum => numeric::le => maximum,
    ExclusiveMinimum => numeric::gt => exclusive_minimum,
    ExclusiveMaximum => numeric::lt => exclusive_maximum,
);

#[cfg(feature = "arbitrary-precision")]
pub(crate) mod bigint_validators {
    use jsonschema_value::JsonNumber;

    use super::{
        numeric, Json, KeywordLocation, LazyLocation, Node, RefTracker, Validate,
        ValidationContext, ValidationError, Value,
    };
    use crate::numeric::bignum::{
        f64_ge_bigfrac, f64_ge_bigint, f64_gt_bigfrac, f64_gt_bigint, f64_le_bigfrac,
        f64_le_bigint, f64_lt_bigfrac, f64_lt_bigint, i64_ge_bigfrac, i64_ge_bigint,
        i64_gt_bigfrac, i64_gt_bigint, i64_le_bigfrac, i64_le_bigint, i64_lt_bigfrac,
        i64_lt_bigint, past_digit_budget, try_parse_bigfraction, u64_ge_bigfrac, u64_ge_bigint,
        u64_gt_bigfrac, u64_gt_bigint, u64_le_bigfrac, u64_le_bigint, u64_lt_bigfrac,
        u64_lt_bigint, Decimal,
    };
    use num_bigint::BigInt;
    use num_traits::ToPrimitive;

    macro_rules! define_bigint_validator {
        ($struct_name:ident, $u64_cmp:path, $i64_cmp:path, $f64_cmp:path, $bigint_op:tt, $error_fn:ident, $infinity_fn:expr) => {
            #[derive(Debug)]
            pub(crate) struct $struct_name {
                pub(super) limit: BigInt,
                pub(super) limit_val: Value,
                pub(super) location: KeywordLocation,
            }

            impl $struct_name {
                pub(crate) fn new(limit: BigInt, limit_val: Value, location: KeywordLocation) -> Self {
                    Self { limit, limit_val, location }
                }
            }

            impl<F: Json> Validate<F> for $struct_name {
                fn validate<'i>(
                    &self,
                    instance: &F::Node<'i>,
                    location: &LazyLocation,
                    tracker: Option<&RefTracker>,
                    ctx: &mut ValidationContext,
                ) -> Result<(), ValidationError<'i>> {
                    if Validate::<F>::is_valid(self, instance, ctx) {
                        Ok(())
                    } else {
                        Err(ValidationError::$error_fn(
                            self.location.clone(),
                            crate::paths::capture_evaluation_path(tracker, &self.location),
                            location.into(),
                            instance.lazy_value(),
                            self.limit_val.clone(),
                        ))
                    }
                }

                fn is_valid(&self, instance: &F::Node<'_>, _ctx: &mut  ValidationContext) -> bool {
                    if let Some(item) = instance.as_number() {
                        if let Some(instance) = past_digit_budget(&item.as_str()) {
                            return instance $bigint_op Decimal::of_integer(&self.limit);
                        }
                        // Try to parse instance as BigInt first
                        if let Some(instance_bigint) = numeric::bignum::try_parse_bigint(&item.to_number()) {
                            // Both are BigInt - direct comparison
                            instance_bigint $bigint_op self.limit
                        } else if let Some(v) = item.as_u64() {
                            $u64_cmp(v, &self.limit)
                        } else if let Some(v) = item.as_i64() {
                            $i64_cmp(v, &self.limit)
                        } else if let Some(v) = item.as_f64() {
                            // Rounding onto the limit's own `f64` loses the side it was on.
                            if self.limit.to_f64() == Some(v) {
                                if let Some(instance_bigfrac) = try_parse_bigfraction(&item.to_number()) {
                                    return instance_bigfrac $bigint_op numeric::bignum::whole(self.limit.clone());
                                }
                            }
                            $f64_cmp(v, &self.limit)
                        } else {
                            // A non-integer past `f64`: compare it as a `BigFraction`.
                            if let Some(instance_bigfrac) = numeric::bignum::try_parse_bigfraction(&item.to_number()) {
                                // Convert BigInt limit to BigFraction for comparison
                                // Use clone to avoid truncation through i128
                                let limit_frac = numeric::bignum::whole(self.limit.clone());
                                instance_bigfrac $bigint_op limit_frac
                            } else {
                                // Unparsable: order it as the infinity of its sign.
                                let is_negative = item.as_str().starts_with('-');
                                $infinity_fn(is_negative)
                            }
                        }
                    } else {
                        true
                    }
                }
            }
        };
    }

    define_bigint_validator!(
        BigIntMinimum,
        u64_ge_bigint,
        i64_ge_bigint,
        f64_ge_bigint,
        >=,
        minimum,
        |is_negative: bool| !is_negative  // For >= and >, positive infinity passes
    );
    define_bigint_validator!(
        BigIntMaximum,
        u64_le_bigint,
        i64_le_bigint,
        f64_le_bigint,
        <=,
        maximum,
        |is_negative: bool| is_negative  // For <= and <, negative infinity passes
    );
    define_bigint_validator!(
        BigIntExclusiveMinimum,
        u64_gt_bigint,
        i64_gt_bigint,
        f64_gt_bigint,
        >,
        exclusive_minimum,
        |is_negative: bool| !is_negative  // For >= and >, positive infinity passes
    );
    define_bigint_validator!(
        BigIntExclusiveMaximum,
        u64_lt_bigint,
        i64_lt_bigint,
        f64_lt_bigint,
        <,
        exclusive_maximum,
        |is_negative: bool| is_negative  // For <= and <, negative infinity passes
    );

    // BigFraction validators for arbitrary precision floats
    use fraction::BigFraction;

    macro_rules! define_bigfrac_validator {
        ($struct_name:ident, $u64_cmp:path, $i64_cmp:path, $f64_cmp:path, $bigfrac_op:tt, $error_fn:ident) => {
            #[derive(Debug)]
            pub(crate) struct $struct_name {
                pub(super) limit: BigFraction,
                pub(super) limit_val: Value,
                pub(super) location: KeywordLocation,
            }

            impl $struct_name {
                pub(crate) fn new(limit: BigFraction, limit_val: Value, location: KeywordLocation) -> Self {
                    Self { limit, limit_val, location }
                }
            }

            impl<F: Json> Validate<F> for $struct_name {
                fn validate<'i>(
                    &self,
                    instance: &F::Node<'i>,
                    location: &LazyLocation,
                    tracker: Option<&RefTracker>,
                    ctx: &mut ValidationContext,
                ) -> Result<(), ValidationError<'i>> {
                    if Validate::<F>::is_valid(self, instance, ctx) {
                        Ok(())
                    } else {
                        Err(ValidationError::$error_fn(
                            self.location.clone(),
                            crate::paths::capture_evaluation_path(tracker, &self.location),
                            location.into(),
                            instance.lazy_value(),
                            self.limit_val.clone(),
                        ))
                    }
                }

                fn is_valid(&self, instance: &F::Node<'_>, _ctx: &mut  ValidationContext) -> bool {
                    if let Some(item) = instance.as_number() {
                        if let Some(instance) = past_digit_budget(&item.as_str()) {
                            if let Some(limit) = Decimal::of_fraction(&self.limit) {
                                return instance $bigfrac_op limit;
                            }
                        }
                        // Try to parse instance as BigFraction for exact precision
                        if let Some(instance_bigfrac) = try_parse_bigfraction(&item.to_number()) {
                            // Both are BigFraction - direct comparison
                            instance_bigfrac $bigfrac_op self.limit
                        } else if let Some(v) = item.as_u64() {
                            $u64_cmp(v, &self.limit)
                        } else if let Some(v) = item.as_i64() {
                            $i64_cmp(v, &self.limit)
                        } else if let Some(instance_bigint) = numeric::bignum::try_parse_bigint(&item.to_number()) {
                            // An integer past i64 is exact as a BigInt, while f64 rounds it onto
                            // limits only a fractional digit separates it from.
                            numeric::bignum::whole(instance_bigint) $bigfrac_op self.limit
                        } else if let Some(v) = item.as_f64() {
                            // Scientific notation or other f64-representable numbers
                            $f64_cmp(v, &self.limit)
                        } else {
                            // No exact form and no `f64`: accepted.
                            true
                        }
                    } else {
                        true
                    }
                }
            }
        };
    }

    define_bigfrac_validator!(
        BigFracMinimum,
        u64_ge_bigfrac,
        i64_ge_bigfrac,
        f64_ge_bigfrac,
        >=,
        minimum
    );
    define_bigfrac_validator!(
        BigFracMaximum,
        u64_le_bigfrac,
        i64_le_bigfrac,
        f64_le_bigfrac,
        <=,
        maximum
    );
    define_bigfrac_validator!(
        BigFracExclusiveMinimum,
        u64_gt_bigfrac,
        i64_gt_bigfrac,
        f64_gt_bigfrac,
        >,
        exclusive_minimum
    );
    define_bigfrac_validator!(
        BigFracExclusiveMaximum,
        u64_lt_bigfrac,
        i64_lt_bigfrac,
        f64_lt_bigfrac,
        <,
        exclusive_maximum
    );

    // Limits with more digits than exact arithmetic takes on.
    macro_rules! define_decimal_validator {
        ($struct_name:ident, $op:tt, $error_fn:ident) => {
            #[derive(Debug)]
            pub(crate) struct $struct_name {
                pub(super) limit: Decimal,
                pub(super) limit_val: Value,
                pub(super) location: KeywordLocation,
            }

            impl $struct_name {
                pub(crate) fn new(limit: Decimal, limit_val: Value, location: KeywordLocation) -> Self {
                    Self { limit, limit_val, location }
                }
            }

            impl<F: Json> Validate<F> for $struct_name {
                fn validate<'i>(
                    &self,
                    instance: &F::Node<'i>,
                    location: &LazyLocation,
                    tracker: Option<&RefTracker>,
                    ctx: &mut ValidationContext,
                ) -> Result<(), ValidationError<'i>> {
                    if Validate::<F>::is_valid(self, instance, ctx) {
                        Ok(())
                    } else {
                        Err(ValidationError::$error_fn(
                            self.location.clone(),
                            crate::paths::capture_evaluation_path(tracker, &self.location),
                            location.into(),
                            instance.lazy_value(),
                            self.limit_val.clone(),
                        ))
                    }
                }

                fn is_valid(&self, instance: &F::Node<'_>, _ctx: &mut ValidationContext) -> bool {
                    instance
                        .as_number()
                        .is_none_or(|item| Decimal::parse(&item.as_str()) $op self.limit)
                }
            }
        };
    }

    define_decimal_validator!(DecimalMinimum, >=, minimum);
    define_decimal_validator!(DecimalMaximum, <=, maximum);
    define_decimal_validator!(DecimalExclusiveMinimum, >, exclusive_minimum);
    define_decimal_validator!(DecimalExclusiveMaximum, <, exclusive_maximum);
}

#[inline]
fn create_validator<T, V, F: Json>(
    ctx: &compiler::Context<F>,
    keyword: BuiltinKeyword,
    limit: T,
    schema: &Value,
) -> CompilationResult<'static, F>
where
    V: From<(T, Value, KeywordLocation)> + Validate<F> + 'static,
{
    let location = ctx.keyword_location(keyword);
    Ok(Box::new(V::from((limit, schema.clone(), location))))
}

fn number_type_error<'a, F: Json>(
    ctx: &compiler::Context<F>,
    keyword: BuiltinKeyword,
    schema: &'a Value,
) -> CompilationResult<'a, F> {
    let location = ctx.location().join(keyword.as_str());
    Err(ValidationError::single_type_error(
        location.clone(),
        location,
        Location::new(),
        LazyInstance::Ready(Cow::Borrowed(schema)),
        JsonType::Number,
    ))
}

macro_rules! create_numeric_validator {
    ($validator_type:ident, $ctx:expr, $keyword:expr, $limit:expr, $schema:expr) => {
        if let Some(limit) = $limit.as_u64() {
            Some(create_validator::<_, $validator_type<u64>, _>(
                $ctx, $keyword, limit, $schema,
            ))
        } else if let Some(limit) = $limit.as_i64() {
            Some(create_validator::<_, $validator_type<i64>, _>(
                $ctx, $keyword, limit, $schema,
            ))
        } else {
            #[cfg(feature = "arbitrary-precision")]
            {
                if let Some(result) = create_bigint_validator($ctx, $keyword, $limit, $schema) {
                    return Some(result);
                }
            }
            if let Some(limit_f64) = $limit.as_f64() {
                Some(create_validator::<_, $validator_type<f64>, _>(
                    $ctx, $keyword, limit_f64, $schema,
                ))
            } else {
                // Past `f64` and not placed exactly (e.g. `1e10000`), so the limit becomes the
                // infinity of its sign. Reachable without `arbitrary-precision` too: another crate
                // in the build can enable `serde_json/arbitrary_precision`.
                let is_negative = jsonschema_value::JsonNumber::as_str($limit).starts_with('-');
                let infinity_limit = if is_negative {
                    f64::NEG_INFINITY
                } else {
                    f64::INFINITY
                };
                Some(create_validator::<_, $validator_type<f64>, _>(
                    $ctx,
                    $keyword,
                    infinity_limit,
                    $schema,
                ))
            }
        }
    };
}

#[cfg(feature = "arbitrary-precision")]
fn create_bigint_validator<F: Json>(
    ctx: &compiler::Context<F>,
    keyword: BuiltinKeyword,
    limit: &serde_json::Number,
    schema: &Value,
) -> Option<CompilationResult<'static, F>> {
    use bigint_validators::{
        BigFracExclusiveMaximum, BigFracExclusiveMinimum, BigFracMaximum, BigFracMinimum,
        BigIntExclusiveMaximum, BigIntExclusiveMinimum, BigIntMaximum, BigIntMinimum,
        DecimalExclusiveMaximum, DecimalExclusiveMinimum, DecimalMaximum, DecimalMinimum,
    };

    if let Some(decimal_limit) = numeric::bignum::past_digit_budget(limit.as_str()) {
        let location = ctx.keyword_location(keyword);
        let validator: Box<dyn Validate<F>> = match keyword {
            BuiltinKeyword::Minimum => {
                Box::new(DecimalMinimum::new(decimal_limit, schema.clone(), location))
            }
            BuiltinKeyword::Maximum => {
                Box::new(DecimalMaximum::new(decimal_limit, schema.clone(), location))
            }
            BuiltinKeyword::ExclusiveMinimum => Box::new(DecimalExclusiveMinimum::new(
                decimal_limit,
                schema.clone(),
                location,
            )),
            BuiltinKeyword::ExclusiveMaximum => Box::new(DecimalExclusiveMaximum::new(
                decimal_limit,
                schema.clone(),
                location,
            )),
            _ => return None,
        };
        return Some(Ok(validator));
    }

    // Try BigInt first for large integers
    if let Some(bigint_limit) = numeric::bignum::try_parse_bigint(limit) {
        let location = ctx.keyword_location(keyword);
        let validator: Box<dyn Validate<F>> = match keyword {
            BuiltinKeyword::Minimum => {
                Box::new(BigIntMinimum::new(bigint_limit, schema.clone(), location))
            }
            BuiltinKeyword::Maximum => {
                Box::new(BigIntMaximum::new(bigint_limit, schema.clone(), location))
            }
            BuiltinKeyword::ExclusiveMinimum => Box::new(BigIntExclusiveMinimum::new(
                bigint_limit,
                schema.clone(),
                location,
            )),
            BuiltinKeyword::ExclusiveMaximum => Box::new(BigIntExclusiveMaximum::new(
                bigint_limit,
                schema.clone(),
                location,
            )),
            _ => return None,
        };
        return Some(Ok(validator));
    }

    // If not a BigInt, try BigFraction for exact decimal precision
    if let Some(bigfrac_limit) = numeric::bignum::try_parse_bigfraction(limit) {
        let location = ctx.keyword_location(keyword);
        let validator: Box<dyn Validate<F>> = match keyword {
            BuiltinKeyword::Minimum => {
                Box::new(BigFracMinimum::new(bigfrac_limit, schema.clone(), location))
            }
            BuiltinKeyword::Maximum => {
                Box::new(BigFracMaximum::new(bigfrac_limit, schema.clone(), location))
            }
            BuiltinKeyword::ExclusiveMinimum => Box::new(BigFracExclusiveMinimum::new(
                bigfrac_limit,
                schema.clone(),
                location,
            )),
            BuiltinKeyword::ExclusiveMaximum => Box::new(BigFracExclusiveMaximum::new(
                bigfrac_limit,
                schema.clone(),
                location,
            )),
            _ => return None,
        };
        return Some(Ok(validator));
    }

    None
}

#[inline]
pub(crate) fn compile_minimum<'a, F: Json>(
    ctx: &compiler::Context<F>,
    _: &'a Map<String, Value>,
    schema: &'a Value,
) -> Option<CompilationResult<'a, F>> {
    match schema {
        Value::Number(limit) => {
            create_numeric_validator!(Minimum, ctx, BuiltinKeyword::Minimum, limit, schema)
        }
        _ => Some(number_type_error(ctx, BuiltinKeyword::Minimum, schema)),
    }
}

#[inline]
pub(crate) fn compile_maximum<'a, F: Json>(
    ctx: &compiler::Context<F>,
    _: &'a Map<String, Value>,
    schema: &'a Value,
) -> Option<CompilationResult<'a, F>> {
    match schema {
        Value::Number(limit) => {
            create_numeric_validator!(Maximum, ctx, BuiltinKeyword::Maximum, limit, schema)
        }
        _ => Some(number_type_error(ctx, BuiltinKeyword::Maximum, schema)),
    }
}

#[inline]
pub(crate) fn compile_exclusive_minimum<'a, F: Json>(
    ctx: &compiler::Context<F>,
    _: &'a Map<String, Value>,
    schema: &'a Value,
) -> Option<CompilationResult<'a, F>> {
    match schema {
        Value::Number(limit) => {
            create_numeric_validator!(
                ExclusiveMinimum,
                ctx,
                BuiltinKeyword::ExclusiveMinimum,
                limit,
                schema
            )
        }
        _ => Some(number_type_error(
            ctx,
            BuiltinKeyword::ExclusiveMinimum,
            schema,
        )),
    }
}

#[inline]
pub(crate) fn compile_exclusive_maximum<'a, F: Json>(
    ctx: &compiler::Context<F>,
    _: &'a Map<String, Value>,
    schema: &'a Value,
) -> Option<CompilationResult<'a, F>> {
    match schema {
        Value::Number(limit) => {
            create_numeric_validator!(
                ExclusiveMaximum,
                ctx,
                BuiltinKeyword::ExclusiveMaximum,
                limit,
                schema
            )
        }
        _ => Some(number_type_error(
            ctx,
            BuiltinKeyword::ExclusiveMaximum,
            schema,
        )),
    }
}

#[cfg(test)]
mod tests {
    use crate::tests_util;
    #[cfg(feature = "arbitrary-precision")]
    use crate::tests_util::parse_json;
    use referencing::Draft;
    use serde_json::{json, Value};
    use test_case::test_case;

    #[test_case(&json!({"minimum": 1_u64 << 54}), &json!((1_u64 << 54) - 1))]
    #[test_case(&json!({"minimum": 1_i64 << 54}), &json!((1_i64 << 54) - 1))]
    #[test_case(&json!({"maximum": 1_u64 << 54}), &json!((1_u64 << 54) + 1))]
    #[test_case(&json!({"maximum": 1_i64 << 54}), &json!((1_i64 << 54) + 1))]
    #[test_case(&json!({"exclusiveMinimum": 1_u64 << 54}), &json!(1_u64 << 54))]
    #[test_case(&json!({"exclusiveMinimum": 1_i64 << 54}), &json!(1_i64 << 54))]
    #[test_case(&json!({"exclusiveMinimum": 1_u64 << 54}), &json!((1_u64 << 54) - 1))]
    #[test_case(&json!({"exclusiveMinimum": 1_i64 << 54}), &json!((1_i64 << 54) - 1))]
    #[test_case(&json!({"exclusiveMaximum": 1_u64 << 54}), &json!(1_u64 << 54))]
    #[test_case(&json!({"exclusiveMaximum": 1_i64 << 54}), &json!(1_i64 << 54))]
    #[test_case(&json!({"exclusiveMaximum": 1_u64 << 54}), &json!((1_u64 << 54) + 1))]
    #[test_case(&json!({"exclusiveMaximum": 1_i64 << 54}), &json!((1_i64 << 54) + 1))]
    fn is_not_valid(schema: &Value, instance: &Value) {
        tests_util::is_not_valid(schema, instance);
    }

    #[test_case(&json!({"minimum": 5}), &json!(1), "/minimum")]
    #[test_case(&json!({"minimum": 6}), &json!(1), "/minimum")]
    #[test_case(&json!({"minimum": 7}), &json!(1), "/minimum")]
    #[test_case(&json!({"maximum": 5}), &json!(10), "/maximum")]
    #[test_case(&json!({"maximum": 6}), &json!(10), "/maximum")]
    #[test_case(&json!({"maximum": 7}), &json!(10), "/maximum")]
    #[test_case(&json!({"exclusiveMinimum": 5}), &json!(1), "/exclusiveMinimum")]
    #[test_case(&json!({"exclusiveMinimum": 6}), &json!(1), "/exclusiveMinimum")]
    #[test_case(&json!({"exclusiveMinimum": 7}), &json!(1), "/exclusiveMinimum")]
    #[test_case(&json!({"exclusiveMaximum": 5}), &json!(7), "/exclusiveMaximum")]
    #[test_case(&json!({"exclusiveMaximum": -1}), &json!(7), "/exclusiveMaximum")]
    #[test_case(&json!({"exclusiveMaximum": -1.0}), &json!(7), "/exclusiveMaximum")]
    fn location(schema: &Value, instance: &Value, expected: &str) {
        tests_util::assert_schema_location(schema, instance, expected);
    }

    // In Draft 4 `exclusiveMinimum` and `exclusiveMaximum` are flags beside the limit. The pair has
    // one result, at the flag when it is `true`.
    #[test_case(r#"{"minimum": 1, "exclusiveMinimum": true}"#, "2", &[("exclusiveMinimum", None)]; "above minimum")]
    #[test_case(r#"{"minimum": 1, "exclusiveMinimum": true}"#, "1", &[("exclusiveMinimum", Some("1 is less than or equal to the minimum of 1"))]; "at minimum")]
    #[test_case(r#"{"minimum": 1, "exclusiveMinimum": true}"#, "0", &[("exclusiveMinimum", Some("0 is less than or equal to the minimum of 1"))]; "below minimum")]
    #[test_case(r#"{"minimum": 1, "exclusiveMinimum": true}"#, r#""a""#, &[("exclusiveMinimum", None)]; "not a number")]
    #[test_case(r#"{"maximum": 1, "exclusiveMaximum": true}"#, "0", &[("exclusiveMaximum", None)]; "below maximum")]
    #[test_case(r#"{"maximum": 1, "exclusiveMaximum": true}"#, "1", &[("exclusiveMaximum", Some("1 is greater than or equal to the maximum of 1"))]; "at maximum")]
    #[test_case(r#"{"minimum": 1, "exclusiveMinimum": false}"#, "0", &[("minimum", Some("0 is less than the minimum of 1"))]; "false flag below minimum")]
    #[test_case(r#"{"maximum": 1, "exclusiveMaximum": false}"#, "2", &[("maximum", Some("2 is greater than the maximum of 1"))]; "false flag above maximum")]
    #[test_case(r#"{"minimum": 1, "exclusiveMinimum": true, "maximum": 5}"#, "6", &[("maximum", Some("6 is greater than the maximum of 5")), ("exclusiveMinimum", None)]; "one flag of two limits")]
    fn draft4_flag_outputs(schema: &str, instance: &str, expected: &[(&str, Option<&str>)]) {
        tests_util::assert_keyword_outputs(
            Draft::Draft4,
            &serde_json::from_str(schema).expect("valid JSON"),
            &serde_json::from_str(instance).expect("valid JSON"),
            expected,
        );
    }

    // Tests for arbitrary-precision feature - valid cases
    #[cfg(feature = "arbitrary-precision")]
    #[test_case(r#"{"minimum": 18446744073709551616}"#, r"18446744073709551617"; "minimum valid above u64_max")]
    #[test_case(r#"{"minimum": -9223372036854775809}"#, r"-9223372036854775808"; "minimum valid below i64_min")]
    #[test_case(r#"{"maximum": 18446744073709551616}"#, r"18446744073709551615"; "maximum valid below limit")]
    #[test_case(r#"{"exclusiveMinimum": 18446744073709551616}"#, r"18446744073709551617"; "exclusive_minimum valid")]
    #[test_case(r#"{"exclusiveMaximum": 18446744073709551616}"#, r"18446744073709551615"; "exclusive_maximum valid")]
    #[test_case(r#"{"minimum": 18446744073709551616}"#, "1e20"; "scientific notation above bigint minimum")]
    #[test_case(r#"{"maximum": 18446744073709551616}"#, "1e15"; "scientific notation below bigint maximum")]
    #[test_case(r#"{"minimum": 0}"#, "1e1000"; "minimum with huge positive number")]
    #[test_case(r#"{"minimum": -1e100}"#, "1e1000"; "minimum with huge positive above limit")]
    #[test_case(r#"{"exclusiveMinimum": 0}"#, "1e1000"; "exclusive minimum with huge positive")]
    #[test_case(r#"{"minimum": 18446744073709551616}"#, "1e20"; "bigint minimum with huge instance valid")]
    #[test_case(r#"{"maximum": 18446744073709551616}"#, "1e15"; "bigint maximum with huge instance valid")]
    #[test_case(r#"{"exclusiveMinimum": 18446744073709551616}"#, "1e25"; "bigint exclusive minimum with huge instance valid")]
    #[test_case(r#"{"minimum": 0}"#, "1e10000"; "infinity positive above minimum")]
    #[test_case(r#"{"maximum": 0}"#, "-1e10000"; "infinity negative below maximum")]
    #[test_case(r#"{"minimum": -100}"#, "1e10000"; "infinity positive above negative minimum")]
    #[test_case(r#"{"maximum": 100}"#, "-1e10000"; "infinity negative below positive maximum")]
    #[test_case(r#"{"minimum": 18446744073709551616}"#, "1e10000"; "infinity above bigint minimum")]
    #[test_case(r#"{"maximum": 18446744073709551616}"#, "-1e10000"; "infinity below bigint maximum")]
    #[test_case(r#"{"exclusiveMaximum": -9223372036854775808}"#, r"-9223372036854775809"; "exclusive_maximum valid just below i64_min limit")]
    #[test_case(r#"{"maximum": -9223372036854775808}"#, r"-9223372036854775809"; "maximum valid below i64_min limit")]
    #[test_case(r#"{"minimum": 18446744073709551615}"#, r"18446744073709551616"; "minimum valid just above u64_max limit")]
    #[test_case(r#"{"maximum": 1e2000000}"#, r"18446744073709551616"; "bigint instance below infinity maximum")]
    #[test_case(r#"{"minimum": -1e2000000}"#, r"-9223372036854775809"; "bigint instance above negative infinity minimum")]
    // Exponents below the f64 subnormal range underflow to a signed zero; the exact value still
    // sits strictly on one side of the limit.
    #[test_case(r#"{"exclusiveMinimum": 0}"#, "1e-400"; "underflowing positive above exclusive zero minimum")]
    #[test_case(r#"{"exclusiveMaximum": 0}"#, "-1e-400"; "underflowing negative below exclusive zero maximum")]
    #[test_case(r#"{"minimum": 0}"#, "1e-400"; "underflowing positive above zero minimum")]
    #[test_case(r#"{"maximum": 0}"#, "-1e-400"; "underflowing negative below zero maximum")]
    #[test_case(r#"{"maximum": 1}"#, "0.99999999999999999999999"; "instance f64 rounds onto an integer maximum")]
    // Past 2^53 an instance and a limit that differ can round to the same `f64`.
    #[test_case(r#"{"minimum": 9007199254740993}"#, "9007199254740993.0"; "integer minimum vs equal instance with fraction")]
    #[test_case(r#"{"exclusiveMinimum": 9007199254740992.0}"#, "9007199254740992.5"; "exclusive minimum with fraction vs instance above")]
    #[test_case(r#"{"$schema": "http://json-schema.org/draft-04/schema#", "minimum": 9007199254740992.0, "exclusiveMinimum": true}"#, "9007199254740992.5"; "draft 4 exclusive minimum with fraction vs instance above")]
    fn is_valid_arbitrary_precision(schema_json: &str, instance_json: &str) {
        let schema = parse_json(schema_json);
        let instance = parse_json(instance_json);
        tests_util::is_valid(&schema, &instance);
    }

    // Tests for arbitrary-precision feature - invalid cases
    #[cfg(feature = "arbitrary-precision")]
    #[test_case(r#"{"minimum": 18446744073709551616}"#, r"18446744073709551615"; "minimum invalid at u64_max")]
    #[test_case(r#"{"maximum": 18446744073709551616}"#, r"18446744073709551617"; "maximum invalid above limit")]
    #[test_case(r#"{"exclusiveMinimum": 18446744073709551616}"#, r"18446744073709551616"; "exclusive_minimum invalid at boundary")]
    #[test_case(r#"{"exclusiveMaximum": 18446744073709551616}"#, r"18446744073709551617"; "exclusive_maximum invalid above limit")]
    #[test_case(r#"{"minimum": 18446744073709551616}"#, "1e10"; "scientific notation below bigint minimum")]
    #[test_case(r#"{"maximum": 18446744073709551616}"#, "1e25"; "scientific notation above bigint maximum")]
    #[test_case(r#"{"maximum": 1e100}"#, "1e1000"; "maximum with huge number above limit")]
    #[test_case(r#"{"exclusiveMaximum": 1e100}"#, "1e1000"; "exclusive maximum with huge number")]
    #[test_case(r#"{"minimum": 1e100}"#, "-1e1000"; "minimum with huge negative below limit")]
    #[test_case(r#"{"minimum": 18446744073709551616}"#, "1e10"; "bigint minimum with huge instance invalid")]
    #[test_case(r#"{"maximum": 18446744073709551616}"#, "1e25"; "bigint maximum with huge instance invalid")]
    #[test_case(r#"{"exclusiveMaximum": 18446744073709551616}"#, "1e25"; "bigint exclusive maximum with huge instance invalid")]
    #[test_case(r#"{"maximum": 0}"#, "1e10000"; "infinity positive above maximum")]
    #[test_case(r#"{"minimum": 0}"#, "-1e10000"; "infinity negative below minimum")]
    #[test_case(r#"{"exclusiveMaximum": 100}"#, "1e10000"; "infinity positive above exclusive maximum")]
    #[test_case(r#"{"exclusiveMinimum": -100}"#, "-1e10000"; "infinity negative below exclusive minimum")]
    #[test_case(r#"{"maximum": 18446744073709551616}"#, "1e10000"; "infinity above bigint maximum")]
    #[test_case(r#"{"minimum": 18446744073709551616}"#, "-1e10000"; "infinity below bigint minimum")]
    #[test_case(r#"{"minimum": -9223372036854775808}"#, r"-9223372036854775809"; "minimum invalid just below i64_min limit")]
    #[test_case(r#"{"minimum": -9223372036854775808}"#, r"-9223372036854776807"; "minimum invalid within f64 rounding window below i64_min")]
    #[test_case(r#"{"exclusiveMinimum": -9223372036854775808}"#, r"-9223372036854775809"; "exclusive_minimum invalid below i64_min limit")]
    #[test_case(r#"{"maximum": 18446744073709551615}"#, r"18446744073709551616"; "maximum invalid just above u64_max limit")]
    #[test_case(r#"{"minimum": 1e2000000}"#, r"18446744073709551616"; "bigint instance below infinity minimum")]
    #[test_case(r#"{"maximum": -1e2000000}"#, r"-9223372036854775809"; "bigint instance above negative infinity maximum")]
    #[test_case(r#"{"maximum": -10000000000000000000000000.1}"#, r"-10000000000000000000000000"; "bigint instance above a fractional maximum f64 rounds onto it")]
    #[test_case(r#"{"minimum": 10000000000000000000000000.1}"#, r"10000000000000000000000000"; "bigint instance below a fractional minimum f64 rounds onto it")]
    // Exponents below the f64 subnormal range underflow to a signed zero; the exact value still
    // sits strictly on one side of the limit.
    #[test_case(r#"{"maximum": 0}"#, "1e-400"; "underflowing positive above zero maximum")]
    #[test_case(r#"{"minimum": 0}"#, "-1e-400"; "underflowing negative below zero minimum")]
    #[test_case(r#"{"exclusiveMaximum": 0}"#, "1e-400"; "underflowing positive above exclusive zero maximum")]
    #[test_case(r#"{"exclusiveMinimum": 0}"#, "-1e-400"; "underflowing negative below exclusive zero minimum")]
    #[test_case(r#"{"minimum": 1}"#, "0.99999999999999999999999"; "instance f64 rounds onto an integer minimum")]
    // Past 2^53 an instance and a limit that differ can round to the same `f64`.
    #[test_case(r#"{"exclusiveMaximum": 9007199254740993}"#, "9007199254740993.0"; "integer exclusive maximum vs equal instance with fraction")]
    #[test_case(r#"{"minimum": 9007199254740993.0}"#, "9007199254740992.5"; "minimum with fraction vs instance below")]
    #[test_case(r#"{"minimum": 9007199254740992.0}"#, "9007199254740991.5"; "minimum at 2^53 with fraction vs instance below")]
    #[test_case(r#"{"minimum": 18446744073709551615.0}"#, "18446744073709551614.5"; "minimum at u64 max with fraction vs instance below")]
    #[test_case(r#"{"maximum": 9007199254740992.0}"#, "9007199254740992.5"; "maximum with fraction vs instance above")]
    #[test_case(r#"{"$schema": "http://json-schema.org/draft-04/schema#", "maximum": 9007199254740993, "exclusiveMaximum": true}"#, "9007199254740993.0"; "draft 4 exclusive maximum vs equal instance with fraction")]
    fn is_not_valid_arbitrary_precision(schema_json: &str, instance_json: &str) {
        let schema = parse_json(schema_json);
        let instance = parse_json(instance_json);
        tests_util::is_not_valid(&schema, &instance);
    }

    // A `BigInt` limit past `i128` against integer instances
    #[cfg(feature = "arbitrary-precision")]
    #[test]
    fn bigint_limit_exceeds_i128_with_fraction() {
        // 10^50 is past `i128::MAX` (~1.7e38)
        let limit = "1".to_string() + &"0".repeat(50);
        let schema_min = parse_json(&format!(r#"{{"minimum": {limit}}}"#));

        // Instance slightly below limit (10^50 - 1), should be INVALID
        let instance_below = "9".to_string() + &"9".repeat(49);
        let instance = parse_json(&instance_below);
        tests_util::is_not_valid(&schema_min, &instance);

        // Instance equal to limit, should be VALID
        let instance = parse_json(&limit);
        tests_util::is_valid(&schema_min, &instance);

        // Test maximum as well
        let schema_max = parse_json(&format!(r#"{{"maximum": {limit}}}"#));

        // Instance above the limit (10^51 + 1) is rejected
        let instance_above = "1".to_string() + &"0".repeat(50) + "1";
        let instance = parse_json(&instance_above);
        tests_util::is_not_valid(&schema_max, &instance);
    }

    // Limits past `f64` build without a panic.
    #[cfg(feature = "arbitrary-precision")]
    #[test_case(r#"{"minimum": 1e10000}"#, "999999999999"; "huge positive scientific notation minimum")]
    #[test_case(r#"{"maximum": 1e10000}"#, "999999999999"; "huge positive scientific notation maximum")]
    #[test_case(r#"{"minimum": -1e10000}"#, "999999999999"; "huge negative scientific notation minimum")]
    #[test_case(r#"{"maximum": -1e10000}"#, "999999999999"; "huge negative scientific notation maximum")]
    #[test_case(r#"{"exclusiveMinimum": 1e10000}"#, "999999999999"; "huge positive scientific notation exclusive minimum")]
    #[test_case(r#"{"exclusiveMaximum": 1e10000}"#, "999999999999"; "huge positive scientific notation exclusive maximum")]
    #[test_case(r#"{"exclusiveMinimum": -1e10000}"#, "999999999999"; "huge negative scientific notation exclusive minimum")]
    #[test_case(r#"{"exclusiveMaximum": -1e10000}"#, "999999999999"; "huge negative scientific notation exclusive maximum")]
    fn extreme_scientific_notation_schema_limits_no_panic(schema_json: &str, instance_json: &str) {
        // This test ensures compilation doesn't panic when schema limits exceed f64 range
        let schema = parse_json(schema_json);
        let instance = parse_json(instance_json);
        let compiled = crate::validator_for(&schema);
        assert!(compiled.is_ok(), "Schema compilation should not panic");

        // Also verify validation works
        let validator = compiled.unwrap();
        let _ = validator.is_valid(&instance);
    }

    // Test validation behavior with extremely large scientific notation schema limits
    #[cfg(feature = "arbitrary-precision")]
    #[test_case(r#"{"minimum": 1e10000}"#, "999999999999", false; "normal number vs huge positive minimum")]
    #[test_case(r#"{"maximum": 1e10000}"#, "999999999999", true; "normal number vs huge positive maximum")]
    #[test_case(r#"{"minimum": -1e10000}"#, "999999999999", true; "normal number vs huge negative minimum")]
    #[test_case(r#"{"maximum": -1e10000}"#, "999999999999", false; "normal number vs huge negative maximum")]
    fn extreme_scientific_notation_schema_limits_validation(
        schema_json: &str,
        instance_json: &str,
        expected_valid: bool,
    ) {
        let schema = parse_json(schema_json);
        let instance = parse_json(instance_json);
        tests_util::assert_validity(&schema, &instance, expected_valid);
    }

    #[test_case("minimum")]
    #[test_case("maximum")]
    #[test_case("exclusiveMinimum")]
    #[test_case("exclusiveMaximum")]
    fn malformed(keyword: &str) {
        tests_util::assert_compile_error(
            &json!({keyword: "a"}),
            "\"a\" is not of type \"number\"",
            &format!("/{keyword}"),
        );
    }
}
