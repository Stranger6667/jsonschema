use super::all_of::ObjectPart;
use crate::{
    compiler,
    error::ValidationError,
    evaluation::ErrorDescription,
    keywords::{BuiltinKeyword, CompilationResult},
    options::TypeCheck,
    paths::Location,
    types::{JsonType, JsonTypeSet},
    validator::{evaluate_assertion, EvaluationResult, Validate, ValidationContext},
    Json, LazyInstance, Node,
};
use serde_json::{json, Map, Value};
use std::{borrow::Cow, marker::PhantomData, str::FromStr, sync::Arc};

use crate::paths::{KeywordLocation, LazyLocation, RefTracker};

// Compile a separate validator only for type declarations with an extra check.
// The usual type validators can be fused or skipped based on the JSON type alone.
struct CheckedTypes<F: Json> {
    types: JsonTypeSet,
    alternatives: Vec<(JsonType, Option<TypeCheck<F>>)>,
    location: KeywordLocation,
    draft4: bool,
}

impl<F: Json> CheckedTypes<F> {
    fn compile(ctx: &compiler::Context<F>, schema: &Value) -> Option<Self> {
        let checks = ctx.type_checks()?;
        let names = schema
            .as_array()
            .map_or_else(|| std::slice::from_ref(schema), Vec::as_slice);
        let mut types = JsonTypeSet::empty();
        for name in names {
            types = types.insert(name.as_str()?.parse().ok()?);
        }
        if !types.iter().any(|ty| checks.contains_key(&ty)) {
            return None;
        }
        let mut alternatives: Vec<_> = types
            .iter()
            .map(|ty| (ty, checks.get(&ty).cloned()))
            .collect();
        // A number can satisfy both "number" and "integer". Try the plain match first.
        alternatives.sort_by_key(|(_, check)| check.is_some());
        Some(Self {
            types,
            alternatives,
            location: ctx.keyword_location(BuiltinKeyword::Type),
            draft4: ctx.draft() == referencing::Draft::Draft4,
        })
    }
}

impl<F: Json> Validate<F> for CheckedTypes<F> {
    fn is_valid(&self, instance: &F::Node<'_>, _ctx: &mut ValidationContext) -> bool {
        self.alternatives.iter().any(|(ty, check)| {
            let matches = if *ty == JsonType::Integer && self.draft4 {
                instance
                    .as_number()
                    .is_some_and(|n| super::legacy::type_draft_4::is_integer(&n))
            } else {
                JsonTypeSet::from(*ty).contains_value_type::<F>(instance)
            };
            matches && check.as_ref().is_none_or(|check| check(instance))
        })
    }

    fn validate<'i>(
        &self,
        instance: &F::Node<'i>,
        location: &LazyLocation,
        tracker: Option<&RefTracker>,
        ctx: &mut ValidationContext,
    ) -> Result<(), ValidationError<'i>> {
        if self.is_valid(instance, ctx) {
            return Ok(());
        }
        let path = crate::paths::capture_evaluation_path(tracker, &self.location);
        Err(if self.types.len() == 1 {
            ValidationError::single_type_error(
                self.location.clone(),
                path,
                location.into(),
                instance.lazy_value(),
                self.types.iter().next().expect("one type"),
            )
        } else {
            ValidationError::multiple_type_error(
                self.location.clone(),
                path,
                location.into(),
                instance.lazy_value(),
                self.types,
            )
        })
    }
}

pub(crate) struct MultipleTypesValidator {
    types: JsonTypeSet,
    location: KeywordLocation,
}

impl MultipleTypesValidator {
    #[inline]
    pub(crate) fn compile<F: Json>(
        items: &[Value],
        location: KeywordLocation,
    ) -> CompilationResult<'_, F> {
        let mut types = JsonTypeSet::empty();
        for item in items {
            match item {
                Value::String(string) => {
                    if let Ok(ty) = JsonType::from_str(string.as_str()) {
                        types = types.insert(ty);
                    } else {
                        return Err(ValidationError::enumeration(
                            location.clone(),
                            location.clone(),
                            Location::new(),
                            LazyInstance::Ready(Cow::Borrowed(item)),
                            &Arc::new(json!([
                                "array", "boolean", "integer", "null", "number", "object", "string"
                            ])),
                        ));
                    }
                }
                _ => {
                    return Err(ValidationError::single_type_error(
                        location.clone(),
                        location.clone(),
                        Location::new(),
                        LazyInstance::Ready(Cow::Borrowed(item)),
                        JsonType::String,
                    ))
                }
            }
        }
        Ok(Box::new(MultipleTypesValidator { types, location }))
    }
}

