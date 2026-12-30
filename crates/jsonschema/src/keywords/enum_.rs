use crate::{
    compiler,
    error::ValidationError,
    hash::AHashSet,
    keywords::{
        BuiltinKeyword, CompilationResult, CompiledKeyword, KeywordResult, NotNullable,
        Nullability, Nullable,
    },
    paths::{KeywordLocation, LazyLocation, Location, RefTracker},
    properties::{KeyHead, PropertyName},
    types::{JsonType, JsonTypeSet},
    validator::{Validate, ValidationContext},
    Json, LazyInstance, Node,
};
use jsonschema_value::JsonNumber;
use serde_json::{Map, Value};
use std::{
    borrow::Cow,
    marker::PhantomData,
    sync::{Arc, OnceLock},
};

const STRING_ENUM_THRESHOLD: usize = 10;

/// Marks an array without `null`; no array is long enough to have this position.
const NO_NULL: usize = usize::MAX;

/// The `enum` array that errors report, rebuilt from a validator's items on the first error, so a
/// build does not keep a second copy of it.
#[derive(Debug)]
struct EnumOptions {
    built: OnceLock<Arc<Value>>,
    /// Where the array holds `null`, for items that leave it out.
    null: usize,
}

impl EnumOptions {
    /// Options for items that hold the whole array.
    fn complete() -> EnumOptions {
        EnumOptions {
            built: OnceLock::new(),
            null: NO_NULL,
        }
    }

    /// Options for items that leave out the `null`s of `array`.
    fn without_nulls(array: &[Value]) -> EnumOptions {
        let mut nulls = (0..array.len()).filter(|&position| array[position].is_null());
        let null = nulls.next().unwrap_or(NO_NULL);
        if nulls.next().is_some() {
            // One position cannot describe several `null`s.
            return EnumOptions {
                built: OnceLock::from(Arc::new(Value::Array(array.to_vec()))),
                null: NO_NULL,
            };
        }
        EnumOptions {
            built: OnceLock::new(),
            null,
        }
    }

    /// The array, given the items in their order.
    fn get(&self, items: impl FnOnce() -> Vec<Value>) -> &Arc<Value> {
        self.built.get_or_init(|| {
            let mut array = items();
            if self.null != NO_NULL {
                array.insert(self.null, Value::Null);
            }
            Arc::new(Value::Array(array))
        })
    }
}

#[derive(Debug)]
pub(crate) struct EnumValidator {
    options: EnumOptions,
    // Types that occur in items
    types: JsonTypeSet,
    items: Vec<Value>,
    location: KeywordLocation,
}

impl EnumValidator {
    #[inline]
    pub(crate) fn compile<F: Json>(
        items: &[Value],
        location: KeywordLocation,
    ) -> CompilationResult<'_, F> {
        let mut types = JsonTypeSet::empty();
        for item in items {
            types = types.insert(JsonType::from(item));
        }
        Ok(Box::new(EnumValidator {
            options: EnumOptions::complete(),
            items: items.to_vec(),
            types,
            location,
        }))
    }
}

impl<F: Json> Validate<F> for EnumValidator {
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
            Err(ValidationError::enumeration(
                self.location.clone(),
                crate::paths::capture_evaluation_path(tracker, &self.location),
                location.into(),
                instance.lazy_value(),
                self.options.get(|| self.items.clone()),
            ))
        }
    }

    fn is_valid(&self, instance: &F::Node<'_>, _ctx: &mut ValidationContext) -> bool {
        // An instance of a type no option has matches none.
        self.types.contains_value_type::<F>(instance)
            && self.items.iter().any(|item| instance.equals_value(item))
    }
}

#[derive(Debug)]
pub(crate) struct SingleValueEnumValidator {
    value: Value,
    options: EnumOptions,
    location: KeywordLocation,
}

impl SingleValueEnumValidator {
    #[inline]
    pub(crate) fn compile<F: Json>(
        value: &Value,
        location: KeywordLocation,
    ) -> CompilationResult<'_, F> {
        Ok(Box::new(SingleValueEnumValidator {
            options: EnumOptions::complete(),
            value: value.clone(),
            location,
        }))
    }
}

impl<F: Json> Validate<F> for SingleValueEnumValidator {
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
            Err(ValidationError::enumeration(
                self.location.clone(),
                crate::paths::capture_evaluation_path(tracker, &self.location),
                location.into(),
                instance.lazy_value(),
                self.options.get(|| vec![self.value.clone()]),
            ))
        }
    }

    fn is_valid(&self, instance: &F::Node<'_>, _ctx: &mut ValidationContext) -> bool {
        instance.equals_value(&self.value)
    }
}

#[derive(Debug)]
pub(crate) struct SmallStringEnumValidator<N> {
    options: EnumOptions,
    items: Vec<PropertyName>,
    location: KeywordLocation,
    nullability: PhantomData<N>,
}

