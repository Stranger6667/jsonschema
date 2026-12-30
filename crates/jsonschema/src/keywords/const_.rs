use crate::{
    compiler,
    error::ValidationError,
    keywords::{BuiltinKeyword, CompilationResult, CompiledKeyword, KeywordResult},
    validator::{Validate, ValidationContext},
    Array, Json, Node,
};
use serde_json::{Map, Value};
use std::{marker::PhantomData, sync::Arc};

use crate::paths::{KeywordLocation, LazyLocation, RefTracker};

/// How an instance is compared with a `const` value of one JSON type.
trait ConstType: Send + Sync + 'static {
    fn is_equal<F: Json>(instance: &F::Node<'_>, expected: &Value) -> bool;
}

struct ConstArray;

impl ConstType for ConstArray {
    #[inline]
    fn is_equal<F: Json>(instance: &F::Node<'_>, expected: &Value) -> bool {
        if let (Some(items), Some(expected)) = (instance.as_array(), expected.as_array()) {
            items.len() == expected.len()
                && items
                    .elements()
                    .zip(expected)
                    .all(|(item, expected)| item.equals_value(expected))
        } else {
            false
        }
    }
}

struct ConstBoolean;

impl ConstType for ConstBoolean {
    #[inline]
    fn is_equal<F: Json>(instance: &F::Node<'_>, expected: &Value) -> bool {
        instance.as_boolean() == expected.as_bool()
    }
}

struct ConstNull;

impl ConstType for ConstNull {
    #[inline]
    fn is_equal<F: Json>(instance: &F::Node<'_>, _expected: &Value) -> bool {
        instance.is_null()
    }
}

struct ConstNumber;

impl ConstType for ConstNumber {
    #[allow(clippy::inline_always)]
    #[inline(always)]
    fn is_equal<F: Json>(instance: &F::Node<'_>, expected: &Value) -> bool {
        if let (Some(item), Some(expected)) = (instance.as_number(), expected.as_number()) {
            crate::cmp::equal_numbers(&item, expected)
        } else {
            false
        }
    }
}

struct ConstObject;

impl ConstType for ConstObject {
    #[inline]
    fn is_equal<F: Json>(instance: &F::Node<'_>, expected: &Value) -> bool {
        instance.equals_value(expected)
    }
}

struct ConstString;

impl ConstType for ConstString {
    #[inline]
    fn is_equal<F: Json>(instance: &F::Node<'_>, expected: &Value) -> bool {
        if let Some(item) = instance.as_string() {
            expected.as_str() == Some(item.as_ref())
        } else {
            false
        }
    }
}

struct ConstValidator<T> {
    // Written as in the schema, which keeps the error message free of precision loss
    value: Arc<Value>,
    location: KeywordLocation,
    const_type: PhantomData<T>,
}

impl<T: ConstType> ConstValidator<T> {
    #[inline]
    fn compile<F: Json>(value: &Value, location: KeywordLocation) -> CompilationResult<'_, F> {
        Ok(Box::new(ConstValidator::<T> {
            value: Arc::new(value.clone()),
            location,
            const_type: PhantomData,
        }))
    }
}

impl<F: Json, T: ConstType> Validate<F> for ConstValidator<T> {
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
            Err(ValidationError::constant(
                self.location.clone(),
                crate::paths::capture_evaluation_path(tracker, &self.location),
                location.into(),
                instance.lazy_value(),
                &self.value,
            ))
        }
    }

    #[inline]
    fn is_valid(&self, instance: &F::Node<'_>, _ctx: &mut ValidationContext) -> bool {
        T::is_equal::<F>(instance, &self.value)
    }
}

#[inline]
pub(crate) fn compile<'a, F: Json>(
    ctx: &compiler::Context<F>,
    _: &'a Map<String, Value>,
    schema: &'a Value,
) -> KeywordResult<'a, F> {
    let location = ctx.keyword_location(BuiltinKeyword::Const);
    match schema {
        Value::Array(_) => ConstValidator::<ConstArray>::compile(schema, location),
        Value::Bool(_) => ConstValidator::<ConstBoolean>::compile(schema, location),
        Value::Null => ConstValidator::<ConstNull>::compile(schema, location),
        Value::Number(_) => ConstValidator::<ConstNumber>::compile(schema, location),
        Value::Object(_) => ConstValidator::<ConstObject>::compile(schema, location),
        Value::String(_) => ConstValidator::<ConstString>::compile(schema, location),
    }
    .map(CompiledKeyword::Check)
}

#[cfg(test)]
mod tests {
    use crate::tests_util;
    use serde_json::{json, Value};
    use test_case::test_case;

    #[test_case(&json!({"const": 1}), &json!(2), "/const")]
    #[test_case(&json!({"const": null}), &json!(3), "/const")]
    #[test_case(&json!({"const": false}), &json!(4), "/const")]
    #[test_case(&json!({"const": []}), &json!(5), "/const")]
    #[test_case(&json!({"const": {}}), &json!(6), "/const")]
    #[test_case(&json!({"const": ""}), &json!(7), "/const")]
    fn location(schema: &Value, instance: &Value, expected: &str) {
        tests_util::assert_schema_location(schema, instance, expected);
    }

    #[cfg(feature = "arbitrary-precision")]
    mod arbitrary_precision {
        use crate::tests_util::{self, parse_json};
        use test_case::test_case;

        #[test_case(r#"{"const": 18446744073709551617}"#, "18446744073709551617", true; "large int exact match")]
        #[test_case(r#"{"const": 18446744073709551617}"#, "18446744073709551616", false; "large int different by one")]
        #[test_case(r#"{"const": 18446744073709551617}"#, "18446744073709551618", false; "large int different by one above")]
        #[test_case(r#"{"const": -9223372036854775809}"#, "-9223372036854775809", true; "large negative int match")]
        #[test_case(r#"{"const": -9223372036854775809}"#, "-9223372036854775808", false; "large negative int different")]
        #[test_case(r#"{"const": 0.1}"#, "0.1", true; "decimal exact match")]
        #[test_case(r#"{"const": 0.1}"#, "0.10000000000000001", false; "decimal precision difference")]
        fn const_arbitrary_precision(schema_json: &str, instance_json: &str, expected_valid: bool) {
            let schema = parse_json(schema_json);
            let instance = parse_json(instance_json);
            tests_util::assert_validity(&schema, &instance, expected_valid);
        }
    }
}