impl<F: Json> Validate<F> for MultipleTypesValidator {
    fn accepted_types(&self) -> Option<JsonTypeSet> {
        Some(self.types)
    }

    fn is_valid(&self, instance: &F::Node<'_>, _ctx: &mut ValidationContext) -> bool {
        self.types.contains_value_type::<F>(instance)
    }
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
            Err(ValidationError::multiple_type_error(
                self.location.clone(),
                crate::paths::capture_evaluation_path(tracker, &self.location),
                location.into(),
                instance.lazy_value(),
                self.types,
            ))
        }
    }
    fn evaluate(
        &self,
        instance: &F::Node<'_>,
        _location: &LazyLocation,
        _tracker: Option<&RefTracker>,
        ctx: &mut ValidationContext,
    ) -> EvaluationResult {
        evaluate_assertion::<F, _>(self, instance, ctx)
    }
}

/// A JSON type that takes no more than a type check. `integer` and `object` have validators of
/// their own: the schema node treats them differently.
pub(crate) trait SingleType: Send + Sync + 'static {
    const TYPE: JsonType;

    fn matches<F: Json>(instance: &F::Node<'_>) -> bool;
}

pub(crate) struct NullType;

impl SingleType for NullType {
    const TYPE: JsonType = JsonType::Null;

    #[inline]
    fn matches<F: Json>(instance: &F::Node<'_>) -> bool {
        instance.is_null()
    }
}

pub(crate) struct BooleanType;

impl SingleType for BooleanType {
    const TYPE: JsonType = JsonType::Boolean;

    #[inline]
    fn matches<F: Json>(instance: &F::Node<'_>) -> bool {
        instance.as_boolean().is_some()
    }
}

pub(crate) struct StringType;

impl SingleType for StringType {
    const TYPE: JsonType = JsonType::String;

    #[inline]
    fn matches<F: Json>(instance: &F::Node<'_>) -> bool {
        instance.is_string()
    }
}

pub(crate) struct ArrayType;

impl SingleType for ArrayType {
    const TYPE: JsonType = JsonType::Array;

    #[inline]
    fn matches<F: Json>(instance: &F::Node<'_>) -> bool {
        instance.as_array().is_some()
    }
}

pub(crate) struct NumberType;

impl SingleType for NumberType {
    const TYPE: JsonType = JsonType::Number;

    #[inline]
    fn matches<F: Json>(instance: &F::Node<'_>) -> bool {
        instance.is_number()
    }
}

pub(crate) struct SingleTypeValidator<T> {
    location: KeywordLocation,
    single_type: PhantomData<T>,
}

pub(crate) type NullTypeValidator = SingleTypeValidator<NullType>;
pub(crate) type BooleanTypeValidator = SingleTypeValidator<BooleanType>;
pub(crate) type StringTypeValidator = SingleTypeValidator<StringType>;
pub(crate) type ArrayTypeValidator = SingleTypeValidator<ArrayType>;
pub(crate) type NumberTypeValidator = SingleTypeValidator<NumberType>;

impl<T: SingleType> SingleTypeValidator<T> {
    #[inline]
    pub(crate) fn compile<'a, F: Json>(location: KeywordLocation) -> CompilationResult<'a, F> {
        Ok(Box::new(SingleTypeValidator::<T> {
            location,
            single_type: PhantomData,
        }))
    }
}

impl<F: Json, T: SingleType> Validate<F> for SingleTypeValidator<T> {
    fn accepted_types(&self) -> Option<JsonTypeSet> {
        Some(JsonTypeSet::empty().insert(T::TYPE))
    }

    fn is_valid(&self, instance: &F::Node<'_>, _ctx: &mut ValidationContext) -> bool {
        T::matches::<F>(instance)
    }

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
            Err(ValidationError::single_type_error(
                self.location.clone(),
                crate::paths::capture_evaluation_path(tracker, &self.location),
                location.into(),
                instance.lazy_value(),
                T::TYPE,
            ))
        }
    }

    fn evaluate(
        &self,
        instance: &F::Node<'_>,
        _location: &LazyLocation,
        _tracker: Option<&RefTracker>,
        ctx: &mut ValidationContext,
    ) -> EvaluationResult {
        if Validate::<F>::is_valid(self, instance, ctx) {
            EvaluationResult::valid_empty()
        } else {
            EvaluationResult::invalid_empty(vec![ErrorDescription::not_of_type(
                &instance.to_value(),
                T::TYPE.as_str(),
            )])
        }
    }
}