impl<N: Nullability> SmallStringEnumValidator<N> {
    #[inline]
    pub(crate) fn compile<F: Json>(
        items: &[Value],
        location: KeywordLocation,
    ) -> CompilationResult<'_, F> {
        Ok(Box::new(SmallStringEnumValidator::<N> {
            options: EnumOptions::without_nulls(items),
            items: items
                .iter()
                .filter_map(Value::as_str)
                .map(PropertyName::new)
                .collect(),
            location,
            nullability: PhantomData,
        }))
    }
}

impl<F: Json, N: Nullability> Validate<F> for SmallStringEnumValidator<N> {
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
            Err(ValidationError::enumeration(
                self.location.clone(),
                crate::paths::capture_evaluation_path(tracker, &self.location),
                location.into(),
                instance.lazy_value(),
                self.options.get(|| {
                    self.items
                        .iter()
                        .map(|item| Value::String(item.as_str().to_owned()))
                        .collect()
                }),
            ))
        }
    }

    fn is_valid(&self, instance: &F::Node<'_>, _ctx: &mut ValidationContext) -> bool {
        if let Some(s) = instance.as_string() {
            let s = s.as_ref();
            let head = KeyHead::of(s);
            self.items.iter().any(|item| item.matches(head, s))
        } else {
            N::ACCEPTS_NULL && instance.is_null()
        }
    }
}

#[derive(Debug)]
pub(crate) struct BigStringEnumValidator<N> {
    options: Arc<Value>,
    items: AHashSet<Box<str>>,
    location: KeywordLocation,
    nullability: PhantomData<N>,
}

impl<N: Nullability> BigStringEnumValidator<N> {
    #[inline]
    pub(crate) fn compile<'a, F: Json>(
        schema: &'a Value,
        items: &'a [Value],
        location: KeywordLocation,
    ) -> CompilationResult<'a, F> {
        Ok(Box::new(BigStringEnumValidator::<N> {
            options: Arc::new(schema.clone()),
            items: items
                .iter()
                .filter_map(Value::as_str)
                .map(Into::into)
                .collect(),
            location,
            nullability: PhantomData,
        }))
    }
}

impl<F: Json, N: Nullability> Validate<F> for BigStringEnumValidator<N> {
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
            Err(ValidationError::enumeration(
                self.location.clone(),
                crate::paths::capture_evaluation_path(tracker, &self.location),
                location.into(),
                instance.lazy_value(),
                &self.options,
            ))
        }
    }

    fn is_valid(&self, instance: &F::Node<'_>, _ctx: &mut ValidationContext) -> bool {
        if let Some(s) = instance.as_string() {
            self.items.contains(s.as_ref())
        } else {
            N::ACCEPTS_NULL && instance.is_null()
        }
    }
}

#[derive(Debug)]
pub(crate) struct IntegerEnumValidator<N> {
    options: EnumOptions,
    items: Vec<Value>,
    /// Sorted and deduplicated; checks instances written as an `i64`.
    integers: Vec<i64>,
    location: KeywordLocation,
    nullability: PhantomData<N>,
}

impl<N: Nullability> IntegerEnumValidator<N> {
    #[inline]
    pub(crate) fn compile<F: Json>(
        items: &[Value],
        location: KeywordLocation,
    ) -> CompilationResult<'_, F> {
        let mut integers: Vec<i64> = items.iter().filter_map(Value::as_i64).collect();
        integers.sort_unstable();
        integers.dedup();
        Ok(Box::new(IntegerEnumValidator::<N> {
            options: EnumOptions::without_nulls(items),
            items: items.iter().filter(|v| !v.is_null()).cloned().collect(),
            integers,
            location,
            nullability: PhantomData,
        }))
    }
}

impl<F: Json, N: Nullability> Validate<F> for IntegerEnumValidator<N> {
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
            Err(ValidationError::enumeration(
                self.location.clone(),
                crate::paths::capture_evaluation_path(tracker, &self.location),
                location.into(),
                instance.lazy_value(),
                self.options.get(|| self.items.clone()),
            ))
        }
    }

    fn is_valid(&self, instance: &F::Node<'_>, _ctx: &mut ValidationContext) -> bool {
        if let Some(number) = instance.as_number() {
            if let Some(value) = number.as_i64() {
                self.integers.binary_search(&value).is_ok()
            } else {
                // `2.0`, `1e2`, past `i64`: numeric equality across written forms and precisions
                self.items.iter().any(|item| instance.equals_value(item))
            }
        } else {
            N::ACCEPTS_NULL && instance.is_null()
        }
    }
}