pub(crate) struct ObjectTypeValidator {
    location: KeywordLocation,
}

impl ObjectTypeValidator {
    #[inline]
    pub(crate) fn compile<'a, F: Json>(location: KeywordLocation) -> CompilationResult<'a, F> {
        Ok(Box::new(ObjectTypeValidator { location }))
    }
}

impl<F: Json> Validate<F> for ObjectTypeValidator {
    fn collect_object_part<'a>(&'a self, part: &mut ObjectPart<'a, F>) -> bool {
        part.object_only = true;
        true
    }

    fn accepted_types(&self) -> Option<JsonTypeSet> {
        Some(JsonTypeSet::empty().insert(JsonType::Object))
    }

    fn is_valid(&self, instance: &F::Node<'_>, _ctx: &mut ValidationContext) -> bool {
        instance.as_object().is_some()
    }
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
            Err(ValidationError::single_type_error(
                self.location.clone(),
                crate::paths::capture_evaluation_path(tracker, &self.location),
                location.into(),
                instance.lazy_value(),
                JsonType::Object,
            ))
        }
    }
    fn evaluate(
        &self,
        instance: &F::Node<'_>,
        _location: &LazyLocation,
        _tracker: Option<&RefTracker>,
        ctx: &mut ValidationContext,
    ) -> EvaluationResult {
        if Validate::<F>::is_valid(self, instance, ctx) {
            EvaluationResult::valid_empty()
        } else {
            EvaluationResult::invalid_empty(vec![ErrorDescription::not_of_type(
                &instance.to_value(),
                "object",
            )])
        }
    }
}

pub(crate) struct IntegerTypeValidator {
    location: KeywordLocation,
}

impl IntegerTypeValidator {
    #[inline]
    pub(crate) fn compile<'a, F: Json>(location: KeywordLocation) -> CompilationResult<'a, F> {
        Ok(Box::new(IntegerTypeValidator { location }))
    }
}

impl<F: Json> Validate<F> for IntegerTypeValidator {
    fn is_valid(&self, instance: &F::Node<'_>, _ctx: &mut ValidationContext) -> bool {
        if let Some(num) = instance.as_number() {
            is_integer(&num)
        } else {
            false
        }
    }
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
            Err(ValidationError::single_type_error(
                self.location.clone(),
                crate::paths::capture_evaluation_path(tracker, &self.location),
                location.into(),
                instance.lazy_value(),
                JsonType::Integer,
            ))
        }
    }
    fn evaluate(
        &self,
        instance: &F::Node<'_>,
        _location: &LazyLocation,
        _tracker: Option<&RefTracker>,
        ctx: &mut ValidationContext,
    ) -> EvaluationResult {
        if Validate::<F>::is_valid(self, instance, ctx) {
            EvaluationResult::valid_empty()
        } else {
            EvaluationResult::invalid_empty(vec![ErrorDescription::not_of_type(
                &instance.to_value(),
                "integer",
            )])
        }
    }
}

pub(crate) fn is_integer<N: jsonschema_value::JsonNumber>(num: &N) -> bool {
    num.is_integer()
}

#[inline]
pub(crate) fn compile<'a, F: Json>(
    ctx: &compiler::Context<F>,
    parent: &'a Map<String, Value>,
    schema: &'a Value,
) -> Option<CompilationResult<'a, F>> {
    if let Some(checked) = CheckedTypes::compile(ctx, schema) {
        return Some(Ok(Box::new(checked)));
    }
    if ctx.draft() == referencing::Draft::Draft4 {
        return super::legacy::type_draft_4::compile(ctx, parent, schema);
    }
    let location = ctx.keyword_location(BuiltinKeyword::Type);
    match schema {
        Value::String(item) => Some(compile_single_type(item.as_str(), location, schema)),
        Value::Array(items) => {
            if items.len() == 1 {
                let item = &items[0];
                if let Value::String(ty) = item {
                    Some(compile_single_type(ty.as_str(), location, item))
                } else {
                    Some(Err(ValidationError::single_type_error(
                        location.clone(),
                        location.clone(),
                        Location::new(),
                        LazyInstance::Ready(Cow::Borrowed(item)),
                        JsonType::String,
                    )))
                }
            } else {
                Some(MultipleTypesValidator::compile(items, location))
            }
        }
        _ => {
            let location = ctx.location().join("type");
            Some(Err(ValidationError::multiple_type_error(
                location.clone(),
                location,
                Location::new(),
                LazyInstance::Ready(Cow::Borrowed(schema)),
                JsonTypeSet::from(JsonType::String).insert(JsonType::Array),
            )))
        }
    }
}

fn compile_single_type<'a, F: Json>(
    item: &str,
    location: KeywordLocation,
    instance: &'a Value,
) -> CompilationResult<'a, F> {
    match JsonType::from_str(item) {
        Ok(JsonType::Array) => ArrayTypeValidator::compile(location),
        Ok(JsonType::Boolean) => BooleanTypeValidator::compile(location),
        Ok(JsonType::Integer) => IntegerTypeValidator::compile(location),
        Ok(JsonType::Null) => NullTypeValidator::compile(location),
        Ok(JsonType::Number) => NumberTypeValidator::compile(location),
        Ok(JsonType::Object) => ObjectTypeValidator::compile(location),
        Ok(JsonType::String) => StringTypeValidator::compile(location),
        Err(()) => Err(ValidationError::compile_error(
            location.clone(),
            location.clone(),
            Location::new(),
            LazyInstance::Ready(Cow::Borrowed(instance)),
            "Unexpected type",
        )),
    }
}

#[cfg(test)]
mod tests {
    use crate::tests_util::{self, parse_json};
    use serde_json::{json, Value};
    use test_case::test_case;

    #[test]
    fn only_matching_checks_disable_type_shortcuts() {
        use crate::JsonType;

        let schema = json!({"type": ["null", "string"]});
        let options = crate::options().with_type_check(JsonType::Integer, |_| false);
        let checked = options.clone().with_type_check(JsonType::String, |_| false);
        for options in [crate::options(), options] {
            let validator = options.build(&schema).unwrap();
            assert_eq!(
                validator.root.shortcut_types(),
                Some(JsonType::Null | JsonType::String)
            );
        }
        let validator = checked.build(&schema).unwrap();
        assert_eq!(validator.root.shortcut_types(), None);
        assert!(!validator.is_valid(&json!("hello")));
        assert!(validator.is_valid(&json!(null)));
    }

    #[test]
    fn type_checks_apply_to_each_alternative() {
        let options = crate::options().with_type_check(crate::JsonType::Integer, |v| v.is_i64());
        let validator = options
            .build(&json!({"type":"array", "items":{"type":"integer"}}))
            .unwrap();
        assert!(validator.is_valid(&json!([1])));
        let value = json!([1.0]);
        assert!(!validator.is_valid(&value));
        let err = validator.validate(&value).unwrap_err();
        assert_eq!(err.instance_path().as_str(), "/0");
        assert_eq!(err.schema_path().as_str(), "/items/type");
        let either = options
            .build(&json!({"type":["integer", "number"]}))
            .unwrap();
        assert!(either.is_valid(&json!(1.0)));
    }

    #[test]
    fn type_checks_preserve_draft4_type_rules() {
        let validator = crate::draft4::options()
            .with_type_check(crate::JsonType::Integer, |_| true)
            .build(&json!({
                "type": "object",
                "properties": {"id": {"type": ["integer", "null"]}}
            }))
            .unwrap();
        assert!(validator.evaluate(&json!({"id": 1})).is_valid());
        assert!(validator.validate(&json!({"id": 1.0})).is_err());
        assert!(!validator.is_valid(&json!(1)));
    }

    #[cfg(all(feature = "resolve-async", not(target_family = "wasm")))]
    #[tokio::test]
    async fn cloned_async_options_preserve_type_checks() {
        let options =
            crate::async_options().with_type_check(crate::JsonType::Integer, |v| v.is_i64());
        let schema = json!({
            "type": "object",
            "properties": {"id": {"type": "integer"}}
        });
        let validator = options.clone().build(&schema).await.unwrap();
        assert!(validator.validate(&json!({"id": 1})).is_ok());
        assert!(!validator.is_valid(&json!({"id": 1.0})));
        assert!(!validator.is_valid(&json!(1)));
    }