#[inline]
pub(crate) fn compile<'a, F: Json>(
    ctx: &compiler::Context<F>,
    _: &'a Map<String, Value>,
    schema: &'a Value,
) -> KeywordResult<'a, F> {
    if let Value::Array(items) = schema {
        let location = ctx.keyword_location(BuiltinKeyword::Enum);
        if items.len() == 1 {
            let value = items.iter().next().expect("Vec is not empty");
            SingleValueEnumValidator::compile(value, location).map(CompiledKeyword::Check)
        } else if items
            .iter()
            .all(|v| matches!(v, Value::String(_) | Value::Null))
        {
            let small = items.len() <= STRING_ENUM_THRESHOLD;
            match (small, items.iter().any(Value::is_null)) {
                (true, true) => SmallStringEnumValidator::<Nullable>::compile(items, location)
                    .map(CompiledKeyword::Check),
                (true, false) => SmallStringEnumValidator::<NotNullable>::compile(items, location)
                    .map(CompiledKeyword::Check),
                (false, true) => {
                    BigStringEnumValidator::<Nullable>::compile(schema, items, location)
                        .map(CompiledKeyword::Check)
                }
                (false, false) => {
                    BigStringEnumValidator::<NotNullable>::compile(schema, items, location)
                        .map(CompiledKeyword::Check)
                }
            }
        } else if items.iter().all(|v| v.is_null() || v.as_i64().is_some()) {
            if items.iter().any(Value::is_null) {
                IntegerEnumValidator::<Nullable>::compile(items, location)
                    .map(CompiledKeyword::Check)
            } else {
                IntegerEnumValidator::<NotNullable>::compile(items, location)
                    .map(CompiledKeyword::Check)
            }
        } else {
            EnumValidator::compile(items, location).map(CompiledKeyword::Check)
        }
    } else {
        let location = ctx.location().join("enum");
        Err(ValidationError::single_type_error(
            location.clone(),
            location,
            Location::new(),
            LazyInstance::Ready(Cow::Borrowed(schema)),
            JsonType::Array,
        ))
    }
}

#[cfg(test)]
mod tests {
    use crate::{error::ValidationErrorKind, tests_util};
    use serde_json::{json, Value};
    use test_case::test_case;

    #[test_case(&json!([1]), &json!(2))]
    #[test_case(&json!(["a"]), &json!("b"))]
    #[test_case(&json!([1, {"a": 1}]), &json!(2))]
    #[test_case(&json!(["a", "b"]), &json!("c"))]
    #[test_case(&json!(["a", null, "b"]), &json!("c"))]
    #[test_case(&json!([null, "a", null, null, "b", null]), &json!("c"))]
    #[test_case(&json!(["a", "a", null]), &json!(1))]
    #[test_case(&json!([1, 2, 3]), &json!(4))]
    #[test_case(&json!([null, 1, 2, null]), &json!(4.5))]
    fn error_reports_the_enum_as_written(options: &Value, instance: &Value) {
        let validator = crate::validator_for(&json!({"enum": options})).expect("Valid schema");
        for _ in 0..2 {
            let error = validator.validate(instance).expect_err("Invalid instance");
            let ValidationErrorKind::Enum { options: reported } = error.kind() else {
                panic!("Unexpected error kind: {:?}", error.kind());
            };
            assert_eq!(&**reported, options);
        }
    }

    #[test_case(&json!({"enum": [1]}), &json!(2), "/enum")]
    #[test_case(&json!({"enum": [1, 3]}), &json!(2), "/enum")]
    fn location(schema: &Value, instance: &Value, expected: &str) {
        tests_util::assert_schema_location(schema, instance, expected);
    }