    #[test_case(&json!({"type": "array"}), &json!(1), "/type")]
    #[test_case(&json!({"type": "boolean"}), &json!(1), "/type")]
    #[test_case(&json!({"type": "integer"}), &json!("f"), "/type")]
    #[test_case(&json!({"type": "null"}), &json!(1), "/type")]
    #[test_case(&json!({"type": "number"}), &json!("f"), "/type")]
    #[test_case(&json!({"type": "object"}), &json!(1), "/type")]
    #[test_case(&json!({"type": "string"}), &json!(1), "/type")]
    #[test_case(&json!({"type": ["string", "object"]}), &json!(1), "/type")]
    fn location(schema: &Value, instance: &Value, expected: &str) {
        tests_util::assert_schema_location(schema, instance, expected);
    }

    // The same message `validate` reports.
    #[test]
    fn multiple_types_evaluate_message() {
        let evaluation = crate::validator_for(&json!({"type": ["string", "null"]}))
            .expect("valid schema")
            .evaluate(&json!(5));
        assert_eq!(
            serde_json::to_value(evaluation.list()).expect("list output"),
            json!({
                "valid": false,
                "details": [
                    {"evaluationPath": "", "instanceLocation": "", "schemaLocation": "", "valid": false},
                    {
                        "errors": {"type": "5 is not of types \"null\", \"string\""},
                        "evaluationPath": "/type",
                        "instanceLocation": "",
                        "schemaLocation": "/type",
                        "valid": false
                    }
                ]
            }),
        );
    }

    #[test_case(&json!({"type": 5}), "5 is not of types \"string\", \"array\""; "not string or array")]
    #[test_case(&json!({"type": "foo"}), "Unexpected type"; "unknown name")]
    #[test_case(&json!({"type": ["foo"]}), "Unexpected type"; "single unknown name")]
    #[test_case(&json!({"type": [5]}), "5 is not of type \"string\""; "single non string")]
    #[test_case(&json!({"type": ["string", "foo"]}), "\"foo\" is not one of \"array\", \"boolean\" or 5 other candidates"; "list unknown name")]
    #[test_case(&json!({"type": [5, "string"]}), "5 is not of type \"string\""; "list non string")]
    fn malformed(schema: &Value, message: &str) {
        tests_util::assert_compile_error(schema, message, "/type");
    }

    #[test_case(r#"{"type": "integer"}"#, "42", true; "plain integer")]
    #[test_case(r#"{"type": "integer"}"#, "-42", true; "negative integer")]
    #[test_case(r#"{"type": "integer"}"#, "0", true; "zero")]
    #[test_case(r#"{"type": "integer"}"#, "1.0", true; "float with .0")]
    #[test_case(r#"{"type": "integer"}"#, "42.0", true; "integer as float")]
    #[test_case(r#"{"type": "integer"}"#, "-42.0", true; "negative float with .0")]
    #[test_case(r#"{"type": "integer"}"#, "1.5", false; "decimal")]
    #[test_case(r#"{"type": "integer"}"#, "0.1", false; "small decimal")]
    #[test_case(r#"{"type": "integer"}"#, "42.7", false; "float with decimal")]
    #[test_case(r#"{"type": "integer"}"#, "9223372036854775807", true; "i64::MAX")]
    #[test_case(r#"{"type": "integer"}"#, "-9223372036854775808", true; "i64::MIN")]
    #[test_case(r#"{"type": "integer"}"#, "18446744073709551615", true; "u64::MAX")]
    #[test_case(r#"{"type": "integer"}"#, "1e10", true; "scientific int 1e10")]
    #[test_case(r#"{"type": "integer"}"#, "1.0e10", true; "scientific 1.0e10")]
    #[test_case(r#"{"type": "integer"}"#, "1.5e10", true; "scientific 1.5e10 equals 15000000000")]
    #[test_case(r#"{"type": "integer"}"#, "1e-10", false; "scientific small 1e-10")]
    #[test_case(r#"{"type": "integer"}"#, "true", false; "boolean")]
    #[test_case(r#"{"type": "integer"}"#, r#""42""#, false; "string")]
    #[test_case(r#"{"type": "integer"}"#, "[]", false; "array")]
    #[test_case(r#"{"type": "integer"}"#, "{}", false; "object")]
    #[test_case(r#"{"type": "integer"}"#, "null", false; "null")]
    fn integer_type_validation(schema_json: &str, instance_json: &str, expected: bool) {
        let schema = parse_json(schema_json);
        let instance = parse_json(instance_json);
        tests_util::assert_validity(&schema, &instance, expected);
    }

    #[cfg(feature = "arbitrary-precision")]
    mod arbitrary_precision {
        use crate::tests_util::{self, parse_json};
        use test_case::test_case;

        #[test_case(r#"{"type": "integer"}"#, "18446744073709551616", true; "u64_max_plus_1_plain")]
        #[test_case(r#"{"type": "integer"}"#, "18446744073709551616.0", true; "u64_max_plus_1_with_dot_0")]
        #[test_case(r#"{"type": "integer"}"#, "99999999999999999999", true; "huge_plain_integer")]
        #[test_case(r#"{"type": "integer"}"#, "99999999999999999999.0", true; "huge_integer_with_dot_0")]
        #[test_case(
            r#"{"type": "integer"}"#,
            "999999999999999999999999999999999999999999999999999999999999999999999999999999",
            true;
            "very_huge_plain_integer"
        )]
        #[test_case(
            r#"{"type": "integer"}"#,
            "999999999999999999999999999999999999999999999999999999999999999999999999999999.0",
            true;
            "very_huge_integer_with_dot_0"
        )]
        #[test_case(r#"{"type": "integer"}"#, "-18446744073709551616", true; "negative_huge_integer")]
        #[test_case(r#"{"type": "integer"}"#, "-18446744073709551616.0", true; "negative_huge_integer_with_dot_0")]
        #[test_case(r#"{"type": "integer"}"#, "-99999999999999999999", true; "negative_huge_plain")]
        #[test_case(r#"{"type": "integer"}"#, "-99999999999999999999.0", true; "negative_huge_plain_with_dot_0")]
        #[test_case(r#"{"type": "integer"}"#, "18446744073709551616.5", false; "huge decimal")]
        #[test_case(r#"{"type": "integer"}"#, "99999999999999999999.5", false; "huge float")]
        #[test_case(
            r#"{"type": "integer"}"#,
            "999999999999999999999999999999999999999999999999999999999999999999999999999999.5",
            false;
            "very huge float"
        )]
        #[test_case(r#"{"type": "integer"}"#, "0.3", false; "bigfrac 0.3")]
        #[test_case(r#"{"type": "integer"}"#, "0.1", false; "bigfrac 0.1")]
        #[test_case(r#"{"type": "integer"}"#, "123.456", false; "bigfrac 123.456")]
        #[test_case(r#"{"type": "integer"}"#, "1e1000", true; "huge scientific notation integer")]
        #[test_case(r#"{"type": "integer"}"#, "1e1000001", true; "past digit budget positive")]
        #[test_case(r#"{"type": "integer"}"#, "-1e1000001", true; "past digit budget negative")]
        #[test_case(r#"{"type": "integer"}"#, "1.5e-1000", false; "huge scientific float")]
        #[test_case(r#"{"type": "number"}"#, "18446744073709551616", true; "huge int valid as number")]
        #[test_case(r#"{"type": "number"}"#, "18446744073709551616.0", true; "huge .0 valid as number")]
        #[test_case(r#"{"type": "number"}"#, "18446744073709551616.5", true; "huge float valid as number")]
        #[test_case(r#"{"type": "number"}"#, "1e10000", true; "infinity valid as number")]
        #[test_case(r#"{"type": ["integer", "string"]}"#, "18446744073709551616", true; "huge int in union")]
        #[test_case(r#"{"type": ["integer", "string"]}"#, "18446744073709551616.0", true; "huge .0 in union")]
        #[test_case(r#"{"type": ["integer", "string"]}"#, "18446744073709551616.5", false; "huge float not in union")]
        #[test_case(r#"{"type": ["integer", "string"]}"#, r#""foo""#, true; "string in union")]
        #[test_case(r#"{"type": ["number", "string"]}"#, "18446744073709551616.5", true; "huge float with number")]
        fn huge_number_integer_validation(schema_json: &str, instance_json: &str, expected: bool) {
            let schema = parse_json(schema_json);
            let instance = parse_json(instance_json);
            tests_util::assert_validity(&schema, &instance, expected);
        }
    }
}