    // 11 entries, one past `STRING_ENUM_THRESHOLD`: exercises `BigStringEnumValidator`
    const BIG_STRING_ENUM: &str = r#"{
        "enum": ["a","b","c","d","e","f","g","h","i","j","k"]
    }"#;

    #[test]
    fn big_string_enum_valid() {
        let schema: Value = serde_json::from_str(BIG_STRING_ENUM).unwrap();
        for s in &["a", "e", "j"] {
            tests_util::is_valid(&schema, &json!(s));
        }
    }

    #[test]
    fn big_string_enum_invalid_string() {
        let schema: Value = serde_json::from_str(BIG_STRING_ENUM).unwrap();
        tests_util::is_not_valid(&schema, &json!("z"));
    }

    #[test]
    fn big_string_enum_invalid_type() {
        let schema: Value = serde_json::from_str(BIG_STRING_ENUM).unwrap();
        tests_util::is_not_valid(&schema, &json!(1));
        tests_util::is_not_valid(&schema, &json!(null));
    }

    #[test]
    fn big_string_enum_location() {
        let schema: Value = serde_json::from_str(BIG_STRING_ENUM).unwrap();
        tests_util::assert_schema_location(&schema, &json!("z"), "/enum");
    }

    // 11 strings plus null — the big string set with `null` allowed
    const BIG_STRING_OR_NULL_ENUM: &str = r#"{
        "enum": ["a","b","c","d","e","f","g","h","i","j","k",null]
    }"#;

    #[test_case(&json!({"enum": ["a", "b", null]}), &json!(null); "small accepts null")]
    #[test_case(&json!({"enum": ["a", "b", null]}), &json!("b"); "small accepts string")]
    #[test_case(&json!({"enum": [null, "a"]}), &json!("a"); "null first accepts string")]
    #[test_case(&serde_json::from_str(BIG_STRING_OR_NULL_ENUM).unwrap(), &json!(null); "big accepts null")]
    #[test_case(&serde_json::from_str(BIG_STRING_OR_NULL_ENUM).unwrap(), &json!("k"); "big accepts string")]
    fn string_or_null_enum_valid(schema: &Value, instance: &Value) {
        tests_util::is_valid(schema, instance);
    }

    #[test_case(&json!({"enum": ["a", "b", null]}), &json!("z"); "small rejects other string")]
    #[test_case(&json!({"enum": ["a", "b", null]}), &json!(1); "small rejects number")]
    #[test_case(&json!({"enum": ["a", "b"]}), &json!(null); "small without null rejects null")]
    #[test_case(&serde_json::from_str(BIG_STRING_OR_NULL_ENUM).unwrap(), &json!("z"); "big rejects other string")]
    #[test_case(&serde_json::from_str(BIG_STRING_OR_NULL_ENUM).unwrap(), &json!(false); "big rejects boolean")]
    #[test_case(&serde_json::from_str(BIG_STRING_ENUM).unwrap(), &json!(null); "big without null rejects null")]
    fn string_or_null_enum_invalid(schema: &Value, instance: &Value) {
        tests_util::is_not_valid(schema, instance);
    }

    #[test_case(&json!({"enum": [1, 2, 3]}), &json!(2); "integer accepts member")]
    #[test_case(&json!({"enum": [1, 2, 3]}), &json!(2.0); "integer accepts integral float")]
    #[test_case(&json!({"enum": [-1, 0]}), &json!(-0.0); "integer accepts negative zero")]
    #[test_case(&json!({"enum": [null, 10, 20]}), &json!(null); "integer with null accepts null")]
    #[test_case(&json!({"enum": [null, 10, 20]}), &json!(10); "null first accepts integer")]
    #[test_case(&json!({"enum": [9_007_199_254_740_993_i64]}), &json!(9_007_199_254_740_993_i64); "integer past 2^53 exact")]
    fn integer_enum_valid(schema: &Value, instance: &Value) {
        tests_util::is_valid(schema, instance);
    }

    #[test_case(&json!({"enum": [1, 2, 3]}), &json!(4); "integer rejects other integer")]
    #[test_case(&json!({"enum": [1, 2, 3]}), &json!("2"); "integer rejects string")]
    #[test_case(&json!({"enum": [1, 2, 3]}), &json!(2.5); "integer rejects fraction")]
    #[test_case(&json!({"enum": [1, 2, 3]}), &json!(null); "integer without null rejects null")]
    #[test_case(&json!({"enum": [1, 2, 3]}), &json!(true); "integer rejects boolean")]
    #[test_case(&json!({"enum": [1]}), &json!(18_446_744_073_709_551_615_u64); "integer rejects u64 past i64")]
    #[test_case(&json!({"enum": [9_007_199_254_740_993_i64]}), &json!(9_007_199_254_740_992.0); "integer rejects float neighbour past 2^53")]
    #[test_case(&json!({"enum": [null, 10, 20]}), &json!(15); "integer with null rejects other integer")]
    fn integer_enum_invalid(schema: &Value, instance: &Value) {
        tests_util::is_not_valid(schema, instance);
    }

    // Options with equal length and equal first and last eight bytes share a `KeyHead`
    #[test_case("prefix0002suffix00", true)]
    #[test_case("prefix0003suffix00", false)]
    #[test_case("prefix0002suffix0", false)]
    fn colliding_string_options(instance: &str, expected: bool) {
        let schema = json!({"enum": ["prefix0001suffix00", "prefix0002suffix00"]});
        assert_eq!(crate::is_valid(&schema, &json!(instance)), expected);
    }

    #[test]
    fn big_string_enum_error_message() {
        let schema: Value = serde_json::from_str(BIG_STRING_ENUM).unwrap();
        tests_util::expect_errors(
            &schema,
            &json!("z"),
            &[r#""z" is not one of "a", "b" or 9 other candidates"#],
        );
    }

    #[test]
    fn malformed() {
        tests_util::assert_compile_error(
            &json!({"enum": 5}),
            "5 is not of type \"array\"",
            "/enum",
        );
    }
}
