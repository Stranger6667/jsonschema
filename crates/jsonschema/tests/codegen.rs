#![allow(clippy::needless_pass_by_value)]
use std::{cell::Cell, error::Error};

use jsonschema::{
    error::ValidationErrorKind,
    paths::{Location, LocationSegment},
    Draft,
};
use test_case::test_case;

fn is_currency_format(value: &str) -> bool {
    value
        .strip_prefix('$')
        .is_some_and(|rest| !rest.is_empty() && rest.chars().all(|ch| ch.is_ascii_digit()))
}

fn is_even_number(number: &serde_json::Number) -> bool {
    number.as_i64().is_some_and(|value| value % 2 == 0)
}

struct EvenKeyword;

impl<'i> jsonschema::Keyword<'i> for EvenKeyword {
    fn validate(
        &self,
        instance: &'i serde_json::Value,
    ) -> Result<(), jsonschema::ValidationError<'i>> {
        if self.is_valid(instance) {
            Ok(())
        } else {
            Err(jsonschema::ValidationError::custom("number must be even"))
        }
    }

    fn is_valid(&self, instance: &'i serde_json::Value) -> bool {
        instance.as_u64().is_none_or(|n| n % 2 == 0)
    }
}

fn even_factory<'a>(
    _parent: &'a serde_json::Map<String, serde_json::Value>,
    value: &'a serde_json::Value,
    _path: jsonschema::paths::Location,
) -> Result<Box<dyn for<'i> jsonschema::Keyword<'i>>, jsonschema::ValidationError<'a>> {
    if value.as_bool() == Some(true) {
        Ok(Box::new(EvenKeyword))
    } else {
        Err(jsonschema::ValidationError::custom("`even` must be true"))
    }
}

struct MultiErrorKeyword;

impl<'i> jsonschema::Keyword<'i> for MultiErrorKeyword {
    fn validate(
        &self,
        instance: &'i serde_json::Value,
    ) -> Result<(), jsonschema::ValidationError<'i>> {
        if self.is_valid(instance) {
            Ok(())
        } else {
            Err(jsonschema::ValidationError::custom("first").with_source("first source"))
        }
    }

    fn is_valid(&self, instance: &'i serde_json::Value) -> bool {
        instance.as_i64().is_none_or(|n| n > 100)
    }

    fn iter_errors(
        &self,
        instance: &'i serde_json::Value,
    ) -> Box<dyn Iterator<Item = jsonschema::ValidationError<'i>> + 'i> {
        if self.is_valid(instance) {
            Box::new(std::iter::empty())
        } else {
            Box::new(
                vec![
                    jsonschema::ValidationError::custom("first").with_source("first source"),
                    jsonschema::ValidationError::custom("second").with_source("second source"),
                ]
                .into_iter(),
            )
        }
    }
}

// The Result wrapping is required by the keyword factory signature.
#[allow(clippy::unnecessary_wraps)]
fn multi_error_factory<'a>(
    _parent: &'a serde_json::Map<String, serde_json::Value>,
    _value: &'a serde_json::Value,
    _path: jsonschema::paths::Location,
) -> Result<Box<dyn for<'i> jsonschema::Keyword<'i>>, jsonschema::ValidationError<'a>> {
    Ok(Box::new(MultiErrorKeyword))
}

// Rejects every value and names the path its factory got.
struct LocatedKeyword(Location);

impl<'i> jsonschema::Keyword<'i> for LocatedKeyword {
    fn validate(
        &self,
        _instance: &'i serde_json::Value,
    ) -> Result<(), jsonschema::ValidationError<'i>> {
        let segments = segments(&self.0);
        Err(jsonschema::ValidationError::custom(format!("{segments:?}")))
    }

    fn is_valid(&self, _instance: &'i serde_json::Value) -> bool {
        false
    }
}

// The Result wrapping is required by the keyword factory signature.
#[allow(clippy::unnecessary_wraps)]
fn located_factory<'a>(
    _parent: &'a serde_json::Map<String, serde_json::Value>,
    _value: &'a serde_json::Value,
    path: Location,
) -> Result<Box<dyn for<'i> jsonschema::Keyword<'i>>, jsonschema::ValidationError<'a>> {
    Ok(Box::new(LocatedKeyword(path)))
}

fn is_hex_content(value: &str) -> bool {
    !value.is_empty() && value.chars().all(|ch| ch.is_ascii_hexdigit())
}

fn check_prefixed(value: &str) -> bool {
    value.starts_with("p:")
}

// The Result/Option wrapping is required by the content-encoding converter signature.
#[allow(clippy::unnecessary_wraps)]
fn convert_prefixed(value: &str) -> Result<Option<String>, jsonschema::ValidationError<'static>> {
    Ok(value.strip_prefix("p:").map(str::to_string))
}

// Equal locations may still differ in which segments are names.
fn assert_same_paths(
    generated: &jsonschema::ValidationError<'_>,
    expected: &jsonschema::ValidationError<'_>,
) {
    for (generated, expected) in [
        (generated.schema_path(), expected.schema_path()),
        (generated.evaluation_path(), expected.evaluation_path()),
        (generated.instance_path(), expected.instance_path()),
    ] {
        assert_eq!(generated, expected);
        assert_eq!(segments(generated), segments(expected));
    }
}

fn segments(location: &Location) -> Vec<LocationSegment<'_>> {
    location.segments().collect()
}

fn assert_validate_parity(
    generated_is_valid: bool,
    generated: Result<(), jsonschema::ValidationError<'_>>,
    runtime: &jsonschema::Validator,
    instance: &serde_json::Value,
) {
    assert_eq!(generated_is_valid, runtime.is_valid(instance));
    match (generated, runtime.validate(instance)) {
        (Ok(()), Ok(())) => {}
        (Err(generated), Err(expected)) => {
            assert_eq!(generated.to_string(), expected.to_string());
            assert_same_paths(&generated, &expected);
            assert_eq!(
                generated.absolute_keyword_location(),
                expected.absolute_keyword_location()
            );
        }
        (generated, expected) => {
            panic!("validate() parity mismatch: generated={generated:?}, runtime={expected:?}")
        }
    }
}

// Builds the default runtime validator from `schema` and defers to `assert_validate_parity`.
fn assert_validate_parity_for(
    schema: &serde_json::Value,
    generated_is_valid: bool,
    generated: Result<(), jsonschema::ValidationError<'_>>,
    instance: &serde_json::Value,
) {
    let runtime = jsonschema::validator_for(schema).expect("valid schema");
    assert_validate_parity(generated_is_valid, generated, &runtime, instance);
}

// Asserts generated `iter_errors()` matches `runtime.iter_errors()` on message + paths, in order.
fn assert_iter_errors_parity<'i>(
    generated: impl Iterator<Item = jsonschema::ValidationError<'i>>,
    runtime: &jsonschema::Validator,
    instance: &serde_json::Value,
) {
    let generated: Vec<_> = generated.collect();
    let expected: Vec<_> = runtime.iter_errors(instance).collect();
    assert_eq!(
        generated.len(),
        expected.len(),
        "iter_errors count mismatch: generated={:?}, runtime={:?}",
        generated
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>(),
        expected.iter().map(ToString::to_string).collect::<Vec<_>>()
    );
    for (generated, expected) in generated.iter().zip(&expected) {
        assert_error_parity(generated, expected);
    }
}

fn error_context(
    kind: &jsonschema::error::ValidationErrorKind,
) -> Option<&[Vec<jsonschema::ValidationError<'static>>]> {
    match kind {
        jsonschema::error::ValidationErrorKind::AnyOf { context }
        | jsonschema::error::ValidationErrorKind::OneOfNotValid { context }
        | jsonschema::error::ValidationErrorKind::OneOfMultipleValid { context } => Some(context),
        _ => None,
    }
}

fn property_names_error(
    kind: &jsonschema::error::ValidationErrorKind,
) -> Option<&jsonschema::ValidationError<'static>> {
    match kind {
        jsonschema::error::ValidationErrorKind::PropertyNames { error } => Some(error),
        _ => None,
    }
}

fn assert_error_parity(
    generated: &jsonschema::ValidationError<'_>,
    expected: &jsonschema::ValidationError<'_>,
) {
    assert_eq!(generated.to_string(), expected.to_string());
    assert_same_paths(generated, expected);
    assert_eq!(
        generated.absolute_keyword_location(),
        expected.absolute_keyword_location()
    );
    assert_eq!(
        std::mem::discriminant(generated.kind()),
        std::mem::discriminant(expected.kind())
    );
    if let (Some(generated), Some(expected)) = (
        property_names_error(generated.kind()),
        property_names_error(expected.kind()),
    ) {
        assert_error_parity(generated, expected);
    }

    let generated_context = error_context(generated.kind());
    let expected_context = error_context(expected.kind());
    assert_eq!(
        generated_context.map(<[_]>::len),
        expected_context.map(<[_]>::len)
    );
    if let (Some(generated_context), Some(expected_context)) = (generated_context, expected_context)
    {
        for (generated_branch, expected_branch) in generated_context.iter().zip(expected_context) {
            assert_eq!(generated_branch.len(), expected_branch.len());
            for (generated, expected) in generated_branch.iter().zip(expected_branch) {
                assert_error_parity(generated, expected);
            }
        }
    }
}

#[jsonschema::validator(
    schema = r#"{"anyOf":[{"type":"integer","minimum":10},{"oneOf":[{"type":"string","minLength":3},{"type":"array","minItems":2}]}]}"#
)]
struct NestedAnyOfContextValidator;

#[jsonschema::validator(schema = r#"{"type": "object", "properties": {"child": {"$ref": ""}}}"#)]
struct EmptyReferenceValidator;

#[test]
fn test_empty_reference_matches_runtime() {
    let schema = serde_json::json!({
        "type": "object",
        "properties": {"child": {"$ref": ""}}
    });
    let instance = serde_json::json!({"child": {"child": 1}});
    let runtime = jsonschema::validator_for(&schema).expect("valid schema");

    assert_error_parity(
        &EmptyReferenceValidator::validate(&instance).expect_err("invalid instance"),
        &runtime.validate(&instance).expect_err("invalid instance"),
    );
    assert_iter_errors_parity(
        EmptyReferenceValidator::iter_errors(&instance),
        &runtime,
        &instance,
    );
}

#[jsonschema::validator(
    schema = r##"{"$defs":{"circle":{"type":"object","required":["kind","radius"],"properties":{"kind":{"const":"circle"},"radius":{"type":"number"}}},"square":{"type":"object","required":["kind","side"],"properties":{"kind":{"const":"square"},"side":{"type":"number"}}}},"oneOf":[{"$ref":"#/$defs/circle"},{"$ref":"#/$defs/square"}]}"##
)]
struct OneOfDiscriminatorContextValidator;

#[test_case(NestedAnyOfContextValidator::validate, NestedAnyOfContextValidator::iter_errors, serde_json::json!({"anyOf": [{"type": "integer", "minimum": 10}, {"oneOf": [{"type": "string", "minLength": 3}, {"type": "array", "minItems": 2}]}]}), serde_json::json!(false) ; "nested_any_of")]
#[test_case(OneOfDiscriminatorContextValidator::validate, OneOfDiscriminatorContextValidator::iter_errors, serde_json::json!({"$defs": {"circle": {"type": "object", "required": ["kind", "radius"], "properties": {"kind": {"const": "circle"}, "radius": {"type": "number"}}}, "square": {"type": "object", "required": ["kind", "side"], "properties": {"kind": {"const": "square"}, "side": {"type": "number"}}}}, "oneOf": [{"$ref": "#/$defs/circle"}, {"$ref": "#/$defs/square"}]}), serde_json::json!({"kind": "circle", "radius": "large"}) ; "one_of_discriminator")]
fn test_error_context_matches_runtime(
    validate: ValidateFn,
    iter_errors: IterErrorsFn,
    schema: serde_json::Value,
    instance: serde_json::Value,
) {
    let runtime = jsonschema::validator_for(&schema).expect("valid schema");
    assert_error_parity(
        &validate(&instance).expect_err("invalid instance"),
        &runtime.validate(&instance).expect_err("invalid instance"),
    );
    assert_iter_errors_parity(iter_errors(&instance), &runtime, &instance);
}

#[jsonschema::validator(
    schema = r##"{"$id":"own/","$ref":"item.json"}"##,
    resources = {
        "json-schema:///own/item.json" => { schema = r##"{"type":"string"}"## },
        "json-schema:///own/own/item.json" => { schema = r##"{"type":"integer"}"## }
    }
)]
struct RelativeRootIdValidator;

#[jsonschema::validator(
    schema = r##"{"$id":"own/","$ref":"item.json"}"##,
    base_uri = "https://example.com/root.json",
    resources = {
        "https://example.com/item.json" => { schema = r##"{"type":"integer"}"## },
        "https://example.com/own/item.json" => { schema = r##"{"type":"string"}"## }
    }
)]
struct RelativeRootIdWithBaseUriValidator;

#[jsonschema::validator(
    schema = r##"{"$id":"https://example.com/own/","$ref":"item.json"}"##,
    base_uri = "https://example.com/root.json",
    resources = {
        "https://example.com/item.json" => { schema = r##"{"type":"integer"}"## },
        "https://example.com/own/item.json" => { schema = r##"{"type":"string"}"## }
    }
)]
struct AbsoluteRootIdWithBaseUriValidator;

#[test_case(serde_json::json!("a"), true; "accepted at the root id")]
fn test_root_id_resolves_references(instance: serde_json::Value, expected: bool) {
    assert_eq!(RelativeRootIdValidator::is_valid(&instance), expected);
    assert_eq!(
        RelativeRootIdValidator::evaluate(&instance).flag().valid,
        expected
    );
    assert_eq!(
        RelativeRootIdWithBaseUriValidator::is_valid(&instance),
        expected
    );
    assert_eq!(
        RelativeRootIdWithBaseUriValidator::evaluate(&instance)
            .flag()
            .valid,
        expected
    );
    assert_eq!(
        AbsoluteRootIdWithBaseUriValidator::is_valid(&instance),
        expected
    );
    assert_eq!(
        AbsoluteRootIdWithBaseUriValidator::evaluate(&instance)
            .flag()
            .valid,
        expected
    );
}

// The subschema's draft does not read the keyword that would evaluate or reject the member
#[jsonschema::validator(
    schema = r##"{"$schema":"https://json-schema.org/draft/2020-12/schema","$ref":"#/$defs/target","$defs":{"target":{"$schema":"http://json-schema.org/draft-07/schema#","dependentSchemas":{"x":{"properties":{"x":true}}}},"any":{}},"unevaluatedProperties":false}"##
)]
struct DependentSchemasInDraft7Validator;

#[jsonschema::validator(
    schema = r##"{"$schema":"https://json-schema.org/draft/2020-12/schema","$ref":"#/$defs/target","$defs":{"target":{"$schema":"http://json-schema.org/draft-07/schema#","unevaluatedProperties":true},"any":{}},"unevaluatedProperties":false}"##
)]
struct UnevaluatedPropertiesInDraft7Validator;

#[jsonschema::validator(
    schema = r##"{"$schema":"https://json-schema.org/draft/2020-12/schema","$ref":"#/$defs/target","$defs":{"target":{"$schema":"https://json-schema.org/draft/2019-09/schema","$dynamicRef":"#/$defs/x"},"any":{},"x":{"properties":{"x":true}}},"unevaluatedProperties":false}"##
)]
struct DynamicRefInDraft201909Validator;

#[jsonschema::validator(
    schema = r##"{"$schema":"https://json-schema.org/draft/2020-12/schema","properties":{"a":true,"b":{"$recursiveRef":"#","unevaluatedProperties":false}}}"##
)]
struct RecursiveRefInDraft202012Validator;

#[jsonschema::validator(
    schema = r##"{"$schema":"https://json-schema.org/draft/2020-12/schema","anyOf":[{"$schema":"http://json-schema.org/draft-06/schema#","properties":{"a":true},"allOf":[{}],"if":{},"then":false}],"unevaluatedProperties":false}"##
)]
struct ConditionalInDraft6BranchValidator;

#[test_case(DependentSchemasInDraft7Validator::is_valid, DependentSchemasInDraft7Validator::evaluate, &serde_json::json!({}), &serde_json::json!({"x": 1}) ; "dependentSchemas in draft 7")]
#[test_case(UnevaluatedPropertiesInDraft7Validator::is_valid, UnevaluatedPropertiesInDraft7Validator::evaluate, &serde_json::json!({}), &serde_json::json!({"x": 1}) ; "unevaluatedProperties in draft 7")]
#[test_case(DynamicRefInDraft201909Validator::is_valid, DynamicRefInDraft201909Validator::evaluate, &serde_json::json!({}), &serde_json::json!({"x": 1}) ; "dynamicRef in draft 2019-09")]
#[test_case(RecursiveRefInDraft202012Validator::is_valid, RecursiveRefInDraft202012Validator::evaluate, &serde_json::json!({"b": {}}), &serde_json::json!({"b": {"a": 1}}) ; "recursiveRef in draft 2020-12")]
#[test_case(ConditionalInDraft6BranchValidator::is_valid, ConditionalInDraft6BranchValidator::evaluate, &serde_json::json!({"a": 1}), &serde_json::json!({"b": 1}) ; "if in a draft 6 branch")]
fn test_keywords_the_draft_does_not_read_with_unevaluated(
    is_valid: fn(&serde_json::Value) -> bool,
    evaluate: EvaluateFn,
    accepted: &serde_json::Value,
    rejected: &serde_json::Value,
) {
    assert!(is_valid(accepted));
    assert!(evaluate(accepted).flag().valid);
    assert!(!is_valid(rejected));
    assert!(!evaluate(rejected).flag().valid);
}

// A `$ref` to the bundled meta-schema of another draft than the root's
#[jsonschema::validator(
    schema = r##"{"$ref":"https://json-schema.org/draft/2020-12/schema"}"##,
    draft = referencing::Draft::Draft7
)]
struct Draft7RefToDraft202012MetaSchemaValidator;

#[jsonschema::validator(schema = r##"{"$ref":"http://json-schema.org/draft-07/schema#"}"##)]
struct Draft202012RefToDraft7MetaSchemaValidator;

#[test_case(Draft7RefToDraft202012MetaSchemaValidator::is_valid, Draft7RefToDraft202012MetaSchemaValidator::validate, referencing::Draft::Draft7, "https://json-schema.org/draft/2020-12/schema", serde_json::json!({"type": 12}) ; "draft 7 to 2020-12 rejects")]
#[test_case(Draft202012RefToDraft7MetaSchemaValidator::is_valid, Draft202012RefToDraft7MetaSchemaValidator::validate, referencing::Draft::Draft202012, "http://json-schema.org/draft-07/schema#", serde_json::json!({"type": 12}) ; "2020-12 to draft 7 rejects")]
fn test_ref_to_meta_schema_of_another_draft_matches_runtime(
    is_valid: IsValidFn,
    validate: ValidateFn,
    draft: referencing::Draft,
    target: &str,
    instance: serde_json::Value,
) {
    let runtime = jsonschema::options()
        .with_draft(draft)
        .offline()
        .build(&serde_json::json!({"$ref": target}))
        .expect("valid schema");
    assert_validate_parity(
        is_valid(&instance),
        validate(&instance),
        &runtime,
        &instance,
    );
}

// `wrap` enters the dynamic scope on the way back to the `$ref` target `cycle` and binds `node`.
#[jsonschema::validator(
    schema = r##"{"$schema":"https://json-schema.org/draft/2020-12/schema","$id":"https://example.com/root","$ref":"start","$defs":{"start":{"$id":"start","$ref":"#/$defs/cycle","$defs":{"cycle":{"properties":{"next":{"$ref":"wrap"}},"additionalProperties":{"$dynamicRef":"leaf#node"}}}},"leaf":{"$id":"leaf","$dynamicAnchor":"node","type":"integer"},"wrap":{"$id":"wrap","$dynamicAnchor":"node","type":"object","$ref":"start#/$defs/cycle"}}}"##
)]
struct DynamicAnchorBoundInsideRefCycle;

#[test_case(serde_json::json!({"a": {}}) ; "leaf rejects before wrap")]
fn test_dynamic_anchor_bound_inside_ref_cycle_matches_runtime(instance: serde_json::Value) {
    let schema = serde_json::json!({"$schema": "https://json-schema.org/draft/2020-12/schema", "$id": "https://example.com/root", "$ref": "start", "$defs": {"start": {"$id": "start", "$ref": "#/$defs/cycle", "$defs": {"cycle": {"properties": {"next": {"$ref": "wrap"}}, "additionalProperties": {"$dynamicRef": "leaf#node"}}}}, "leaf": {"$id": "leaf", "$dynamicAnchor": "node", "type": "integer"}, "wrap": {"$id": "wrap", "$dynamicAnchor": "node", "type": "object", "$ref": "start#/$defs/cycle"}}});
    let runtime = jsonschema::validator_for(&schema).expect("valid schema");
    assert_validate_parity(
        DynamicAnchorBoundInsideRefCycle::is_valid(&instance),
        DynamicAnchorBoundInsideRefCycle::validate(&instance),
        &runtime,
        &instance,
    );
    assert_iter_errors_parity(
        DynamicAnchorBoundInsideRefCycle::iter_errors(&instance),
        &runtime,
        &instance,
    );
    assert_eq!(
        evaluation_outputs(&DynamicAnchorBoundInsideRefCycle::evaluate(&instance)),
        evaluation_outputs(&runtime.evaluate(&instance)),
    );
}

const LARGE_SUBSCHEMAS: &str = r#"{"oneOf":[{"type":"object","properties":{"a":{"type":"integer"},"b":{"type":"integer"},"c":{"type":"integer"},"d":{"type":"integer"},"e":{"type":"integer"},"f":{"type":"integer"},"g":{"type":"integer"},"h":{"type":"integer"},"i":{"type":"integer"},"j":{"type":"integer"},"k":{"type":"integer"},"l":{"type":"integer"},"m":{"type":"integer"},"n":{"type":"integer"},"o":{"type":"integer"},"p":{"type":"integer"}},"required":["a"]},{"type":"array","items":{"properties":{"a":{"minimum":0},"b":{"minimum":0},"c":{"minimum":0},"d":{"minimum":0},"e":{"minimum":0},"f":{"minimum":0},"g":{"minimum":0},"h":{"minimum":0},"i":{"minimum":0},"j":{"minimum":0},"k":{"minimum":0},"l":{"minimum":0},"m":{"minimum":0},"n":{"minimum":0},"o":{"minimum":0},"p":{"minimum":0}}}},{"type":"null"}]}"#;

// A `oneOf` branch and an `items` subschema with code large enough for functions of their own.
#[jsonschema::validator(
    schema = r#"{"oneOf":[{"type":"object","properties":{"a":{"type":"integer"},"b":{"type":"integer"},"c":{"type":"integer"},"d":{"type":"integer"},"e":{"type":"integer"},"f":{"type":"integer"},"g":{"type":"integer"},"h":{"type":"integer"},"i":{"type":"integer"},"j":{"type":"integer"},"k":{"type":"integer"},"l":{"type":"integer"},"m":{"type":"integer"},"n":{"type":"integer"},"o":{"type":"integer"},"p":{"type":"integer"}},"required":["a"]},{"type":"array","items":{"properties":{"a":{"minimum":0},"b":{"minimum":0},"c":{"minimum":0},"d":{"minimum":0},"e":{"minimum":0},"f":{"minimum":0},"g":{"minimum":0},"h":{"minimum":0},"i":{"minimum":0},"j":{"minimum":0},"k":{"minimum":0},"l":{"minimum":0},"m":{"minimum":0},"n":{"minimum":0},"o":{"minimum":0},"p":{"minimum":0}}}},{"type":"null"}]}"#
)]
struct LargeSubschemasValidator;

#[test_case(serde_json::json!([{"a": 1}, {"p": 0}]) ; "array branch accepts")]
fn test_large_subschemas_match_runtime(instance: serde_json::Value) {
    let schema: serde_json::Value = serde_json::from_str(LARGE_SUBSCHEMAS).expect("valid JSON");
    let runtime = jsonschema::validator_for(&schema).expect("valid schema");
    assert_eq!(
        evaluation_outputs(&LargeSubschemasValidator::evaluate(&instance)),
        evaluation_outputs(&runtime.evaluate(&instance)),
    );
}

const MASKED_WITH_UNEVALUATED: &str = r#"{"properties":{"type":{"type":"integer"},"length":{"minLength":10},"contains":{"contains":{"type":"integer"}},"one_of":{"oneOf":[{},{}]},"false":false},"unevaluatedProperties":{"type":"integer"}}"#;

// `unevaluatedProperties` makes `evaluate` take its errors from an errors run.
#[jsonschema::validator(
    schema = r#"{"properties":{"type":{"type":"integer"},"length":{"minLength":10},"contains":{"contains":{"type":"integer"}},"one_of":{"oneOf":[{},{}]},"false":false},"unevaluatedProperties":{"type":"integer"}}"#
)]
struct MaskedWithUnevaluatedValidator;

fn masked_messages(evaluation: &jsonschema::Evaluation) -> Vec<String> {
    evaluation
        .iter_errors()
        .map(|entry| entry.error.masked_with("[REDACTED]").to_string())
        .collect()
}

#[test_case(MaskedWithUnevaluatedValidator::evaluate, MASKED_WITH_UNEVALUATED ; "errors run")]
fn test_masked_evaluate_matches_runtime(evaluate: EvaluateFn, schema: &str) {
    let schema: serde_json::Value = serde_json::from_str(schema).expect("valid JSON");
    let runtime = jsonschema::validator_for(&schema).expect("valid schema");
    let instance = serde_json::json!({"type": "secret", "length": "secret", "contains": ["secret"], "one_of": "secret", "false": "secret", "other": "secret"});
    assert_eq!(
        masked_messages(&evaluate(&instance)),
        masked_messages(&runtime.evaluate(&instance)),
    );
}

const NO_VALIDATION_META_SCHEMA: &str = r#"{"$id":"json-schema:///meta/no-validation","$schema":"https://json-schema.org/draft/2020-12/schema","$vocabulary":{"https://json-schema.org/draft/2020-12/vocab/core":true,"https://json-schema.org/draft/2020-12/vocab/applicator":true,"https://json-schema.org/draft/2020-12/vocab/validation":false,"https://json-schema.org/draft/2020-12/vocab/unevaluated":true,"https://json-schema.org/draft/2020-12/vocab/format-annotation":true}}"#;
const SUBSCHEMA_IN_DRAFT_4: &str = r#"{"properties":{"a":{"$schema":"http://json-schema.org/draft-04/schema#","type":"integer"}}}"#;
const TARGET_IN_DRAFT_4_UNDER_UNKNOWN_KEYWORD: &str = r##"{"$schema":"http://json-schema.org/draft-07/schema#","properties":{"a":{"$ref":"#/x/a"},"b":{"$ref":"#/x/a/definitions/b"}},"x":{"a":{"$schema":"http://json-schema.org/draft-04/schema#","minimum":0,"exclusiveMinimum":true,"definitions":{"b":{"type":"integer"}}}}}"##;
const CONTAINS_LIMITS_UNDER_META_SCHEMA: &str = r#"{"$schema":"json-schema:///meta/no-validation","properties":{"min":{"contains":{"items":false},"minContains":2},"max":{"contains":{"items":false},"maxContains":1},"zero":{"contains":{"items":false},"minContains":0}}}"#;
const EVALUATED_BRANCH_UNDER_META_SCHEMA: &str = r#"{"$schema":"json-schema:///meta/no-validation","anyOf":[{"properties":{"a":{}},"allOf":[{"properties":{"a":{"minimum":5}}}]},{"properties":{"b":{}}}],"unevaluatedProperties":false}"#;
const EVALUATED_BRANCHES_WITH_ONE_SUBSCHEMA: &str = r#"{"$schema":"json-schema:///meta/no-validation","anyOf":[{"allOf":[{"properties":{"a":{"minimum":5}},"allOf":[{}]}]},{"$schema":"https://json-schema.org/draft/2020-12/schema","allOf":[{"properties":{"a":{"minimum":5}},"allOf":[{}]}],"properties":{"b":{}}}],"unevaluatedProperties":false}"#;
const RESOURCE_WITH_SUBSCHEMA_IN_DRAFT_4: &str = r#"{"properties":{"a":{"$schema":"http://json-schema.org/draft-04/schema#","type":"integer"}}}"#;
const ONE_OF_BRANCH_IN_DRAFT_4: &str = r#"{"oneOf":[{"$schema":"http://json-schema.org/draft-04/schema#","type":"object","required":["kind"],"properties":{"kind":{"const":"a"}}},{"type":"object","required":["kind"],"properties":{"kind":{"const":"b"}}}]}"#;
const ONE_OF_PROPERTY_IN_DRAFT_4: &str = r#"{"oneOf":[{"type":"object","required":["kind"],"properties":{"kind":{"$schema":"http://json-schema.org/draft-04/schema#","const":"a"}}},{"type":"object","required":["kind"],"properties":{"kind":{"const":"b"}}}]}"#;
const PROPERTY_NAMES_IN_DRAFT_7_THROUGH_REF: &str = r##"{"propertyNames":{"$ref":"#/$defs/a/definitions/b"},"$defs":{"a":{"$schema":"http://json-schema.org/draft-07/schema#","definitions":{"b":{"format":"ipv4"}}}}}"##;
const SUBSCHEMA_IN_ROOT_DRAFT_UNDER_ANOTHER: &str = r#"{"$schema":"https://json-schema.org/draft/2020-12/schema","dependentRequired":{"x":["y"]},"properties":{"a":{"$schema":"https://json-schema.org/draft/2020-12/schema","dependentRequired":{"x":["y"]}}}}"#;
const UNEVALUATED_BESIDE_DRAFT_7_BRANCH: &str = r##"{"allOf":[{"$schema":"http://json-schema.org/draft-07/schema#","$ref":"#/$defs/any","properties":{"a":{}}}],"$defs":{"any":{}},"unevaluatedProperties":false}"##;
const UNEVALUATED_BESIDE_DRAFT_4_RESOURCE_THROUGH_REF: &str = r##"{"$ref":"#/$defs/hop","$defs":{"hop":{"allOf":[{"$schema":"http://json-schema.org/draft-04/schema#","id":"https://example.com/r/","allOf":[{"$ref":"target"}]}]},"target":{"$id":"https://example.com/r/target","properties":{"a":{}}}},"unevaluatedProperties":false}"##;

#[jsonschema::validator(
    schema = r#"{"properties":{"a":{"$schema":"http://json-schema.org/draft-04/schema#","type":"integer"}}}"#
)]
struct SubschemaInDraft4;

#[jsonschema::validator(
    schema = r##"{"$schema":"http://json-schema.org/draft-07/schema#","properties":{"a":{"$ref":"#/x/a"},"b":{"$ref":"#/x/a/definitions/b"}},"x":{"a":{"$schema":"http://json-schema.org/draft-04/schema#","minimum":0,"exclusiveMinimum":true,"definitions":{"b":{"type":"integer"}}}}}"##
)]
struct TargetInDraft4UnderUnknownKeyword;

#[jsonschema::validator(
    schema = r##"{"$ref":"https://example.com/openapi.json#user"}"##,
    resources = { "https://example.com/openapi.json" => { openapi_path = "tests/openapi_document.json" } }
)]
struct OpenApiDocumentResourceFromPathValidator;

// The documents have one `$id`, and each reference in them stays in its own document.
#[jsonschema::validator(
    schema = r##"{"properties":{"a":{"$ref":"https://example.com/a"},"b":{"$ref":"https://example.com/dir/b"}}}"##,
    resources = {
        "https://example.com/a" => { schema = r##"{"$id":"https://example.com/shared","allOf":[{"$ref":"#v"},{"$ref":"limit"}],"properties":{"next":{"$ref":"#"}},"$defs":{"v":{"$anchor":"v","type":["integer","object"]}}}"## },
        "https://example.com/dir/b" => { schema = r##"{"$id":"https://example.com/shared","allOf":[{"$ref":"shared#v"},{"$ref":"limit"},{"$ref":"own"}],"properties":{"next":{"$ref":"shared"}},"$defs":{"v":{"$anchor":"v","type":["string","object"]},"own":{"$id":"own","maxProperties":1}}}"## },
        "https://example.com/limit" => { schema = r##"{"minimum":1,"minLength":1}"## },
    }
)]
struct DocumentsWithOneIdentifierValidator;

#[test_case(serde_json::json!({"a": "s"}), false ; "type of the second document")]
fn test_documents_with_one_identifier_match_runtime(instance: serde_json::Value, expected: bool) {
    let registry = jsonschema::Registry::new()
        .extend([
            ("https://example.com/a", serde_json::json!({"$id":"https://example.com/shared","allOf":[{"$ref":"#v"},{"$ref":"limit"}],"properties":{"next":{"$ref":"#"}},"$defs":{"v":{"$anchor":"v","type":["integer","object"]}}})),
            ("https://example.com/dir/b", serde_json::json!({"$id":"https://example.com/shared","allOf":[{"$ref":"shared#v"},{"$ref":"limit"},{"$ref":"own"}],"properties":{"next":{"$ref":"shared"}},"$defs":{"v":{"$anchor":"v","type":["string","object"]},"own":{"$id":"own","maxProperties":1}}})),
            ("https://example.com/limit", serde_json::json!({"minimum":1,"minLength":1})),
        ])
        .expect("documents should be accepted")
        .prepare()
        .expect("registry builds");
    let runtime = jsonschema::options()
        .with_registry(&registry)
        .build(&serde_json::json!({"properties":{"a":{"$ref":"https://example.com/a"},"b":{"$ref":"https://example.com/dir/b"}}}))
        .expect("valid schema");
    assert_eq!(runtime.is_valid(&instance), expected);
    assert_validate_parity(
        DocumentsWithOneIdentifierValidator::is_valid(&instance),
        DocumentsWithOneIdentifierValidator::validate(&instance),
        &runtime,
        &instance,
    );
    assert_iter_errors_parity(
        DocumentsWithOneIdentifierValidator::iter_errors(&instance),
        &runtime,
        &instance,
    );
}

#[jsonschema::validator(
    schema = r##"{"anyOf":[{"$ref":"https://example.com/openapi.json#/components/schemas/Tree"},{"$ref":"https://example.com/openapi.json#/components/schemas/Name"}]}"##,
    resources = {
        "https://example.com/openapi.json" => { openapi = r##"{"openapi":"3.1.0","$schema":"json-schema:///meta/no-validation","$recursiveAnchor":true,"components":{"schemas":{"Node":{"$schema":"https://json-schema.org/draft/2019-09/schema","$id":"https://example.com/node","$recursiveAnchor":true,"type":"object","properties":{"child":{"$recursiveRef":"#"}}},"Tree":{"$ref":"https://example.com/node"},"Name":{"type":"string"}}}}"## },
        "json-schema:///meta/no-validation" => { schema = r##"{"$id":"json-schema:///meta/no-validation","$schema":"https://json-schema.org/draft/2020-12/schema","$vocabulary":{"https://json-schema.org/draft/2020-12/vocab/core":true,"https://json-schema.org/draft/2020-12/vocab/applicator":true}}"## },
    }
)]
struct OpenApiDocumentWithSchemaKeywordsAtRootValidator;

#[test_case(serde_json::json!({"child": {}}), true ; "tree")]
fn test_openapi_document_root_is_not_a_schema(instance: serde_json::Value, expected: bool) {
    assert_eq!(
        OpenApiDocumentWithSchemaKeywordsAtRootValidator::is_valid(&instance),
        expected
    );
    assert_eq!(
        OpenApiDocumentWithSchemaKeywordsAtRootValidator::validate(&instance).is_ok(),
        expected
    );
}

// The custom meta-schema builds on draft 7, where the keywords beside `$ref` are ignored.
#[jsonschema::validator(
    schema = r##"{"$schema":"https://example.com/meta","$ref":"#/definitions/Number","minimum":5,"definitions":{"Number":{"type":"number"}}}"##,
    resources = { "https://example.com/meta" => { schema = r##"{"$id":"https://example.com/meta","$schema":"http://json-schema.org/draft-07/schema#"}"## } }
)]
struct CustomMetaSchemaAtRootValidator;

#[jsonschema::validator(
    schema = r##"{"$ref":"https://example.com/sized"}"##,
    resources = {
        "https://example.com/meta" => { schema = r##"{"$id":"https://example.com/meta","$schema":"http://json-schema.org/draft-07/schema#"}"## },
        "https://example.com/sized" => { schema = r##"{"$schema":"https://example.com/meta","$ref":"#/definitions/Number","minimum":5,"definitions":{"Number":{"type":"number"}}}"## }
    }
)]
struct CustomMetaSchemaOfResourceValidator;

// In draft 7 an `$id` with only a fragment gives the root a name, not a base URI.
#[jsonschema::validator(
    schema = r##"{"$schema":"https://example.com/meta","$id":"#root","$ref":"#/definitions/Number","minimum":5,"definitions":{"Number":{"type":"number"}}}"##,
    resources = { "https://example.com/meta" => { schema = r##"{"$id":"https://example.com/meta","$schema":"http://json-schema.org/draft-07/schema#"}"## } }
)]
struct CustomMetaSchemaFragmentIdValidator;

#[test_case(serde_json::json!(1), true ; "number below the ignored minimum")]
fn test_custom_meta_schema_draft(instance: serde_json::Value, expected: bool) {
    assert_eq!(
        CustomMetaSchemaAtRootValidator::is_valid(&instance),
        expected
    );
    assert_eq!(
        CustomMetaSchemaOfResourceValidator::is_valid(&instance),
        expected
    );
    assert_eq!(
        CustomMetaSchemaFragmentIdValidator::is_valid(&instance),
        expected
    );
}

#[jsonschema::validator(
    schema = r##"{"$schema":"https://spec.openapis.org/oas/3.1/dialect/base","prefixItems":[{"type":"string"}],"items":false}"##
)]
struct OpenApiDialectValidator;

#[test_case(&serde_json::json!([1]), false ; "number")]
fn test_openapi_dialect(instance: &serde_json::Value, expected: bool) {
    assert_eq!(OpenApiDialectValidator::is_valid(instance), expected);
}

#[jsonschema::validator(
    schema = r##"{"properties":{"value":{"$schema":"https://example.com/meta","$ref":"#/definitions/Number","minimum":5}},"definitions":{"Number":{"type":"number"}}}"##,
    resources = { "https://example.com/meta" => { schema = r##"{"$id":"https://example.com/meta","$schema":"http://json-schema.org/draft-07/schema#"}"## } }
)]
struct CustomMetaSchemaOfSubschemaValidator;

#[test_case(serde_json::json!({"value": 1}), true ; "number below the ignored minimum")]
fn test_custom_meta_schema_draft_of_subschema(instance: serde_json::Value, expected: bool) {
    assert_eq!(
        CustomMetaSchemaOfSubschemaValidator::is_valid(&instance),
        expected
    );
}

#[test_case(serde_json::json!({"name": "Ann"}), true ; "user")]
fn test_openapi_document_resource_from_path(instance: serde_json::Value, expected: bool) {
    assert_eq!(
        OpenApiDocumentResourceFromPathValidator::is_valid(&instance),
        expected
    );
}

#[jsonschema::validator(
    openapi_path = "tests/openapi_document.json",
    base_uri = "https://example.com/openapi.json",
    pointer = "/paths/~1users~1{id}/get/responses/200/content/application~1json/schema"
)]
struct OpenApiResponseSchemaAt;

#[jsonschema::validator(
    openapi_path = "tests/openapi_document.json",
    base_uri = "https://example.com/openapi.json",
    pointer = "/paths/~1users~1{id}/get/parameters/0/schema"
)]
struct OpenApiParameterSchemaAt;

#[jsonschema::validator(
    openapi_path = "tests/openapi_document.json",
    base_uri = "https://example.com/openapi.json",
    pointer = "/components/schemas/User"
)]
struct OpenApiSchemaObjectAt;

#[jsonschema::validator(
    openapi_path = "tests/openapi_document.json",
    base_uri = "https://example.com/openapi.json",
    pointer = "/components/schemas/Address/properties/city"
)]
struct OpenApiSubschemaOfEmbeddedResourceAt;

#[test_case(OpenApiResponseSchemaAt::is_valid, OpenApiResponseSchemaAt::validate, OpenApiResponseSchemaAt::iter_errors, OpenApiResponseSchemaAt::evaluate, "/paths/~1users~1{id}/get/responses/200/content/application~1json/schema", serde_json::json!({}) ; "response schema without name")]
#[test_case(OpenApiParameterSchemaAt::is_valid, OpenApiParameterSchemaAt::validate, OpenApiParameterSchemaAt::iter_errors, OpenApiParameterSchemaAt::evaluate, "/paths/~1users~1{id}/get/parameters/0/schema", serde_json::json!("1") ; "parameter schema with a string")]
#[test_case(OpenApiSchemaObjectAt::is_valid, OpenApiSchemaObjectAt::validate, OpenApiSchemaObjectAt::iter_errors, OpenApiSchemaObjectAt::evaluate, "/components/schemas/User", serde_json::json!({"name": "Ann", "friends": [{"name": 1}, {}]}) ; "schema object referencing itself")]
#[test_case(OpenApiSubschemaOfEmbeddedResourceAt::is_valid, OpenApiSubschemaOfEmbeddedResourceAt::validate, OpenApiSubschemaOfEmbeddedResourceAt::iter_errors, OpenApiSubschemaOfEmbeddedResourceAt::evaluate, "/components/schemas/Address/properties/city", serde_json::json!("Brno") ; "subschema of an embedded resource")]
fn test_openapi_schema_at_pointer_matches_runtime(
    is_valid: IsValidFn,
    validate: ValidateFn,
    iter_errors: IterErrorsFn,
    evaluate: EvaluateFn,
    pointer: &str,
    instance: serde_json::Value,
) {
    let document: serde_json::Value =
        serde_json::from_str(include_str!("openapi_document.json")).expect("valid JSON");
    let registry = jsonschema::Registry::new()
        .add(
            "https://example.com/openapi.json",
            jsonschema::OpenApi::document(&document),
        )
        .expect("document should be accepted")
        .prepare()
        .expect("registry builds");
    let runtime = jsonschema::options()
        .with_registry(&registry)
        .build_at("https://example.com/openapi.json", pointer)
        .expect("valid schema");
    assert_validate_parity(
        is_valid(&instance),
        validate(&instance),
        &runtime,
        &instance,
    );
    assert_iter_errors_parity(iter_errors(&instance), &runtime, &instance);
    assert_eq!(
        evaluation_outputs(&evaluate(&instance)),
        evaluation_outputs(&runtime.evaluate(&instance)),
    );
}

const OPENAPI_ROOT_WITH_SCHEMA_KEYWORDS: &str = r##"{"openapi":"3.1.0","jsonSchemaDialect":"https://json-schema.org/draft/2019-09/schema","$recursiveAnchor":true,"type":"string","components":{"schemas":{"Node":{"$id":"https://example.com/node","$recursiveAnchor":true,"type":"object","properties":{"child":{"$recursiveRef":"#"}}}}}}"##;
const OPENAPI_DYNAMIC_ANCHOR_IN_DOCUMENT: &str = r##"{"openapi":"3.1.0","components":{"schemas":{"Item":{"$dynamicAnchor":"item","type":"string"},"List":{"$id":"https://example.com/list","type":"array","items":{"$dynamicRef":"#item"},"$defs":{"item":{"$dynamicAnchor":"item","type":"integer"}}}}}}"##;

#[jsonschema::validator(
    openapi = r##"{"openapi":"3.1.0","jsonSchemaDialect":"https://json-schema.org/draft/2019-09/schema","$recursiveAnchor":true,"type":"string","components":{"schemas":{"Node":{"$id":"https://example.com/node","$recursiveAnchor":true,"type":"object","properties":{"child":{"$recursiveRef":"#"}}}}}}"##,
    base_uri = "https://example.com/openapi.json",
    draft = Draft201909,
    pointer = "/components/schemas/Node"
)]
struct OpenApiRootWithSchemaKeywordsInDraft201909At;

#[jsonschema::validator(
    openapi = r##"{"openapi":"3.1.0","components":{"schemas":{"Item":{"$dynamicAnchor":"item","type":"string"},"List":{"$id":"https://example.com/list","type":"array","items":{"$dynamicRef":"#item"},"$defs":{"item":{"$dynamicAnchor":"item","type":"integer"}}}}}}"##,
    base_uri = "https://example.com/openapi.json",
    pointer = "/components/schemas/List"
)]
struct OpenApiDynamicAnchorInDocumentAt;

#[test_case(OpenApiRootWithSchemaKeywordsInDraft201909At::is_valid, OpenApiRootWithSchemaKeywordsInDraft201909At::validate, OpenApiRootWithSchemaKeywordsInDraft201909At::iter_errors, OpenApiRootWithSchemaKeywordsInDraft201909At::evaluate, OPENAPI_ROOT_WITH_SCHEMA_KEYWORDS, "/components/schemas/Node", serde_json::json!({"child": {}}) ; "root with schema keywords under draft 2019-09")]
#[test_case(OpenApiDynamicAnchorInDocumentAt::is_valid, OpenApiDynamicAnchorInDocumentAt::validate, OpenApiDynamicAnchorInDocumentAt::iter_errors, OpenApiDynamicAnchorInDocumentAt::evaluate, OPENAPI_DYNAMIC_ANCHOR_IN_DOCUMENT, "/components/schemas/List", serde_json::json!([1]) ; "dynamic anchor in the document with an integer")]
fn test_inline_openapi_schema_at_pointer_matches_runtime(
    is_valid: IsValidFn,
    validate: ValidateFn,
    iter_errors: IterErrorsFn,
    evaluate: EvaluateFn,
    document: &str,
    pointer: &str,
    instance: serde_json::Value,
) {
    let document: serde_json::Value = serde_json::from_str(document).expect("valid JSON");
    let registry = jsonschema::Registry::new()
        .add(
            "https://example.com/openapi.json",
            jsonschema::OpenApi::document(&document),
        )
        .expect("document should be accepted")
        .prepare()
        .expect("registry builds");
    let runtime = jsonschema::options()
        .with_registry(&registry)
        .build_at("https://example.com/openapi.json", pointer)
        .expect("valid schema");
    assert_validate_parity(
        is_valid(&instance),
        validate(&instance),
        &runtime,
        &instance,
    );
    assert_iter_errors_parity(iter_errors(&instance), &runtime, &instance);
    assert_eq!(
        evaluation_outputs(&evaluate(&instance)),
        evaluation_outputs(&runtime.evaluate(&instance)),
    );
}

const USER_DEFINITIONS: &str = r##"{"properties":{"user":{"$ref":"#/$defs/User"}},"$defs":{"Name":{"type":"string"},"User":{"properties":{"name":{"$ref":"#/$defs/Name"}}}}}"##;
const RECURSIVE_REF_TO_DOCUMENT_ROOT: &str = r##"{"$schema":"https://json-schema.org/draft/2019-09/schema","$id":"https://example.com/root","properties":{"a":{"type":"string"}},"$defs":{"node":{"$recursiveRef":"#","unevaluatedProperties":false}}}"##;
const NEGATED_REFERENCE_CYCLE: &str = r##"{"x-schemas":{"A":{"not":{"$ref":"#/x-schemas/B"}},"B":{"allOf":[{"$ref":"#/x-schemas/A"}]}}}"##;
const RECURSIVE_ANCHOR_AT_DOCUMENT_ROOT: &str = r##"{"$schema":"https://json-schema.org/draft/2019-09/schema","$id":"https://example.com/root","$recursiveAnchor":true,"properties":{"value":{"type":"string"}},"$defs":{"node":{"$id":"https://example.com/node","$recursiveAnchor":true,"properties":{"child":{"$recursiveRef":"#"}}}}}"##;

#[jsonschema::validator(
    schema = r##"{"properties":{"user":{"$ref":"#/$defs/User"}},"$defs":{"Name":{"type":"string"},"User":{"properties":{"name":{"$ref":"#/$defs/Name"}}}}}"##,
    base_uri = "https://example.com/schema.json",
    pointer = ""
)]
struct WholeSchemaAt;

#[jsonschema::validator(
    schema = r##"{"$schema":"https://json-schema.org/draft/2019-09/schema","$id":"https://example.com/root","$recursiveAnchor":true,"properties":{"value":{"type":"string"}},"$defs":{"node":{"$id":"https://example.com/node","$recursiveAnchor":true,"properties":{"child":{"$recursiveRef":"#"}}}}}"##,
    pointer = "/$defs/node"
)]
struct RecursiveAnchorAtDocumentRootAt;

#[jsonschema::validator(
    schema = r##"{"x-schemas":{"A":{"not":{"$ref":"#/x-schemas/B"}},"B":{"allOf":[{"$ref":"#/x-schemas/A"}]}}}"##,
    base_uri = "https://example.com/schema.json",
    pointer = "/x-schemas/A"
)]
struct NegatedReferenceCycleAt;

#[jsonschema::validator(
    schema = r##"{"$schema":"https://json-schema.org/draft/2019-09/schema","$id":"https://example.com/root","properties":{"a":{"type":"string"}},"$defs":{"node":{"$recursiveRef":"#","unevaluatedProperties":false}}}"##,
    pointer = "/$defs/node"
)]
struct RecursiveRefToDocumentRootAt;

#[test_case(WholeSchemaAt::is_valid, WholeSchemaAt::validate, WholeSchemaAt::iter_errors, WholeSchemaAt::evaluate, USER_DEFINITIONS, "https://example.com/schema.json", "", serde_json::json!({"user": {"name": 1}}) ; "whole schema with a number for a name")]
#[test_case(RecursiveAnchorAtDocumentRootAt::is_valid, RecursiveAnchorAtDocumentRootAt::validate, RecursiveAnchorAtDocumentRootAt::iter_errors, RecursiveAnchorAtDocumentRootAt::evaluate, RECURSIVE_ANCHOR_AT_DOCUMENT_ROOT, "https://example.com/root", "/$defs/node", serde_json::json!({"child": {"value": "a"}}) ; "recursive anchor at the document root with a string")]
#[test_case(RecursiveRefToDocumentRootAt::is_valid, RecursiveRefToDocumentRootAt::validate, RecursiveRefToDocumentRootAt::iter_errors, RecursiveRefToDocumentRootAt::evaluate, RECURSIVE_REF_TO_DOCUMENT_ROOT, "https://example.com/root", "/$defs/node", serde_json::json!({"a": "x"}) ; "recursive reference to the document root")]
#[test_case(NegatedReferenceCycleAt::is_valid, NegatedReferenceCycleAt::validate, NegatedReferenceCycleAt::iter_errors, NegatedReferenceCycleAt::evaluate, NEGATED_REFERENCE_CYCLE, "https://example.com/schema.json", "/x-schemas/A", serde_json::json!(1) ; "negated reference cycle")]
fn test_schema_at_pointer_matches_runtime(
    is_valid: IsValidFn,
    validate: ValidateFn,
    iter_errors: IterErrorsFn,
    evaluate: EvaluateFn,
    document: &str,
    uri: &str,
    pointer: &str,
    instance: serde_json::Value,
) {
    let document: serde_json::Value = serde_json::from_str(document).expect("valid JSON");
    let registry = jsonschema::Registry::new()
        .add(uri, &document)
        .expect("document should be accepted")
        .prepare()
        .expect("registry builds");
    let runtime = jsonschema::options()
        .with_registry(&registry)
        .build_at(uri, pointer)
        .expect("valid schema");
    assert_validate_parity(
        is_valid(&instance),
        validate(&instance),
        &runtime,
        &instance,
    );
    assert_iter_errors_parity(iter_errors(&instance), &runtime, &instance);
    assert_eq!(
        evaluation_outputs(&evaluate(&instance)),
        evaluation_outputs(&runtime.evaluate(&instance)),
    );
}

#[jsonschema::validator(
    schema = r#"{"$schema":"json-schema:///meta/no-validation","properties":{"min":{"contains":{"items":false},"minContains":2},"max":{"contains":{"items":false},"maxContains":1},"zero":{"contains":{"items":false},"minContains":0}}}"#,
    resources = {
        "json-schema:///meta/no-validation" => { schema = r#"{"$id":"json-schema:///meta/no-validation","$schema":"https://json-schema.org/draft/2020-12/schema","$vocabulary":{"https://json-schema.org/draft/2020-12/vocab/core":true,"https://json-schema.org/draft/2020-12/vocab/applicator":true,"https://json-schema.org/draft/2020-12/vocab/validation":false,"https://json-schema.org/draft/2020-12/vocab/unevaluated":true,"https://json-schema.org/draft/2020-12/vocab/format-annotation":true}}"# },
    }
)]
struct ContainsLimitsUnderMetaSchema;

// The first branch evaluates `a` only where it accepts, with `minimum` off.
#[jsonschema::validator(
    schema = r#"{"$schema":"json-schema:///meta/no-validation","anyOf":[{"properties":{"a":{}},"allOf":[{"properties":{"a":{"minimum":5}}}]},{"properties":{"b":{}}}],"unevaluatedProperties":false}"#,
    resources = {
        "json-schema:///meta/no-validation" => { schema = r#"{"$id":"json-schema:///meta/no-validation","$schema":"https://json-schema.org/draft/2020-12/schema","$vocabulary":{"https://json-schema.org/draft/2020-12/vocab/core":true,"https://json-schema.org/draft/2020-12/vocab/applicator":true,"https://json-schema.org/draft/2020-12/vocab/validation":false,"https://json-schema.org/draft/2020-12/vocab/unevaluated":true,"https://json-schema.org/draft/2020-12/vocab/format-annotation":true}}"# },
    }
)]
struct EvaluatedBranchUnderMetaSchema;

// Both branches hold the same subschema, whose `minimum` applies only in the second one.
#[jsonschema::validator(
    schema = r#"{"$schema":"json-schema:///meta/no-validation","anyOf":[{"allOf":[{"properties":{"a":{"minimum":5}},"allOf":[{}]}]},{"$schema":"https://json-schema.org/draft/2020-12/schema","allOf":[{"properties":{"a":{"minimum":5}},"allOf":[{}]}],"properties":{"b":{}}}],"unevaluatedProperties":false}"#,
    resources = {
        "json-schema:///meta/no-validation" => { schema = r#"{"$id":"json-schema:///meta/no-validation","$schema":"https://json-schema.org/draft/2020-12/schema","$vocabulary":{"https://json-schema.org/draft/2020-12/vocab/core":true,"https://json-schema.org/draft/2020-12/vocab/applicator":true,"https://json-schema.org/draft/2020-12/vocab/validation":false,"https://json-schema.org/draft/2020-12/vocab/unevaluated":true,"https://json-schema.org/draft/2020-12/vocab/format-annotation":true}}"# },
    },
    draft = referencing::Draft::Draft202012
)]
struct EvaluatedBranchesWithOneSubschema;

#[jsonschema::validator(
    schema = r#"{"oneOf":[{"$schema":"http://json-schema.org/draft-04/schema#","type":"object","required":["kind"],"properties":{"kind":{"const":"a"}}},{"type":"object","required":["kind"],"properties":{"kind":{"const":"b"}}}]}"#
)]
struct OneOfBranchInDraft4;

#[jsonschema::validator(
    schema = r#"{"oneOf":[{"type":"object","required":["kind"],"properties":{"kind":{"$schema":"http://json-schema.org/draft-04/schema#","const":"a"}}},{"type":"object","required":["kind"],"properties":{"kind":{"const":"b"}}}]}"#
)]
struct OneOfPropertyInDraft4;

#[jsonschema::validator(
    schema = r##"{"propertyNames":{"$ref":"#/$defs/a/definitions/b"},"$defs":{"a":{"$schema":"http://json-schema.org/draft-07/schema#","definitions":{"b":{"format":"ipv4"}}}}}"##
)]
struct PropertyNamesInDraft7ThroughRef;

// The root stays in the configured draft; the subschema is in the draft its `$schema` names.
#[jsonschema::validator(
    schema = r#"{"$schema":"https://json-schema.org/draft/2020-12/schema","dependentRequired":{"x":["y"]},"properties":{"a":{"$schema":"https://json-schema.org/draft/2020-12/schema","dependentRequired":{"x":["y"]}}}}"#,
    draft = referencing::Draft::Draft7
)]
struct SubschemaInRootDraftUnderAnother;

// Draft 7 ignores `properties` beside `$ref`, so the branch evaluates nothing.
#[jsonschema::validator(
    schema = r##"{"allOf":[{"$schema":"http://json-schema.org/draft-07/schema#","$ref":"#/$defs/any","properties":{"a":{}}}],"$defs":{"any":{}},"unevaluatedProperties":false}"##
)]
struct UnevaluatedBesideDraft7Branch;

// The branch is a resource by the `id` of Draft 4, which `target` resolves against.
#[jsonschema::validator(
    schema = r##"{"$ref":"#/$defs/hop","$defs":{"hop":{"allOf":[{"$schema":"http://json-schema.org/draft-04/schema#","id":"https://example.com/r/","allOf":[{"$ref":"target"}]}]},"target":{"$id":"https://example.com/r/target","properties":{"a":{}}}},"unevaluatedProperties":false}"##
)]
struct UnevaluatedBesideDraft4ResourceThroughRef;

#[test_case(SubschemaInDraft4::is_valid, SubschemaInDraft4::validate, SubschemaInDraft4::iter_errors, SubschemaInDraft4::evaluate, SUBSCHEMA_IN_DRAFT_4, referencing::Draft::Draft202012, serde_json::json!({"a": 1.0}) ; "draft4_subschema_float")]
#[test_case(TargetInDraft4UnderUnknownKeyword::is_valid, TargetInDraft4UnderUnknownKeyword::validate, TargetInDraft4UnderUnknownKeyword::iter_errors, TargetInDraft4UnderUnknownKeyword::evaluate, TARGET_IN_DRAFT_4_UNDER_UNKNOWN_KEYWORD, referencing::Draft::Draft7, serde_json::json!({"a": 0, "b": 1.0}) ; "draft4_target_under_unknown_keyword")]
#[test_case(ContainsLimitsUnderMetaSchema::is_valid, ContainsLimitsUnderMetaSchema::validate, ContainsLimitsUnderMetaSchema::iter_errors, ContainsLimitsUnderMetaSchema::evaluate, CONTAINS_LIMITS_UNDER_META_SCHEMA, referencing::Draft::Draft202012, serde_json::json!({"zero": [[1]]}) ; "no matching item with minContains zero under the meta-schema")]
#[test_case(EvaluatedBranchUnderMetaSchema::is_valid, EvaluatedBranchUnderMetaSchema::validate, EvaluatedBranchUnderMetaSchema::iter_errors, EvaluatedBranchUnderMetaSchema::evaluate, EVALUATED_BRANCH_UNDER_META_SCHEMA, referencing::Draft::Draft202012, serde_json::json!({"a": 1, "b": 1}) ; "evaluated_branch_under_meta_schema")]
#[test_case(EvaluatedBranchesWithOneSubschema::is_valid, EvaluatedBranchesWithOneSubschema::validate, EvaluatedBranchesWithOneSubschema::iter_errors, EvaluatedBranchesWithOneSubschema::evaluate, EVALUATED_BRANCHES_WITH_ONE_SUBSCHEMA, referencing::Draft::Draft202012, serde_json::json!({"a": 1, "b": 1}) ; "one_subschema_in_two_evaluated_branches")]
#[test_case(SubschemaInRootDraftUnderAnother::is_valid, SubschemaInRootDraftUnderAnother::validate, SubschemaInRootDraftUnderAnother::iter_errors, SubschemaInRootDraftUnderAnother::evaluate, SUBSCHEMA_IN_ROOT_DRAFT_UNDER_ANOTHER, referencing::Draft::Draft7, serde_json::json!({"x": 1}) ; "configured_draft_root")]
#[test_case(OneOfBranchInDraft4::is_valid, OneOfBranchInDraft4::validate, OneOfBranchInDraft4::iter_errors, OneOfBranchInDraft4::evaluate, ONE_OF_BRANCH_IN_DRAFT_4, referencing::Draft::Draft202012, serde_json::json!({"kind": "z"}) ; "draft4_one_of_branch")]
#[test_case(OneOfPropertyInDraft4::is_valid, OneOfPropertyInDraft4::validate, OneOfPropertyInDraft4::iter_errors, OneOfPropertyInDraft4::evaluate, ONE_OF_PROPERTY_IN_DRAFT_4, referencing::Draft::Draft202012, serde_json::json!({"kind": "z"}) ; "draft4_one_of_property")]
#[test_case(PropertyNamesInDraft7ThroughRef::is_valid, PropertyNamesInDraft7ThroughRef::validate, PropertyNamesInDraft7ThroughRef::iter_errors, PropertyNamesInDraft7ThroughRef::evaluate, PROPERTY_NAMES_IN_DRAFT_7_THROUGH_REF, referencing::Draft::Draft202012, serde_json::json!({"z": 1}) ; "draft7_property_names_through_ref")]
#[test_case(UnevaluatedBesideDraft7Branch::is_valid, UnevaluatedBesideDraft7Branch::validate, UnevaluatedBesideDraft7Branch::iter_errors, UnevaluatedBesideDraft7Branch::evaluate, UNEVALUATED_BESIDE_DRAFT_7_BRANCH, referencing::Draft::Draft202012, serde_json::json!({"a": 1}) ; "unevaluated_beside_draft7_branch")]
#[test_case(UnevaluatedBesideDraft4ResourceThroughRef::is_valid, UnevaluatedBesideDraft4ResourceThroughRef::validate, UnevaluatedBesideDraft4ResourceThroughRef::iter_errors, UnevaluatedBesideDraft4ResourceThroughRef::evaluate, UNEVALUATED_BESIDE_DRAFT_4_RESOURCE_THROUGH_REF, referencing::Draft::Draft202012, serde_json::json!({"a": 1}) ; "unevaluated_beside_draft4_resource_through_ref")]
fn test_subschema_in_the_dialect_its_schema_names_matches_runtime(
    is_valid: IsValidFn,
    validate: ValidateFn,
    iter_errors: IterErrorsFn,
    evaluate: EvaluateFn,
    schema: &str,
    draft: referencing::Draft,
    instance: serde_json::Value,
) {
    let meta_schema: serde_json::Value =
        serde_json::from_str(NO_VALIDATION_META_SCHEMA).expect("valid JSON");
    let other: serde_json::Value =
        serde_json::from_str(RESOURCE_WITH_SUBSCHEMA_IN_DRAFT_4).expect("valid JSON");
    let registry = jsonschema::Registry::new()
        .add("json-schema:///meta/no-validation", &meta_schema)
        .expect("resource should be accepted")
        .add("json-schema:///other", &other)
        .expect("resource should be accepted")
        .prepare()
        .expect("registry builds");
    let runtime = jsonschema::options()
        .with_draft(draft)
        .with_registry(&registry)
        .build(&serde_json::from_str(schema).expect("valid JSON"))
        .expect("valid schema");
    assert_validate_parity(
        is_valid(&instance),
        validate(&instance),
        &runtime,
        &instance,
    );
    assert_iter_errors_parity(iter_errors(&instance), &runtime, &instance);
    assert_eq!(
        evaluation_outputs(&evaluate(&instance)),
        evaluation_outputs(&runtime.evaluate(&instance)),
    );
}

const NESTED_SCHEMA_UNDER_2020_12: &str = r##"{"$schema":"https://json-schema.org/draft/2020-12/schema","properties":{"draft4_type":{"$schema":"http://json-schema.org/draft-04/schema#","type":"integer"},"draft4_type_ref":{"$ref":"#/definitions/draft4_type"},"draft4_exclusive_maximum":{"$schema":"http://json-schema.org/draft-04/schema#","maximum":5,"exclusiveMaximum":true},"draft4_exclusive_maximum_ref":{"$ref":"#/definitions/draft4_exclusive_maximum"},"draft201909_prefix_items":{"$schema":"https://json-schema.org/draft/2019-09/schema","prefixItems":[{"type":"string"}]},"draft201909_prefix_items_ref":{"$ref":"#/definitions/draft201909_prefix_items"},"draft7_prefix_items":{"$schema":"http://json-schema.org/draft-07/schema#","prefixItems":[{"type":"string"}]},"draft7_prefix_items_ref":{"$ref":"#/definitions/draft7_prefix_items"},"draft201909_items":{"$schema":"https://json-schema.org/draft/2019-09/schema","items":[{"type":"string"}]},"draft201909_items_ref":{"$ref":"#/definitions/draft201909_items"},"draft7_items":{"$schema":"http://json-schema.org/draft-07/schema#","items":[{"type":"string"}]},"draft7_items_ref":{"$ref":"#/definitions/draft7_items"},"draft7_beside_ref":{"$schema":"http://json-schema.org/draft-07/schema#","allOf":[{"$ref":"#/definitions/any","type":"integer"}]},"draft7_beside_ref_ref":{"$ref":"#/definitions/draft7_beside_ref"}},"definitions":{"any":{},"draft4_type":{"$schema":"http://json-schema.org/draft-04/schema#","type":"integer"},"draft4_exclusive_maximum":{"$schema":"http://json-schema.org/draft-04/schema#","maximum":5,"exclusiveMaximum":true},"draft201909_prefix_items":{"$schema":"https://json-schema.org/draft/2019-09/schema","prefixItems":[{"type":"string"}]},"draft7_prefix_items":{"$schema":"http://json-schema.org/draft-07/schema#","prefixItems":[{"type":"string"}]},"draft201909_items":{"$schema":"https://json-schema.org/draft/2019-09/schema","items":[{"type":"string"}]},"draft7_items":{"$schema":"http://json-schema.org/draft-07/schema#","items":[{"type":"string"}]},"draft7_beside_ref":{"$schema":"http://json-schema.org/draft-07/schema#","allOf":[{"$ref":"#/definitions/any","type":"integer"}]}}}"##;
#[jsonschema::validator(
    schema = r##"{"$schema":"https://json-schema.org/draft/2020-12/schema","properties":{"draft4_type":{"$schema":"http://json-schema.org/draft-04/schema#","type":"integer"},"draft4_type_ref":{"$ref":"#/definitions/draft4_type"},"draft4_exclusive_maximum":{"$schema":"http://json-schema.org/draft-04/schema#","maximum":5,"exclusiveMaximum":true},"draft4_exclusive_maximum_ref":{"$ref":"#/definitions/draft4_exclusive_maximum"},"draft201909_prefix_items":{"$schema":"https://json-schema.org/draft/2019-09/schema","prefixItems":[{"type":"string"}]},"draft201909_prefix_items_ref":{"$ref":"#/definitions/draft201909_prefix_items"},"draft7_prefix_items":{"$schema":"http://json-schema.org/draft-07/schema#","prefixItems":[{"type":"string"}]},"draft7_prefix_items_ref":{"$ref":"#/definitions/draft7_prefix_items"},"draft201909_items":{"$schema":"https://json-schema.org/draft/2019-09/schema","items":[{"type":"string"}]},"draft201909_items_ref":{"$ref":"#/definitions/draft201909_items"},"draft7_items":{"$schema":"http://json-schema.org/draft-07/schema#","items":[{"type":"string"}]},"draft7_items_ref":{"$ref":"#/definitions/draft7_items"},"draft7_beside_ref":{"$schema":"http://json-schema.org/draft-07/schema#","allOf":[{"$ref":"#/definitions/any","type":"integer"}]},"draft7_beside_ref_ref":{"$ref":"#/definitions/draft7_beside_ref"}},"definitions":{"any":{},"draft4_type":{"$schema":"http://json-schema.org/draft-04/schema#","type":"integer"},"draft4_exclusive_maximum":{"$schema":"http://json-schema.org/draft-04/schema#","maximum":5,"exclusiveMaximum":true},"draft201909_prefix_items":{"$schema":"https://json-schema.org/draft/2019-09/schema","prefixItems":[{"type":"string"}]},"draft7_prefix_items":{"$schema":"http://json-schema.org/draft-07/schema#","prefixItems":[{"type":"string"}]},"draft201909_items":{"$schema":"https://json-schema.org/draft/2019-09/schema","items":[{"type":"string"}]},"draft7_items":{"$schema":"http://json-schema.org/draft-07/schema#","items":[{"type":"string"}]},"draft7_beside_ref":{"$schema":"http://json-schema.org/draft-07/schema#","allOf":[{"$ref":"#/definitions/any","type":"integer"}]}}}"##
)]
struct NestedSchemaUnder202012;

// A subschema's `$schema` picks its draft inline and through a `$ref`.

#[test_case(NestedSchemaUnder202012::is_valid, NestedSchemaUnder202012::validate, NestedSchemaUnder202012::iter_errors, NestedSchemaUnder202012::evaluate, NESTED_SCHEMA_UNDER_2020_12, serde_json::json!({"draft4_exclusive_maximum_ref": 5}), false ; "draft 4 exclusive maximum under 2020-12 through ref")]
fn test_nested_schema_on_every_path_matches_runtime(
    is_valid: IsValidFn,
    validate: ValidateFn,
    iter_errors: IterErrorsFn,
    evaluate: EvaluateFn,
    schema: &str,
    instance: serde_json::Value,
    expected: bool,
) {
    let runtime = jsonschema::validator_for(&serde_json::from_str(schema).expect("valid JSON"))
        .expect("valid schema");
    assert_eq!(runtime.is_valid(&instance), expected);
    assert_validate_parity(
        is_valid(&instance),
        validate(&instance),
        &runtime,
        &instance,
    );
    assert_iter_errors_parity(iter_errors(&instance), &runtime, &instance);
    assert_eq!(
        evaluation_outputs(&evaluate(&instance)),
        evaluation_outputs(&runtime.evaluate(&instance)),
    );
}
const RECURSIVE_REF_CYCLE_ON_REF_TARGET: &str = r##"{"$schema":"https://json-schema.org/draft/2019-09/schema","$id":"https://example.com/root","$ref":"tree","$defs":{"tree":{"$id":"tree","$recursiveAnchor":true,"minimum":1,"allOf":[{"$recursiveRef":"#"}]}}}"##;
const DYNAMIC_REF_CYCLE_ON_ROOT: &str = r##"{"$schema":"https://json-schema.org/draft/2020-12/schema","$id":"https://example.com/root","$dynamicAnchor":"node","minimum":1,"allOf":[{"$dynamicRef":"#node"}]}"##;
const DYNAMIC_REF_NOT_CYCLE_ON_ROOT: &str = r##"{"$schema":"https://json-schema.org/draft/2020-12/schema","$dynamicAnchor":"node","not":{"$dynamicRef":"#node"}}"##;
const DYNAMIC_REF_NOT_CYCLE_ON_REF_TARGET: &str = r##"{"$schema":"https://json-schema.org/draft/2020-12/schema","$id":"https://example.com/root","$ref":"tree","$defs":{"tree":{"$id":"tree","$dynamicAnchor":"node","not":{"$dynamicRef":"#node"}}}}"##;

#[jsonschema::validator(
    schema = r##"{"$schema":"https://json-schema.org/draft/2019-09/schema","$id":"https://example.com/root","$ref":"tree","$defs":{"tree":{"$id":"tree","$recursiveAnchor":true,"minimum":1,"allOf":[{"$recursiveRef":"#"}]}}}"##,
    draft = Draft201909
)]
struct RecursiveRefCycleOnRefTarget;

// Each `$recursiveRef` or `$dynamicRef` lands on the anchor that holds it, and comes back to the
// instance it holds. Under `not`, validity tells how many times it does.
#[jsonschema::validator(
    schema = r##"{"$schema":"https://json-schema.org/draft/2020-12/schema","$id":"https://example.com/root","$dynamicAnchor":"node","minimum":1,"allOf":[{"$dynamicRef":"#node"}]}"##
)]
struct DynamicRefCycleOnRoot;

#[jsonschema::validator(
    schema = r##"{"$schema":"https://json-schema.org/draft/2020-12/schema","$dynamicAnchor":"node","not":{"$dynamicRef":"#node"}}"##
)]
struct DynamicRefNotCycleOnRoot;

#[jsonschema::validator(
    schema = r##"{"$schema":"https://json-schema.org/draft/2020-12/schema","$id":"https://example.com/root","$ref":"tree","$defs":{"tree":{"$id":"tree","$dynamicAnchor":"node","not":{"$dynamicRef":"#node"}}}}"##
)]
struct DynamicRefNotCycleOnRefTarget;

#[test_case(RecursiveRefCycleOnRefTarget::is_valid, RecursiveRefCycleOnRefTarget::validate, RecursiveRefCycleOnRefTarget::iter_errors, RecursiveRefCycleOnRefTarget::evaluate, RECURSIVE_REF_CYCLE_ON_REF_TARGET, serde_json::json!(0) ; "recursive_ref_on_ref_target")]
#[test_case(DynamicRefCycleOnRoot::is_valid, DynamicRefCycleOnRoot::validate, DynamicRefCycleOnRoot::iter_errors, DynamicRefCycleOnRoot::evaluate, DYNAMIC_REF_CYCLE_ON_ROOT, serde_json::json!(1) ; "dynamic_ref_on_root_valid")]
#[test_case(DynamicRefNotCycleOnRoot::is_valid, DynamicRefNotCycleOnRoot::validate, DynamicRefNotCycleOnRoot::iter_errors, DynamicRefNotCycleOnRoot::evaluate, DYNAMIC_REF_NOT_CYCLE_ON_ROOT, serde_json::json!(0) ; "dynamic_ref_not_on_root")]
#[test_case(DynamicRefNotCycleOnRefTarget::is_valid, DynamicRefNotCycleOnRefTarget::validate, DynamicRefNotCycleOnRefTarget::iter_errors, DynamicRefNotCycleOnRefTarget::evaluate, DYNAMIC_REF_NOT_CYCLE_ON_REF_TARGET, serde_json::json!(0) ; "dynamic_ref_not_on_ref_target")]
fn test_dynamic_scope_cycle_back_to_its_instance_matches_runtime(
    is_valid: IsValidFn,
    validate: ValidateFn,
    iter_errors: IterErrorsFn,
    evaluate: EvaluateFn,
    schema: &str,
    instance: serde_json::Value,
) {
    let schema = serde_json::from_str(schema).expect("valid JSON");
    let runtime = jsonschema::validator_for(&schema).expect("valid schema");
    assert_validate_parity(
        is_valid(&instance),
        validate(&instance),
        &runtime,
        &instance,
    );
    assert_iter_errors_parity(iter_errors(&instance), &runtime, &instance);
    assert_eq!(
        evaluation_outputs(&evaluate(&instance)),
        evaluation_outputs(&runtime.evaluate(&instance)),
    );
}

// Checking what a branch evaluates leads back to that branch on the same instance.
const REF_CYCLE_THROUGH_UNEVALUATED_PROPERTIES: &str = r##"{"$schema":"https://json-schema.org/draft/2020-12/schema","$ref":"#/$defs/node","unevaluatedProperties":false,"$defs":{"node":{"properties":{"child":{"$ref":"#/$defs/node"}},"anyOf":[{"allOf":[{"$ref":"#/$defs/node"}]}],"unevaluatedProperties":false}}}"##;
const REF_CYCLE_THROUGH_UNEVALUATED_ITEMS: &str = r##"{"$schema":"https://json-schema.org/draft/2020-12/schema","$ref":"#/$defs/node","unevaluatedItems":false,"$defs":{"node":{"prefixItems":[{"$ref":"#/$defs/node"}],"anyOf":[{"allOf":[{"$ref":"#/$defs/node"}]}],"unevaluatedItems":false}}}"##;
const DYNAMIC_REF_CYCLE_THROUGH_UNEVALUATED_ITEMS: &str = r##"{"$schema":"https://json-schema.org/draft/2020-12/schema","$ref":"#a","$defs":{"a":{"$dynamicAnchor":"a","allOf":[{"$dynamicRef":"#a"},{"$dynamicRef":"#b"}]},"b":{"$dynamicAnchor":"b","anyOf":[{"allOf":[{"$dynamicRef":"#b"}]}],"unevaluatedItems":false}}}"##;

#[jsonschema::validator(
    schema = r##"{"$schema":"https://json-schema.org/draft/2020-12/schema","$ref":"#/$defs/node","unevaluatedProperties":false,"$defs":{"node":{"properties":{"child":{"$ref":"#/$defs/node"}},"anyOf":[{"allOf":[{"$ref":"#/$defs/node"}]}],"unevaluatedProperties":false}}}"##
)]
struct RefCycleThroughUnevaluatedProperties;

#[jsonschema::validator(
    schema = r##"{"$schema":"https://json-schema.org/draft/2020-12/schema","$ref":"#/$defs/node","unevaluatedItems":false,"$defs":{"node":{"prefixItems":[{"$ref":"#/$defs/node"}],"anyOf":[{"allOf":[{"$ref":"#/$defs/node"}]}],"unevaluatedItems":false}}}"##
)]
struct RefCycleThroughUnevaluatedItems;

#[jsonschema::validator(
    schema = r##"{"$schema":"https://json-schema.org/draft/2020-12/schema","$ref":"#a","$defs":{"a":{"$dynamicAnchor":"a","allOf":[{"$dynamicRef":"#a"},{"$dynamicRef":"#b"}]},"b":{"$dynamicAnchor":"b","anyOf":[{"allOf":[{"$dynamicRef":"#b"}]}],"unevaluatedItems":false}}}"##
)]
struct DynamicRefCycleThroughUnevaluatedItems;

// A nested value leads back to a schema whose evaluated items or properties are being collected.
const REF_CYCLE_THROUGH_CONTAINS: &str = r##"{"$schema":"https://json-schema.org/draft/2020-12/schema","contains":{"$ref":"#","unevaluatedItems":false}}"##;
const REF_CYCLE_THROUGH_UNEVALUATED_PROPERTY: &str = r##"{"$schema":"https://json-schema.org/draft/2020-12/schema","$ref":"#/$defs/node","$defs":{"node":{"unevaluatedProperties":{"$ref":"#/$defs/node","unevaluatedProperties":false}}}}"##;
const RECURSIVE_REF_CYCLE_THROUGH_UNEVALUATED_PROPERTY: &str = r##"{"$schema":"https://json-schema.org/draft/2019-09/schema","unevaluatedProperties":{"$recursiveRef":"#","unevaluatedProperties":false}}"##;
const DYNAMIC_REF_CYCLE_THROUGH_UNEVALUATED_PROPERTY: &str = r##"{"$schema":"https://json-schema.org/draft/2020-12/schema","$dynamicRef":"#/$defs/node","$defs":{"node":{"unevaluatedProperties":{"$dynamicRef":"#/$defs/node","unevaluatedProperties":false}}}}"##;

#[jsonschema::validator(
    schema = r##"{"$schema":"https://json-schema.org/draft/2020-12/schema","contains":{"$ref":"#","unevaluatedItems":false}}"##
)]
struct RefCycleThroughContains;

#[jsonschema::validator(
    schema = r##"{"$schema":"https://json-schema.org/draft/2020-12/schema","$ref":"#/$defs/node","$defs":{"node":{"unevaluatedProperties":{"$ref":"#/$defs/node","unevaluatedProperties":false}}}}"##
)]
struct RefCycleThroughUnevaluatedProperty;

#[jsonschema::validator(
    schema = r##"{"$schema":"https://json-schema.org/draft/2019-09/schema","unevaluatedProperties":{"$recursiveRef":"#","unevaluatedProperties":false}}"##
)]
struct RecursiveRefCycleThroughUnevaluatedProperty;

#[jsonschema::validator(
    schema = r##"{"$schema":"https://json-schema.org/draft/2020-12/schema","$dynamicRef":"#/$defs/node","$defs":{"node":{"unevaluatedProperties":{"$dynamicRef":"#/$defs/node","unevaluatedProperties":false}}}}"##
)]
struct DynamicRefCycleThroughUnevaluatedProperty;

#[test_case(RefCycleThroughUnevaluatedProperties::is_valid, RefCycleThroughUnevaluatedProperties::validate, RefCycleThroughUnevaluatedProperties::iter_errors, RefCycleThroughUnevaluatedProperties::evaluate, REF_CYCLE_THROUGH_UNEVALUATED_PROPERTIES, serde_json::json!({"child": {}}) ; "ref_properties_valid")]
#[test_case(RefCycleThroughUnevaluatedItems::is_valid, RefCycleThroughUnevaluatedItems::validate, RefCycleThroughUnevaluatedItems::iter_errors, RefCycleThroughUnevaluatedItems::evaluate, REF_CYCLE_THROUGH_UNEVALUATED_ITEMS, serde_json::json!([[]]) ; "ref_items_valid")]
#[test_case(RefCycleThroughUnevaluatedItems::is_valid, RefCycleThroughUnevaluatedItems::validate, RefCycleThroughUnevaluatedItems::iter_errors, RefCycleThroughUnevaluatedItems::evaluate, REF_CYCLE_THROUGH_UNEVALUATED_ITEMS, serde_json::json!([[[], 0]]) ; "ref_items_invalid")]
#[test_case(DynamicRefCycleThroughUnevaluatedItems::is_valid, DynamicRefCycleThroughUnevaluatedItems::validate, DynamicRefCycleThroughUnevaluatedItems::iter_errors, DynamicRefCycleThroughUnevaluatedItems::evaluate, DYNAMIC_REF_CYCLE_THROUGH_UNEVALUATED_ITEMS, serde_json::json!([0]) ; "dynamic_ref_items_invalid")]
#[test_case(RefCycleThroughContains::is_valid, RefCycleThroughContains::validate, RefCycleThroughContains::iter_errors, RefCycleThroughContains::evaluate, REF_CYCLE_THROUGH_CONTAINS, serde_json::json!([[[1]], []]) ; "ref_from_a_contained_item")]
#[test_case(RefCycleThroughUnevaluatedProperty::is_valid, RefCycleThroughUnevaluatedProperty::validate, RefCycleThroughUnevaluatedProperty::iter_errors, RefCycleThroughUnevaluatedProperty::evaluate, REF_CYCLE_THROUGH_UNEVALUATED_PROPERTY, serde_json::json!({"a": {"b": {"c": 1}}}) ; "ref_from_an_unevaluated_property")]
#[test_case(RecursiveRefCycleThroughUnevaluatedProperty::is_valid, RecursiveRefCycleThroughUnevaluatedProperty::validate, RecursiveRefCycleThroughUnevaluatedProperty::iter_errors, RecursiveRefCycleThroughUnevaluatedProperty::evaluate, RECURSIVE_REF_CYCLE_THROUGH_UNEVALUATED_PROPERTY, serde_json::json!({"a": {"b": {"c": 1}}}) ; "recursive_ref_from_an_unevaluated_property")]
#[test_case(DynamicRefCycleThroughUnevaluatedProperty::is_valid, DynamicRefCycleThroughUnevaluatedProperty::validate, DynamicRefCycleThroughUnevaluatedProperty::iter_errors, DynamicRefCycleThroughUnevaluatedProperty::evaluate, DYNAMIC_REF_CYCLE_THROUGH_UNEVALUATED_PROPERTY, serde_json::json!({"a": {"b": {"c": 1}}}) ; "dynamic_ref_from_an_unevaluated_property")]
fn test_ref_cycle_through_unevaluated_keyword_matches_runtime(
    is_valid: IsValidFn,
    validate: ValidateFn,
    iter_errors: IterErrorsFn,
    evaluate: EvaluateFn,
    schema: &str,
    instance: serde_json::Value,
) {
    let schema = serde_json::from_str(schema).expect("valid JSON");
    let runtime = jsonschema::validator_for(&schema).expect("valid schema");
    assert_validate_parity(
        is_valid(&instance),
        validate(&instance),
        &runtime,
        &instance,
    );
    assert_iter_errors_parity(iter_errors(&instance), &runtime, &instance);
    assert_eq!(
        evaluation_outputs(&evaluate(&instance)),
        evaluation_outputs(&runtime.evaluate(&instance)),
    );
}

#[jsonschema::validator(schema = r##"{"not": {"$ref": "#"}}"##, methods = { evaluate = true })]
struct RootNotReferencingItself;

#[jsonschema::validator(
    schema = r##"{"minProperties": 2, "allOf": [{"$ref": "#"}]}"##,
    draft = referencing::Draft::Draft4,
    methods = { evaluate = true }
)]
struct RootAllOfReferencingItselfDraft4;

#[jsonschema::validator(
    schema = r##"{"type": "object", "properties": {"c": {"$ref": "#"}}, "patternProperties": {"^c": {"$ref": "#"}}, "allOf": [{"$ref": "#"}]}"##,
    methods = { evaluate = true }
)]
struct RootTreeReferencingItself;

#[jsonschema::validator(
    schema = r##"{"type": "object", "properties": {"c": {"$ref": "#"}}, "patternProperties": {"^c": {"$ref": "#"}}, "allOf": [{"$ref": "#"}]}"##,
    draft = referencing::Draft::Draft7,
    methods = { evaluate = true }
)]
struct RootTreeReferencingItselfDraft7;

#[jsonschema::validator(
    schema = r##"{"$ref": "#", "minimum": 1, "allOf": [{"$ref": "#"}]}"##,
    methods = { evaluate = true }
)]
struct RootBesideReferenceToItself;

#[jsonschema::validator(
    schema = r##"{"oneOf": [false, {"$ref": "#"}], "additionalItems": {"$ref": "https://example.invalid/missing"}}"##,
    methods = { evaluate = true }
)]
struct RootOneOfReferencingItselfBesideAdditionalItems;

#[jsonschema::validator(
    schema = r##"{"$schema": "http://json-schema.org/draft-06/schema#", "oneOf": [{"$ref": "#"}], "not": {"additionalItems": {"$ref": "#missing"}, "minimum": 0}}"##,
    methods = { evaluate = true }
)]
struct RootOneOfReferencingItselfBesideAdditionalItemsWithoutItemsArray;

// A `$ref: "#"` runs the root's own code, so on a cycle back to the root's instance it stops where
// it would below a root that only references the schema, and one the root holds itself applies
// nothing.
#[test_case(RootNotReferencingItself::is_valid, RootNotReferencingItself::validate, RootNotReferencingItself::iter_errors, RootNotReferencingItself::evaluate, jsonschema::options(), serde_json::json!({"not": {"$ref": "#"}}) ; "not")]
#[test_case(RootAllOfReferencingItselfDraft4::is_valid, RootAllOfReferencingItselfDraft4::validate, RootAllOfReferencingItselfDraft4::iter_errors, RootAllOfReferencingItselfDraft4::evaluate, jsonschema::options().with_draft(referencing::Draft::Draft4), serde_json::json!({"minProperties": 2, "allOf": [{"$ref": "#"}]}) ; "all_of_draft4")]
#[test_case(RootTreeReferencingItself::is_valid, RootTreeReferencingItself::validate, RootTreeReferencingItself::iter_errors, RootTreeReferencingItself::evaluate, jsonschema::options(), serde_json::json!({"type": "object", "properties": {"c": {"$ref": "#"}}, "patternProperties": {"^c": {"$ref": "#"}}, "allOf": [{"$ref": "#"}]}) ; "tree")]
#[test_case(RootTreeReferencingItselfDraft7::is_valid, RootTreeReferencingItselfDraft7::validate, RootTreeReferencingItselfDraft7::iter_errors, RootTreeReferencingItselfDraft7::evaluate, jsonschema::options().with_draft(referencing::Draft::Draft7), serde_json::json!({"type": "object", "properties": {"c": {"$ref": "#"}}, "patternProperties": {"^c": {"$ref": "#"}}, "allOf": [{"$ref": "#"}]}) ; "tree_draft7")]
#[test_case(RootBesideReferenceToItself::is_valid, RootBesideReferenceToItself::validate, RootBesideReferenceToItself::iter_errors, RootBesideReferenceToItself::evaluate, jsonschema::options(), serde_json::json!({"$ref": "#", "minimum": 1, "allOf": [{"$ref": "#"}]}) ; "beside_reference_to_itself")]
#[test_case(RootOneOfReferencingItselfBesideAdditionalItems::is_valid, RootOneOfReferencingItselfBesideAdditionalItems::validate, RootOneOfReferencingItselfBesideAdditionalItems::iter_errors, RootOneOfReferencingItselfBesideAdditionalItems::evaluate, jsonschema::options(), serde_json::json!({"oneOf": [false, {"$ref": "#"}], "additionalItems": {"$ref": "https://example.invalid/missing"}}) ; "one_of_beside_additional_items")]
#[test_case(RootOneOfReferencingItselfBesideAdditionalItemsWithoutItemsArray::is_valid, RootOneOfReferencingItselfBesideAdditionalItemsWithoutItemsArray::validate, RootOneOfReferencingItselfBesideAdditionalItemsWithoutItemsArray::iter_errors, RootOneOfReferencingItselfBesideAdditionalItemsWithoutItemsArray::evaluate, jsonschema::options(), serde_json::json!({"$schema": "http://json-schema.org/draft-06/schema#", "oneOf": [{"$ref": "#"}], "not": {"additionalItems": {"$ref": "#missing"}, "minimum": 0}}) ; "one_of_beside_additional_items_without_items_array")]
fn test_root_referencing_itself_matches_runtime(
    is_valid: IsValidFn,
    validate: ValidateFn,
    iter_errors: IterErrorsFn,
    evaluate: EvaluateFn,
    options: jsonschema::ValidationOptions,
    schema: serde_json::Value,
) {
    let runtime = options.build(&schema).expect("valid schema");
    for instance in [
        serde_json::json!({}),
        serde_json::json!({"a": 1, "b": 2}),
        serde_json::json!({"c": {"c": 1}}),
        serde_json::json!({"c": {"c": {}}}),
        serde_json::json!(0),
        serde_json::json!(1),
    ] {
        assert_validate_parity(
            is_valid(&instance),
            validate(&instance),
            &runtime,
            &instance,
        );
        assert_iter_errors_parity(iter_errors(&instance), &runtime, &instance);
        assert_eq!(
            evaluation_outputs(&evaluate(&instance)),
            evaluation_outputs(&runtime.evaluate(&instance)),
            "{instance}"
        );
    }
}
const ANCHORED_RECURSIVE_REF_TO_INLINE_RESOURCE_HOLDING_IT: &str = r##"{"$schema":"https://json-schema.org/draft/2019-09/schema","$id":"https://example.com/root","allOf":[{"$id":"x","$recursiveAnchor":true,"properties":{"s":true},"$recursiveRef":"#"}]}"##;
const REF_TO_INLINE_RESOURCE_HOLDING_IT: &str = r##"{"$schema":"https://json-schema.org/draft/2020-12/schema","$id":"https://example.com/root","allOf":[{"$id":"x","properties":{"s":true},"$ref":"#"}]}"##;
const DYNAMIC_REF_HELD_BY_ITS_TARGET_LOOPING_THROUGH_ROOT: &str = r##"{"$schema":"https://json-schema.org/draft/2020-12/schema","$id":"https://example.com/root","$dynamicAnchor":"n","properties":{"s":true},"allOf":[{"$ref":"x"}],"$defs":{"x":{"$id":"x","$dynamicAnchor":"n","$dynamicRef":"#n"}}}"##;
const DYNAMIC_REF_LANDING_ON_ROOT_HOLDING_IT: &str = r#"{"$schema":"https://json-schema.org/draft/2020-12/schema","$id":"https://example.com/root","$dynamicAnchor":"n","properties":{"s":true},"$dynamicRef":"other#n","$defs":{"other":{"$id":"other","$dynamicAnchor":"n","type":"integer"}}}"#;

#[jsonschema::validator(
    schema = r##"{"$schema":"https://json-schema.org/draft/2019-09/schema","$id":"https://example.com/root","allOf":[{"$id":"x","$recursiveAnchor":true,"properties":{"s":true},"$recursiveRef":"#"}]}"##,
    draft = Draft201909
)]
struct AnchoredRecursiveRefToInlineResourceHoldingIt;

#[jsonschema::validator(
    schema = r##"{"$schema":"https://json-schema.org/draft/2020-12/schema","$id":"https://example.com/root","allOf":[{"$id":"x","properties":{"s":true},"$ref":"#"}]}"##
)]
struct RefToInlineResourceHoldingIt;

#[jsonschema::validator(
    schema = r##"{"$schema":"https://json-schema.org/draft/2020-12/schema","$id":"https://example.com/root","$dynamicAnchor":"n","properties":{"s":true},"allOf":[{"$ref":"x"}],"$defs":{"x":{"$id":"x","$dynamicAnchor":"n","$dynamicRef":"#n"}}}"##
)]
struct DynamicRefHeldByItsTargetLoopingThroughRoot;

#[jsonschema::validator(
    schema = r#"{"$schema":"https://json-schema.org/draft/2020-12/schema","$id":"https://example.com/root","$dynamicAnchor":"n","properties":{"s":true},"$dynamicRef":"other#n","$defs":{"other":{"$id":"other","$dynamicAnchor":"n","type":"integer"}}}"#
)]
struct DynamicRefLandingOnRootHoldingIt;

// A reference landing on the schema holding it applies nothing, and one landing elsewhere through
// the dynamic scope applies the schema it lands on.

#[test_case(AnchoredRecursiveRefToInlineResourceHoldingIt::is_valid, AnchoredRecursiveRefToInlineResourceHoldingIt::validate, AnchoredRecursiveRefToInlineResourceHoldingIt::iter_errors, AnchoredRecursiveRefToInlineResourceHoldingIt::evaluate, ANCHORED_RECURSIVE_REF_TO_INLINE_RESOURCE_HOLDING_IT ; "anchored_recursive_ref_in_inline_resource")]
#[test_case(RefToInlineResourceHoldingIt::is_valid, RefToInlineResourceHoldingIt::validate, RefToInlineResourceHoldingIt::iter_errors, RefToInlineResourceHoldingIt::evaluate, REF_TO_INLINE_RESOURCE_HOLDING_IT ; "ref_in_inline_resource")]
#[test_case(DynamicRefHeldByItsTargetLoopingThroughRoot::is_valid, DynamicRefHeldByItsTargetLoopingThroughRoot::validate, DynamicRefHeldByItsTargetLoopingThroughRoot::iter_errors, DynamicRefHeldByItsTargetLoopingThroughRoot::evaluate, DYNAMIC_REF_HELD_BY_ITS_TARGET_LOOPING_THROUGH_ROOT ; "dynamic_ref_looping_through_outer_resource")]
#[test_case(DynamicRefLandingOnRootHoldingIt::is_valid, DynamicRefLandingOnRootHoldingIt::validate, DynamicRefLandingOnRootHoldingIt::iter_errors, DynamicRefLandingOnRootHoldingIt::evaluate, DYNAMIC_REF_LANDING_ON_ROOT_HOLDING_IT ; "dynamic_ref_landing_on_root_holding_it")]
fn test_reference_to_the_schema_holding_it_matches_runtime(
    is_valid: IsValidFn,
    validate: ValidateFn,
    iter_errors: IterErrorsFn,
    evaluate: EvaluateFn,
    schema: &str,
) {
    let schema = serde_json::from_str(schema).expect("valid JSON");
    let runtime = jsonschema::validator_for(&schema).expect("valid schema");
    for instance in [
        serde_json::json!({"s": 1}),
        serde_json::json!(1),
        serde_json::json!({"a": 1}),
        serde_json::json!({"a": 1, "p": {}}),
        serde_json::json!({"a": 1, "p": {"a": 1}}),
    ] {
        assert_validate_parity(
            is_valid(&instance),
            validate(&instance),
            &runtime,
            &instance,
        );
        assert_iter_errors_parity(iter_errors(&instance), &runtime, &instance);
        assert_eq!(
            evaluation_outputs(&evaluate(&instance)),
            evaluation_outputs(&runtime.evaluate(&instance)),
            "{instance}"
        );
    }
}
const DYNAMIC_REF_IN_EMBEDDED_RESOURCE_BEHIND_REF: &str = r##"{"$schema":"https://json-schema.org/draft/2020-12/schema","$ref":"https://example.com/x","$defs":{"x":{"$id":"https://example.com/x","$dynamicAnchor":"node","type":"object","properties":{"c":{"$id":"inner","$dynamicAnchor":"node","properties":{"c":{"$dynamicRef":"#node"}}}}}}}"##;
const REFERENCE_FROM_EMBEDDED_RESOURCE_UNDER_ITEMS: &str = r#"{"$schema":"https://json-schema.org/draft/2020-12/schema","$id":"https://example.com/x","$dynamicAnchor":"node","type":"object","properties":{"c":{"items":{"$id":"inner","$ref":"middle"}}},"$defs":{"middle":{"$id":"middle","$dynamicRef":"leaf#node"},"leaf":{"$id":"leaf","$dynamicAnchor":"node"}}}"#;

#[jsonschema::validator(
    schema = r##"{"$schema":"https://json-schema.org/draft/2020-12/schema","$ref":"https://example.com/x","$defs":{"x":{"$id":"https://example.com/x","$dynamicAnchor":"node","type":"object","properties":{"c":{"$id":"inner","$dynamicAnchor":"node","properties":{"c":{"$dynamicRef":"#node"}}}}}}}"##
)]
struct DynamicRefInEmbeddedResourceBehindRef;

#[jsonschema::validator(
    schema = r#"{"$schema":"https://json-schema.org/draft/2020-12/schema","$id":"https://example.com/x","$dynamicAnchor":"node","type":"object","properties":{"c":{"items":{"$id":"inner","$ref":"middle"}}},"$defs":{"middle":{"$id":"middle","$dynamicRef":"leaf#node"},"leaf":{"$id":"leaf","$dynamicAnchor":"node"}}}"#
)]
struct ReferenceFromEmbeddedResourceUnderItems;

const DYNAMIC_REF_TO_SCHEMA_WITH_DIRECTORY_ID: &str = r##"{"$schema":"https://json-schema.org/draft/2020-12/schema","$id":"https://example.com/x","$ref":"tree/","$defs":{"tree":{"$id":"tree/","$dynamicAnchor":"node","type":"object","properties":{"c":{"$dynamicRef":"#node"},"a":{"$ref":"#/$defs/value"}},"$defs":{"value":{"type":"integer"}}}}}"##;

#[jsonschema::validator(
    schema = r##"{"$schema":"https://json-schema.org/draft/2020-12/schema","$id":"https://example.com/x","$ref":"tree/","$defs":{"tree":{"$id":"tree/","$dynamicAnchor":"node","type":"object","properties":{"c":{"$dynamicRef":"#node"},"a":{"$ref":"#/$defs/value"}},"$defs":{"value":{"type":"integer"}}}}}"##
)]
struct DynamicRefToSchemaWithDirectoryId;

// A resource `x` holds stays in the dynamic scope below it, entered inline or by a pointer, so a
// reference there lands on `x`, the outermost resource with the anchor.

#[test_case(DynamicRefInEmbeddedResourceBehindRef::is_valid, DynamicRefInEmbeddedResourceBehindRef::validate, DynamicRefInEmbeddedResourceBehindRef::iter_errors, DynamicRefInEmbeddedResourceBehindRef::evaluate, DYNAMIC_REF_IN_EMBEDDED_RESOURCE_BEHIND_REF ; "dynamic_ref_behind_ref")]
#[test_case(ReferenceFromEmbeddedResourceUnderItems::is_valid, ReferenceFromEmbeddedResourceUnderItems::validate, ReferenceFromEmbeddedResourceUnderItems::iter_errors, ReferenceFromEmbeddedResourceUnderItems::evaluate, REFERENCE_FROM_EMBEDDED_RESOURCE_UNDER_ITEMS ; "reference_from_resource_under_items")]
#[test_case(DynamicRefToSchemaWithDirectoryId::is_valid, DynamicRefToSchemaWithDirectoryId::validate, DynamicRefToSchemaWithDirectoryId::iter_errors, DynamicRefToSchemaWithDirectoryId::evaluate, DYNAMIC_REF_TO_SCHEMA_WITH_DIRECTORY_ID ; "dynamic_ref_to_schema_with_directory_id")]
fn test_embedded_resource_in_dynamic_scope_matches_runtime(
    is_valid: IsValidFn,
    validate: ValidateFn,
    iter_errors: IterErrorsFn,
    evaluate: EvaluateFn,
    schema: &str,
) {
    let schema = serde_json::from_str(schema).expect("valid JSON");
    let runtime = jsonschema::validator_for(&schema).expect("valid schema");
    for instance in [
        serde_json::json!({}),
        serde_json::json!({"c": {"c": 1}}),
        serde_json::json!({"c": {"c": {}}}),
        serde_json::json!({"c": {"c": {"c": 1}}}),
        serde_json::json!({"a": {"b": {"c": 1}}}),
        serde_json::json!({"a": {"b": {"c": {}}}}),
        serde_json::json!({"c": [1]}),
        serde_json::json!({"c": [{}]}),
        serde_json::json!({"ab": 1}),
        serde_json::json!({"a": 1}),
        serde_json::json!(1),
    ] {
        assert_validate_parity(
            is_valid(&instance),
            validate(&instance),
            &runtime,
            &instance,
        );
        assert_iter_errors_parity(iter_errors(&instance), &runtime, &instance);
        assert_eq!(
            evaluation_outputs(&evaluate(&instance)),
            evaluation_outputs(&runtime.evaluate(&instance)),
            "{instance}"
        );
    }
}
const RECURSIVE_REF_PAST_INLINE_RESOURCE_WITH_ANCHOR_FALSE: &str = r##"{"$schema":"https://json-schema.org/draft/2019-09/schema","$id":"https://example.com/a","$recursiveAnchor":true,"anyOf":[{"type":"boolean"},{"$id":"https://example.com/b","$recursiveAnchor":false,"anyOf":[{"type":"string"},{"$id":"https://example.com/c","$recursiveAnchor":true,"anyOf":[{"type":"integer"},{"type":"object","additionalProperties":{"$recursiveRef":"#"}}]}]}]}"##;
const RECURSIVE_REF_PAST_RESOURCE_WITHOUT_ANCHOR_UNEVALUATED_ITEMS: &str = r##"{"$schema":"https://json-schema.org/draft/2019-09/schema","$id":"https://example.com/a","$recursiveAnchor":true,"items":[true],"$ref":"b","$defs":{"b":{"$id":"https://example.com/b","$ref":"c"},"c":{"$id":"https://example.com/c","$recursiveAnchor":true,"properties":{"x":{"$recursiveRef":"#","unevaluatedItems":false}}}}}"##;

#[jsonschema::validator(
    schema = r##"{"$schema":"https://json-schema.org/draft/2019-09/schema","$id":"https://example.com/a","$recursiveAnchor":true,"anyOf":[{"type":"boolean"},{"$id":"https://example.com/b","$recursiveAnchor":false,"anyOf":[{"type":"string"},{"$id":"https://example.com/c","$recursiveAnchor":true,"anyOf":[{"type":"integer"},{"type":"object","additionalProperties":{"$recursiveRef":"#"}}]}]}]}"##,
    draft = Draft201909
)]
struct RecursiveRefPastInlineResourceWithAnchorFalse;

#[jsonschema::validator(
    schema = r##"{"$schema":"https://json-schema.org/draft/2019-09/schema","$id":"https://example.com/a","$recursiveAnchor":true,"items":[true],"$ref":"b","$defs":{"b":{"$id":"https://example.com/b","$ref":"c"},"c":{"$id":"https://example.com/c","$recursiveAnchor":true,"properties":{"x":{"$recursiveRef":"#","unevaluatedItems":false}}}}}"##,
    draft = Draft201909
)]
struct RecursiveRefPastResourceWithoutAnchorUnevaluatedItems;

// A `$recursiveRef` in `c` lands on `a`, the outermost resource with `$recursiveAnchor: true`,
// past `b`, which has none.

#[test_case(RecursiveRefPastInlineResourceWithAnchorFalse::is_valid, RecursiveRefPastInlineResourceWithAnchorFalse::validate, RecursiveRefPastInlineResourceWithAnchorFalse::iter_errors, RecursiveRefPastInlineResourceWithAnchorFalse::evaluate, RECURSIVE_REF_PAST_INLINE_RESOURCE_WITH_ANCHOR_FALSE ; "past_inline_resource_with_anchor_false")]
#[test_case(RecursiveRefPastResourceWithoutAnchorUnevaluatedItems::is_valid, RecursiveRefPastResourceWithoutAnchorUnevaluatedItems::validate, RecursiveRefPastResourceWithoutAnchorUnevaluatedItems::iter_errors, RecursiveRefPastResourceWithoutAnchorUnevaluatedItems::evaluate, RECURSIVE_REF_PAST_RESOURCE_WITHOUT_ANCHOR_UNEVALUATED_ITEMS ; "past_resource_without_anchor_unevaluated_items")]
fn test_recursive_ref_past_resource_without_anchor_matches_runtime(
    is_valid: IsValidFn,
    validate: ValidateFn,
    iter_errors: IterErrorsFn,
    evaluate: EvaluateFn,
    schema: &str,
) {
    let schema = serde_json::from_str(schema).expect("valid JSON");
    let runtime = jsonschema::validator_for(&schema).expect("valid schema");
    for instance in [
        serde_json::json!({"x": true}),
        serde_json::json!({"x": "s"}),
        serde_json::json!({"x": 1}),
        serde_json::json!({"x": {"y": true}}),
        serde_json::json!({"x": []}),
        serde_json::json!({"m": {"x": true}}),
        serde_json::json!({"m": {"x": 1}}),
        serde_json::json!({"a": {"x": true}}),
        serde_json::json!({"a": {"x": 1}}),
        serde_json::json!({"z": {"x": true}}),
        serde_json::json!({"z": {"x": 1}}),
        serde_json::json!({"x": {"y": 1}}),
        serde_json::json!({"x": {"z": 1}}),
        serde_json::json!({"x": [1]}),
        serde_json::json!({"x": [1, 2]}),
    ] {
        assert_validate_parity(
            is_valid(&instance),
            validate(&instance),
            &runtime,
            &instance,
        );
        assert_iter_errors_parity(iter_errors(&instance), &runtime, &instance);
        assert_eq!(
            evaluation_outputs(&evaluate(&instance)),
            evaluation_outputs(&runtime.evaluate(&instance)),
            "{instance}"
        );
    }
}
const CALLER_SCOPE_THROUGH_DYNAMIC_REF: &str = r##"{"$schema":"https://json-schema.org/draft/2020-12/schema","$id":"https://example.com/root","$ref":"caller","$defs":{"a":{"$dynamicAnchor":"a","$dynamicRef":"leaf#b"},"caller":{"$id":"caller","$dynamicRef":"#a","$defs":{"a":{"$dynamicAnchor":"a","type":"null"},"b":{"$dynamicAnchor":"b","type":"string"}}},"leaf":{"$id":"leaf","$defs":{"b":{"$dynamicAnchor":"b","type":"integer"}}}}}"##;
const CALLER_SCOPE_UNEVALUATED_PROPERTIES_INLINE: &str = r##"{"$schema":"https://json-schema.org/draft/2020-12/schema","$id":"https://example.com/root","unevaluatedProperties":false,"allOf":[{"$id":"caller","$dynamicRef":"#a","$defs":{"a":{"$dynamicAnchor":"a","type":"null"},"b":{"$dynamicAnchor":"b","properties":{"s":true}}}}],"$defs":{"a":{"$dynamicAnchor":"a","$ref":"leaf"},"leaf":{"$id":"leaf","$dynamicRef":"#b","$defs":{"b":{"$dynamicAnchor":"b","properties":{"i":true}}}}}}"##;
const CALLER_SCOPE_UNEVALUATED_ITEMS_INLINE: &str = r##"{"$schema":"https://json-schema.org/draft/2020-12/schema","$id":"https://example.com/root","unevaluatedItems":false,"allOf":[{"$id":"caller","$dynamicRef":"#a","$defs":{"a":{"$dynamicAnchor":"a","type":"null"},"b":{"$dynamicAnchor":"b","prefixItems":[true]}}}],"$defs":{"a":{"$dynamicAnchor":"a","$ref":"leaf"},"leaf":{"$id":"leaf","$dynamicRef":"#b","$defs":{"b":{"$dynamicAnchor":"b","prefixItems":[true,true]}}}}}"##;

#[jsonschema::validator(
    schema = r##"{"$schema":"https://json-schema.org/draft/2020-12/schema","$id":"https://example.com/root","$ref":"caller","$defs":{"a":{"$dynamicAnchor":"a","$dynamicRef":"leaf#b"},"caller":{"$id":"caller","$dynamicRef":"#a","$defs":{"a":{"$dynamicAnchor":"a","type":"null"},"b":{"$dynamicAnchor":"b","type":"string"}}},"leaf":{"$id":"leaf","$defs":{"b":{"$dynamicAnchor":"b","type":"integer"}}}}}"##
)]
struct CallerScopeThroughDynamicRef;

#[jsonschema::validator(
    schema = r##"{"$schema":"https://json-schema.org/draft/2020-12/schema","$id":"https://example.com/root","unevaluatedProperties":false,"allOf":[{"$id":"caller","$dynamicRef":"#a","$defs":{"a":{"$dynamicAnchor":"a","type":"null"},"b":{"$dynamicAnchor":"b","properties":{"s":true}}}}],"$defs":{"a":{"$dynamicAnchor":"a","$ref":"leaf"},"leaf":{"$id":"leaf","$dynamicRef":"#b","$defs":{"b":{"$dynamicAnchor":"b","properties":{"i":true}}}}}}"##
)]
struct CallerScopeUnevaluatedPropertiesInline;

#[jsonschema::validator(
    schema = r##"{"$schema":"https://json-schema.org/draft/2020-12/schema","$id":"https://example.com/root","unevaluatedItems":false,"allOf":[{"$id":"caller","$dynamicRef":"#a","$defs":{"a":{"$dynamicAnchor":"a","type":"null"},"b":{"$dynamicAnchor":"b","prefixItems":[true]}}}],"$defs":{"a":{"$dynamicAnchor":"a","$ref":"leaf"},"leaf":{"$id":"leaf","$dynamicRef":"#b","$defs":{"b":{"$dynamicAnchor":"b","prefixItems":[true,true]}}}}}"##
)]
struct CallerScopeUnevaluatedItemsInline;

// `caller` declares `b`, which no resource around it does. Its `$dynamicRef` lands in another
// resource, below which `caller` stays in the dynamic scope, so `leaf`'s `$dynamicRef "#b"` binds
// `caller`'s `b` rather than its own.

#[test_case(CallerScopeThroughDynamicRef::is_valid, CallerScopeThroughDynamicRef::validate, CallerScopeThroughDynamicRef::iter_errors, CallerScopeThroughDynamicRef::evaluate, CALLER_SCOPE_THROUGH_DYNAMIC_REF, serde_json::json!("x"), serde_json::json!(1) ; "landed target holds a dynamic reference")]
#[test_case(CallerScopeUnevaluatedPropertiesInline::is_valid, CallerScopeUnevaluatedPropertiesInline::validate, CallerScopeUnevaluatedPropertiesInline::iter_errors, CallerScopeUnevaluatedPropertiesInline::evaluate, CALLER_SCOPE_UNEVALUATED_PROPERTIES_INLINE, serde_json::json!({"s": 1}), serde_json::json!({"i": 1}) ; "unevaluated properties, caller entered inline")]
#[test_case(CallerScopeUnevaluatedItemsInline::is_valid, CallerScopeUnevaluatedItemsInline::validate, CallerScopeUnevaluatedItemsInline::iter_errors, CallerScopeUnevaluatedItemsInline::evaluate, CALLER_SCOPE_UNEVALUATED_ITEMS_INLINE, serde_json::json!([1]), serde_json::json!([1, 2]) ; "unevaluated items, caller entered inline")]
fn test_dynamic_ref_keeps_its_resource_in_dynamic_scope_matches_runtime(
    is_valid: IsValidFn,
    validate: ValidateFn,
    iter_errors: IterErrorsFn,
    evaluate: EvaluateFn,
    schema: &str,
    valid: serde_json::Value,
    invalid: serde_json::Value,
) {
    let schema = serde_json::from_str(schema).expect("valid JSON");
    let runtime = jsonschema::validator_for(&schema).expect("valid schema");
    for (instance, expected) in [(valid, true), (invalid, false)] {
        assert_eq!(is_valid(&instance), expected, "{instance}");
        assert_validate_parity(
            is_valid(&instance),
            validate(&instance),
            &runtime,
            &instance,
        );
        assert_iter_errors_parity(iter_errors(&instance), &runtime, &instance);
        assert_eq!(
            evaluation_outputs(&evaluate(&instance)),
            evaluation_outputs(&runtime.evaluate(&instance)),
            "{instance}"
        );
    }
}
const TARGETS_WITH_ID: &str = r##"{"$schema":"https://json-schema.org/draft/2020-12/schema","$id":"https://example.com/root.json","properties":{"pointer":{"$ref":"#/$defs/pointer"},"id":{"$ref":"id/"},"anchor":{"$ref":"anchor/#named"},"nested":{"$ref":"#/$defs/nested"},"chain":{"$ref":"#/$defs/chain"},"members":{"$ref":"#/$defs/members","unevaluatedProperties":false},"items":{"$ref":"#/$defs/items","unevaluatedItems":false},"branch":{"anyOf":[{"$ref":"#/$defs/branch"},true],"unevaluatedProperties":false},"items_branch":{"anyOf":[{"$ref":"#/$defs/items_branch"},true],"unevaluatedItems":false},"composed":{"anyOf":[{"$ref":"#/$defs/composed"},true],"unevaluatedProperties":false},"ignored":{"$ref":"#/components/ignored"},"ignored_absolute":{"$ref":"#/components/ignored_absolute"}},"components":{"ignored":{"$id":"ignored/","$ref":"#/$defs/checked"},"ignored_absolute":{"$id":"https://example.com/ignored/","$ref":"#/$defs/checked"}},"$defs":{"checked":{"type":"integer"},"ignored":{"$id":"ignored/","$defs":{"checked":{"type":"string"}}},"pointer":{"$id":"pointer/","$ref":"#/$defs/checked","$defs":{"checked":{"type":"integer"},"again":{"$id":"pointer/","$defs":{"checked":{"type":"string"}}}}},"id":{"$id":"id/","$ref":"#/$defs/checked","$defs":{"checked":{"type":"integer"},"again":{"$id":"id/","$defs":{"checked":{"type":"string"}}}}},"anchor":{"$id":"anchor/","$anchor":"named","$ref":"#/$defs/checked","$defs":{"checked":{"type":"integer"},"again":{"$id":"anchor/","$defs":{"checked":{"type":"string"}}}}},"nested":{"$id":"nested/","allOf":[{"$id":"inner/","$ref":"#/$defs/checked","$defs":{"checked":{"type":"integer"}}}],"$defs":{"again":{"$id":"nested/","$defs":{"inner":{"$id":"inner/","$defs":{"checked":{"type":"string"}}}}}}},"chain":{"$id":"chain/","$ref":"next/","$defs":{"next":{"$id":"next/","$ref":"#/$defs/checked","$defs":{"checked":{"type":"integer"},"again":{"$id":"next/","$defs":{"checked":{"type":"string"}}}}},"again":{"$id":"chain/","$defs":{"next":{"$id":"next/","type":"string"}}}}},"members":{"$id":"members/","$ref":"#/$defs/checked","$defs":{"checked":{"properties":{"a":true}},"again":{"$id":"members/","$defs":{"checked":{"properties":{"b":true}}}}}},"items":{"$id":"items/","$ref":"#/$defs/checked","$defs":{"checked":{"prefixItems":[true]},"again":{"$id":"items/","$defs":{"checked":{}}}}},"branch":{"anyOf":[{"$id":"branch/","minProperties":1,"$ref":"#/$defs/checked","$defs":{"checked":{"required":["a"],"properties":{"a":true}},"again":{"$id":"branch/","$defs":{"checked":{"required":["b"],"properties":{"b":true}}}}}}]},"items_branch":{"anyOf":[{"$id":"items_branch/","minItems":1,"$ref":"#/$defs/checked","$defs":{"checked":{"prefixItems":[true]},"again":{"$id":"items_branch/","$defs":{"checked":{"maxItems":0}}}}}]},"composed":{"anyOf":[{"$id":"composed/","allOf":[{"minProperties":1}],"$ref":"#/$defs/checked","$defs":{"checked":{"required":["a"],"properties":{"a":true}},"again":{"$id":"composed/","$defs":{"checked":{"required":["b"],"properties":{"b":true}}}}}}]}}}"##;
const RECURSIVE_REF_IN_TARGET_WITH_ID: &str = r##"{"$schema":"https://json-schema.org/draft/2019-09/schema","$id":"https://example.com/root.json","properties":{"tree":{"$ref":"#/$defs/tree"},"extended":{"$ref":"#/$defs/extended"}},"$defs":{"extended":{"$id":"extended/","$recursiveAnchor":true,"$ref":"#/$defs/base","properties":{"value":{"$ref":"#/$defs/checked"}},"$defs":{"checked":{"type":"integer"},"base":{"$id":"base","$recursiveAnchor":true,"properties":{"next":{"$recursiveRef":"#"}}},"again":{"$id":"extended/","$recursiveAnchor":true,"$defs":{"checked":{"type":"string"},"base":{}}}}},"tree":{"$id":"tree/","$recursiveAnchor":true,"properties":{"next":{"$recursiveRef":"#"},"value":{"$ref":"#/$defs/checked"}},"unevaluatedProperties":false,"$defs":{"checked":{"type":"integer"},"again":{"$id":"tree/","$recursiveAnchor":true,"$defs":{"checked":{"type":"string"}}}}}}}"##;

#[jsonschema::validator(
    schema = r##"{"$schema":"https://json-schema.org/draft/2020-12/schema","$id":"https://example.com/root.json","properties":{"pointer":{"$ref":"#/$defs/pointer"},"id":{"$ref":"id/"},"anchor":{"$ref":"anchor/#named"},"nested":{"$ref":"#/$defs/nested"},"chain":{"$ref":"#/$defs/chain"},"members":{"$ref":"#/$defs/members","unevaluatedProperties":false},"items":{"$ref":"#/$defs/items","unevaluatedItems":false},"branch":{"anyOf":[{"$ref":"#/$defs/branch"},true],"unevaluatedProperties":false},"items_branch":{"anyOf":[{"$ref":"#/$defs/items_branch"},true],"unevaluatedItems":false},"composed":{"anyOf":[{"$ref":"#/$defs/composed"},true],"unevaluatedProperties":false},"ignored":{"$ref":"#/components/ignored"},"ignored_absolute":{"$ref":"#/components/ignored_absolute"}},"components":{"ignored":{"$id":"ignored/","$ref":"#/$defs/checked"},"ignored_absolute":{"$id":"https://example.com/ignored/","$ref":"#/$defs/checked"}},"$defs":{"checked":{"type":"integer"},"ignored":{"$id":"ignored/","$defs":{"checked":{"type":"string"}}},"pointer":{"$id":"pointer/","$ref":"#/$defs/checked","$defs":{"checked":{"type":"integer"},"again":{"$id":"pointer/","$defs":{"checked":{"type":"string"}}}}},"id":{"$id":"id/","$ref":"#/$defs/checked","$defs":{"checked":{"type":"integer"},"again":{"$id":"id/","$defs":{"checked":{"type":"string"}}}}},"anchor":{"$id":"anchor/","$anchor":"named","$ref":"#/$defs/checked","$defs":{"checked":{"type":"integer"},"again":{"$id":"anchor/","$defs":{"checked":{"type":"string"}}}}},"nested":{"$id":"nested/","allOf":[{"$id":"inner/","$ref":"#/$defs/checked","$defs":{"checked":{"type":"integer"}}}],"$defs":{"again":{"$id":"nested/","$defs":{"inner":{"$id":"inner/","$defs":{"checked":{"type":"string"}}}}}}},"chain":{"$id":"chain/","$ref":"next/","$defs":{"next":{"$id":"next/","$ref":"#/$defs/checked","$defs":{"checked":{"type":"integer"},"again":{"$id":"next/","$defs":{"checked":{"type":"string"}}}}},"again":{"$id":"chain/","$defs":{"next":{"$id":"next/","type":"string"}}}}},"members":{"$id":"members/","$ref":"#/$defs/checked","$defs":{"checked":{"properties":{"a":true}},"again":{"$id":"members/","$defs":{"checked":{"properties":{"b":true}}}}}},"items":{"$id":"items/","$ref":"#/$defs/checked","$defs":{"checked":{"prefixItems":[true]},"again":{"$id":"items/","$defs":{"checked":{}}}}},"branch":{"anyOf":[{"$id":"branch/","minProperties":1,"$ref":"#/$defs/checked","$defs":{"checked":{"required":["a"],"properties":{"a":true}},"again":{"$id":"branch/","$defs":{"checked":{"required":["b"],"properties":{"b":true}}}}}}]},"items_branch":{"anyOf":[{"$id":"items_branch/","minItems":1,"$ref":"#/$defs/checked","$defs":{"checked":{"prefixItems":[true]},"again":{"$id":"items_branch/","$defs":{"checked":{"maxItems":0}}}}}]},"composed":{"anyOf":[{"$id":"composed/","allOf":[{"minProperties":1}],"$ref":"#/$defs/checked","$defs":{"checked":{"required":["a"],"properties":{"a":true}},"again":{"$id":"composed/","$defs":{"checked":{"required":["b"],"properties":{"b":true}}}}}}]}}}"##
)]
struct TargetsWithId;

#[jsonschema::validator(
    schema = r##"{"$schema":"https://json-schema.org/draft/2019-09/schema","$id":"https://example.com/root.json","properties":{"tree":{"$ref":"#/$defs/tree"},"extended":{"$ref":"#/$defs/extended"}},"$defs":{"extended":{"$id":"extended/","$recursiveAnchor":true,"$ref":"#/$defs/base","properties":{"value":{"$ref":"#/$defs/checked"}},"$defs":{"checked":{"type":"integer"},"base":{"$id":"base","$recursiveAnchor":true,"properties":{"next":{"$recursiveRef":"#"}}},"again":{"$id":"extended/","$recursiveAnchor":true,"$defs":{"checked":{"type":"string"},"base":{}}}}},"tree":{"$id":"tree/","$recursiveAnchor":true,"properties":{"next":{"$recursiveRef":"#"},"value":{"$ref":"#/$defs/checked"}},"unevaluatedProperties":false,"$defs":{"checked":{"type":"integer"},"again":{"$id":"tree/","$recursiveAnchor":true,"$defs":{"checked":{"type":"string"}}}}}}}"##
)]
struct RecursiveRefInTargetWithId;

// Each target declares a resource its `$id` would name if it applied twice, whose `checked` accepts
// other values.

#[test_case(TargetsWithId::is_valid, TargetsWithId::validate, TargetsWithId::iter_errors, TargetsWithId::evaluate, TARGETS_WITH_ID, serde_json::json!({"composed": {"a": 1}}) ; "composed_a")]
#[test_case(RecursiveRefInTargetWithId::is_valid, RecursiveRefInTargetWithId::validate, RecursiveRefInTargetWithId::iter_errors, RecursiveRefInTargetWithId::evaluate, RECURSIVE_REF_IN_TARGET_WITH_ID, serde_json::json!({"tree": {"next": {"value": "x"}}}) ; "recursive_ref_tree_nested_string")]
#[test_case(RecursiveRefInTargetWithId::is_valid, RecursiveRefInTargetWithId::validate, RecursiveRefInTargetWithId::iter_errors, RecursiveRefInTargetWithId::evaluate, RECURSIVE_REF_IN_TARGET_WITH_ID, serde_json::json!({"extended": {"next": {"value": "x"}}}) ; "recursive_ref_extended_nested_string")]
fn test_reference_target_with_id_matches_runtime(
    is_valid: IsValidFn,
    validate: ValidateFn,
    iter_errors: IterErrorsFn,
    evaluate: EvaluateFn,
    schema: &str,
    instance: serde_json::Value,
) {
    let schema = serde_json::from_str(schema).expect("valid JSON");
    let runtime = jsonschema::validator_for(&schema).expect("valid schema");
    assert_validate_parity(
        is_valid(&instance),
        validate(&instance),
        &runtime,
        &instance,
    );
    assert_iter_errors_parity(iter_errors(&instance), &runtime, &instance);
    assert_eq!(
        evaluation_outputs(&evaluate(&instance)),
        evaluation_outputs(&runtime.evaluate(&instance)),
    );
}

const ROOT_WITH_ID: &str = r#"{"$id":"own/","type":"object","properties":{"value":{"$ref":"item.json"}},"$defs":{"right":{"$id":"item.json","type":"integer"},"wrong":{"$id":"https://example.com/item.json","type":"string"},"again":{"$id":"own/","$defs":{"wrong":{"$id":"item.json","type":"string"}}}}}"#;

#[jsonschema::validator(
    schema = r#"{"$id":"own/","type":"object","properties":{"value":{"$ref":"item.json"}},"$defs":{"right":{"$id":"item.json","type":"integer"},"wrong":{"$id":"https://example.com/item.json","type":"string"},"again":{"$id":"own/","$defs":{"wrong":{"$id":"item.json","type":"string"}}}}}"#,
    base_uri = "https://example.com/root.json"
)]
struct RootWithId;

// `item.json` is another schema under `base_uri` than under the root's `$id`.

#[test_case(RootWithId::is_valid, RootWithId::validate, RootWithId::iter_errors, RootWithId::evaluate, ROOT_WITH_ID, serde_json::json!({"value": "x"}) ; "value_string")]
fn test_root_id_under_another_base_uri_matches_runtime(
    is_valid: IsValidFn,
    validate: ValidateFn,
    iter_errors: IterErrorsFn,
    evaluate: EvaluateFn,
    schema: &str,
    instance: serde_json::Value,
) {
    let schema = serde_json::from_str(schema).expect("valid JSON");
    let runtime = jsonschema::options()
        .with_base_uri("https://example.com/root.json")
        .build(&schema)
        .expect("valid schema");
    assert_validate_parity(
        is_valid(&instance),
        validate(&instance),
        &runtime,
        &instance,
    );
    assert_iter_errors_parity(iter_errors(&instance), &runtime, &instance);
    assert_eq!(
        evaluation_outputs(&evaluate(&instance)),
        evaluation_outputs(&runtime.evaluate(&instance)),
    );
}
const DYNAMIC_SCOPE_TWO_PATHS: &str = r##"{"$schema":"https://json-schema.org/draft/2020-12/schema","$dynamicAnchor":"node","type":"object","properties":{"c":{"$dynamicRef":"#node"}},"patternProperties":{"^c":{"$dynamicRef":"#node"}}}"##;

// Under a dynamic scope, each cycle reaches every nested instance more than once.
#[jsonschema::validator(
    schema = r##"{"$schema":"https://json-schema.org/draft/2020-12/schema","$dynamicAnchor":"node","type":"object","properties":{"c":{"$dynamicRef":"#node"}},"patternProperties":{"^c":{"$dynamicRef":"#node"}}}"##
)]
struct DynamicScopeTwoPaths;

#[jsonschema::validator(
    schema = r##"{"$schema":"https://json-schema.org/draft/2019-09/schema","$recursiveAnchor":true,"type":"object","properties":{"c":{"$recursiveRef":"#"}},"patternProperties":{"^c":{"$recursiveRef":"#"}}}"##,
    draft = Draft201909
)]
struct RecursiveScopeTwoPaths;

#[test_case(DynamicScopeTwoPaths::is_valid, DynamicScopeTwoPaths::validate, DynamicScopeTwoPaths::iter_errors, DYNAMIC_SCOPE_TWO_PATHS, serde_json::json!({"c": {"c": 1}}) ; "dynamic_two_paths_invalid")]
fn test_ref_cycle_reaching_instances_twice_under_dynamic_scope_matches_runtime(
    is_valid: IsValidFn,
    validate: ValidateFn,
    iter_errors: IterErrorsFn,
    schema: &str,
    instance: serde_json::Value,
) {
    let schema = serde_json::from_str(schema).expect("valid JSON");
    let runtime = jsonschema::validator_for(&schema).expect("valid schema");
    assert_validate_parity(
        is_valid(&instance),
        validate(&instance),
        &runtime,
        &instance,
    );
    assert_iter_errors_parity(iter_errors(&instance), &runtime, &instance);
}

// `tree` runs on each instance under scopes binding `leaf` to strings and to numbers. A result is
// kept once it costs enough, which an accepted instance does, and answers for its scope alone.
#[jsonschema::validator(
    schema = r##"{"$schema":"https://json-schema.org/draft/2020-12/schema","$id":"https://example.com/root","oneOf":[{"$ref":"strings"},{"$ref":"numbers"}],"$defs":{"strings":{"$id":"strings","$ref":"tree","$defs":{"leaf":{"$dynamicAnchor":"leaf","type":"string"}}},"numbers":{"$id":"numbers","$ref":"tree","$defs":{"leaf":{"$dynamicAnchor":"leaf","type":"number"}}},"tree":{"$id":"tree","properties":{"c":{"$ref":"#"}},"patternProperties":{"^c":{"$ref":"#"}},"additionalProperties":{"$dynamicRef":"#leaf"},"$defs":{"leaf":{"$dynamicAnchor":"leaf"}}}}}"##
)]
struct DynamicAnchorBoundToStringsThenNumbers;

const DYNAMIC_ANCHOR_BOUND_TO_STRINGS_THEN_NUMBERS: &str = r##"{"$schema":"https://json-schema.org/draft/2020-12/schema","$id":"https://example.com/root","oneOf":[{"$ref":"strings"},{"$ref":"numbers"}],"$defs":{"strings":{"$id":"strings","$ref":"tree","$defs":{"leaf":{"$dynamicAnchor":"leaf","type":"string"}}},"numbers":{"$id":"numbers","$ref":"tree","$defs":{"leaf":{"$dynamicAnchor":"leaf","type":"number"}}},"tree":{"$id":"tree","properties":{"c":{"$ref":"#"}},"patternProperties":{"^c":{"$ref":"#"}},"additionalProperties":{"$dynamicRef":"#leaf"},"$defs":{"leaf":{"$dynamicAnchor":"leaf"}}}}}"##;

// Each level holds the next one as `c`, the deepest `{"x": leaf}`.
fn chain_of_c_to(depth: usize, leaf: serde_json::Value) -> serde_json::Value {
    (0..depth).fold(
        serde_json::json!({"x": leaf}),
        |child, _| serde_json::json!({"c": child}),
    )
}

#[test_case(DynamicAnchorBoundToStringsThenNumbers::is_valid, DynamicAnchorBoundToStringsThenNumbers::validate, DynamicAnchorBoundToStringsThenNumbers::iter_errors, DYNAMIC_ANCHOR_BOUND_TO_STRINGS_THEN_NUMBERS, serde_json::json!("a"), true ; "strings_then_numbers_string")]
fn test_ref_cycle_results_are_kept_per_dynamic_scope(
    is_valid: IsValidFn,
    validate: ValidateFn,
    iter_errors: IterErrorsFn,
    schema: &str,
    leaf: serde_json::Value,
    expected: bool,
) {
    let schema = serde_json::from_str(schema).expect("valid JSON");
    let runtime = jsonschema::validator_for(&schema).expect("valid schema");
    let instance = chain_of_c_to(8, leaf);
    assert_eq!(runtime.is_valid(&instance), expected);
    assert_validate_parity(
        is_valid(&instance),
        validate(&instance),
        &runtime,
        &instance,
    );
    assert_iter_errors_parity(iter_errors(&instance), &runtime, &instance);
}

// Asserts that the generated `is_valid` result agrees with the default runtime
// validator built from `schema`.
fn assert_is_valid_parity(
    schema: &serde_json::Value,
    generated_is_valid: bool,
    instance: &serde_json::Value,
) {
    let runtime = jsonschema::validator_for(schema).expect("valid schema");
    assert_eq!(
        generated_is_valid,
        runtime.is_valid(instance),
        "codegen/runtime mismatch for {instance}"
    );
}

#[cfg(feature = "arbitrary-precision")]
fn runtime_valid(schema: &serde_json::Value, instance: &serde_json::Value) -> bool {
    jsonschema::validator_for(schema)
        .expect("valid schema")
        .is_valid(instance)
}

fn build_runtime_with_resources<'a>(
    schema: serde_json::Value,
    resources: impl IntoIterator<Item = (&'a str, serde_json::Value)>,
) -> jsonschema::Validator {
    let resources: Vec<_> = resources.into_iter().collect();
    let mut builder = jsonschema::Registry::new();
    for (uri, resource) in &resources {
        builder = builder.add(*uri, resource).expect("resource accepted");
    }
    let registry = builder.prepare().expect("registry build failed");
    jsonschema::options()
        .with_registry(&registry)
        .build(&schema)
        .expect("schema should build with custom vocabulary resources")
}

// Runtime validator for `schema` whose `$schema` is `json-schema:///meta/no-<disabled>`: Draft
// 2020-12 with the `disabled` vocabulary set to `false`.
fn build_runtime_without_vocabulary(
    disabled: &str,
    schema: serde_json::Value,
) -> jsonschema::Validator {
    let uri = format!("json-schema:///meta/no-{disabled}");
    let vocabularies: serde_json::Map<_, _> = [
        "core",
        "applicator",
        "validation",
        "unevaluated",
        "format-annotation",
    ]
    .into_iter()
    .map(|name| {
        (
            format!("https://json-schema.org/draft/2020-12/vocab/{name}"),
            serde_json::json!(name != disabled),
        )
    })
    .collect();
    let meta_schema = serde_json::json!({
        "$id": uri,
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "$vocabulary": vocabularies
    });
    build_runtime_with_resources(schema, [(uri.as_str(), meta_schema)])
}

#[jsonschema::validator(
    schema = r#"{"multi":true}"#,
    keywords = { "multi" => crate::multi_error_factory }
)]
struct MultiErrorCustomValidator;

#[test]
fn test_custom_keyword_iter_errors_multi() {
    let schema = serde_json::json!({"multi": true});
    let instance = serde_json::json!(1);
    let runtime = jsonschema::options()
        .with_keyword("multi", multi_error_factory)
        .build(&schema)
        .expect("valid schema");
    assert_iter_errors_parity(
        MultiErrorCustomValidator::iter_errors(&instance),
        &runtime,
        &instance,
    );
}

fn sources(errors: &[jsonschema::ValidationError<'_>]) -> Vec<Option<String>> {
    errors
        .iter()
        .map(|error| error.source().map(ToString::to_string))
        .collect()
}

#[jsonschema::validator(
    schema = r#"{"anyOf":[{"multi":true},{"type":"string"}],"multi":true}"#,
    keywords = { "multi" => crate::multi_error_factory }
)]
struct MultiErrorInAnyOfValidator;

#[test]
fn test_custom_keyword_errors_keep_their_source() {
    let schema = serde_json::json!({"anyOf": [{"multi": true}, {"type": "string"}], "multi": true});
    let instance = serde_json::json!(1);
    let runtime = jsonschema::options()
        .with_keyword("multi", multi_error_factory)
        .build(&schema)
        .expect("valid schema");
    let expected = [
        Some("first source".to_string()),
        Some("second source".to_string()),
    ];
    for errors in [
        runtime.iter_errors(&instance).collect::<Vec<_>>(),
        MultiErrorInAnyOfValidator::iter_errors(&instance).collect(),
    ] {
        let (any_of, custom): (Vec<_>, Vec<_>) = errors
            .into_iter()
            .partition(|error| matches!(error.kind(), ValidationErrorKind::AnyOf { .. }));
        assert_eq!(sources(&custom), expected);
        assert_eq!(sources(&any_of), [None]);
        let ValidationErrorKind::AnyOf { context } = any_of[0].kind() else {
            unreachable!("partitioned by kind")
        };
        assert_eq!(sources(&context[0]), expected);
        assert_eq!(sources(&context[1]), [None]);
    }
}

#[jsonschema::validator(
    schema = r#"{"type":"integer","even":true}"#,
    keywords = { "even" => crate::even_factory }
)]
struct CustomKeywordValidator;

#[test_case(serde_json::json!(4) ; "even_integer")]
#[test_case(serde_json::json!(3) ; "odd_integer")]
fn test_custom_keyword_matches_runtime(instance: serde_json::Value) {
    let schema = serde_json::json!({"type":"integer","even":true});
    let runtime = jsonschema::options()
        .with_keyword("even", even_factory)
        .build(&schema)
        .expect("valid schema");
    assert_eq!(
        CustomKeywordValidator::is_valid(&instance),
        runtime.is_valid(&instance)
    );
    match (
        CustomKeywordValidator::validate(&instance),
        runtime.validate(&instance),
    ) {
        (Ok(()), Ok(())) => {}
        (Err(generated), Err(expected)) => {
            assert_eq!(generated.to_string(), expected.to_string());
            assert_eq!(generated.schema_path(), expected.schema_path());
            assert_eq!(generated.instance_path(), expected.instance_path());
        }
        (generated, expected) => {
            panic!("validate() parity mismatch: generated={generated:?}, runtime={expected:?}")
        }
    }
}

#[jsonschema::validator(
    schema = r#"{"contentMediaType":"text/hex"}"#,
    draft = Draft7,
    content_media_types = { "text/hex" => crate::is_hex_content }
)]
struct CustomContentMediaTypeValidator;

#[jsonschema::validator(
    schema = r#"{"contentEncoding":"prefixed"}"#,
    draft = Draft7,
    content_encodings = { "prefixed" => { check = crate::check_prefixed, convert = crate::convert_prefixed } }
)]
struct CustomContentEncodingValidator;

#[jsonschema::validator(
    schema = r#"{"contentEncoding":"base64","contentMediaType":"application/json"}"#,
    draft = Draft7
)]
struct Base64JsonContentValidator;

const DRAFT4_EXCLUSIVE_MINIMUM: &str = r#"{"$schema":"http://json-schema.org/draft-04/schema#","id":"https://example.com/bounds","minimum":3,"exclusiveMinimum":true,"maximum":2.5}"#;

#[jsonschema::validator(
    schema = r#"{"$schema":"http://json-schema.org/draft-04/schema#","id":"https://example.com/bounds","minimum":3,"exclusiveMinimum":true,"maximum":2.5}"#
)]
struct Draft4ExclusiveMinimumValidator;

#[test_case(3 ; "at minimum and above maximum")]
fn test_draft4_exclusive_minimum_matches_runtime(instance: i64) {
    let instance = serde_json::json!(instance);
    let schema = serde_json::from_str(DRAFT4_EXCLUSIVE_MINIMUM).expect("valid JSON");
    let runtime = jsonschema::validator_for(&schema).expect("valid schema");
    assert_validate_parity(
        Draft4ExclusiveMinimumValidator::is_valid(&instance),
        Draft4ExclusiveMinimumValidator::validate(&instance),
        &runtime,
        &instance,
    );
    assert_iter_errors_parity(
        Draft4ExclusiveMinimumValidator::iter_errors(&instance),
        &runtime,
        &instance,
    );
}

// `"abcd"` decodes to bytes that are not UTF-8.
#[test_case(serde_json::json!("abcd") ; "not_utf8")]
fn test_base64_json_content_matches_runtime(instance: serde_json::Value) {
    let runtime = jsonschema::options()
        .with_draft(jsonschema::Draft::Draft7)
        .build(&serde_json::json!({"contentEncoding": "base64", "contentMediaType": "application/json"}))
        .expect("valid schema");
    assert_validate_parity(
        Base64JsonContentValidator::is_valid(&instance),
        Base64JsonContentValidator::validate(&instance),
        &runtime,
        &instance,
    );
    assert_iter_errors_parity(
        Base64JsonContentValidator::iter_errors(&instance),
        &runtime,
        &instance,
    );
}

#[jsonschema::validator(
    schema = r#"{"contentEncoding":"base64","contentMediaType":"text/x-unknown"}"#,
    draft = Draft7
)]
struct Base64UnknownMediaTypeContentValidator;

// An unknown media type leaves the encoding checked on its own.
#[test_case(serde_json::json!("!!") ; "not_base64")]
fn test_base64_unknown_media_type_content_matches_runtime(instance: serde_json::Value) {
    let runtime = jsonschema::options()
        .with_draft(jsonschema::Draft::Draft7)
        .build(
            &serde_json::json!({"contentEncoding": "base64", "contentMediaType": "text/x-unknown"}),
        )
        .expect("valid schema");
    assert_validate_parity(
        Base64UnknownMediaTypeContentValidator::is_valid(&instance),
        Base64UnknownMediaTypeContentValidator::validate(&instance),
        &runtime,
        &instance,
    );
    assert_iter_errors_parity(
        Base64UnknownMediaTypeContentValidator::iter_errors(&instance),
        &runtime,
        &instance,
    );
}

#[test_case(serde_json::json!("xyz") ; "invalid_hex")]
fn test_custom_content_media_type_matches_runtime(instance: serde_json::Value) {
    let runtime = jsonschema::options()
        .with_draft(jsonschema::Draft::Draft7)
        .with_content_media_type("text/hex", is_hex_content)
        .build(&serde_json::json!({"contentMediaType":"text/hex"}))
        .expect("valid schema");
    assert_validate_parity(
        CustomContentMediaTypeValidator::is_valid(&instance),
        CustomContentMediaTypeValidator::validate(&instance),
        &runtime,
        &instance,
    );
}

#[test_case(serde_json::json!("payload") ; "missing_prefix")]
fn test_custom_content_encoding_matches_runtime(instance: serde_json::Value) {
    let runtime = jsonschema::options()
        .with_draft(jsonschema::Draft::Draft7)
        .with_content_encoding("prefixed", check_prefixed, convert_prefixed)
        .build(&serde_json::json!({"contentEncoding":"prefixed"}))
        .expect("valid schema");
    assert_validate_parity(
        CustomContentEncodingValidator::is_valid(&instance),
        CustomContentEncodingValidator::validate(&instance),
        &runtime,
        &instance,
    );
}

// The engine would unroll a huge count past the default size limit; the runtime counts characters
// or collapses the count instead, and so does generated code.
#[jsonschema::validator(schema = r#"{"pattern":"^.{0,262144}$"}"#)]
struct HugeCountPatternValidator;

#[jsonschema::validator(
    schema = r#"{"pattern":"^.{0,262144}$"}"#,
    pattern_options = {
        engine = regex
    }
)]
struct HugeCountPatternRegexValidator;

#[jsonschema::validator(schema = r#"{"pattern":"[^\\p{C}]{1,204800}"}"#)]
struct HugeEdgeCountPatternValidator;

#[test_case(serde_json::json!("ab") ; "matches")]
fn test_huge_count_pattern_parity(instance: serde_json::Value) {
    let schema = serde_json::json!({"pattern":"^.{0,262144}$"});
    assert_validate_parity_for(
        &schema,
        HugeCountPatternValidator::is_valid(&instance),
        HugeCountPatternValidator::validate(&instance),
        &instance,
    );
    let runtime = jsonschema::options()
        .with_pattern_options(jsonschema::PatternOptions::regex())
        .build(&schema)
        .expect("valid schema");
    assert_validate_parity(
        HugeCountPatternRegexValidator::is_valid(&instance),
        HugeCountPatternRegexValidator::validate(&instance),
        &runtime,
        &instance,
    );
    let schema = serde_json::json!({"pattern":"[^\\p{C}]{1,204800}"});
    assert_validate_parity_for(
        &schema,
        HugeEdgeCountPatternValidator::is_valid(&instance),
        HugeEdgeCountPatternValidator::validate(&instance),
        &instance,
    );
}

#[jsonschema::validator(
    schema = r#"{"patternProperties":{"^(?<n>.)\\k<n>$":false},"propertyNames":{"pattern":"^(?<n>.)\\k<n>"}}"#
)]
struct NamedBackreferenceKeysValidator;

#[test_case(serde_json::json!({"ab": 1}) ; "key without a repeat")]
fn test_backreference_keys_parity(instance: serde_json::Value) {
    assert_validate_parity_for(
        &serde_json::json!({"patternProperties":{"^(?<n>.)\\k<n>$":false},"propertyNames":{"pattern":"^(?<n>.)\\k<n>"}}),
        NamedBackreferenceKeysValidator::is_valid(&instance),
        NamedBackreferenceKeysValidator::validate(&instance),
        &instance,
    );
}

// Each of the 40 definitions applies the next one twice, so walking every path to the last one
// never finishes.
#[jsonschema::validator(
    schema = r##"{"$schema":"https://json-schema.org/draft/2020-12/schema","$defs":{"d0":{"anyOf":[{"$ref":"#/$defs/d1"},{"$ref":"#/$defs/d1"}],"properties":{"p":{}}},"d1":{"anyOf":[{"$ref":"#/$defs/d2"},{"$ref":"#/$defs/d2"}],"properties":{"p":{}}},"d2":{"anyOf":[{"$ref":"#/$defs/d3"},{"$ref":"#/$defs/d3"}],"properties":{"p":{}}},"d3":{"anyOf":[{"$ref":"#/$defs/d4"},{"$ref":"#/$defs/d4"}],"properties":{"p":{}}},"d4":{"anyOf":[{"$ref":"#/$defs/d5"},{"$ref":"#/$defs/d5"}],"properties":{"p":{}}},"d5":{"anyOf":[{"$ref":"#/$defs/d6"},{"$ref":"#/$defs/d6"}],"properties":{"p":{}}},"d6":{"anyOf":[{"$ref":"#/$defs/d7"},{"$ref":"#/$defs/d7"}],"properties":{"p":{}}},"d7":{"anyOf":[{"$ref":"#/$defs/d8"},{"$ref":"#/$defs/d8"}],"properties":{"p":{}}},"d8":{"anyOf":[{"$ref":"#/$defs/d9"},{"$ref":"#/$defs/d9"}],"properties":{"p":{}}},"d9":{"anyOf":[{"$ref":"#/$defs/d10"},{"$ref":"#/$defs/d10"}],"properties":{"p":{}}},"d10":{"anyOf":[{"$ref":"#/$defs/d11"},{"$ref":"#/$defs/d11"}],"properties":{"p":{}}},"d11":{"anyOf":[{"$ref":"#/$defs/d12"},{"$ref":"#/$defs/d12"}],"properties":{"p":{}}},"d12":{"anyOf":[{"$ref":"#/$defs/d13"},{"$ref":"#/$defs/d13"}],"properties":{"p":{}}},"d13":{"anyOf":[{"$ref":"#/$defs/d14"},{"$ref":"#/$defs/d14"}],"properties":{"p":{}}},"d14":{"anyOf":[{"$ref":"#/$defs/d15"},{"$ref":"#/$defs/d15"}],"properties":{"p":{}}},"d15":{"anyOf":[{"$ref":"#/$defs/d16"},{"$ref":"#/$defs/d16"}],"properties":{"p":{}}},"d16":{"anyOf":[{"$ref":"#/$defs/d17"},{"$ref":"#/$defs/d17"}],"properties":{"p":{}}},"d17":{"anyOf":[{"$ref":"#/$defs/d18"},{"$ref":"#/$defs/d18"}],"properties":{"p":{}}},"d18":{"anyOf":[{"$ref":"#/$defs/d19"},{"$ref":"#/$defs/d19"}],"properties":{"p":{}}},"d19":{"anyOf":[{"$ref":"#/$defs/d20"},{"$ref":"#/$defs/d20"}],"properties":{"p":{}}},"d20":{"anyOf":[{"$ref":"#/$defs/d21"},{"$ref":"#/$defs/d21"}],"properties":{"p":{}}},"d21":{"anyOf":[{"$ref":"#/$defs/d22"},{"$ref":"#/$defs/d22"}],"properties":{"p":{}}},"d22":{"anyOf":[{"$ref":"#/$defs/d23"},{"$ref":"#/$defs/d23"}],"properties":{"p":{}}},"d23":{"anyOf":[{"$ref":"#/$defs/d24"},{"$ref":"#/$defs/d24"}],"properties":{"p":{}}},"d24":{"anyOf":[{"$ref":"#/$defs/d25"},{"$ref":"#/$defs/d25"}],"properties":{"p":{}}},"d25":{"anyOf":[{"$ref":"#/$defs/d26"},{"$ref":"#/$defs/d26"}],"properties":{"p":{}}},"d26":{"anyOf":[{"$ref":"#/$defs/d27"},{"$ref":"#/$defs/d27"}],"properties":{"p":{}}},"d27":{"anyOf":[{"$ref":"#/$defs/d28"},{"$ref":"#/$defs/d28"}],"properties":{"p":{}}},"d28":{"anyOf":[{"$ref":"#/$defs/d29"},{"$ref":"#/$defs/d29"}],"properties":{"p":{}}},"d29":{"anyOf":[{"$ref":"#/$defs/d30"},{"$ref":"#/$defs/d30"}],"properties":{"p":{}}},"d30":{"anyOf":[{"$ref":"#/$defs/d31"},{"$ref":"#/$defs/d31"}],"properties":{"p":{}}},"d31":{"anyOf":[{"$ref":"#/$defs/d32"},{"$ref":"#/$defs/d32"}],"properties":{"p":{}}},"d32":{"anyOf":[{"$ref":"#/$defs/d33"},{"$ref":"#/$defs/d33"}],"properties":{"p":{}}},"d33":{"anyOf":[{"$ref":"#/$defs/d34"},{"$ref":"#/$defs/d34"}],"properties":{"p":{}}},"d34":{"anyOf":[{"$ref":"#/$defs/d35"},{"$ref":"#/$defs/d35"}],"properties":{"p":{}}},"d35":{"anyOf":[{"$ref":"#/$defs/d36"},{"$ref":"#/$defs/d36"}],"properties":{"p":{}}},"d36":{"anyOf":[{"$ref":"#/$defs/d37"},{"$ref":"#/$defs/d37"}],"properties":{"p":{}}},"d37":{"anyOf":[{"$ref":"#/$defs/d38"},{"$ref":"#/$defs/d38"}],"properties":{"p":{}}},"d38":{"anyOf":[{"$ref":"#/$defs/d39"},{"$ref":"#/$defs/d39"}],"properties":{"p":{}}},"d39":{"anyOf":[{"$ref":"#/$defs/d40"},{"$ref":"#/$defs/d40"}],"properties":{"p":{}}},"d40":{"required":["p"]}},"$ref":"#/$defs/d0","unevaluatedProperties":false}"##
)]
struct SharedTargetsUnderUnevaluatedProperties;

// `t` evaluates `q` when reached from `a`, whose `node` its `$dynamicRef` lands on, but not from `b`.
#[jsonschema::validator(
    schema = r##"{"$schema":"https://json-schema.org/draft/2020-12/schema","$id":"https://example.com/root","$defs":{"a":{"$id":"https://example.com/a","$defs":{"node":{"$dynamicAnchor":"node","properties":{"q":{}}}},"$ref":"https://example.com/t"},"b":{"$id":"https://example.com/b","$defs":{"node":{"$dynamicAnchor":"node"}},"$ref":"https://example.com/t"},"t":{"$id":"https://example.com/t","$defs":{"node":{"$dynamicAnchor":"node"},"c0":{"patternProperties":{"^z":{}},"$ref":"#/$defs/c1"},"c1":{"patternProperties":{"^z":{}},"$ref":"#/$defs/c2"},"c2":{"patternProperties":{"^z":{}},"$ref":"#/$defs/c3"},"c3":{"patternProperties":{"^z":{}},"$ref":"#/$defs/c4"},"c4":{"patternProperties":{"^z":{}},"$ref":"#/$defs/c5"},"c5":{"patternProperties":{"^z":{}},"$ref":"#/$defs/c6"},"c6":{"patternProperties":{"^z":{}},"$ref":"#/$defs/c7"},"c7":{"patternProperties":{"^z":{}},"$ref":"#/$defs/c8"},"c8":{"patternProperties":{"^z":{}},"$ref":"#/$defs/c9"},"c9":{"patternProperties":{"^z":{}},"$ref":"#/$defs/c10"},"c10":{"patternProperties":{"^z":{}},"$ref":"#/$defs/c11"},"c11":{"patternProperties":{"^z":{}},"$ref":"#/$defs/c12"},"c12":{"patternProperties":{"^z":{}},"$ref":"#/$defs/c13"},"c13":{"patternProperties":{"^z":{}},"$ref":"#/$defs/c14"},"c14":{"patternProperties":{"^z":{}},"$ref":"#/$defs/c15"},"c15":{"patternProperties":{"^z":{}},"$ref":"#/$defs/c16"},"c16":{"patternProperties":{"^z":{}},"$ref":"#/$defs/c17"},"c17":{"patternProperties":{"^z":{}},"$ref":"#/$defs/c18"},"c18":{"patternProperties":{"^z":{}},"$ref":"#/$defs/c19"},"c19":{"patternProperties":{"^z":{}},"$ref":"#/$defs/c20"},"c20":{"patternProperties":{"^z":{}}}},"$ref":"#/$defs/c0","$dynamicRef":"#node"}},"allOf":[{"$ref":"https://example.com/b"},{"$ref":"https://example.com/a"}],"unevaluatedProperties":false}"##
)]
struct DynamicScopeOfSharedTarget;

// Under the first `unevaluatedProperties`, `y` runs inside `x`, so its `$dynamicRef` back to `x` adds
// nothing. Under the second, `x` evaluates `q` for it.
#[jsonschema::validator(
    schema = r##"{"$schema":"https://json-schema.org/draft/2020-12/schema","$defs":{"x":{"$dynamicAnchor":"x","allOf":[{"$dynamicRef":"#y"}],"$ref":"#/$defs/hasq"},"hasq":{"properties":{"q":{}}},"y":{"$dynamicAnchor":"y","$ref":"#/$defs/c0","$dynamicRef":"#x"},"c0":{"patternProperties":{"^z":{}},"$ref":"#/$defs/c1"},"c1":{"patternProperties":{"^z":{}},"$ref":"#/$defs/c2"},"c2":{"patternProperties":{"^z":{}},"$ref":"#/$defs/c3"},"c3":{"patternProperties":{"^z":{}},"$ref":"#/$defs/c4"},"c4":{"patternProperties":{"^z":{}},"$ref":"#/$defs/c5"},"c5":{"patternProperties":{"^z":{}},"$ref":"#/$defs/c6"},"c6":{"patternProperties":{"^z":{}},"$ref":"#/$defs/c7"},"c7":{"patternProperties":{"^z":{}},"$ref":"#/$defs/c8"},"c8":{"patternProperties":{"^z":{}},"$ref":"#/$defs/c9"},"c9":{"patternProperties":{"^z":{}},"$ref":"#/$defs/c10"},"c10":{"patternProperties":{"^z":{}},"$ref":"#/$defs/c11"},"c11":{"patternProperties":{"^z":{}},"$ref":"#/$defs/c12"},"c12":{"patternProperties":{"^z":{}},"$ref":"#/$defs/c13"},"c13":{"patternProperties":{"^z":{}},"$ref":"#/$defs/c14"},"c14":{"patternProperties":{"^z":{}},"$ref":"#/$defs/c15"},"c15":{"patternProperties":{"^z":{}},"$ref":"#/$defs/c16"},"c16":{"patternProperties":{"^z":{}},"$ref":"#/$defs/c17"},"c17":{"patternProperties":{"^z":{}},"$ref":"#/$defs/c18"},"c18":{"patternProperties":{"^z":{}},"$ref":"#/$defs/c19"},"c19":{"patternProperties":{"^z":{}},"$ref":"#/$defs/c20"},"c20":{"patternProperties":{"^z":{}}}},"allOf":[{"$dynamicRef":"#x","unevaluatedProperties":false},{"$dynamicRef":"#y","unevaluatedProperties":false}]}"##
)]
struct TargetFirstReachedInsideCycle;
// The last definition may evaluate any member or item, so for one nothing evaluates, every path
// to it is walked.
#[jsonschema::validator(
    schema = r##"{"$schema":"https://json-schema.org/draft/2020-12/schema","$defs":{"d0":{"anyOf":[{"$dynamicRef":"#/$defs/d1"},{"$dynamicRef":"#/$defs/d1"}],"properties":{"p":{}}},"d1":{"anyOf":[{"$dynamicRef":"#/$defs/d2"},{"$dynamicRef":"#/$defs/d2"}],"properties":{"p":{}}},"d2":{"anyOf":[{"$dynamicRef":"#/$defs/d3"},{"$dynamicRef":"#/$defs/d3"}],"properties":{"p":{}}},"d3":{"anyOf":[{"$dynamicRef":"#/$defs/d4"},{"$dynamicRef":"#/$defs/d4"}],"properties":{"p":{}}},"d4":{"anyOf":[{"$dynamicRef":"#/$defs/d5"},{"$dynamicRef":"#/$defs/d5"}],"properties":{"p":{}}},"d5":{"anyOf":[{"$dynamicRef":"#/$defs/d6"},{"$dynamicRef":"#/$defs/d6"}],"properties":{"p":{}}},"d6":{"anyOf":[{"$dynamicRef":"#/$defs/d7"},{"$dynamicRef":"#/$defs/d7"}],"properties":{"p":{}}},"d7":{"anyOf":[{"$dynamicRef":"#/$defs/d8"},{"$dynamicRef":"#/$defs/d8"}],"properties":{"p":{}}},"d8":{"anyOf":[{"$dynamicRef":"#/$defs/d9"},{"$dynamicRef":"#/$defs/d9"}],"properties":{"p":{}}},"d9":{"anyOf":[{"$dynamicRef":"#/$defs/d10"},{"$dynamicRef":"#/$defs/d10"}],"properties":{"p":{}}},"d10":{"anyOf":[{"$dynamicRef":"#/$defs/d11"},{"$dynamicRef":"#/$defs/d11"}],"properties":{"p":{}}},"d11":{"anyOf":[{"$dynamicRef":"#/$defs/d12"},{"$dynamicRef":"#/$defs/d12"}],"properties":{"p":{}}},"d12":{"anyOf":[{"$dynamicRef":"#/$defs/d13"},{"$dynamicRef":"#/$defs/d13"}],"properties":{"p":{}}},"d13":{"anyOf":[{"$dynamicRef":"#/$defs/d14"},{"$dynamicRef":"#/$defs/d14"}],"properties":{"p":{}}},"d14":{"anyOf":[{"$dynamicRef":"#/$defs/d15"},{"$dynamicRef":"#/$defs/d15"}],"properties":{"p":{}}},"d15":{"anyOf":[{"$dynamicRef":"#/$defs/d16"},{"$dynamicRef":"#/$defs/d16"}],"properties":{"p":{}}},"d16":{"anyOf":[{"$dynamicRef":"#/$defs/d17"},{"$dynamicRef":"#/$defs/d17"}],"properties":{"p":{}}},"d17":{"anyOf":[{"$dynamicRef":"#/$defs/d18"},{"$dynamicRef":"#/$defs/d18"}],"properties":{"p":{}}},"d18":{"anyOf":[{"$dynamicRef":"#/$defs/d19"},{"$dynamicRef":"#/$defs/d19"}],"properties":{"p":{}}},"d19":{"anyOf":[{"$dynamicRef":"#/$defs/d20"},{"$dynamicRef":"#/$defs/d20"}],"properties":{"p":{}}},"d20":{"anyOf":[{"$dynamicRef":"#/$defs/d21"},{"$dynamicRef":"#/$defs/d21"}],"properties":{"p":{}}},"d21":{"anyOf":[{"$dynamicRef":"#/$defs/d22"},{"$dynamicRef":"#/$defs/d22"}],"properties":{"p":{}}},"d22":{"anyOf":[{"$dynamicRef":"#/$defs/d23"},{"$dynamicRef":"#/$defs/d23"}],"properties":{"p":{}}},"d23":{"anyOf":[{"$dynamicRef":"#/$defs/d24"},{"$dynamicRef":"#/$defs/d24"}],"properties":{"p":{}}},"d24":{"anyOf":[{"$dynamicRef":"#/$defs/d25"},{"$dynamicRef":"#/$defs/d25"}],"properties":{"p":{}}},"d25":{"anyOf":[{"$dynamicRef":"#/$defs/d26"},{"$dynamicRef":"#/$defs/d26"}],"properties":{"p":{}}},"d26":{"anyOf":[{"$dynamicRef":"#/$defs/d27"},{"$dynamicRef":"#/$defs/d27"}],"properties":{"p":{}}},"d27":{"anyOf":[{"$dynamicRef":"#/$defs/d28"},{"$dynamicRef":"#/$defs/d28"}],"properties":{"p":{}}},"d28":{"anyOf":[{"$dynamicRef":"#/$defs/d29"},{"$dynamicRef":"#/$defs/d29"}],"properties":{"p":{}}},"d29":{"anyOf":[{"$dynamicRef":"#/$defs/d30"},{"$dynamicRef":"#/$defs/d30"}],"properties":{"p":{}}},"d30":{"anyOf":[{"$dynamicRef":"#/$defs/d31"},{"$dynamicRef":"#/$defs/d31"}],"properties":{"p":{}}},"d31":{"anyOf":[{"$dynamicRef":"#/$defs/d32"},{"$dynamicRef":"#/$defs/d32"}],"properties":{"p":{}}},"d32":{"anyOf":[{"$dynamicRef":"#/$defs/d33"},{"$dynamicRef":"#/$defs/d33"}],"properties":{"p":{}}},"d33":{"anyOf":[{"$dynamicRef":"#/$defs/d34"},{"$dynamicRef":"#/$defs/d34"}],"properties":{"p":{}}},"d34":{"anyOf":[{"$dynamicRef":"#/$defs/d35"},{"$dynamicRef":"#/$defs/d35"}],"properties":{"p":{}}},"d35":{"anyOf":[{"$dynamicRef":"#/$defs/d36"},{"$dynamicRef":"#/$defs/d36"}],"properties":{"p":{}}},"d36":{"anyOf":[{"$dynamicRef":"#/$defs/d37"},{"$dynamicRef":"#/$defs/d37"}],"properties":{"p":{}}},"d37":{"anyOf":[{"$dynamicRef":"#/$defs/d38"},{"$dynamicRef":"#/$defs/d38"}],"properties":{"p":{}}},"d38":{"anyOf":[{"$dynamicRef":"#/$defs/d39"},{"$dynamicRef":"#/$defs/d39"}],"properties":{"p":{}}},"d39":{"anyOf":[{"$dynamicRef":"#/$defs/d40"},{"$dynamicRef":"#/$defs/d40"}],"properties":{"p":{}}},"d40":{"required":["p"]}},"$ref":"#/$defs/d0","unevaluatedProperties":false}"##
)]
struct DynamicTargetsUnderUnevaluatedProperties;
#[jsonschema::validator(
    schema = r##"{"$schema":"https://json-schema.org/draft/2020-12/schema","$defs":{"d0":{"anyOf":[{"$ref":"#/$defs/d1"},{"$ref":"#/$defs/d1"}],"prefixItems":[{}]},"d1":{"anyOf":[{"$ref":"#/$defs/d2"},{"$ref":"#/$defs/d2"}],"prefixItems":[{}]},"d2":{"anyOf":[{"$ref":"#/$defs/d3"},{"$ref":"#/$defs/d3"}],"prefixItems":[{}]},"d3":{"anyOf":[{"$ref":"#/$defs/d4"},{"$ref":"#/$defs/d4"}],"prefixItems":[{}]},"d4":{"anyOf":[{"$ref":"#/$defs/d5"},{"$ref":"#/$defs/d5"}],"prefixItems":[{}]},"d5":{"anyOf":[{"$ref":"#/$defs/d6"},{"$ref":"#/$defs/d6"}],"prefixItems":[{}]},"d6":{"anyOf":[{"$ref":"#/$defs/d7"},{"$ref":"#/$defs/d7"}],"prefixItems":[{}]},"d7":{"anyOf":[{"$ref":"#/$defs/d8"},{"$ref":"#/$defs/d8"}],"prefixItems":[{}]},"d8":{"anyOf":[{"$ref":"#/$defs/d9"},{"$ref":"#/$defs/d9"}],"prefixItems":[{}]},"d9":{"anyOf":[{"$ref":"#/$defs/d10"},{"$ref":"#/$defs/d10"}],"prefixItems":[{}]},"d10":{"anyOf":[{"$ref":"#/$defs/d11"},{"$ref":"#/$defs/d11"}],"prefixItems":[{}]},"d11":{"anyOf":[{"$ref":"#/$defs/d12"},{"$ref":"#/$defs/d12"}],"prefixItems":[{}]},"d12":{"anyOf":[{"$ref":"#/$defs/d13"},{"$ref":"#/$defs/d13"}],"prefixItems":[{}]},"d13":{"anyOf":[{"$ref":"#/$defs/d14"},{"$ref":"#/$defs/d14"}],"prefixItems":[{}]},"d14":{"anyOf":[{"$ref":"#/$defs/d15"},{"$ref":"#/$defs/d15"}],"prefixItems":[{}]},"d15":{"anyOf":[{"$ref":"#/$defs/d16"},{"$ref":"#/$defs/d16"}],"prefixItems":[{}]},"d16":{"anyOf":[{"$ref":"#/$defs/d17"},{"$ref":"#/$defs/d17"}],"prefixItems":[{}]},"d17":{"anyOf":[{"$ref":"#/$defs/d18"},{"$ref":"#/$defs/d18"}],"prefixItems":[{}]},"d18":{"anyOf":[{"$ref":"#/$defs/d19"},{"$ref":"#/$defs/d19"}],"prefixItems":[{}]},"d19":{"anyOf":[{"$ref":"#/$defs/d20"},{"$ref":"#/$defs/d20"}],"prefixItems":[{}]},"d20":{"anyOf":[{"$ref":"#/$defs/d21"},{"$ref":"#/$defs/d21"}],"prefixItems":[{}]},"d21":{"anyOf":[{"$ref":"#/$defs/d22"},{"$ref":"#/$defs/d22"}],"prefixItems":[{}]},"d22":{"anyOf":[{"$ref":"#/$defs/d23"},{"$ref":"#/$defs/d23"}],"prefixItems":[{}]},"d23":{"anyOf":[{"$ref":"#/$defs/d24"},{"$ref":"#/$defs/d24"}],"prefixItems":[{}]},"d24":{"anyOf":[{"$ref":"#/$defs/d25"},{"$ref":"#/$defs/d25"}],"prefixItems":[{}]},"d25":{"anyOf":[{"$ref":"#/$defs/d26"},{"$ref":"#/$defs/d26"}],"prefixItems":[{}]},"d26":{"anyOf":[{"$ref":"#/$defs/d27"},{"$ref":"#/$defs/d27"}],"prefixItems":[{}]},"d27":{"anyOf":[{"$ref":"#/$defs/d28"},{"$ref":"#/$defs/d28"}],"prefixItems":[{}]},"d28":{"anyOf":[{"$ref":"#/$defs/d29"},{"$ref":"#/$defs/d29"}],"prefixItems":[{}]},"d29":{"anyOf":[{"$ref":"#/$defs/d30"},{"$ref":"#/$defs/d30"}],"prefixItems":[{}]},"d30":{"anyOf":[{"$ref":"#/$defs/d31"},{"$ref":"#/$defs/d31"}],"prefixItems":[{}]},"d31":{"anyOf":[{"$ref":"#/$defs/d32"},{"$ref":"#/$defs/d32"}],"prefixItems":[{}]},"d32":{"anyOf":[{"$ref":"#/$defs/d33"},{"$ref":"#/$defs/d33"}],"prefixItems":[{}]},"d33":{"anyOf":[{"$ref":"#/$defs/d34"},{"$ref":"#/$defs/d34"}],"prefixItems":[{}]},"d34":{"anyOf":[{"$ref":"#/$defs/d35"},{"$ref":"#/$defs/d35"}],"prefixItems":[{}]},"d35":{"anyOf":[{"$ref":"#/$defs/d36"},{"$ref":"#/$defs/d36"}],"prefixItems":[{}]},"d36":{"anyOf":[{"$ref":"#/$defs/d37"},{"$ref":"#/$defs/d37"}],"prefixItems":[{}]},"d37":{"anyOf":[{"$ref":"#/$defs/d38"},{"$ref":"#/$defs/d38"}],"prefixItems":[{}]},"d38":{"anyOf":[{"$ref":"#/$defs/d39"},{"$ref":"#/$defs/d39"}],"prefixItems":[{}]},"d39":{"anyOf":[{"$ref":"#/$defs/d40"},{"$ref":"#/$defs/d40"}],"prefixItems":[{}]},"d40":{"minItems":1,"contains":{"type":"integer"}}},"$ref":"#/$defs/d0","unevaluatedItems":false}"##
)]
struct ContainsTargetsUnderUnevaluatedItems;

#[test_case(SharedTargetsUnderUnevaluatedProperties::is_valid, SharedTargetsUnderUnevaluatedProperties::validate, serde_json::json!({"p": 1, "q": 2}), false ; "properties_rejected")]
#[test_case(DynamicTargetsUnderUnevaluatedProperties::is_valid, DynamicTargetsUnderUnevaluatedProperties::validate, serde_json::json!({"p": 1, "q": 2}), false ; "properties_through_dynamic_reference_rejected")]
#[test_case(ContainsTargetsUnderUnevaluatedItems::is_valid, ContainsTargetsUnderUnevaluatedItems::validate, serde_json::json!([1, "s"]), false ; "items_by_contains_rejected")]
#[test_case(DynamicScopeOfSharedTarget::is_valid, DynamicScopeOfSharedTarget::validate, serde_json::json!({"q": 1}), true ; "dynamic_scope_accepted")]
#[test_case(TargetFirstReachedInsideCycle::is_valid, TargetFirstReachedInsideCycle::validate, serde_json::json!({"q": 1}), true ; "outside_cycle_accepted")]
fn test_shared_reference_targets_under_unevaluated(
    is_valid: IsValidFn,
    validate: ValidateFn,
    instance: serde_json::Value,
    expected: bool,
) {
    assert_eq!(is_valid(&instance), expected);
    assert_eq!(validate(&instance).is_ok(), expected);
}

// Every definition applies the next one twice, so each path to the last one would be walked.
#[jsonschema::validator(
    schema = r##"{"$schema":"https://json-schema.org/draft/2020-12/schema","$defs":{"d0":{"allOf":[{"$ref":"#/$defs/d1"},{"$ref":"#/$defs/d1"}]},"d1":{"allOf":[{"$ref":"#/$defs/d2"},{"$ref":"#/$defs/d2"}]},"d2":{"allOf":[{"$ref":"#/$defs/d3"},{"$ref":"#/$defs/d3"}]},"d3":{"allOf":[{"$ref":"#/$defs/d4"},{"$ref":"#/$defs/d4"}]},"d4":{"allOf":[{"$ref":"#/$defs/d5"},{"$ref":"#/$defs/d5"}]},"d5":{"allOf":[{"$ref":"#/$defs/d6"},{"$ref":"#/$defs/d6"}]},"d6":{"allOf":[{"$ref":"#/$defs/d7"},{"$ref":"#/$defs/d7"}]},"d7":{"allOf":[{"$ref":"#/$defs/d8"},{"$ref":"#/$defs/d8"}]},"d8":{"allOf":[{"$ref":"#/$defs/d9"},{"$ref":"#/$defs/d9"}]},"d9":{"allOf":[{"$ref":"#/$defs/d10"},{"$ref":"#/$defs/d10"}]},"d10":{"allOf":[{"$ref":"#/$defs/d11"},{"$ref":"#/$defs/d11"}]},"d11":{"allOf":[{"$ref":"#/$defs/d12"},{"$ref":"#/$defs/d12"}]},"d12":{"allOf":[{"$ref":"#/$defs/d13"},{"$ref":"#/$defs/d13"}]},"d13":{"allOf":[{"$ref":"#/$defs/d14"},{"$ref":"#/$defs/d14"}]},"d14":{"allOf":[{"$ref":"#/$defs/d15"},{"$ref":"#/$defs/d15"}]},"d15":{"allOf":[{"$ref":"#/$defs/d16"},{"$ref":"#/$defs/d16"}]},"d16":{"allOf":[{"$ref":"#/$defs/d17"},{"$ref":"#/$defs/d17"}]},"d17":{"allOf":[{"$ref":"#/$defs/d18"},{"$ref":"#/$defs/d18"}]},"d18":{"allOf":[{"$ref":"#/$defs/d19"},{"$ref":"#/$defs/d19"}]},"d19":{"allOf":[{"$ref":"#/$defs/d20"},{"$ref":"#/$defs/d20"}]},"d20":{"allOf":[{"$ref":"#/$defs/d21"},{"$ref":"#/$defs/d21"}]},"d21":{"allOf":[{"$ref":"#/$defs/d22"},{"$ref":"#/$defs/d22"}]},"d22":{"allOf":[{"$ref":"#/$defs/d23"},{"$ref":"#/$defs/d23"}]},"d23":{"allOf":[{"$ref":"#/$defs/d24"},{"$ref":"#/$defs/d24"}]},"d24":{"allOf":[{"$ref":"#/$defs/d25"},{"$ref":"#/$defs/d25"}]},"d25":{"allOf":[{"$ref":"#/$defs/d26"},{"$ref":"#/$defs/d26"}]},"d26":{"allOf":[{"$ref":"#/$defs/d27"},{"$ref":"#/$defs/d27"}]},"d27":{"allOf":[{"$ref":"#/$defs/d28"},{"$ref":"#/$defs/d28"}]},"d28":{"allOf":[{"$ref":"#/$defs/d29"},{"$ref":"#/$defs/d29"}]},"d29":{"allOf":[{"$ref":"#/$defs/d30"},{"$ref":"#/$defs/d30"}]},"d30":{"allOf":[{"$ref":"#/$defs/d31"},{"$ref":"#/$defs/d31"}]},"d31":{"allOf":[{"$ref":"#/$defs/d32"},{"$ref":"#/$defs/d32"}]},"d32":{"allOf":[{"$ref":"#/$defs/d33"},{"$ref":"#/$defs/d33"}]},"d33":{"allOf":[{"$ref":"#/$defs/d34"},{"$ref":"#/$defs/d34"}]},"d34":{"allOf":[{"$ref":"#/$defs/d35"},{"$ref":"#/$defs/d35"}]},"d35":{"allOf":[{"$ref":"#/$defs/d36"},{"$ref":"#/$defs/d36"}]},"d36":{"allOf":[{"$ref":"#/$defs/d37"},{"$ref":"#/$defs/d37"}]},"d37":{"allOf":[{"$ref":"#/$defs/d38"},{"$ref":"#/$defs/d38"}]},"d38":{"allOf":[{"$ref":"#/$defs/d39"},{"$ref":"#/$defs/d39"}]},"d39":{"allOf":[{"$ref":"#/$defs/d40"},{"$ref":"#/$defs/d40"}]},"d40":{"required":["p"]}},"$ref":"#/$defs/d0"}"##
)]
struct SharedTargetsInAllOf;

#[jsonschema::validator(
    schema = r##"{"$schema":"https://json-schema.org/draft/2020-12/schema","$defs":{"d0":{"allOf":[{"$ref":"#/$defs/d1"},{"$ref":"#/$defs/d1"}]},"d1":{"allOf":[{"$ref":"#/$defs/d2"},{"$ref":"#/$defs/d2"}]},"d2":{"allOf":[{"$ref":"#/$defs/d3"},{"$ref":"#/$defs/d3"}]},"d3":{"allOf":[{"$ref":"#/$defs/d4"},{"$ref":"#/$defs/d4"}]},"d4":{"allOf":[{"$ref":"#/$defs/d5"},{"$ref":"#/$defs/d5"}]},"d5":{"allOf":[{"$ref":"#/$defs/d6"},{"$ref":"#/$defs/d6"}]},"d6":{"allOf":[{"$ref":"#/$defs/d7"},{"$ref":"#/$defs/d7"}]},"d7":{"allOf":[{"$ref":"#/$defs/d8"},{"$ref":"#/$defs/d8"}]},"d8":{"allOf":[{"$ref":"#/$defs/d9"},{"$ref":"#/$defs/d9"}]},"d9":{"allOf":[{"$ref":"#/$defs/d10"},{"$ref":"#/$defs/d10"}]},"d10":{"allOf":[{"$ref":"#/$defs/d11"},{"$ref":"#/$defs/d11"}]},"d11":{"allOf":[{"$ref":"#/$defs/d12"},{"$ref":"#/$defs/d12"}]},"d12":{"const":"a"}},"propertyNames":{"$ref":"#/$defs/d0"}}"##
)]
struct SharedTargetsUnderPropertyNames;

// An error under `anyOf` or `oneOf` holds the errors of every branch, so only the answer is checked.

#[test_case(|instance| SharedTargetsUnderPropertyNames::validate(instance).is_ok(), serde_json::json!({"a": 1, "b": 2}), false ; "property_names_rejected_validate")]
fn test_shared_reference_targets_reached_twice_per_level(
    is_valid: IsValidFn,
    instance: serde_json::Value,
    expected: bool,
) {
    assert_eq!(is_valid(&instance), expected);
}

#[jsonschema::validator(
    schema = r#"{"type":"object","properties":{"a":{}},"patternProperties":{"^x_":{}},"additionalProperties":false}"#
)]
struct AdditionalPropsPatternParityValidator;

#[jsonschema::validator(
    schema = r#"{"type":"object","patternProperties":{"^x_":{}},"additionalProperties":false}"#
)]
struct AdditionalPropsPatternOnlyParityValidator;

#[test]
fn test_additional_properties_pattern_validate_parity() {
    // properties + patternProperties + additionalProperties:false
    let schema = serde_json::json!({"type":"object","properties":{"a":{}},"patternProperties":{"^x_":{}},"additionalProperties":false});
    let instance = serde_json::json!({"a":1,"bad":2,"worse":3,"x_ok":4,"y":5});
    assert_validate_parity_for(
        &schema,
        AdditionalPropsPatternParityValidator::is_valid(&instance),
        AdditionalPropsPatternParityValidator::validate(&instance),
        &instance,
    );

    // patternProperties only + additionalProperties:false (no `properties`)
    let schema = serde_json::json!({"type":"object","patternProperties":{"^x_":{}},"additionalProperties":false});
    let instance = serde_json::json!({"bad":1,"x_ok":2,"y":3});
    assert_validate_parity_for(
        &schema,
        AdditionalPropsPatternOnlyParityValidator::is_valid(&instance),
        AdditionalPropsPatternOnlyParityValidator::validate(&instance),
        &instance,
    );
}

// properties with a non-trivial value schema + additionalProperties:false (no patternProperties):
// the value error and the additionalProperties error must interleave in a single instance-order
// pass, so whichever offending key appears first is reported first.
#[jsonschema::validator(
    schema = r#"{"properties":{"m":{"type":"integer"}},"additionalProperties":false}"#
)]
struct AdditionalPropsFalseNonTrivialParityValidator;

#[test_case(serde_json::json!({"a":1,"m":"x","z":1}) ; "covered_value_between_additional")]
fn test_additional_properties_false_nontrivial_validate_parity(instance: serde_json::Value) {
    let schema =
        serde_json::json!({"properties":{"m":{"type":"integer"}},"additionalProperties":false});
    assert_validate_parity_for(
        &schema,
        AdditionalPropsFalseNonTrivialParityValidator::is_valid(&instance),
        AdditionalPropsFalseNonTrivialParityValidator::validate(&instance),
        &instance,
    );
}

// A missing-required error precedes the additionalProperties error.
#[jsonschema::validator(
    schema = r#"{"properties":{"m":{"type":"integer"}},"required":["m"],"additionalProperties":false}"#
)]
struct AdditionalPropsFalseRequiredParityValidator;

#[test_case(serde_json::json!({"z":1}) ; "missing_required_before_additional")]
fn test_additional_properties_false_required_validate_parity(instance: serde_json::Value) {
    let schema = serde_json::json!({"properties":{"m":{"type":"integer"}},"required":["m"],"additionalProperties":false});
    assert_validate_parity_for(
        &schema,
        AdditionalPropsFalseRequiredParityValidator::is_valid(&instance),
        AdditionalPropsFalseRequiredParityValidator::validate(&instance),
        &instance,
    );
}

#[jsonschema::validator(
    path = "../benchmark/data/recursive_schema.json",
    draft = referencing::Draft::Draft7
)]
struct InlineValidator;

#[test]
fn test_inline_validator_accepts_benchmark_instance() {
    let instance: serde_json::Value =
        serde_json::from_str(include_str!("../../benchmark/data/recursive_instance.json"))
            .expect("valid JSON");
    assert!(InlineValidator::is_valid(&instance));
    assert!(!InlineValidator::is_valid(&serde_json::json!(null)));
}

#[jsonschema::validator(
    path = "../benchmark/data/openapi.json",
    draft = referencing::Draft::Draft4
)]
struct OpenApiValidator;

#[test]
fn test_openapi_validator_accepts_minimal_valid_document() {
    let valid = serde_json::json!({"openapi": "3.0.0", "info": {"title": "Test", "version": "0"}, "paths": {}});
    assert!(OpenApiValidator::is_valid(&valid));
    assert!(!OpenApiValidator::is_valid(&serde_json::json!({})));
}

#[jsonschema::validator(schema = r#"{"type":"integer","enum":[1.5]}"#)]
struct IntegerTypeWithNumberEnumValidator;

#[jsonschema::validator(
    schema = r#"{"oneOf":[{"type":"object","required":["k"],"properties":{"k":{"const":"a"}}},{"type":"object","required":["k"],"properties":{"k":{"const":true}}},{"type":"object","required":["k"],"properties":{"k":{"const":"c"}}}]}"#
)]
struct OneOfMixedConstKindsValidator;

#[jsonschema::validator(schema = r#"{"type":"string","pattern":"^(a|b)$"}"#)]
struct StringAlternationPatternValidator;

#[jsonschema::validator(schema = r#"{"pattern":"^a\\b."}"#)]
struct FancyWordBoundary;

#[test]
fn generated_fancy_word_boundary() {
    assert!(FancyWordBoundary::is_valid(&serde_json::json!("a!")));
    assert!(!FancyWordBoundary::is_valid(&serde_json::json!("ab")));
}

#[jsonschema::validator(
    schema = r#"{"pattern":"^a\\B."}"#,
    pattern_options = { engine = regex }
)]
struct NonWordBoundary;

#[test_case("aβ", true)]
fn generated_word_boundary(text: &str, boundary: bool) {
    let instance = serde_json::json!(text);

    assert_eq!(NonWordBoundary::is_valid(&instance), !boundary);
}

#[jsonschema::validator(
    schema = r#"{"type":"string","pattern":"^ab+$"}"#,
    pattern_options = {
        engine = fancy_regex,
        backtrack_limit = 1_000_000,
        size_limit = 1_000_000,
        dfa_size_limit = 2_000_000,
    }
)]
struct FancyRegexPatternOptionsValidator;

#[cfg(feature = "arbitrary-precision")]
#[jsonschema::validator(schema = r#"{"type":"number","minimum":18446744073709551616}"#)]
struct ArbitraryPrecisionMinimumValidator;

#[cfg(feature = "arbitrary-precision")]
#[jsonschema::validator(schema = r#"{"type":"number","maximum":18446744073709551616}"#)]
struct ArbitraryPrecisionMaximumValidator;

#[cfg(feature = "arbitrary-precision")]
#[jsonschema::validator(schema = r#"{"type":"number","exclusiveMinimum":0.1}"#)]
struct ArbitraryPrecisionExclusiveMinimumValidator;

#[cfg(feature = "arbitrary-precision")]
#[jsonschema::validator(schema = r#"{"type":"number","exclusiveMaximum":0.1}"#)]
struct ArbitraryPrecisionExclusiveMaximumValidator;

#[cfg(feature = "arbitrary-precision")]
#[jsonschema::validator(schema = r#"{"type":"number","multipleOf":18446744073709551616}"#)]
struct ArbitraryPrecisionMultipleOfBigIntValidator;

#[cfg(feature = "arbitrary-precision")]
#[jsonschema::validator(schema = r#"{"type":"number","multipleOf":0.1}"#)]
struct ArbitraryPrecisionMultipleOfBigFracValidator;

#[cfg(feature = "arbitrary-precision")]
#[jsonschema::validator(schema = r#"{"type":"number","multipleOf":1e400}"#)]
struct ArbitraryPrecisionMultipleOfExtremeValidator;

// Strict `exclusive*` comparisons against a bound larger than u64 (the inclusive
// `minimum`/`maximum` validators above cover the non-strict comparisons).
#[cfg(feature = "arbitrary-precision")]
#[jsonschema::validator(schema = r#"{"type":"number","exclusiveMinimum":18446744073709551616}"#)]
struct ArbitraryPrecisionExclusiveMinimumBigIntValidator;

#[cfg(feature = "arbitrary-precision")]
#[jsonschema::validator(schema = r#"{"type":"number","exclusiveMaximum":18446744073709551616}"#)]
struct ArbitraryPrecisionExclusiveMaximumBigIntValidator;

// Non-strict comparisons against a fractional bound smaller than any integer.
#[cfg(feature = "arbitrary-precision")]
#[jsonschema::validator(schema = r#"{"type":"number","minimum":0.1}"#)]
struct ArbitraryPrecisionMinimumBigFracValidator;

#[cfg(feature = "arbitrary-precision")]
#[jsonschema::validator(schema = r#"{"type":"number","maximum":0.1}"#)]
struct ArbitraryPrecisionMaximumBigFracValidator;

// Exponents beyond the range f64 can represent: the generated validator must
// still agree with the runtime validator on such extreme schemas.
#[cfg(feature = "arbitrary-precision")]
#[jsonschema::validator(schema = r#"{"type":"number","exclusiveMinimum":1e-2000000}"#)]
struct ArbitraryPrecisionTinyExclusiveMinimumValidator;

#[cfg(feature = "arbitrary-precision")]
#[jsonschema::validator(schema = r#"{"type":"number","exclusiveMaximum":1e2000000}"#)]
struct ArbitraryPrecisionHugeExclusiveMaximumValidator;

#[cfg(feature = "arbitrary-precision")]
#[jsonschema::validator(schema = r#"{"type":"number","multipleOf":1e2000000}"#)]
struct ArbitraryPrecisionHugeMultipleOfValidator;

// Inclusive bounds whose exponent overflows f64: the non-strict operators must
// still agree with the runtime validator.
#[cfg(feature = "arbitrary-precision")]
#[jsonschema::validator(schema = r#"{"type":"number","minimum":1e2000000}"#)]
struct ArbitraryPrecisionHugeMinimumValidator;

#[cfg(feature = "arbitrary-precision")]
#[jsonschema::validator(schema = r#"{"type":"number","maximum":1e2000000}"#)]
struct ArbitraryPrecisionHugeMaximumValidator;

#[cfg(feature = "arbitrary-precision")]
#[jsonschema::validator(schema = r#"{"type":"number","minimum":-1e2000000}"#)]
struct ArbitraryPrecisionHugeNegativeMinimumValidator;

#[jsonschema::validator(schema = r##"{"$ref":"#"}"##)]
struct SelfRefValidator;

#[jsonschema::validator(
    schema = r##"{"$schema":"https://json-schema.org/draft/2020-12/schema","$id":"https://example.com/root.json","$ref":"tree.json","$defs":{"node":{"$dynamicAnchor":"node","$ref":"#/$defs/leaf"},"leaf":{"properties":{"v":{"type":"integer"}}}}}"##,
    resources = {
        "https://example.com/tree.json" => { schema = r##"{"$schema":"https://json-schema.org/draft/2020-12/schema","$id":"https://example.com/tree.json","$dynamicAnchor":"node","type":"object","properties":{"child":{"$dynamicRef":"#node"}},"$defs":{"leaf":{"type":"string"}}}"## },
    }
)]
struct CrossDocumentDynamicRefValidator;

#[jsonschema::validator(schema = r#"{"type":"number","multipleOf":9007199254740993}"#)]
struct WholeMultipleOfPastSafeIntegerValidator;

#[jsonschema::validator(schema = r#"{"type":"number","multipleOf":100}"#)]
struct WholeMultipleOfValidator;

#[jsonschema::validator(
    schema = r##"{"$defs":{"node":{"type":"array","items":{"$ref":"#/$defs/node"}}},"$ref":"#/$defs/node"}"##
)]
struct RecursiveNodeValidator;

#[jsonschema::validator(schema = r#"{"type":"string","minLength":0,"maxLength":0}"#)]
struct StringEmptyOnlyValidator;

#[jsonschema::validator(schema = r#"{"type":"number","minimum":5,"maximum":5}"#)]
struct NumericEqualBoundsValidator;

#[jsonschema::validator(schema = r#"{"type":"number","minimum":-3,"maximum":-3}"#)]
struct NumericEqualNegativeBoundsValidator;

#[jsonschema::validator(
    schema = r#"{"type":"object","additionalProperties":false,"patternProperties":{"^[a-z]{2,}$":{"type":"string"}},"propertyNames":{"pattern":"^[a-z]{2,}$"}}"#
)]
struct PropertyNamesCoveredByPatternValidator;

#[jsonschema::validator(schema = r#"{"type":"object","additionalProperties":false}"#)]
struct AdditionalPropertiesFalseValidator;

#[jsonschema::validator(
    schema = r#"{"type":"object","anyOf":[{"allOf":[{"properties":{"a":{}}}],"not":{"required":["z"]}}],"unevaluatedProperties":false}"#
)]
struct UnevalPropsNestedGuardValidator;

#[jsonschema::validator(
    schema = r##"{"$schema":"https://json-schema.org/draft/2019-09/schema","$recursiveAnchor":true,"type":"object","properties":{"child":{"$recursiveRef":"#"}},"unevaluatedProperties":false}"##
)]
struct RecursiveUnevaluatedPropertiesValidator;

#[jsonschema::validator(
    schema = r##"{"$schema":"https://json-schema.org/draft/2019-09/schema","$recursiveAnchor":true,"items":[{"type":"integer"}],"unevaluatedItems":{"$recursiveRef":"#"}}"##
)]
struct RecursiveUnevaluatedItemsValidator;

// `$recursiveRef` whose target lacks `$recursiveAnchor` behaves like a plain `$ref`.
#[jsonschema::validator(
    schema = r##"{"$schema":"https://json-schema.org/draft/2019-09/schema","type":"object","properties":{"a":{"type":"integer"}},"$recursiveRef":"#","unevaluatedProperties":false}"##
)]
struct NonAnchorRecursiveRefUnevalPropsValidator;

// A lexical self `$dynamicRef` (no matching `$dynamicAnchor`) as a direct sibling of the unevaluated keyword.
#[jsonschema::validator(
    schema = r##"{"$schema":"https://json-schema.org/draft/2020-12/schema","$dynamicRef":"#","prefixItems":[{"type":"integer"}],"unevaluatedItems":false}"##
)]
struct DynamicRefUnevalItemsValidator;

// `oneOf` whose branches are all boolean schemas.
#[jsonschema::validator(
    schema = r#"{"type":"object","oneOf":[true,false],"unevaluatedProperties":false}"#
)]
struct BooleanOneOfUnevalPropsValidator;

#[jsonschema::validator(
    schema = r#"{"type":"array","contains":{"type":"integer"},"minContains":2,"maxContains":3}"#,
    draft = referencing::Draft::Draft201909
)]
struct ContainsBoundsDraft201909Validator;

#[jsonschema::validator(
    schema = r#"{"type":"string","format":"ipv4"}"#,
    draft = referencing::Draft::Draft201909
)]
struct Draft201909FormatDefaultOffValidator;

#[jsonschema::validator(
    schema = r#"{"type":"string","format":"email"}"#,
    draft = referencing::Draft::Draft7,
    validate_formats = true,
    email_options = {
        required_tld = true,
        allow_domain_literal = false,
        allow_display_text = false
    }
)]
struct EmailOptionsConfiguredValidator;

#[jsonschema::validator(
    schema = r#"{"type":"string","format":"email"}"#,
    draft = referencing::Draft::Draft7,
    validate_formats = true,
    email_options = {
        required_tld = true,
        allow_domain_literal = true,
        allow_display_text = true
    }
)]
struct EmailOptionsAllowedFormsValidator;

#[jsonschema::validator(
    schema = r#"{"type":"string","format":"email"}"#,
    draft = referencing::Draft::Draft7,
    validate_formats = true,
    email_options = {
        minimum_sub_domains = 2,
    }
)]
struct EmailOptionsMinimumSubDomainsValidator;

#[jsonschema::validator(
    schema = r#"{"type":"string","format":"email"}"#,
    draft = referencing::Draft::Draft7,
    validate_formats = true,
    email_options = {
        no_minimum_sub_domains = true,
        allow_domain_literal = false,
        allow_display_text = false,
    }
)]
struct EmailOptionsNoMinimumSubDomainsValidator;

#[jsonschema::validator(
    schema = r#"{"type":"string","minLength":1,"format":"made-up"}"#,
    draft = referencing::Draft::Draft7,
    validate_formats = true,
    ignore_unknown_formats = true
)]
struct UnknownFormatIgnoredWithSiblingValidator;

#[jsonschema::validator(
    schema = r#"{"if":{"const":1},"then":false}"#,
    draft = referencing::Draft::Draft4
)]
struct Draft4IfThenIgnoredValidator;

#[jsonschema::validator(
    schema = r#"{"propertyNames":{"pattern":"^x"}}"#,
    draft = referencing::Draft::Draft4
)]
struct Draft4PropertyNamesIgnoredValidator;

#[jsonschema::validator(
    schema = r#"{"contains":{"type":"integer"}}"#,
    draft = referencing::Draft::Draft4
)]
struct Draft4ContainsIgnoredValidator;

#[jsonschema::validator(
    schema = r##"{"$id":"https://ex/root","$schema":"https://json-schema.org/draft/2019-09/schema","$recursiveAnchor":true,"properties":{"value":{"type":"integer"}},"allOf":[{"$ref":"https://ex/sub"}],"$defs":{"sub":{"$id":"https://ex/sub","$recursiveAnchor":true,"properties":{"child":{"$ref":"#/$defs/wrapper"}},"$defs":{"wrapper":{"$recursiveRef":"#"}}}}}"##,
    draft = referencing::Draft::Draft201909
)]
struct RecursiveRefCrossResourceValidator;

#[jsonschema::validator(schema = r#"{"type":"integer","minimum":0}"#)]
struct IntegerMinimumValidator;

#[jsonschema::validator(schema = r#"{"type":["integer","string"],"maximum":0}"#)]
struct IntegerOrStringMaximumValidator;

#[jsonschema::validator(schema = r#"{"type":["integer","boolean"],"minItems":1}"#)]
struct IntegerOrBooleanMinItemsValidator;

#[jsonschema::validator(schema = r#"{"type":["integer","string"],"properties":{"a":true}}"#)]
struct IntegerOrStringPropertiesValidator;

#[jsonschema::validator(
    schema = r#"{"oneOf":[{"type":"object","required":["tag"],"properties":{"tag":{"const":1},"a":{"type":"string"}}},{"type":"object","required":["tag"],"properties":{"tag":{"const":2},"a":{"type":"integer"}}}]}"#
)]
struct OneOfIntDiscriminatorValidator;

#[jsonschema::validator(
    schema = r#"{"$schema":"json-schema:///meta/no-validation","type":"string","minLength":2,"enum":["ab"]}"#,
    draft = referencing::Draft::Draft202012,
    resources = {
        "json-schema:///meta/no-validation" => { schema = r#"{"$id":"json-schema:///meta/no-validation","$schema":"https://json-schema.org/draft/2020-12/schema","$vocabulary":{"https://json-schema.org/draft/2020-12/vocab/core":true,"https://json-schema.org/draft/2020-12/vocab/applicator":true,"https://json-schema.org/draft/2020-12/vocab/validation":false,"https://json-schema.org/draft/2020-12/vocab/unevaluated":true,"https://json-schema.org/draft/2020-12/vocab/format-annotation":true}}"# },
    }
)]
struct NoValidationVocabularyValidator;

#[jsonschema::validator(
    schema = r#"{"$schema":"json-schema:///meta/no-applicator","type":"object","properties":{"a":{"type":"string"}},"additionalProperties":false,"allOf":[{"required":["a"]}]}"#,
    draft = referencing::Draft::Draft202012,
    resources = {
        "json-schema:///meta/no-applicator" => { schema = r#"{"$id":"json-schema:///meta/no-applicator","$schema":"https://json-schema.org/draft/2020-12/schema","$vocabulary":{"https://json-schema.org/draft/2020-12/vocab/core":true,"https://json-schema.org/draft/2020-12/vocab/applicator":false,"https://json-schema.org/draft/2020-12/vocab/validation":true,"https://json-schema.org/draft/2020-12/vocab/unevaluated":true,"https://json-schema.org/draft/2020-12/vocab/format-annotation":true}}"# },
    }
)]
struct NoApplicatorVocabularyValidator;

#[jsonschema::validator(
    schema = r#"{"$schema":"json-schema:///meta/no-unevaluated","type":"object","properties":{"a":{"type":"string"}},"unevaluatedProperties":false}"#,
    draft = referencing::Draft::Draft202012,
    resources = {
        "json-schema:///meta/no-unevaluated" => { schema = r#"{"$id":"json-schema:///meta/no-unevaluated","$schema":"https://json-schema.org/draft/2020-12/schema","$vocabulary":{"https://json-schema.org/draft/2020-12/vocab/core":true,"https://json-schema.org/draft/2020-12/vocab/applicator":true,"https://json-schema.org/draft/2020-12/vocab/validation":true,"https://json-schema.org/draft/2020-12/vocab/unevaluated":false,"https://json-schema.org/draft/2020-12/vocab/format-annotation":true}}"# },
    }
)]
struct NoUnevaluatedVocabularyValidator;

#[jsonschema::validator(
    schema = r#"{"$schema":"json-schema:///meta/no-unevaluated","type":"array","prefixItems":[{"type":"string"}],"unevaluatedItems":false}"#,
    draft = referencing::Draft::Draft202012,
    resources = {
        "json-schema:///meta/no-unevaluated" => { schema = r#"{"$id":"json-schema:///meta/no-unevaluated","$schema":"https://json-schema.org/draft/2020-12/schema","$vocabulary":{"https://json-schema.org/draft/2020-12/vocab/core":true,"https://json-schema.org/draft/2020-12/vocab/applicator":true,"https://json-schema.org/draft/2020-12/vocab/validation":true,"https://json-schema.org/draft/2020-12/vocab/unevaluated":false,"https://json-schema.org/draft/2020-12/vocab/format-annotation":true}}"# },
    }
)]
struct NoUnevaluatedArrayVocabularyValidator;

#[jsonschema::validator(
    schema = r#"{"$schema":"json-schema:///meta/draft2019-format","type":"string","format":"date-time"}"#,
    draft = referencing::Draft::Draft201909,
    resources = {
        "json-schema:///meta/draft2019-format" => { schema = r#"{"$id":"json-schema:///meta/draft2019-format","$schema":"https://json-schema.org/draft/2019-09/schema","$vocabulary":{"https://json-schema.org/draft/2019-09/vocab/core":true,"https://json-schema.org/draft/2019-09/vocab/validation":true,"https://json-schema.org/draft/2019-09/vocab/format":true}}"# },
    }
)]
struct Draft201909FormatVocabularyValidator;

#[jsonschema::validator(
    schema = r#"{"$schema":"json-schema:///meta/custom-vocab","type":"string"}"#,
    draft = referencing::Draft::Draft202012,
    vocabularies = ["https://example.com/vocab/made-up"],
    resources = {
        "json-schema:///meta/custom-vocab" => { schema = r#"{"$id":"json-schema:///meta/custom-vocab","$schema":"https://json-schema.org/draft/2020-12/schema","$vocabulary":{"https://json-schema.org/draft/2020-12/vocab/core":true,"https://json-schema.org/draft/2020-12/vocab/validation":true,"https://example.com/vocab/made-up":true}}"# },
    }
)]
struct DeclaredVocabularyValidator;

// A required property whose `const` kinds disagree across `oneOf` branches.

#[test_case(serde_json::json!({"k": "x"}), false ; "unmatched_string")]
fn test_one_of_mixed_const_kinds_discriminator(instance: serde_json::Value, valid: bool) {
    assert_eq!(OneOfMixedConstKindsValidator::is_valid(&instance), valid);
}

#[test]
fn test_integer_type_is_not_redundant_with_number_enum() {
    assert!(!IntegerTypeWithNumberEnumValidator::is_valid(
        &serde_json::json!(1.5)
    ));
}

#[test]
fn test_string_pattern_alternation_validator_compiles_and_validates() {
    assert!(StringAlternationPatternValidator::is_valid(
        &serde_json::json!("a")
    ));
    assert!(StringAlternationPatternValidator::is_valid(
        &serde_json::json!("b")
    ));
    assert!(!StringAlternationPatternValidator::is_valid(
        &serde_json::json!("c")
    ));
}

#[test_case(serde_json::json!("a"), false ; "non_empty_rejected")]
fn test_string_empty_only_match_runtime(instance: serde_json::Value, expected: bool) {
    let schema = serde_json::json!({"type":"string","minLength":0,"maxLength":0});
    let runtime = jsonschema::validator_for(&schema).expect("valid schema");
    assert_eq!(runtime.is_valid(&instance), expected);
    assert_eq!(StringEmptyOnlyValidator::is_valid(&instance), expected);
}

#[test_case(serde_json::json!(4) ; "below_reports_minimum")]
#[test_case(serde_json::json!(5) ; "equal_is_valid")]
#[test_case(serde_json::json!(5.5) ; "float_instance_skipped")]
fn test_numeric_equal_bounds_match_runtime(instance: serde_json::Value) {
    let schema = serde_json::json!({"type":"number","minimum":5,"maximum":5});
    assert_validate_parity_for(
        &schema,
        NumericEqualBoundsValidator::is_valid(&instance),
        NumericEqualBoundsValidator::validate(&instance),
        &instance,
    );
}

#[test_case(serde_json::json!(-4) ; "below_reports_minimum")]
fn test_numeric_equal_negative_bounds_match_runtime(instance: serde_json::Value) {
    let schema = serde_json::json!({"type":"number","minimum":-3,"maximum":-3});
    assert_validate_parity_for(
        &schema,
        NumericEqualNegativeBoundsValidator::is_valid(&instance),
        NumericEqualNegativeBoundsValidator::validate(&instance),
        &instance,
    );
}

#[cfg(feature = "arbitrary-precision")]
#[test_case(false ; "huge_negative_reports_minimum")]
fn test_numeric_equal_bounds_arbitrary_precision(positive: bool) {
    let sign = if positive { "" } else { "-" };
    let raw = format!("{sign}{}.5", "9".repeat(320));
    let instance: serde_json::Value = serde_json::from_str(&raw).expect("valid number");
    let schema = serde_json::json!({"type":"number","minimum":5,"maximum":5});
    assert_validate_parity_for(
        &schema,
        NumericEqualBoundsValidator::is_valid(&instance),
        NumericEqualBoundsValidator::validate(&instance),
        &instance,
    );
}

#[test_case(serde_json::json!({"abc": "x"}) ; "all_keys_covered_valid")]
fn test_property_names_covered_by_pattern_match_runtime(instance: serde_json::Value) {
    let schema = serde_json::json!({"type":"object","additionalProperties":false,"patternProperties":{"^[a-z]{2,}$":{"type":"string"}},"propertyNames":{"pattern":"^[a-z]{2,}$"}});
    assert_validate_parity_for(
        &schema,
        PropertyNamesCoveredByPatternValidator::is_valid(&instance),
        PropertyNamesCoveredByPatternValidator::validate(&instance),
        &instance,
    );
}

#[test_case(serde_json::json!({}) ; "empty_object")]
#[test_case(serde_json::json!({"a": 1, "c": 2}) ; "two_properties")]
fn test_additional_properties_false_errors_match_runtime(instance: serde_json::Value) {
    let schema = serde_json::json!({"type":"object","additionalProperties":false});
    let runtime = jsonschema::validator_for(&schema).expect("valid schema");
    assert_validate_parity(
        AdditionalPropertiesFalseValidator::is_valid(&instance),
        AdditionalPropertiesFalseValidator::validate(&instance),
        &runtime,
        &instance,
    );
    assert_iter_errors_parity(
        AdditionalPropertiesFalseValidator::iter_errors(&instance),
        &runtime,
        &instance,
    );
}

#[test_case(serde_json::json!({"child": {}}) ; "evaluated_child")]
fn test_recursive_unevaluated_properties_match_runtime(instance: serde_json::Value) {
    let schema = serde_json::json!({"$schema":"https://json-schema.org/draft/2019-09/schema","$recursiveAnchor":true,"type":"object","properties":{"child":{"$recursiveRef":"#"}},"unevaluatedProperties":false});
    assert_is_valid_parity(
        &schema,
        RecursiveUnevaluatedPropertiesValidator::is_valid(&instance),
        &instance,
    );
}

#[test]
fn test_recursive_unevaluated_properties_validate_parity() {
    let schema = serde_json::json!({"$schema":"https://json-schema.org/draft/2019-09/schema","$recursiveAnchor":true,"type":"object","properties":{"child":{"$recursiveRef":"#"}},"unevaluatedProperties":false});
    let instance = serde_json::json!({"other": 1});
    assert_validate_parity_for(
        &schema,
        RecursiveUnevaluatedPropertiesValidator::is_valid(&instance),
        RecursiveUnevaluatedPropertiesValidator::validate(&instance),
        &instance,
    );
}

#[test_case(serde_json::json!({"child": {"value": "bad"}}), false ; "cross_resource_recurses_to_root_reject")]
fn test_recursive_ref_cross_resource_match_runtime(instance: serde_json::Value, expected: bool) {
    let schema = serde_json::json!({"$id":"https://ex/root","$schema":"https://json-schema.org/draft/2019-09/schema","$recursiveAnchor":true,"properties":{"value":{"type":"integer"}},"allOf":[{"$ref":"https://ex/sub"}],"$defs":{"sub":{"$id":"https://ex/sub","$recursiveAnchor":true,"properties":{"child":{"$ref":"#/$defs/wrapper"}},"$defs":{"wrapper":{"$recursiveRef":"#"}}}}});
    let runtime = jsonschema::validator_for(&schema).expect("valid schema");
    assert_eq!(
        runtime.is_valid(&instance),
        expected,
        "runtime oracle for {instance}"
    );
    assert_eq!(
        RecursiveRefCrossResourceValidator::is_valid(&instance),
        expected,
        "codegen/runtime mismatch for {instance}"
    );
}

const RECURSIVE_ANCHOR_IN_BRANCH_BESIDE_UNEVALUATED_ITEMS: &str = r##"{"$schema":"https://json-schema.org/draft/2019-09/schema","$recursiveAnchor":true,"allOf":[{"$id":"https://example.com/n","$recursiveAnchor":true,"anyOf":[{"type":"array"}]}],"unevaluatedItems":{"$recursiveRef":"#"}}"##;

#[jsonschema::validator(
    schema = r##"{"$schema":"https://json-schema.org/draft/2019-09/schema","$recursiveAnchor":true,"allOf":[{"$id":"https://example.com/n","$recursiveAnchor":true,"anyOf":[{"type":"array"}]}],"unevaluatedItems":{"$recursiveRef":"#"}}"##
)]
struct RecursiveAnchorInBranchBesideUnevaluatedItems;

#[test_case(serde_json::json!({"x": 1}), false ; "not an array")]
#[test_case(serde_json::json!([[]]), true ; "array in array")]
fn test_recursive_anchor_in_branch_beside_unevaluated_items(
    instance: serde_json::Value,
    expected: bool,
) {
    let schema = serde_json::from_str(RECURSIVE_ANCHOR_IN_BRANCH_BESIDE_UNEVALUATED_ITEMS)
        .expect("valid JSON");
    let runtime = jsonschema::validator_for(&schema).expect("valid schema");
    assert_eq!(runtime.is_valid(&instance), expected);
    assert_validate_parity(
        RecursiveAnchorInBranchBesideUnevaluatedItems::is_valid(&instance),
        RecursiveAnchorInBranchBesideUnevaluatedItems::validate(&instance),
        &runtime,
        &instance,
    );
    assert_iter_errors_parity(
        RecursiveAnchorInBranchBesideUnevaluatedItems::iter_errors(&instance),
        &runtime,
        &instance,
    );
    assert_eq!(
        evaluation_outputs(&RecursiveAnchorInBranchBesideUnevaluatedItems::evaluate(
            &instance
        )),
        evaluation_outputs(&runtime.evaluate(&instance)),
    );
}

#[test_case(serde_json::json!([5, "x"]) ; "unevaluated_non_array")]
fn test_recursive_unevaluated_items_match_runtime(instance: serde_json::Value) {
    let schema = serde_json::json!({"$schema":"https://json-schema.org/draft/2019-09/schema","$recursiveAnchor":true,"items":[{"type":"integer"}],"unevaluatedItems":{"$recursiveRef":"#"}});
    assert_is_valid_parity(
        &schema,
        RecursiveUnevaluatedItemsValidator::is_valid(&instance),
        &instance,
    );
}

#[test]
fn test_recursive_unevaluated_items_validate_parity() {
    let schema = serde_json::json!({"$schema":"https://json-schema.org/draft/2019-09/schema","$recursiveAnchor":true,"items":[{"type":"integer"}],"unevaluatedItems":{"$recursiveRef":"#"}});
    let instance = serde_json::json!([5, ["x"]]);
    assert_validate_parity_for(
        &schema,
        RecursiveUnevaluatedItemsValidator::is_valid(&instance),
        RecursiveUnevaluatedItemsValidator::validate(&instance),
        &instance,
    );
    assert!(RecursiveUnevaluatedItemsValidator::validate(&instance).is_err());
}

#[test_case(serde_json::json!({"a": 1}) ; "evaluated_property")]
#[test_case(serde_json::json!({"a": 1, "other": 2}) ; "unevaluated_property")]
fn test_non_anchor_recursive_ref_uneval_props(instance: serde_json::Value) {
    let schema = serde_json::json!({"$schema":"https://json-schema.org/draft/2019-09/schema","type":"object","properties":{"a":{"type":"integer"}},"$recursiveRef":"#","unevaluatedProperties":false});
    assert_is_valid_parity(
        &schema,
        NonAnchorRecursiveRefUnevalPropsValidator::is_valid(&instance),
        &instance,
    );
}

#[test_case(serde_json::json!([1, 2]) ; "unevaluated_item")]
fn test_dynamic_ref_uneval_items(instance: serde_json::Value) {
    let schema = serde_json::json!({"$schema":"https://json-schema.org/draft/2020-12/schema","$dynamicRef":"#","prefixItems":[{"type":"integer"}],"unevaluatedItems":false});
    assert_is_valid_parity(
        &schema,
        DynamicRefUnevalItemsValidator::is_valid(&instance),
        &instance,
    );
}

#[test_case(serde_json::json!({}) ; "empty_matches_true_branch")]
fn test_boolean_one_of_uneval_props(instance: serde_json::Value) {
    let schema =
        serde_json::json!({"type":"object","oneOf":[true,false],"unevaluatedProperties":false});
    assert_is_valid_parity(
        &schema,
        BooleanOneOfUnevalPropsValidator::is_valid(&instance),
        &instance,
    );
}

macro_rules! uneval_differential {
    ($name:ident, $validator:ty, $schema:literal, [$($inst:expr),+ $(,)?]) => {
        #[test]
        fn $name() {
            let schema: serde_json::Value =
                serde_json::from_str($schema).expect("valid schema json");
            let runtime = jsonschema::validator_for(&schema).expect("valid schema");
            for inst in [$($inst),+] {
                assert_eq!(
                    <$validator>::is_valid(&inst),
                    runtime.is_valid(&inst),
                    "codegen/runtime mismatch for {inst} under {schema}"
                );
            }
        }
    };
}
uneval_differential!(
    test_uneval_props_nested_guard,
    UnevalPropsNestedGuardValidator,
    r#"{"type":"object","anyOf":[{"allOf":[{"properties":{"a":{}}}],"not":{"required":["z"]}}],"unevaluatedProperties":false}"#,
    [
        serde_json::json!({"a":1}),
        serde_json::json!({"z":1}),
        serde_json::json!({"a":1,"b":2})
    ]
);
#[jsonschema::validator(
    schema = r##"{"$ref":"#/$defs/integers","unevaluatedItems":false,"$defs":{"integers":{"unevaluatedItems":{"type":"integer"}}}}"##
)]
struct UnevalItemsRefToUnevalItemsValidator;

uneval_differential!(
    test_uneval_items_ref_to_uneval_items,
    UnevalItemsRefToUnevalItemsValidator,
    r##"{"$ref":"#/$defs/integers","unevaluatedItems":false,"$defs":{"integers":{"unevaluatedItems":{"type":"integer"}}}}"##,
    [
        serde_json::json!([1, 2]),
        serde_json::json!([1, "s"]),
        serde_json::json!([])
    ]
);

#[jsonschema::validator(
    schema = r##"{"$schema":"https://json-schema.org/draft/2020-12/schema","$id":"https://example.com/tree","$dynamicAnchor":"node","properties":{"child":{"$dynamicRef":"#node"},"metadata":{"$ref":"#/$defs/anything"},"removed":{"$ref":"#/$defs/nothing"}},"unevaluatedProperties":false,"$defs":{"anything":true,"nothing":false}}"##
)]
struct DynamicTreeWithBooleanDefinitionsValidator;

#[test_case(serde_json::json!({"child": {"removed": 1}}), false ; "false_definition")]
fn test_boolean_definitions_beside_dynamic_ref(instance: serde_json::Value, expected: bool) {
    assert_eq!(
        DynamicTreeWithBooleanDefinitionsValidator::is_valid(&instance),
        expected
    );
    assert_eq!(
        DynamicTreeWithBooleanDefinitionsValidator::validate(&instance).is_ok(),
        expected
    );
    assert_eq!(
        DynamicTreeWithBooleanDefinitionsValidator::iter_errors(&instance)
            .next()
            .is_none(),
        expected
    );
}

#[test_case(serde_json::json!("a"), false ; "fancy_engine_rejects_non_match")]
fn test_pattern_options_fancy_engine(instance: serde_json::Value, expected: bool) {
    assert_eq!(
        FancyRegexPatternOptionsValidator::is_valid(&instance),
        expected
    );
}

#[cfg(feature = "arbitrary-precision")]
#[jsonschema::validator(schema = r#"{"minimum":9007199254740993.0}"#)]
struct ArbitraryPrecisionMinimumWithFractionPastSafeIntegerValidator;

#[cfg(feature = "arbitrary-precision")]
#[jsonschema::validator(schema = r#"{"minimum":9007199254740993,"maximum":9007199254740993}"#)]
struct ArbitraryPrecisionEqualBoundsPastSafeIntegerValidator;

#[cfg(feature = "arbitrary-precision")]
#[jsonschema::validator(schema = r#"{"minimum":9223372036854775809}"#)]
struct ArbitraryPrecisionMinimumPastSignedIntegerValidator;

// Past 2^53 an instance and a limit that differ can round to the same `f64`.
#[cfg(feature = "arbitrary-precision")]
#[test_case(r#"{"minimum":9007199254740993.0}"#, ArbitraryPrecisionMinimumWithFractionPastSafeIntegerValidator::is_valid, "9007199254740992.5", false ; "minimum_with_fraction_vs_instance_below")]
#[test_case(r#"{"minimum":9007199254740993,"maximum":9007199254740993}"#, ArbitraryPrecisionEqualBoundsPastSafeIntegerValidator::is_valid, "9007199254740993.0", true ; "equal_bounds_vs_equal_instance_with_fraction")]
#[test_case(r#"{"minimum":9007199254740993,"maximum":9007199254740993}"#, ArbitraryPrecisionEqualBoundsPastSafeIntegerValidator::is_valid, "9007199254740992.0", false ; "equal_bounds_vs_instance_below")]
#[test_case(r#"{"minimum":9223372036854775809}"#, ArbitraryPrecisionMinimumPastSignedIntegerValidator::is_valid, &format!("9223372036854775809.{}", "0".repeat(10_001)), true ; "minimum_past_i64_vs_equal_instance_with_long_fraction")]
fn test_arbitrary_precision_bounds_past_safe_integer(
    schema_json: &str,
    is_valid: fn(&serde_json::Value) -> bool,
    instance_json: &str,
    expected: bool,
) {
    let schema: serde_json::Value = serde_json::from_str(schema_json).expect("valid schema json");
    let instance: serde_json::Value =
        serde_json::from_str(instance_json).expect("valid instance json");
    assert_eq!(runtime_valid(&schema, &instance), expected, "runtime");
    assert_eq!(is_valid(&instance), expected, "generated");
}

#[cfg(feature = "arbitrary-precision")]
#[jsonschema::validator(schema = r#"{"type":"integer"}"#)]
struct ArbitraryPrecisionIntegerTypeValidator;

#[cfg(feature = "arbitrary-precision")]
#[test_case(r#"{"type":"number","maximum":18446744073709551616}"#, "18446744073709551617"; "maximum_bigint_above")]
#[test_case(r#"{"type":"number","exclusiveMaximum":0.1}"#, "0.1"; "exclusive_maximum_bigfrac_boundary")]
#[test_case(r#"{"type":"number","multipleOf":1e400}"#, "2e400"; "multiple_of_extreme_ignored")]
// A bound larger than u64 compared against instances written as a small integer,
// a negative integer, and a fraction.
#[test_case(r#"{"type":"number","minimum":18446744073709551616}"#, "5"; "minimum_bigint_vs_small_u64")]
#[test_case(r#"{"type":"number","minimum":18446744073709551616}"#, "-5"; "minimum_bigint_vs_negative_i64")]
#[test_case(r#"{"type":"number","minimum":18446744073709551616}"#, "0.5"; "minimum_bigint_vs_fractional_f64")]
// A fractional bound compared against non-fractional instances: a small integer,
// a negative integer, and an integer larger than u64.
#[test_case(r#"{"type":"number","exclusiveMinimum":0.1}"#, "5"; "exclusive_minimum_bigfrac_vs_small_u64")]
#[test_case(r#"{"type":"number","exclusiveMinimum":0.1}"#, "-5"; "exclusive_minimum_bigfrac_vs_negative_i64")]
#[test_case(r#"{"type":"number","exclusiveMinimum":0.1}"#, "1e20"; "exclusive_minimum_bigfrac_vs_big_integer")]
#[test_case(r#"{"type":"number","exclusiveMaximum":0.1}"#, "1e400"; "exclusive_maximum_bigfrac_vs_past_range_integer")]
#[test_case(r#"{"type":"number","exclusiveMinimum":0.1}"#, "-1e400"; "exclusive_minimum_bigfrac_vs_past_range_integer")]
// Strict comparisons against a bound larger than u64, across instance shapes.
#[test_case(r#"{"type":"number","exclusiveMinimum":18446744073709551616}"#, "36893488147419103232"; "exclusive_minimum_bigint_vs_bigint")]
#[test_case(r#"{"type":"number","exclusiveMinimum":18446744073709551616}"#, "18446744073709551616"; "exclusive_minimum_bigint_boundary")]
#[test_case(r#"{"type":"number","exclusiveMinimum":18446744073709551616}"#, "-5"; "exclusive_minimum_bigint_vs_negative_i64")]
#[test_case(r#"{"type":"number","minimum":0.1}"#, "-5"; "minimum_bigfrac_vs_negative_i64")]
#[test_case(r#"{"type":"number","minimum":0.1}"#, "1e20"; "minimum_bigfrac_vs_big_integer")]
// Bounds and a divisor whose exponents overflow or underflow f64.
#[test_case(r#"{"type":"number","exclusiveMinimum":1e-2000000}"#, "1"; "tiny_exclusive_minimum_vs_one")]
#[test_case(r#"{"type":"number","exclusiveMinimum":1e-2000000}"#, "0"; "tiny_exclusive_minimum_vs_zero")]
#[test_case(r#"{"type":"number","exclusiveMaximum":1e2000000}"#, "1e400"; "huge_exclusive_maximum_vs_big")]
#[test_case(r#"{"type":"number","multipleOf":1e2000000}"#, "1"; "huge_multiple_of_vs_one")]
#[test_case(r#"{"type":"number","multipleOf":1e2000000}"#, "0"; "huge_multiple_of_vs_zero")]
#[test_case(r#"{"type":"number","minimum":1e2000000}"#, "1e400"; "huge_minimum_vs_big")]
// A bound larger than u64 compared against an instance whose exponent overflows f64.
#[test_case(r#"{"type":"number","minimum":18446744073709551616}"#, "1e2000000"; "minimum_bigint_vs_huge_scientific")]
// Constraints checked against an instance whose exponent overflows f64.
#[test_case(r#"{"type":"number","minimum":0.1}"#, "1e2000000"; "minimum_bigfrac_vs_huge_scientific")]
#[test_case(r#"{"type":"number","multipleOf":18446744073709551616}"#, "1e2000000"; "multiple_of_bigint_vs_huge_scientific")]
fn test_arbitrary_precision_codegen_matches_runtime(schema_json: &str, instance_json: &str) {
    let schema: serde_json::Value = serde_json::from_str(schema_json).expect("valid schema json");
    let instance: serde_json::Value =
        serde_json::from_str(instance_json).expect("valid instance json");
    let runtime = runtime_valid(&schema, &instance);

    let generated = match schema_json {
        r#"{"type":"number","minimum":18446744073709551616}"# => {
            ArbitraryPrecisionMinimumValidator::is_valid(&instance)
        }
        r#"{"type":"number","maximum":18446744073709551616}"# => {
            ArbitraryPrecisionMaximumValidator::is_valid(&instance)
        }
        r#"{"type":"number","exclusiveMinimum":0.1}"# => {
            ArbitraryPrecisionExclusiveMinimumValidator::is_valid(&instance)
        }
        r#"{"type":"number","exclusiveMaximum":0.1}"# => {
            ArbitraryPrecisionExclusiveMaximumValidator::is_valid(&instance)
        }
        r#"{"type":"number","multipleOf":18446744073709551616}"# => {
            ArbitraryPrecisionMultipleOfBigIntValidator::is_valid(&instance)
        }
        r#"{"type":"number","multipleOf":0.1}"# => {
            ArbitraryPrecisionMultipleOfBigFracValidator::is_valid(&instance)
        }
        r#"{"type":"number","multipleOf":1e400}"# => {
            ArbitraryPrecisionMultipleOfExtremeValidator::is_valid(&instance)
        }
        r#"{"type":"number","exclusiveMinimum":18446744073709551616}"# => {
            ArbitraryPrecisionExclusiveMinimumBigIntValidator::is_valid(&instance)
        }
        r#"{"type":"number","exclusiveMaximum":18446744073709551616}"# => {
            ArbitraryPrecisionExclusiveMaximumBigIntValidator::is_valid(&instance)
        }
        r#"{"type":"number","minimum":0.1}"# => {
            ArbitraryPrecisionMinimumBigFracValidator::is_valid(&instance)
        }
        r#"{"type":"number","maximum":0.1}"# => {
            ArbitraryPrecisionMaximumBigFracValidator::is_valid(&instance)
        }
        r#"{"type":"number","exclusiveMinimum":1e-2000000}"# => {
            ArbitraryPrecisionTinyExclusiveMinimumValidator::is_valid(&instance)
        }
        r#"{"type":"number","exclusiveMaximum":1e2000000}"# => {
            ArbitraryPrecisionHugeExclusiveMaximumValidator::is_valid(&instance)
        }
        r#"{"type":"number","multipleOf":1e2000000}"# => {
            ArbitraryPrecisionHugeMultipleOfValidator::is_valid(&instance)
        }
        r#"{"type":"number","minimum":1e2000000}"# => {
            ArbitraryPrecisionHugeMinimumValidator::is_valid(&instance)
        }
        r#"{"type":"number","maximum":1e2000000}"# => {
            ArbitraryPrecisionHugeMaximumValidator::is_valid(&instance)
        }
        r#"{"type":"number","minimum":-1e2000000}"# => {
            ArbitraryPrecisionHugeNegativeMinimumValidator::is_valid(&instance)
        }
        _ => unreachable!("unknown schema in test matrix"),
    };

    assert_eq!(
        generated, runtime,
        "codegen/runtime mismatch for schema={schema_json}, instance={instance_json}"
    );
}

#[cfg(feature = "arbitrary-precision")]
#[jsonschema::validator(schema = r#"{"multipleOf":1e-2000000}"#)]
struct ArbitraryPrecisionTinyMultipleOfValidator;

// Numbers with more digits than exact arithmetic materialises.
#[cfg(feature = "arbitrary-precision")]
#[test_case(ArbitraryPrecisionIntegerTypeValidator::is_valid, "1e-2000000", false)]
#[test_case(
    ArbitraryPrecisionTinyMultipleOfValidator::is_valid,
    "1e-2000001",
    false
)]
fn test_arbitrary_precision_codegen_past_digit_budget(
    is_valid: fn(&serde_json::Value) -> bool,
    instance: &str,
    expected: bool,
) {
    let instance: serde_json::Value = serde_json::from_str(instance).expect("valid instance json");
    assert_eq!(is_valid(&instance), expected);
}

#[cfg(feature = "arbitrary-precision")]
#[test_case(
    r#"{"type":"number","minimum":18446744073709551616}"#,
    ArbitraryPrecisionMinimumValidator::is_valid;
    "minimum_bigint_vs_huge_non_integer_decimal"
)]
#[test_case(
    r#"{"type":"number","maximum":18446744073709551616}"#,
    ArbitraryPrecisionMaximumValidator::is_valid;
    "maximum_bigint_vs_huge_non_integer_decimal"
)]
#[test_case(
    r#"{"type":"number","exclusiveMinimum":18446744073709551616}"#,
    ArbitraryPrecisionExclusiveMinimumBigIntValidator::is_valid;
    "exclusive_minimum_bigint_vs_huge_non_integer_decimal"
)]
#[test_case(
    r#"{"type":"number","exclusiveMaximum":18446744073709551616}"#,
    ArbitraryPrecisionExclusiveMaximumBigIntValidator::is_valid;
    "exclusive_maximum_bigint_vs_huge_non_integer_decimal"
)]
fn test_bigint_bound_vs_huge_non_integer_decimal(
    schema_json: &str,
    generated: fn(&serde_json::Value) -> bool,
) {
    let instance_json = format!("{}.5", "9".repeat(320));
    let instance: serde_json::Value =
        serde_json::from_str(&instance_json).expect("valid instance json");
    let schema: serde_json::Value = serde_json::from_str(schema_json).expect("valid schema json");
    assert_eq!(generated(&instance), runtime_valid(&schema, &instance));
}

#[test]
fn test_self_ref_schema_does_not_emit_runtime_self_calls() {
    assert!(SelfRefValidator::is_valid(&serde_json::json!({"a": 1})));
    assert!(SelfRefValidator::is_valid(&serde_json::json!(null)));
}

// The branch's second hop resolves inside `other`, whose `a` accepts another `kind`.
#[jsonschema::validator(
    schema = r##"{"$defs": {"a": {"required": ["kind"], "properties": {"kind": {"const": "x"}}}, "other": {"$id": "http://example.com/other", "$defs": {"hop": {"$ref": "#/$defs/a"}, "a": {"required": ["kind"], "properties": {"kind": {"const": "y"}}}}}}, "oneOf": [{"$ref": "http://example.com/other#/$defs/hop"}, {"required": ["kind"], "properties": {"kind": {"const": "z"}}}]}"##
)]
struct OneOfDiscriminatorThroughReferenceChain;

#[test_case(serde_json::json!({"kind": "y"}) ; "resource_definition")]
fn test_one_of_discriminator_through_reference_chain_into_another_resource(
    instance: serde_json::Value,
) {
    let schema = serde_json::json!({"$defs": {"a": {"required": ["kind"], "properties": {"kind": {"const": "x"}}}, "other": {"$id": "http://example.com/other", "$defs": {"hop": {"$ref": "#/$defs/a"}, "a": {"required": ["kind"], "properties": {"kind": {"const": "y"}}}}}}, "oneOf": [{"$ref": "http://example.com/other#/$defs/hop"}, {"required": ["kind"], "properties": {"kind": {"const": "z"}}}]});
    assert_is_valid_parity(
        &schema,
        OneOfDiscriminatorThroughReferenceChain::is_valid(&instance),
        &instance,
    );
}

// JSON Schema `const: 1` matches `1.0`, so a float-valued integer tag must select
// the same `oneOf` branch as its integer form.

#[test_case(serde_json::json!({"tag": 1.5}) ; "non_integer_tag")]
fn test_one_of_int_discriminator_matches_runtime(instance: serde_json::Value) {
    let schema = serde_json::json!({
        "oneOf": [
            {"type":"object","required":["tag"],"properties":{"tag":{"const":1},"a":{"type":"string"}}},
            {"type":"object","required":["tag"],"properties":{"tag":{"const":2},"a":{"type":"integer"}}}
        ]
    });
    let runtime = jsonschema::validator_for(&schema).expect("valid schema");
    let expected = runtime.is_valid(&instance);
    assert_eq!(
        OneOfIntDiscriminatorValidator::is_valid(&instance),
        expected
    );
    assert_eq!(
        OneOfIntDiscriminatorValidator::validate(&instance).is_ok(),
        expected
    );
}

// The dynamic target's `$ref` resolves against the document holding the target

#[test_case(
    serde_json::json!({"child": {"v": "x"}}),
    Some(("\"x\" is not of type \"integer\"", "/$defs/leaf/properties/v/type"))
    ; "target_relative_ref_rejects_string"
)]
fn test_cross_document_dynamic_ref_uses_target_base(
    instance: serde_json::Value,
    expected_error: Option<(&str, &str)>,
) {
    assert_eq!(
        CrossDocumentDynamicRefValidator::is_valid(&instance),
        expected_error.is_none()
    );
    let result = CrossDocumentDynamicRefValidator::validate(&instance);
    match expected_error {
        Some((message, schema_path)) => {
            let error = result.expect_err("Should fail");
            assert_eq!(error.to_string(), message);
            assert_eq!(error.schema_path().as_str(), schema_path);
        }
        None => assert!(result.is_ok()),
    }
}

#[test_case("9007199254740993", true ; "divides_itself")]
#[test_case("9007199254740992", false ; "does_not_divide_its_neighbour")]
fn test_multiple_of_whole_divisor_past_safe_integer(instance: &str, expected: bool) {
    let instance: serde_json::Value = serde_json::from_str(instance).expect("valid instance");
    assert_eq!(
        WholeMultipleOfPastSafeIntegerValidator::is_valid(&instance),
        expected
    );
}

#[cfg_attr(not(feature = "arbitrary-precision"), test_case("1e23", false ; "whole_float_is_the_integer_it_holds"))]
#[cfg_attr(feature = "arbitrary-precision", test_case("700.00000000000001", false ; "fraction_rounding_to_a_multiple"))]
fn test_multiple_of_whole_divisor(instance: &str, expected: bool) {
    let instance: serde_json::Value = serde_json::from_str(instance).expect("valid instance");
    assert_eq!(WholeMultipleOfValidator::is_valid(&instance), expected);
}

#[test_case(serde_json::json!([[]]), true ; "nested_empty_array")]
fn test_recursive_ref_constraints_are_not_compiled_away(
    instance: serde_json::Value,
    expected: bool,
) {
    assert_eq!(RecursiveNodeValidator::is_valid(&instance), expected);
}

const NESTED_THEN_SAME_INSTANCE_CYCLE: &str = r##"{"$ref":"#/$defs/cycle","$defs":{"cycle":{"minProperties":1,"allOf":[{"$ref":"#/$defs/cycle"}],"additionalProperties":{"$ref":"#/$defs/cycle"}}}}"##;

// Each cycle reaches a nested instance first and comes back to that instance through `allOf` or
// `not`.
#[jsonschema::validator(
    schema = r##"{"$ref":"#/$defs/cycle","$defs":{"cycle":{"minProperties":1,"allOf":[{"$ref":"#/$defs/cycle"}],"additionalProperties":{"$ref":"#/$defs/cycle"}}}}"##,
    draft = Draft202012
)]
struct NestedThenSameInstanceCycle;

// Each level holds the next one as `c`.
fn chain_of_c(depth: usize) -> serde_json::Value {
    (0..depth).fold(
        serde_json::json!({}),
        |child, _| serde_json::json!({"c": child}),
    )
}

#[test_case(NestedThenSameInstanceCycle::is_valid, NestedThenSameInstanceCycle::validate, NestedThenSameInstanceCycle::iter_errors, NESTED_THEN_SAME_INSTANCE_CYCLE, serde_json::json!({"a": {}}) ; "cycle_one_level")]
fn test_ref_cycle_into_nested_then_same_instance_matches_runtime(
    is_valid: IsValidFn,
    validate: ValidateFn,
    iter_errors: IterErrorsFn,
    schema: &str,
    instance: serde_json::Value,
) {
    let schema = serde_json::from_str(schema).expect("valid JSON");
    let runtime = jsonschema::validator_for(&schema).expect("valid schema");
    assert_validate_parity(
        is_valid(&instance),
        validate(&instance),
        &runtime,
        &instance,
    );
    assert_iter_errors_parity(iter_errors(&instance), &runtime, &instance);
}
// Schemas naming one `$ref` target in different ways, and different targets in similar ways.
#[jsonschema::validator(
    schema = r##"{"$ref":"#/$defs/a%23%25b","$defs":{"a#%b":{"minProperties":1,"allOf":[{"$ref":"#/$defs/a%23%25%62"}],"additionalProperties":{"$ref":"#/$defs/a%23%25b"}}}}"##,
    draft = Draft202012
)]
struct RefCyclePercentEncodedNumberSignAndPercent;
#[jsonschema::validator(
    schema = r##"{"$id":"https://example.com/root","$ref":"#/$defs/cycle","$defs":{"leaf":{"$id":"leaf","minProperties":1},"cycle":{"$id":"cycle","allOf":[{"$ref":"leaf"},{"$ref":"root#/$defs/cycle"}],"additionalProperties":{"$ref":"https://example.com/root#/$defs/cycle"}}}}"##,
    draft = Draft202012
)]
struct RefCyclePointerThroughResource;

// Every way of naming a target within one document gives one function, as it gives one node in the
// runtime.

#[test_case(RefCyclePercentEncodedNumberSignAndPercent::is_valid, RefCyclePercentEncodedNumberSignAndPercent::validate, RefCyclePercentEncodedNumberSignAndPercent::iter_errors, RefCyclePercentEncodedNumberSignAndPercent::evaluate, r##"{"$ref":"#/$defs/a%23%25b","$defs":{"a#%b":{"minProperties":1,"allOf":[{"$ref":"#/$defs/a%23%25%62"}],"additionalProperties":{"$ref":"#/$defs/a%23%25b"}}}}"##, Draft::Draft202012 ; "percent_encoded_number_sign_and_percent")]
#[test_case(RefCyclePointerThroughResource::is_valid, RefCyclePointerThroughResource::validate, RefCyclePointerThroughResource::iter_errors, RefCyclePointerThroughResource::evaluate, r##"{"$id":"https://example.com/root","$ref":"#/$defs/cycle","$defs":{"leaf":{"$id":"leaf","minProperties":1},"cycle":{"$id":"cycle","allOf":[{"$ref":"leaf"},{"$ref":"root#/$defs/cycle"}],"additionalProperties":{"$ref":"https://example.com/root#/$defs/cycle"}}}}"##, Draft::Draft202012 ; "pointer_through_resource")]
fn test_ref_target_named_in_different_ways_matches_runtime(
    is_valid: IsValidFn,
    validate: ValidateFn,
    iter_errors: IterErrorsFn,
    evaluate: EvaluateFn,
    schema: &str,
    draft: Draft,
) {
    let schema = serde_json::from_str(schema).expect("valid JSON");
    let runtime = jsonschema::options()
        .with_draft(draft)
        .build(&schema)
        .expect("valid schema");
    for instance in [
        serde_json::json!({}),
        serde_json::json!({"a": {}}),
        serde_json::json!({"a": {"b": {}}}),
        serde_json::json!({"a": {"x": 1}}),
        serde_json::json!({"b": {}}),
        serde_json::json!({"b": {"x": 1}}),
        serde_json::json!(1),
    ] {
        assert_validate_parity(
            is_valid(&instance),
            validate(&instance),
            &runtime,
            &instance,
        );
        assert_iter_errors_parity(iter_errors(&instance), &runtime, &instance);
        assert_eq!(
            evaluation_outputs(&evaluate(&instance)),
            evaluation_outputs(&runtime.evaluate(&instance)),
        );
    }
}
#[jsonschema::validator(
    schema = r##"{"$id":"https://example.com/root","$ref":"#/$defs/inner/allOf/0","$defs":{"inner":{"$id":"inner","allOf":[{"minProperties":1,"properties":{"p":{"type":"string"}}}]}}}"##,
    draft = Draft202012,
    methods = { evaluate = true }
)]
struct PointerToArrayItemInResource;
#[jsonschema::validator(
    schema = r##"{"$id":"https://example.com/root","$ref":"#%2F$defs%2Finner%2F$defs%2Fleaf","$defs":{"inner":{"$id":"inner","$defs":{"leaf":{"minProperties":1,"properties":{"p":{"type":"string"}}}}}}}"##,
    draft = Draft202012,
    methods = { evaluate = true }
)]
struct PercentEncodedPointerIntoResource;
#[jsonschema::validator(
    schema = r##"{"$id":"https://example.com/root","$ref":"#/$defs/200/$defs/1","$defs":{"200":{"$id":"inner","$defs":{"1":{"minProperties":1,"properties":{"0":{"items":{"type":"string"}}}}}}}}"##,
    draft = Draft202012,
    methods = { evaluate = true }
)]
struct NumericNamesInResource;

// Their absolute locations count from the root of that resource, wherever a reference enters it.

#[test_case(PointerToArrayItemInResource::is_valid, PointerToArrayItemInResource::validate, PointerToArrayItemInResource::iter_errors, PointerToArrayItemInResource::evaluate, r##"{"$id":"https://example.com/root","$ref":"#/$defs/inner/allOf/0","$defs":{"inner":{"$id":"inner","allOf":[{"minProperties":1,"properties":{"p":{"type":"string"}}}]}}}"##, Draft::Draft202012, "https://example.com/inner#/allOf/0/minProperties" ; "pointer_to_array_item_in_resource")]
#[test_case(PercentEncodedPointerIntoResource::is_valid, PercentEncodedPointerIntoResource::validate, PercentEncodedPointerIntoResource::iter_errors, PercentEncodedPointerIntoResource::evaluate, r##"{"$id":"https://example.com/root","$ref":"#%2F$defs%2Finner%2F$defs%2Fleaf","$defs":{"inner":{"$id":"inner","$defs":{"leaf":{"minProperties":1,"properties":{"p":{"type":"string"}}}}}}}"##, Draft::Draft202012, "https://example.com/inner#/$defs/leaf/minProperties" ; "percent_encoded_pointer_into_resource")]
#[test_case(NumericNamesInResource::is_valid, NumericNamesInResource::validate, NumericNamesInResource::iter_errors, NumericNamesInResource::evaluate, r##"{"$id":"https://example.com/root","$ref":"#/$defs/200/$defs/1","$defs":{"200":{"$id":"inner","$defs":{"1":{"minProperties":1,"properties":{"0":{"items":{"type":"string"}}}}}}}}"##, Draft::Draft202012, "https://example.com/inner#/$defs/1/minProperties" ; "numeric_names_in_resource")]
fn test_keywords_in_embedded_resource_are_located_in_it(
    is_valid: IsValidFn,
    validate: ValidateFn,
    iter_errors: IterErrorsFn,
    evaluate: EvaluateFn,
    schema: &str,
    draft: Draft,
    location: &str,
) {
    let schema = serde_json::from_str(schema).expect("valid JSON");
    let runtime = jsonschema::options()
        .with_draft(draft)
        .build(&schema)
        .expect("valid schema");
    let rejected = serde_json::json!({});
    assert_eq!(
        validate(&rejected)
            .expect_err("`{}` is rejected")
            .absolute_keyword_location()
            .map(jsonschema::Uri::as_str),
        Some(location)
    );
    for instance in [
        serde_json::json!({}),
        serde_json::json!({"p": 1}),
        serde_json::json!({"p": "x"}),
        serde_json::json!({"q": 1}),
        serde_json::json!({"a": {}}),
        serde_json::json!({"a": {"p": 1}}),
        serde_json::json!({"0": [1]}),
        serde_json::json!(1),
    ] {
        assert_validate_parity(
            is_valid(&instance),
            validate(&instance),
            &runtime,
            &instance,
        );
        assert_iter_errors_parity(iter_errors(&instance), &runtime, &instance);
        assert_eq!(
            evaluation_outputs(&evaluate(&instance)),
            evaluation_outputs(&runtime.evaluate(&instance)),
        );
    }
}

#[jsonschema::validator(
    schema = r##"{"properties":{"200":{"anyOf":[{"type":"string"},{"properties":{"6":{"minimum":3}}}]},"0":{"prefixItems":[{"$ref":"#/$defs/1"}]},"2":false,"9":{"$id":"https://example.com/nine","type":"string"},"10":{"$ref":"#leaf"}},"patternProperties":{"33":{"maxLength":1}},"dependentSchemas":{"4":{"located":true}},"additionalProperties":{"allOf":[{"properties":{"5":{"located":true}}}]},"$defs":{"1":{"$anchor":"leaf","properties":{"7":{"type":"string"}},"required":["8"]}}}"##,
    keywords = { "located" => crate::located_factory },
    methods = { evaluate = true }
)]
struct NumericNames;

#[test]
fn test_numeric_names_match_runtime() {
    let schema = serde_json::from_str(r##"{"properties":{"200":{"anyOf":[{"type":"string"},{"properties":{"6":{"minimum":3}}}]},"0":{"prefixItems":[{"$ref":"#/$defs/1"}]},"2":false,"9":{"$id":"https://example.com/nine","type":"string"},"10":{"$ref":"#leaf"}},"patternProperties":{"33":{"maxLength":1}},"dependentSchemas":{"4":{"located":true}},"additionalProperties":{"allOf":[{"properties":{"5":{"located":true}}}]},"$defs":{"1":{"$anchor":"leaf","properties":{"7":{"type":"string"}},"required":["8"]}}}"##)
    .expect("valid JSON");
    let runtime = jsonschema::options()
        .with_keyword("located", located_factory)
        .build(&schema)
        .expect("valid schema");
    let instance = serde_json::json!({"200": {"6": 1}, "0": [{"7": 1}], "2": 1, "9": 1, "10": {"7": 1}, "33": "ab", "4": 1, "x": {"5": 1}});
    assert_validate_parity(
        NumericNames::is_valid(&instance),
        NumericNames::validate(&instance),
        &runtime,
        &instance,
    );
    assert_iter_errors_parity(NumericNames::iter_errors(&instance), &runtime, &instance);
    assert_eq!(
        evaluation_outputs(&NumericNames::evaluate(&instance)),
        evaluation_outputs(&runtime.evaluate(&instance)),
    );
}

// A subschema applied inline and as a `$ref` target, with a reference below it.
#[jsonschema::validator(
    schema = r##"{"$id":"http://example.com/a.json","properties":{"foo":{"$id":"http://example.com/b.json","definitions":{"inner":{"properties":{"bar":{"type":"string"}}}},"allOf":[{"$ref":"#/definitions/inner"}]}},"$ref":"#/properties/foo/allOf/0"}"##
)]
struct InlineAndReferencedInEmbeddedResource;

// Its errors report the evaluation path of the route that reached it.
#[test_case(InlineAndReferencedInEmbeddedResource::is_valid, InlineAndReferencedInEmbeddedResource::validate, InlineAndReferencedInEmbeddedResource::iter_errors, InlineAndReferencedInEmbeddedResource::evaluate, r##"{"$id":"http://example.com/a.json","properties":{"foo":{"$id":"http://example.com/b.json","definitions":{"inner":{"properties":{"bar":{"type":"string"}}}},"allOf":[{"$ref":"#/definitions/inner"}]}},"$ref":"#/properties/foo/allOf/0"}"##, Draft::Draft202012 ; "embedded_resource")]
fn test_subschema_applied_inline_and_by_reference_matches_runtime(
    is_valid: IsValidFn,
    validate: ValidateFn,
    iter_errors: IterErrorsFn,
    evaluate: EvaluateFn,
    schema: &str,
    draft: Draft,
) {
    let schema = serde_json::from_str(schema).expect("valid JSON");
    let runtime = jsonschema::options()
        .with_draft(draft)
        .build(&schema)
        .expect("valid schema");
    for instance in [
        serde_json::json!({"bar": 1, "foo": {"bar": 1}}),
        serde_json::json!({"bar": "a", "foo": {"bar": 1}}),
        serde_json::json!({"bar": 1, "foo": {"bar": "a"}}),
        serde_json::json!({"bar": "a", "foo": {"bar": "a"}}),
    ] {
        assert_validate_parity(
            is_valid(&instance),
            validate(&instance),
            &runtime,
            &instance,
        );
        assert_iter_errors_parity(iter_errors(&instance), &runtime, &instance);
        assert_eq!(
            evaluation_outputs(&evaluate(&instance)),
            evaluation_outputs(&runtime.evaluate(&instance)),
        );
    }
}

const REF_IN_INLINE_RESOURCE: &str = r##"{"$id":"https://example.com/root","unevaluatedProperties":false,"allOf":[{"$id":"x","$ref":"#/$defs/t","$defs":{"t":{"properties":{"s":true}}}}],"$defs":{"t":{"properties":{"i":true}}}}"##;
const RECURSIVE_REF_IN_INLINE_RESOURCE: &str = r##"{"$schema":"https://json-schema.org/draft/2019-09/schema","$id":"https://example.com/root","$recursiveAnchor":true,"properties":{"o":true,"a":{"$id":"h","unevaluatedProperties":false,"allOf":[{"$id":"x","$recursiveAnchor":true,"$recursiveRef":"#"}]}}}"##;

#[jsonschema::validator(
    schema = r##"{"$id":"https://example.com/root","unevaluatedProperties":false,"allOf":[{"$id":"x","$ref":"#/$defs/t","$defs":{"t":{"properties":{"s":true}}}}],"$defs":{"t":{"properties":{"i":true}}}}"##
)]
struct RefInInlineResource;
#[jsonschema::validator(
    schema = r##"{"$schema":"https://json-schema.org/draft/2019-09/schema","$id":"https://example.com/root","$recursiveAnchor":true,"properties":{"o":true,"a":{"$id":"h","unevaluatedProperties":false,"allOf":[{"$id":"x","$recursiveAnchor":true,"$recursiveRef":"#"}]}}}"##,
    draft = Draft201909
)]
struct RecursiveRefInInlineResource;

// A reference in a subschema with an `$id` resolves in that subschema's resource, also where
// `unevaluated*` counts what the subschema evaluates.
#[test_case(RefInInlineResource::is_valid, RefInInlineResource::validate, RefInInlineResource::iter_errors, RefInInlineResource::evaluate, REF_IN_INLINE_RESOURCE, serde_json::json!({"s": 1}), serde_json::json!({"i": 1}) ; "ref")]
#[test_case(RecursiveRefInInlineResource::is_valid, RecursiveRefInInlineResource::validate, RecursiveRefInInlineResource::iter_errors, RecursiveRefInInlineResource::evaluate, RECURSIVE_REF_IN_INLINE_RESOURCE, serde_json::json!({"a": {"o": 1}}), serde_json::json!({"a": {"z": 1}}) ; "recursive ref")]
fn test_reference_in_inline_resource_under_unevaluated_matches_runtime(
    is_valid: IsValidFn,
    validate: ValidateFn,
    iter_errors: IterErrorsFn,
    evaluate: EvaluateFn,
    schema: &str,
    valid: serde_json::Value,
    invalid: serde_json::Value,
) {
    let schema = serde_json::from_str(schema).expect("valid JSON");
    let runtime = jsonschema::validator_for(&schema).expect("valid schema");
    for (instance, expected) in [(valid, true), (invalid, false)] {
        assert_eq!(runtime.is_valid(&instance), expected, "{instance}");
        assert_validate_parity(
            is_valid(&instance),
            validate(&instance),
            &runtime,
            &instance,
        );
        assert_iter_errors_parity(iter_errors(&instance), &runtime, &instance);
        assert_eq!(
            evaluation_outputs(&evaluate(&instance)),
            evaluation_outputs(&runtime.evaluate(&instance)),
            "{instance}"
        );
    }
}

#[test_case(serde_json::json!([1]), false ; "below_min")]
fn test_contains_min_max_bounds_draft_201909(instance: serde_json::Value, expected: bool) {
    assert_eq!(
        ContainsBoundsDraft201909Validator::is_valid(&instance),
        expected
    );
}

#[test_case(serde_json::json!("not an ip"), true ; "default_off_ignores_format")]
fn test_draft_201909_format_validation_default_off(instance: serde_json::Value, expected: bool) {
    assert_eq!(
        Draft201909FormatDefaultOffValidator::is_valid(&instance),
        expected
    );
}

#[test_case(serde_json::json!("Name <user@example.com>"); "display_text_disallowed")]
#[test_case(serde_json::json!("user@[127.0.0.1]"); "domain_literal_disallowed")]
fn test_email_options_codegen_matches_runtime(instance: serde_json::Value) {
    let schema = serde_json::json!({"type":"string","format":"email"});
    let runtime = jsonschema::options()
        .with_draft(referencing::Draft::Draft7)
        .should_validate_formats(true)
        .with_email_options(
            jsonschema::EmailOptions::default()
                .with_required_tld()
                .without_domain_literal()
                .without_display_text(),
        )
        .build(&schema)
        .expect("valid schema");
    assert_eq!(
        EmailOptionsConfiguredValidator::is_valid(&instance),
        runtime.is_valid(&instance)
    );
}

#[test_case(serde_json::json!("Name <user@example.com>"), true; "display_text_allowed")]
#[test_case(serde_json::json!("user@[127.0.0.1]"), true; "domain_literal_allowed")]
#[test_case(serde_json::json!("user@localhost"), false; "missing_tld")]
fn test_email_options_allowed_forms(instance: serde_json::Value, expected: bool) {
    assert_eq!(
        EmailOptionsAllowedFormsValidator::is_valid(&instance),
        expected
    );
}

#[test_case(serde_json::json!("user@localhost"); "single_segment_domain")]
fn test_email_options_sub_domain_variants_match_runtime(instance: serde_json::Value) {
    let schema = serde_json::json!({"type":"string","format":"email"});

    let runtime = jsonschema::options()
        .with_draft(referencing::Draft::Draft7)
        .should_validate_formats(true)
        .with_email_options(jsonschema::EmailOptions::default().with_minimum_sub_domains(2))
        .build(&schema)
        .expect("valid schema");
    assert_eq!(
        EmailOptionsMinimumSubDomainsValidator::is_valid(&instance),
        runtime.is_valid(&instance)
    );

    let runtime = jsonschema::options()
        .with_draft(referencing::Draft::Draft7)
        .should_validate_formats(true)
        .with_email_options(
            jsonschema::EmailOptions::default()
                .with_no_minimum_sub_domains()
                .without_domain_literal()
                .without_display_text(),
        )
        .build(&schema)
        .expect("valid schema");
    assert_eq!(
        EmailOptionsNoMinimumSubDomainsValidator::is_valid(&instance),
        runtime.is_valid(&instance)
    );
}

#[jsonschema::validator(schema = r#"{"minLength":2,"format":"even"}"#, draft = Draft7, formats = { "even" => number(crate::is_even_number) })]
struct NumberFormatBesideMinLengthValidator;

#[jsonschema::validator(schema = r#"{"minimum":2,"format":"even"}"#, draft = Draft201909, formats = { "even" => number(crate::is_even_number) })]
struct NumberFormatAsAnnotationBesideMinimumValidator;

#[test_case(NumberFormatBesideMinLengthValidator::is_valid, serde_json::json!(5), false ; "odd number")]
#[test_case(NumberFormatAsAnnotationBesideMinimumValidator::is_valid, serde_json::json!(3), true ; "odd number where formats are annotations")]
fn test_number_format_beside_other_keywords(
    is_valid: fn(&serde_json::Value) -> bool,
    instance: serde_json::Value,
    expected: bool,
) {
    assert_eq!(is_valid(&instance), expected);
}

#[test_case(serde_json::json!("x"), true ; "sibling_min_length_satisfied_format_ignored")]
fn test_unknown_format_ignored_with_string_sibling(instance: serde_json::Value, expected: bool) {
    assert_eq!(
        UnknownFormatIgnoredWithSiblingValidator::is_valid(&instance),
        expected
    );
}

#[test_case(serde_json::json!("x"), true ; "draft4_if_then_ignored_other_value")]
fn test_if_then_is_ignored_in_draft4_codegen(instance: serde_json::Value, expected: bool) {
    assert_eq!(Draft4IfThenIgnoredValidator::is_valid(&instance), expected);
}

#[test_case(serde_json::json!({"y": 1}), true ; "draft4_property_names_ignored")]
fn test_property_names_is_ignored_in_draft4_codegen(instance: serde_json::Value, expected: bool) {
    assert_eq!(
        Draft4PropertyNamesIgnoredValidator::is_valid(&instance),
        expected
    );
}

#[test_case(serde_json::json!(["x"]), true ; "draft4_contains_ignored_non_matching")]
fn test_contains_is_ignored_in_draft4_codegen(instance: serde_json::Value, expected: bool) {
    assert_eq!(
        Draft4ContainsIgnoredValidator::is_valid(&instance),
        expected
    );
}

#[test_case(serde_json::json!(1.5), false ; "fractional_number_is_invalid")]
fn test_numeric_keywords_respect_integer_only_type(instance: serde_json::Value, expected: bool) {
    assert_eq!(IntegerMinimumValidator::is_valid(&instance), expected);
}

#[test_case(serde_json::json!("abc"), true ; "string_type_branch_is_valid")]
#[test_case(serde_json::json!(true), false ; "non_declared_type_is_invalid")]
fn test_numeric_keywords_do_not_widen_integer_in_union_types(
    instance: serde_json::Value,
    expected: bool,
) {
    assert_eq!(
        IntegerOrStringMaximumValidator::is_valid(&instance),
        expected
    );
}

#[test_case(r#"{"type":["integer","boolean"],"minItems":1}"#, IntegerOrBooleanMinItemsValidator::is_valid, IntegerOrBooleanMinItemsValidator::validate, r"true" ; "integer_or_boolean_boolean")]
#[test_case(r#"{"type":["integer","string"],"properties":{"a":true}}"#, IntegerOrStringPropertiesValidator::is_valid, IntegerOrStringPropertiesValidator::validate, r#"{"a":1}"# ; "integer_or_string_object")]
fn test_integer_in_type_union_beside_types_without_keywords(
    schema_json: &str,
    is_valid: fn(&serde_json::Value) -> bool,
    validate: for<'i> fn(&'i serde_json::Value) -> Result<(), jsonschema::ValidationError<'i>>,
    instance_json: &str,
) {
    let schema: serde_json::Value = serde_json::from_str(schema_json).expect("valid schema json");
    let instance: serde_json::Value =
        serde_json::from_str(instance_json).expect("valid instance json");
    let expected = jsonschema::validator_for(&schema)
        .expect("valid schema")
        .is_valid(&instance);
    assert_eq!(is_valid(&instance), expected, "is_valid");
    assert_eq!(validate(&instance).is_ok(), expected, "validate");
}

#[test_case(
    serde_json::json!("a"),
    true
; "string_short_still_valid_when_validation_vocab_disabled"
)]
fn test_validation_vocabulary_gating_parity(instance: serde_json::Value, expected: bool) {
    let runtime = build_runtime_without_vocabulary(
        "validation",
        serde_json::json!({
            "$schema": "json-schema:///meta/no-validation",
            "type": "string",
            "minLength": 2,
            "enum": ["ab"]
        }),
    );

    assert_eq!(runtime.is_valid(&instance), expected);
    assert_eq!(
        NoValidationVocabularyValidator::is_valid(&instance),
        expected
    );
}

#[test_case(
    Draft201909FormatVocabularyValidator::is_valid,
    "json-schema:///meta/draft2019-format",
    serde_json::json!({
        "$id": "json-schema:///meta/draft2019-format",
        "$schema": "https://json-schema.org/draft/2019-09/schema",
        "$vocabulary": {
            "https://json-schema.org/draft/2019-09/vocab/core": true,
            "https://json-schema.org/draft/2019-09/vocab/validation": true,
            "https://json-schema.org/draft/2019-09/vocab/format": true
        }
    })
    ; "draft2019_format_vocab_required"
)]
fn test_dialect_asserts_formats_parity(
    is_valid: fn(&serde_json::Value) -> bool,
    meta_uri: &'static str,
    meta: serde_json::Value,
) {
    let schema = serde_json::json!({
        "$schema": meta_uri,
        "type": "string",
        "format": "date-time"
    });
    let runtime = build_runtime_with_resources(schema, [(meta_uri, meta)]);

    for (instance, expected) in [
        (serde_json::json!("2026-08-22T12:00:00Z"), true),
        (serde_json::json!("not-a-date"), false),
    ] {
        assert_eq!(runtime.is_valid(&instance), expected);
        assert_eq!(is_valid(&instance), expected);
    }
}

#[test]
fn test_declared_vocabulary_compiles() {
    assert!(DeclaredVocabularyValidator::is_valid(&serde_json::json!(
        "text"
    )));
    assert!(!DeclaredVocabularyValidator::is_valid(&serde_json::json!(
        1
    )));
}

#[test_case(
    serde_json::json!({}),
    true
; "empty_object_still_valid_when_only_type_applies"
)]
fn test_applicator_vocabulary_gating_parity(instance: serde_json::Value, expected: bool) {
    let runtime = build_runtime_without_vocabulary(
        "applicator",
        serde_json::json!({
            "$schema": "json-schema:///meta/no-applicator",
            "type": "object",
            "properties": {"a": {"type": "string"}},
            "additionalProperties": false,
            "allOf": [{"required": ["a"]}]
        }),
    );

    assert_eq!(runtime.is_valid(&instance), expected);
    assert_eq!(
        NoApplicatorVocabularyValidator::is_valid(&instance),
        expected
    );
}

#[test_case(
    serde_json::json!({"a":"ok","extra":1}),
    true
; "unevaluated_properties_ignored_when_unevaluated_vocab_disabled"
)]
#[test_case(
    serde_json::json!({"a": 1}),
    false
; "properties_still_apply_with_applicator_vocab_enabled"
)]
fn test_unevaluated_vocabulary_gating_parity(instance: serde_json::Value, expected: bool) {
    let runtime = build_runtime_without_vocabulary(
        "unevaluated",
        serde_json::json!({
            "$schema": "json-schema:///meta/no-unevaluated",
            "type": "object",
            "properties": {"a": {"type": "string"}},
            "unevaluatedProperties": false
        }),
    );

    assert_eq!(runtime.is_valid(&instance), expected);
    assert_eq!(
        NoUnevaluatedVocabularyValidator::is_valid(&instance),
        expected
    );
}

#[test_case(
    serde_json::json!(["ok", 1]),
    true
; "unevaluated_items_ignored_when_unevaluated_vocab_disabled"
)]
fn test_array_unevaluated_vocabulary_gating_parity(instance: serde_json::Value, expected: bool) {
    let runtime = build_runtime_without_vocabulary(
        "unevaluated",
        serde_json::json!({
            "$schema": "json-schema:///meta/no-unevaluated",
            "type": "array",
            "prefixItems": [{"type": "string"}],
            "unevaluatedItems": false
        }),
    );

    assert_eq!(runtime.is_valid(&instance), expected);
    assert_eq!(
        NoUnevaluatedArrayVocabularyValidator::is_valid(&instance),
        expected
    );
}

#[jsonschema::validator(
    schema = r##"{"$defs":{"a":{"$ref":"#/$defs/b"},"b":{"$ref":"#/$defs/a"}},"$ref":"#/$defs/a"}"##,
    draft = Draft202012
)]
struct PureMutualRefCycleValidator;

#[jsonschema::validator(
    schema = r##"{"$defs":{"x":{"allOf":[{"$ref":"#/$defs/x"}]}},"$ref":"#/$defs/x"}"##,
    draft = Draft202012
)]
struct AllOfSelfRefCycleValidator;

#[jsonschema::validator(
    schema = r##"{"$defs":{"x":{"anyOf":[{"$ref":"#/$defs/x"}]}},"$ref":"#/$defs/x"}"##,
    draft = Draft202012
)]
struct AnyOfSelfRefCycleValidator;

#[jsonschema::validator(
    schema = r##"{"$defs":{"a":{"$ref":"#/$defs/b"},"b":{"$ref":"#/$defs/c"},"c":{"$ref":"#/$defs/a"}},"$ref":"#/$defs/a"}"##,
    draft = Draft202012
)]
struct TriangleRefCycleValidator;

#[test_case(serde_json::json!("string") ; "string")]
fn test_pure_ref_cycles_match_runtime(instance: serde_json::Value) {
    assert_validate_parity_for(
        &serde_json::json!({"$defs":{"a":{"$ref":"#/$defs/b"},"b":{"$ref":"#/$defs/a"}},"$ref":"#/$defs/a"}),
        PureMutualRefCycleValidator::is_valid(&instance),
        PureMutualRefCycleValidator::validate(&instance),
        &instance,
    );
    assert_validate_parity_for(
        &serde_json::json!({"$defs":{"x":{"allOf":[{"$ref":"#/$defs/x"}]}},"$ref":"#/$defs/x"}),
        AllOfSelfRefCycleValidator::is_valid(&instance),
        AllOfSelfRefCycleValidator::validate(&instance),
        &instance,
    );
    assert_validate_parity_for(
        &serde_json::json!({"$defs":{"x":{"anyOf":[{"$ref":"#/$defs/x"}]}},"$ref":"#/$defs/x"}),
        AnyOfSelfRefCycleValidator::is_valid(&instance),
        AnyOfSelfRefCycleValidator::validate(&instance),
        &instance,
    );
    assert_validate_parity_for(
        &serde_json::json!({"$defs":{"a":{"$ref":"#/$defs/b"},"b":{"$ref":"#/$defs/c"},"c":{"$ref":"#/$defs/a"}},"$ref":"#/$defs/a"}),
        TriangleRefCycleValidator::is_valid(&instance),
        TriangleRefCycleValidator::validate(&instance),
        &instance,
    );
}
// `$ref` cycles in schemas that also resolve `$recursiveRef` or `$dynamicRef` through the dynamic
// scope: through nested instances, through the same instance, and to one target from two scopes.
#[jsonschema::validator(
    schema = r##"{"$dynamicAnchor": "meta", "properties": {"a": {"$dynamicRef": "#meta"}, "b": {"$ref": "#/$defs/node"}}, "$defs": {"node": {"minimum": 1, "allOf": [{"$ref": "#/$defs/node"}]}}}"##,
    draft = Draft202012
)]
struct SameInstanceRefCycleBesideDynamicRef;
#[jsonschema::validator(
    schema = r##"{"$id": "https://example.com/root", "allOf": [{"$ref": "strict"}, {"$ref": "tree"}], "$defs": {"tree": {"$id": "tree", "$dynamicAnchor": "node", "$ref": "#/$defs/cycle", "$defs": {"cycle": {"minProperties": 1, "allOf": [{"$ref": "#/$defs/cycle"}], "additionalProperties": {"$dynamicRef": "#node"}}}}, "strict": {"$id": "strict", "$dynamicAnchor": "node", "$ref": "tree", "maxProperties": 1}}}"##,
    draft = Draft202012
)]
struct RefCycleUnderTwoDynamicScopes;

#[test_case(SameInstanceRefCycleBesideDynamicRef::is_valid, SameInstanceRefCycleBesideDynamicRef::validate, SameInstanceRefCycleBesideDynamicRef::iter_errors, SameInstanceRefCycleBesideDynamicRef::evaluate, serde_json::json!({"$dynamicAnchor": "meta", "properties": {"a": {"$dynamicRef": "#meta"}, "b": {"$ref": "#/$defs/node"}}, "$defs": {"node": {"minimum": 1, "allOf": [{"$ref": "#/$defs/node"}]}}}), Draft::Draft202012 ; "same_instance_dynamic_ref")]
#[test_case(RefCycleUnderTwoDynamicScopes::is_valid, RefCycleUnderTwoDynamicScopes::validate, RefCycleUnderTwoDynamicScopes::iter_errors, RefCycleUnderTwoDynamicScopes::evaluate, serde_json::json!({"$id": "https://example.com/root", "allOf": [{"$ref": "strict"}, {"$ref": "tree"}], "$defs": {"tree": {"$id": "tree", "$dynamicAnchor": "node", "$ref": "#/$defs/cycle", "$defs": {"cycle": {"minProperties": 1, "allOf": [{"$ref": "#/$defs/cycle"}], "additionalProperties": {"$dynamicRef": "#node"}}}}, "strict": {"$id": "strict", "$dynamicAnchor": "node", "$ref": "tree", "maxProperties": 1}}}), Draft::Draft202012 ; "two_dynamic_scopes")]
fn test_ref_cycle_under_dynamic_scope_matches_runtime(
    is_valid: IsValidFn,
    validate: ValidateFn,
    iter_errors: IterErrorsFn,
    evaluate: EvaluateFn,
    schema: serde_json::Value,
    draft: Draft,
) {
    let runtime = jsonschema::options()
        .with_draft(draft)
        .build(&schema)
        .expect("valid schema");
    for instance in [
        serde_json::json!({"b": {"x": {"y": 1}}}),
        serde_json::json!({"b": {"q": 1, "r": 2, "s": 3, "t": 4, "x": {"y": 1}}}),
        serde_json::json!({"b": 1}),
        serde_json::json!({"b": 0}),
        serde_json::json!({"a": {"b": {"x": 1}}}),
        serde_json::json!({"a": {"b": 0}}),
        serde_json::json!({"a": {"b": 1, "c": 2}}),
        serde_json::json!({"a": {"b": 1}}),
        serde_json::json!({"a": 1}),
        serde_json::json!({"a": "x"}),
        serde_json::json!({}),
        serde_json::json!(1),
    ] {
        assert_validate_parity(
            is_valid(&instance),
            validate(&instance),
            &runtime,
            &instance,
        );
        assert_iter_errors_parity(iter_errors(&instance), &runtime, &instance);
        // The evaluation tree of a same-instance cycle stops one visit before the runtime's.
        assert_eq!(
            evaluate(&instance).flag().valid,
            runtime.is_valid(&instance),
            "evaluate outcome mismatch for {instance}"
        );
    }
}

#[jsonschema::validator(
    schema = r#"{"type":"object","minProperties":1,"maxProperties":2}"#,
    draft = Draft7
)]
struct ObjectCountBoundsValidator;

#[test_case(serde_json::json!({"a":1,"b":2,"c":3}) ; "above_maximum")]
fn test_object_count_bounds_error_matches_runtime(instance: serde_json::Value) {
    let runtime = jsonschema::options()
        .with_draft(jsonschema::Draft::Draft7)
        .build(&serde_json::json!({"type": "object", "minProperties": 1, "maxProperties": 2}))
        .expect("valid schema");
    assert_validate_parity(
        ObjectCountBoundsValidator::is_valid(&instance),
        ObjectCountBoundsValidator::validate(&instance),
        &runtime,
        &instance,
    );
}

// A count past `u64`, or a whole number written with an exponent, still bounds the count
#[jsonschema::validator(schema = r#"{"maxItems": 1e+30}"#)]
struct MaxItemsWrittenWithExponent;

#[jsonschema::validator(schema = r#"{"minItems": 18446744073709551616}"#)]
struct MinItemsPastU64;

#[test_case(MaxItemsWrittenWithExponent::is_valid, MaxItemsWrittenWithExponent::validate, r#"{"maxItems": 1e+30}"# ; "max_items_written_with_exponent")]
#[test_case(MinItemsPastU64::is_valid, MinItemsPastU64::validate, r#"{"minItems": 18446744073709551616}"# ; "min_items_past_u64")]
fn test_count_past_u64_matches_runtime(is_valid: IsValidFn, validate: ValidateFn, schema: &str) {
    let runtime = jsonschema::validator_for(&serde_json::from_str(schema).expect("valid JSON"))
        .expect("valid schema");
    for instance in [
        serde_json::json!([]),
        serde_json::json!([1, 2]),
        serde_json::json!("ab"),
        serde_json::json!({}),
    ] {
        assert_validate_parity(
            is_valid(&instance),
            validate(&instance),
            &runtime,
            &instance,
        );
    }
}

#[jsonschema::validator(
    schema = r#"{"type":"object","properties":{"a":{"type":"string"}},"patternProperties":{"^x-":{"type":"string"}},"required":["a","b"]}"#
)]
struct RequiredMix;

#[test_case(serde_json::json!({"a":"s","b":1}) ; "both_required_present")]
fn single_pass_required_mix(instance: serde_json::Value) {
    let schema = serde_json::json!({"type":"object","properties":{"a":{"type":"string"}},"patternProperties":{"^x-":{"type":"string"}},"required":["a","b"]});
    assert_is_valid_parity(&schema, RequiredMix::is_valid(&instance), &instance);
}

// items as an empty (always-valid) schema.
#[jsonschema::validator(schema = r#"{"type":"array","items":{}}"#)]
struct TrivialItems;

#[test_case(serde_json::json!([1, "x", true]) ; "any_items")]
#[test_case(serde_json::json!("not_array") ; "non_array")]
fn trivial_items_matches_runtime(instance: serde_json::Value) {
    let schema = serde_json::json!({"type":"array","items":{}});
    assert_is_valid_parity(&schema, TrivialItems::is_valid(&instance), &instance);
}

// Draft 7 tuple items with an empty additionalItems schema.
#[jsonschema::validator(
    schema = r#"{"$schema":"http://json-schema.org/draft-07/schema#","type":"array","items":[{"type":"string"}],"additionalItems":{}}"#
)]
struct TrivialAdditionalItems;

#[test_case(serde_json::json!(["s", 1, true]) ; "extra_items_any")]
fn trivial_additional_items_matches_runtime(instance: serde_json::Value) {
    let schema = serde_json::json!({"$schema":"http://json-schema.org/draft-07/schema#","type":"array","items":[{"type":"string"}],"additionalItems":{}});
    assert_is_valid_parity(
        &schema,
        TrivialAdditionalItems::is_valid(&instance),
        &instance,
    );
}

// Draft 6 does not define the content keywords either.
#[jsonschema::validator(
    schema = r#"{"$schema":"http://json-schema.org/draft-06/schema#","contentEncoding":"base64"}"#
)]
struct Draft6ContentEncodingIgnored;

#[test_case(Draft6ContentEncodingIgnored::is_valid, serde_json::json!({"$schema":"http://json-schema.org/draft-06/schema#","contentEncoding":"base64"}), serde_json::json!("not base64!") ; "encoding")]
fn draft6_content_ignored_matches_runtime(
    is_valid: fn(&serde_json::Value) -> bool,
    schema: serde_json::Value,
    instance: serde_json::Value,
) {
    assert!(is_valid(&instance));
    assert_is_valid_parity(&schema, is_valid(&instance), &instance);
}

// properties alongside an empty (always-valid) additionalProperties schema.
#[jsonschema::validator(
    schema = r#"{"type":"object","properties":{"a":{"type":"string"}},"additionalProperties":{}}"#
)]
struct PropertiesTrivialAdditional;

#[test_case(serde_json::json!({"extra":1}) ; "additional_allowed")]
fn properties_trivial_additional_matches_runtime(instance: serde_json::Value) {
    let schema = serde_json::json!({"type":"object","properties":{"a":{"type":"string"}},"additionalProperties":{}});
    assert_is_valid_parity(
        &schema,
        PropertiesTrivialAdditional::is_valid(&instance),
        &instance,
    );
}

#[jsonschema::validator(
    schema = r#"{"type":"object","properties":{},"unevaluatedProperties":false}"#
)]
struct UnevalPropsEmptyProperties;

#[test_case(serde_json::json!({}) ; "empty_ok")]
fn uneval_props_empty_properties_matches_runtime(instance: serde_json::Value) {
    let schema = serde_json::json!({"type":"object","properties":{},"unevaluatedProperties":false});
    assert_is_valid_parity(
        &schema,
        UnevalPropsEmptyProperties::is_valid(&instance),
        &instance,
    );
}

#[jsonschema::validator(
    schema = r#"{"type":"object","allOf":[{"properties":{"a":{}},"unevaluatedProperties":{"type":"string"}}],"unevaluatedProperties":false}"#
)]
struct NestedUnevalPropsSchema;

#[test_case(serde_json::json!({"a":1,"b":"s"}) ; "extra_string_ok")]
fn nested_uneval_props_schema_matches_runtime(instance: serde_json::Value) {
    let schema = serde_json::json!({"type":"object","allOf":[{"properties":{"a":{}},"unevaluatedProperties":{"type":"string"}}],"unevaluatedProperties":false});
    assert_is_valid_parity(
        &schema,
        NestedUnevalPropsSchema::is_valid(&instance),
        &instance,
    );
}

// oneOf distinguished by a boolean const on a shared key.
#[jsonschema::validator(
    schema = r#"{"oneOf":[{"type":"object","properties":{"flag":{"const":true},"v":{"type":"string"}},"required":["flag"]},{"type":"object","properties":{"flag":{"const":false},"v":{"type":"integer"}},"required":["flag"]}]}"#
)]
struct BoolDiscriminator;

#[test_case(serde_json::json!({"flag":true,"v":5}) ; "true_branch_bad")]
fn bool_discriminator_matches_runtime(instance: serde_json::Value) {
    let schema = serde_json::json!({"oneOf":[{"type":"object","properties":{"flag":{"const":true},"v":{"type":"string"}},"required":["flag"]},{"type":"object","properties":{"flag":{"const":false},"v":{"type":"integer"}},"required":["flag"]}]});
    assert_is_valid_parity(&schema, BoolDiscriminator::is_valid(&instance), &instance);
}

// type union of string and number with no number-specific keywords.
#[jsonschema::validator(schema = r#"{"type":["string","number"]}"#)]
struct StringOrNumber;

#[test_case(serde_json::json!(1.5) ; "number")]
fn string_or_number_matches_runtime(instance: serde_json::Value) {
    let schema = serde_json::json!({"type":["string","number"]});
    assert_is_valid_parity(&schema, StringOrNumber::is_valid(&instance), &instance);
}

// oneOf over const/enum literal shapes on a shared key.
#[jsonschema::validator(
    schema = r#"{"oneOf":[{"type":"object","required":["k"],"properties":{"k":{"const":null}}},{"type":"object","required":["k"],"properties":{"k":{"enum":[true,false]}}},{"type":"object","required":["k"],"properties":{"k":{"enum":[null]}}},{"type":"object","required":["k"],"properties":{"k":{"enum":[]}}},{"type":"object","required":["x"],"properties":{}}]}"#
)]
struct OneOfDiscriminatorEdges;

#[test_case(serde_json::json!({"k":true}) ; "enum_bool")]
fn one_of_discriminator_edges_matches_runtime(instance: serde_json::Value) {
    let schema = serde_json::json!({"oneOf":[{"type":"object","required":["k"],"properties":{"k":{"const":null}}},{"type":"object","required":["k"],"properties":{"k":{"enum":[true,false]}}},{"type":"object","required":["k"],"properties":{"k":{"enum":[null]}}},{"type":"object","required":["k"],"properties":{"k":{"enum":[]}}},{"type":"object","required":["x"],"properties":{}}]});
    assert_is_valid_parity(
        &schema,
        OneOfDiscriminatorEdges::is_valid(&instance),
        &instance,
    );
}

// oneOf where one branch lacks the key the others share.
#[jsonschema::validator(
    schema = r#"{"oneOf":[{"type":"object","required":["a"],"properties":{"a":{"const":"a1"}}},{"type":"object","required":["a"],"properties":{"a":{"const":"a2"}}},{"type":"object","required":["b"],"properties":{"b":{"const":"b1"}}}]}"#
)]
struct OneOfBranchMissingKey;

#[test_case(serde_json::json!({"a":"a1"}) ; "keyed_branch")]
fn one_of_branch_missing_key_matches_runtime(instance: serde_json::Value) {
    let schema = serde_json::json!({"oneOf":[{"type":"object","required":["a"],"properties":{"a":{"const":"a1"}}},{"type":"object","required":["a"],"properties":{"a":{"const":"a2"}}},{"type":"object","required":["b"],"properties":{"b":{"const":"b1"}}}]});
    assert_is_valid_parity(
        &schema,
        OneOfBranchMissingKey::is_valid(&instance),
        &instance,
    );
}

// oneOf with two candidate keys distinguishing the branches.
#[jsonschema::validator(
    schema = r#"{"oneOf":[{"type":"object","required":["a","b"],"properties":{"a":{"const":"a1"},"b":{"const":"b1"}}},{"type":"object","required":["a","b"],"properties":{"a":{"const":"a2"},"b":{"const":"b2"}}},{"type":"object","required":["b"],"properties":{"b":{"const":"b3"}}}]}"#
)]
struct OneOfDiscriminatorTiebreak;

#[test_case(serde_json::json!({"a":"a1","b":"b1"}) ; "first")]
fn one_of_discriminator_tiebreak_matches_runtime(instance: serde_json::Value) {
    let schema = serde_json::json!({"oneOf":[{"type":"object","required":["a","b"],"properties":{"a":{"const":"a1"},"b":{"const":"b1"}}},{"type":"object","required":["a","b"],"properties":{"a":{"const":"a2"},"b":{"const":"b2"}}},{"type":"object","required":["b"],"properties":{"b":{"const":"b3"}}}]});
    assert_is_valid_parity(
        &schema,
        OneOfDiscriminatorTiebreak::is_valid(&instance),
        &instance,
    );
}

#[jsonschema::validator(
    schema = r#"{"oneOf":[{"type":"object","required":["k"],"properties":{"k":{"const":"a","enum":["b"]}}},{"type":"object","required":["k"],"properties":{"k":{"const":"abcdef","minLength":3}}}]}"#
)]
struct OneOfDiscriminatorSiblingConstraints;

#[test_case(serde_json::json!({"k":"a"}) ; "const_passes_enum_sibling_fails")]
fn one_of_discriminator_sibling_constraints_matches_runtime(instance: serde_json::Value) {
    let schema = serde_json::json!({"oneOf":[{"type":"object","required":["k"],"properties":{"k":{"const":"a","enum":["b"]}}},{"type":"object","required":["k"],"properties":{"k":{"const":"abcdef","minLength":3}}}]});
    assert_is_valid_parity(
        &schema,
        OneOfDiscriminatorSiblingConstraints::is_valid(&instance),
        &instance,
    );
}

// patternProperties with an empty (always-valid) additionalProperties schema.
#[jsonschema::validator(
    schema = r#"{"oneOf":[{"type":"object","required":["k"],"properties":{"k":{"const":"a"},"x":{"type":"string"}}},{"type":"object","required":["k"],"properties":{"k":{"const":"b"},"x":{"type":"number"}}}]}"#,
    draft = referencing::Draft::Draft4
)]
struct OneOfConstTagsDraft4;

#[test_case(serde_json::json!({"k":"a","x":1}) ; "second_body_valid_despite_first_tag")]
fn one_of_const_tags_draft4_matches_runtime(instance: serde_json::Value) {
    let schema = serde_json::json!({"oneOf":[{"type":"object","required":["k"],"properties":{"k":{"const":"a"},"x":{"type":"string"}}},{"type":"object","required":["k"],"properties":{"k":{"const":"b"},"x":{"type":"number"}}}]});
    let runtime = jsonschema::options()
        .with_draft(jsonschema::Draft::Draft4)
        .build(&schema)
        .expect("valid schema");
    let expected = runtime.is_valid(&instance);
    assert_eq!(OneOfConstTagsDraft4::is_valid(&instance), expected);
    assert_eq!(OneOfConstTagsDraft4::validate(&instance).is_ok(), expected);
}

#[jsonschema::validator(
    schema = r#"{"type":"object","patternProperties":{"^x-":{"type":"string"}},"additionalProperties":{}}"#
)]
struct PatternTrivialAp;

#[test_case(serde_json::json!({"x-1":5}) ; "pattern_fails")]
fn single_pass_pattern_trivial_ap(instance: serde_json::Value) {
    let schema = serde_json::json!({"type":"object","patternProperties":{"^x-":{"type":"string"}},"additionalProperties":{}});
    assert_is_valid_parity(&schema, PatternTrivialAp::is_valid(&instance), &instance);
}

// empty patternProperties object.
#[jsonschema::validator(
    schema = r#"{"type":"object","properties":{"a":{"type":"string"}},"patternProperties":{}}"#
)]
struct EmptyPatternProps;

#[test_case(serde_json::json!({"other":1}) ; "extra_key_allowed")]
fn single_pass_empty_pattern_props(instance: serde_json::Value) {
    let schema = serde_json::json!({"type":"object","properties":{"a":{"type":"string"}},"patternProperties":{}});
    assert_is_valid_parity(&schema, EmptyPatternProps::is_valid(&instance), &instance);
}

#[jsonschema::validator(schema = r#"{"type": "integer", "minLength": 1}"#)]
struct TypeExcludesString;
#[jsonschema::validator(schema = r#"{"type": "string", "minItems": 1}"#)]
struct TypeExcludesArray;
#[jsonschema::validator(schema = r#"{"type": "string", "minimum": 1}"#)]
struct TypeExcludesNumber;
#[jsonschema::validator(
    schema = r#"{"type": "integer", "properties": {"b": {"minimum": 5}}, "required": ["c"]}"#
)]
struct TypeExcludesObject;
#[jsonschema::validator(schema = r#"{"type": ["string", "null"], "properties": {"a": {}}}"#)]
struct TypeListExcludesObject;
#[jsonschema::validator(schema = r#"{"type": "object", "minLength": 1}"#)]
struct TypeObjectExcludesString;

type IsValidFn = fn(&serde_json::Value) -> bool;
type ValidateFn = for<'i> fn(&'i serde_json::Value) -> Result<(), jsonschema::ValidationError<'i>>;
type IterErrorsFn = for<'i> fn(&'i serde_json::Value) -> jsonschema::ErrorIterator<'i>;

// A `type` that leaves out the instance's type rejects it, even beside keywords for that type.
#[test_case(TypeExcludesString::is_valid, TypeExcludesString::validate, TypeExcludesString::iter_errors, serde_json::json!({"type": "integer", "minLength": 1}) ; "string_keywords")]
#[test_case(TypeExcludesArray::is_valid, TypeExcludesArray::validate, TypeExcludesArray::iter_errors, serde_json::json!({"type": "string", "minItems": 1}) ; "array_keywords")]
#[test_case(TypeExcludesNumber::is_valid, TypeExcludesNumber::validate, TypeExcludesNumber::iter_errors, serde_json::json!({"type": "string", "minimum": 1}) ; "number_keywords")]
#[test_case(TypeExcludesObject::is_valid, TypeExcludesObject::validate, TypeExcludesObject::iter_errors, serde_json::json!({"type": "integer", "properties": {"b": {"minimum": 5}}, "required": ["c"]}) ; "object_keywords")]
#[test_case(TypeListExcludesObject::is_valid, TypeListExcludesObject::validate, TypeListExcludesObject::iter_errors, serde_json::json!({"type": ["string", "null"], "properties": {"a": {}}}) ; "type_list_object_keywords")]
#[test_case(TypeObjectExcludesString::is_valid, TypeObjectExcludesString::validate, TypeObjectExcludesString::iter_errors, serde_json::json!({"type": "object", "minLength": 1}) ; "object_type_string_keywords")]
fn test_type_rejects_types_it_excludes(
    is_valid: IsValidFn,
    validate: ValidateFn,
    iter_errors: IterErrorsFn,
    schema: serde_json::Value,
) {
    let runtime = jsonschema::validator_for(&schema).expect("valid schema");
    for instance in [
        serde_json::json!("abc"),
        serde_json::json!(""),
        serde_json::json!([1]),
        serde_json::json!(5),
        serde_json::json!(0),
        serde_json::json!({"b": 1}),
        serde_json::json!({"c": 1}),
        serde_json::json!(null),
    ] {
        assert_validate_parity(
            is_valid(&instance),
            validate(&instance),
            &runtime,
            &instance,
        );
        assert_iter_errors_parity(iter_errors(&instance), &runtime, &instance);
    }
}
#[jsonschema::validator(schema = r#"{"type": "null", "const": null}"#)]
struct TypeBesideNullConst;

// `type` reports its own error even where `const` or `enum` already reject every other type.

#[test_case(TypeBesideNullConst::is_valid, TypeBesideNullConst::validate, TypeBesideNullConst::iter_errors, serde_json::json!({"type": "null", "const": null}) ; "null_const")]
fn test_type_beside_const_or_enum_reports_its_error(
    is_valid: IsValidFn,
    validate: ValidateFn,
    iter_errors: IterErrorsFn,
    schema: serde_json::Value,
) {
    let runtime = jsonschema::validator_for(&schema).expect("valid schema");
    for instance in [
        serde_json::json!("a"),
        serde_json::json!("c"),
        serde_json::json!(2),
        serde_json::json!(null),
        serde_json::json!([]),
    ] {
        assert_validate_parity(
            is_valid(&instance),
            validate(&instance),
            &runtime,
            &instance,
        );
        assert_iter_errors_parity(iter_errors(&instance), &runtime, &instance);
    }
}

#[jsonschema::validator(schema = r#"{"enum": []}"#)]
struct EmptyEnum;

// `enum: []` rejects every value; no other `enum` produces its message.
#[test]
fn test_empty_enum_message() {
    let runtime =
        jsonschema::validator_for(&serde_json::json!({"enum": []})).expect("valid schema");
    let instance = serde_json::json!(1);
    let generated_evaluation = EmptyEnum::evaluate(&instance);
    let runtime_evaluation = runtime.evaluate(&instance);
    let messages: Vec<String> = EmptyEnum::validate(&instance)
        .err()
        .into_iter()
        .chain(runtime.validate(&instance).err())
        .chain(EmptyEnum::iter_errors(&instance))
        .chain(runtime.iter_errors(&instance))
        .map(|error| error.to_string())
        .chain(
            generated_evaluation
                .iter_errors()
                .chain(runtime_evaluation.iter_errors())
                .map(|entry| entry.error.to_string()),
        )
        .collect();
    assert_eq!(messages, vec![r#"Empty "enum" does not allow 1"#; 6]);
}
#[jsonschema::validator(
    schema = r##"{"$defs": {"t": {"prefixItems": [{"type": "string"}]}}, "$ref": "#/$defs/t", "unevaluatedItems": false}"##
)]
struct FailingReferenceItems;
#[jsonschema::validator(
    schema = r#"{"if": true, "then": {"prefixItems": [{"type": "string"}]}, "unevaluatedItems": false}"#
)]
struct FailingThenItems;
#[jsonschema::validator(
    schema = r#"{"if": false, "else": {"prefixItems": [{"type": "string"}]}, "unevaluatedItems": false}"#
)]
struct FailingElseItems;
#[jsonschema::validator(
    schema = r#"{"allOf": [{"prefixItems": [{"type": "string"}]}], "unevaluatedItems": false}"#
)]
struct FailingAllOfItems;
#[jsonschema::validator(schema = r##"{"$recursiveAnchor": true, "$defs": {"t": {"items": [{}, {}, {"type": "string"}]}}, "$ref": "#/$defs/t", "items": [{"type": "string"}, {"$recursiveRef": "#"}], "unevaluatedItems": false}"##, draft = referencing::Draft::Draft201909)]
struct FailingReferenceBesideRecursiveAnchorItems;

// A subschema that fails evaluates nothing, so `unevaluated*` reports what it would have
// evaluated; keywords beside it evaluate theirs whether they pass or not.

#[test_case(FailingReferenceItems::is_valid, FailingReferenceItems::validate, FailingReferenceItems::iter_errors, jsonschema::options(), serde_json::json!({"$defs": {"t": {"prefixItems": [{"type": "string"}]}}, "$ref": "#/$defs/t", "unevaluatedItems": false}), serde_json::json!([[1, 2], ["x", 2]]) ; "reference_items")]
#[test_case(FailingThenItems::is_valid, FailingThenItems::validate, FailingThenItems::iter_errors, jsonschema::options(), serde_json::json!({"if": true, "then": {"prefixItems": [{"type": "string"}]}, "unevaluatedItems": false}), serde_json::json!([[1, 2]]) ; "then_items")]
#[test_case(FailingElseItems::is_valid, FailingElseItems::validate, FailingElseItems::iter_errors, jsonschema::options(), serde_json::json!({"if": false, "else": {"prefixItems": [{"type": "string"}]}, "unevaluatedItems": false}), serde_json::json!([[1, 2]]) ; "else_items")]
#[test_case(FailingAllOfItems::is_valid, FailingAllOfItems::validate, FailingAllOfItems::iter_errors, jsonschema::options(), serde_json::json!({"allOf": [{"prefixItems": [{"type": "string"}]}], "unevaluatedItems": false}), serde_json::json!([[1, 2]]) ; "all_of_items")]
#[test_case(FailingReferenceBesideRecursiveAnchorItems::is_valid, FailingReferenceBesideRecursiveAnchorItems::validate, FailingReferenceBesideRecursiveAnchorItems::iter_errors, jsonschema::options().with_draft(referencing::Draft::Draft201909), serde_json::json!({"$recursiveAnchor": true, "$defs": {"t": {"items": [{}, {}, {"type": "string"}]}}, "$ref": "#/$defs/t", "items": [{"type": "string"}, {"$recursiveRef": "#"}], "unevaluatedItems": false}), serde_json::json!([["a", [], 3], ["a", ["x"], "y"]]) ; "reference_beside_recursive_anchor_items")]
fn test_failing_subschema_evaluates_nothing(
    is_valid: IsValidFn,
    validate: ValidateFn,
    iter_errors: IterErrorsFn,
    options: jsonschema::ValidationOptions,
    schema: serde_json::Value,
    instances: serde_json::Value,
) {
    let runtime = options.build(&schema).expect("valid schema");
    for instance in instances.as_array().expect("instance list") {
        assert_validate_parity(is_valid(instance), validate(instance), &runtime, instance);
        assert_iter_errors_parity(iter_errors(instance), &runtime, instance);
    }
}

#[jsonschema::validator(schema = r#"{"contains": {"type": "integer"}, "unevaluatedItems": false}"#, draft = Draft201909)]
struct ContainsBesideUnevaluatedItems201909;

// `contains` evaluates the items it matches from 2020-12 on, wherever it applies in place
#[test_case(ContainsBesideUnevaluatedItems201909::is_valid, ContainsBesideUnevaluatedItems201909::validate, ContainsBesideUnevaluatedItems201909::iter_errors, ContainsBesideUnevaluatedItems201909::evaluate, Draft::Draft201909, serde_json::json!({"contains": {"type": "integer"}, "unevaluatedItems": false}), false ; "2019_09_beside")]
fn test_contains_evaluates_items_from_2020_12(
    is_valid: IsValidFn,
    validate: ValidateFn,
    iter_errors: IterErrorsFn,
    evaluate: EvaluateFn,
    draft: Draft,
    schema: serde_json::Value,
    expected: bool,
) {
    let runtime = jsonschema::options()
        .with_draft(draft)
        .build(&schema)
        .expect("valid schema");
    let instance = serde_json::json!([1]);
    assert_eq!(is_valid(&instance), expected);
    assert_validate_parity(
        is_valid(&instance),
        validate(&instance),
        &runtime,
        &instance,
    );
    assert_iter_errors_parity(iter_errors(&instance), &runtime, &instance);
    assert_evaluations_match(evaluate, &runtime);
}
#[jsonschema::validator(
    schema = r#"{"type": ["string", "null"], "minLength": 5, "enum": ["abcdefg"]}"#
)]
struct TypesBeforeEnum;
#[jsonschema::validator(schema = r#"{"type": "integer", "minimum": 5, "const": 7}"#)]
struct IntegerBeforeConst;
#[jsonschema::validator(
    schema = r#"{"dependentSchemas": {"a": {"required": ["q"]}}, "properties": {"a": {"type": "string"}}, "required": ["r"], "dependentRequired": {"a": ["s"]}}"#
)]
struct DependentKeywords;
#[jsonschema::validator(
    schema = r##"{"$ref": "#/x/target", "x": {"target": {"dependencies": {"a": ["b", "c", "b"]}}}}"##
)]
struct DependenciesRepeatedName;
#[jsonschema::validator(schema = r#"{"minLength": 5, "maxLength": 1}"#)]
struct LengthBoundsBothFail;

// Errors come in the runtime's keyword order: `type`, `const` and `enum`, keywords for one type,
// `allOf` to `if`, `unevaluated*`, then references.

#[test_case(TypesBeforeEnum::is_valid, TypesBeforeEnum::validate, TypesBeforeEnum::iter_errors, jsonschema::options(), serde_json::json!({"type": ["string", "null"], "minLength": 5, "enum": ["abcdefg"]}), serde_json::json!([2, "ab"]) ; "types_before_enum")]
#[test_case(IntegerBeforeConst::is_valid, IntegerBeforeConst::validate, IntegerBeforeConst::iter_errors, jsonschema::options(), serde_json::json!({"type": "integer", "minimum": 5, "const": 7}), serde_json::json!([2.5, 2]) ; "integer_before_const")]
#[test_case(DependentKeywords::is_valid, DependentKeywords::validate, DependentKeywords::iter_errors, jsonschema::options(), serde_json::json!({"dependentSchemas": {"a": {"required": ["q"]}}, "properties": {"a": {"type": "string"}}, "required": ["r"], "dependentRequired": {"a": ["s"]}}), serde_json::json!([{"a": 1}]) ; "dependent_keywords")]
#[test_case(DependenciesRepeatedName::is_valid, DependenciesRepeatedName::validate, DependenciesRepeatedName::iter_errors, jsonschema::options(), serde_json::json!({"$ref": "#/x/target", "x": {"target": {"dependencies": {"a": ["b", "c", "b"]}}}}), serde_json::json!([{"a": 1}, {"a": 1, "b": 2, "c": 3}]) ; "dependencies_repeated_name")]
#[test_case(LengthBoundsBothFail::is_valid, LengthBoundsBothFail::validate, LengthBoundsBothFail::iter_errors, jsonschema::options(), serde_json::json!({"minLength": 5, "maxLength": 1}), serde_json::json!(["abc"]) ; "length_bounds_both_fail")]
fn test_errors_follow_keyword_priority(
    is_valid: IsValidFn,
    validate: ValidateFn,
    iter_errors: IterErrorsFn,
    options: jsonschema::ValidationOptions,
    schema: serde_json::Value,
    instances: serde_json::Value,
) {
    let runtime = options.build(&schema).expect("valid schema");
    for instance in instances.as_array().expect("instance list") {
        assert_validate_parity(is_valid(instance), validate(instance), &runtime, instance);
        assert_iter_errors_parity(iter_errors(instance), &runtime, instance);
    }
}

#[jsonschema::validator(
    schema = r##"{"anyOf": [{"required": ["a"], "allOf": [{"properties": {"a": true}}]}], "prefixItems": [true], "unevaluatedItems": false, "unevaluatedProperties": false}"##
)]
struct UnevaluatedBesideAnyOf;
#[jsonschema::validator(
    schema = r##"{"items": [{}], "additionalItems": {"patternProperties": {"^x-": {}}}}"##,
    draft = referencing::Draft::Draft7
)]
struct AdditionalItemsAcceptingEverything;
#[jsonschema::validator(
    schema = r##"{"properties": {"p": {"patternProperties": {"^a": {"patternProperties": {"^x-": {}}}}}, "q": {"prefixItems": [{"patternProperties": {"^x-": {}}}]}, "r": {"additionalProperties": {"patternProperties": {"^x-": {}}}}}, "additionalProperties": {"patternProperties": {"^x-": {}}}}"##
)]
struct SubschemasAcceptingEveryObject;
#[jsonschema::validator(
    schema = r##"{"properties": {"a": true}, "dependentSchemas": {"b": false}, "unevaluatedProperties": false}"##
)]
struct BooleanDependentSchemaBesideUnevaluatedProperties;
#[jsonschema::validator(
    schema = r##"{"$recursiveAnchor": true, "properties": {"child": {"$ref": "#"}}, "$recursiveRef": "#"}"##,
    draft = referencing::Draft::Draft201909
)]
struct RecursiveRefBesideSelfReference;
#[jsonschema::validator(
    schema = r##"{"properties": {"number": {"type": "number", "const": 5}, "integer": {"type": "integer", "const": 1}, "boolean": {"type": "boolean", "const": true}, "array": {"type": "array", "const": [1, 2]}, "none": {"type": "string", "enum": []}, "booleans": {"type": "boolean", "enum": [true, false]}, "null": {"type": "null", "enum": [null]}, "arrays": {"type": "array", "enum": [[1], [2]]}, "objects": {"type": "object", "enum": [{"a": 1}]}, "string_const_true": {"type": "string", "const": true}, "string_const_array": {"type": "string", "const": [1, 2]}, "string_enum_null": {"type": "string", "enum": [null]}, "string_enum_array": {"type": "string", "enum": [[1]]}, "string_enum_object": {"type": "string", "enum": [{"a": 1}]}}}"##
)]
struct TypeBesideConstOrEnum;

#[test_case(UnevaluatedBesideAnyOf::is_valid, UnevaluatedBesideAnyOf::validate, UnevaluatedBesideAnyOf::iter_errors, jsonschema::options(), serde_json::json!({"anyOf": [{"required": ["a"], "allOf": [{"properties": {"a": true}}]}], "prefixItems": [true], "unevaluatedItems": false, "unevaluatedProperties": false}), serde_json::json!([[1], [1, 2], {"a": 1}, {"a": 1, "b": 2}, {"b": 1}, "s"]) ; "unevaluated_items_and_properties_beside_any_of")]
#[test_case(AdditionalItemsAcceptingEverything::is_valid, AdditionalItemsAcceptingEverything::validate, AdditionalItemsAcceptingEverything::iter_errors, jsonschema::options().with_draft(referencing::Draft::Draft7), serde_json::json!({"items": [{}], "additionalItems": {"patternProperties": {"^x-": {}}}}), serde_json::json!([[1, {"x-a": 1}], [1, 2]]) ; "additional_items_accepting_everything")]
#[test_case(SubschemasAcceptingEveryObject::is_valid, SubschemasAcceptingEveryObject::validate, SubschemasAcceptingEveryObject::iter_errors, jsonschema::options(), serde_json::json!({"properties": {"p": {"patternProperties": {"^a": {"patternProperties": {"^x-": {}}}}}, "q": {"prefixItems": [{"patternProperties": {"^x-": {}}}]}, "r": {"additionalProperties": {"patternProperties": {"^x-": {}}}}}, "additionalProperties": {"patternProperties": {"^x-": {}}}}), serde_json::json!([{"p": {"ab": {"x-c": 1}}, "q": [{"x-a": 1}], "r": {"z": {}}, "s": {}}, 5]) ; "subschemas_accepting_every_object")]
#[test_case(BooleanDependentSchemaBesideUnevaluatedProperties::is_valid, BooleanDependentSchemaBesideUnevaluatedProperties::validate, BooleanDependentSchemaBesideUnevaluatedProperties::iter_errors, jsonschema::options(), serde_json::json!({"properties": {"a": true}, "dependentSchemas": {"b": false}, "unevaluatedProperties": false}), serde_json::json!([{"a": 1}, {"a": 1, "c": 1}, {"b": 1}]) ; "boolean_dependent_schema_beside_unevaluated_properties")]
#[test_case(RecursiveRefBesideSelfReference::is_valid, RecursiveRefBesideSelfReference::validate, RecursiveRefBesideSelfReference::iter_errors, jsonschema::options().with_draft(referencing::Draft::Draft201909), serde_json::json!({"$recursiveAnchor": true, "properties": {"child": {"$ref": "#"}}, "$recursiveRef": "#"}), serde_json::json!([{}, {"child": {}}, 5]) ; "recursive_ref_beside_self_reference")]
#[test_case(TypeBesideConstOrEnum::is_valid, TypeBesideConstOrEnum::validate, TypeBesideConstOrEnum::iter_errors, jsonschema::options(), serde_json::json!({"properties": {"number": {"type": "number", "const": 5}, "integer": {"type": "integer", "const": 1}, "boolean": {"type": "boolean", "const": true}, "array": {"type": "array", "const": [1, 2]}, "none": {"type": "string", "enum": []}, "booleans": {"type": "boolean", "enum": [true, false]}, "null": {"type": "null", "enum": [null]}, "arrays": {"type": "array", "enum": [[1], [2]]}, "objects": {"type": "object", "enum": [{"a": 1}]}, "string_const_true": {"type": "string", "const": true}, "string_const_array": {"type": "string", "const": [1, 2]}, "string_enum_null": {"type": "string", "enum": [null]}, "string_enum_array": {"type": "string", "enum": [[1]]}, "string_enum_object": {"type": "string", "enum": [{"a": 1}]}}}), serde_json::json!([{"number": 5}, {"number": "x"}, {"integer": 1}, {"integer": 2.5}, {"boolean": true}, {"boolean": 1}, {"array": [1, 2]}, {"array": "x"}, {"none": "a"}, {"none": 1}, {"booleans": false}, {"booleans": "x"}, {"null": null}, {"null": 0}, {"arrays": [1]}, {"arrays": {}}, {"objects": {"a": 1}}, {"objects": []}, {"string_const_true": true}, {"string_const_array": [1, 2]}, {"string_enum_null": null}, {"string_enum_array": [1]}, {"string_enum_object": {"a": 1}}]) ; "type_beside_const_or_enum")]
fn test_matches_runtime(
    is_valid: IsValidFn,
    validate: ValidateFn,
    iter_errors: IterErrorsFn,
    options: jsonschema::ValidationOptions,
    schema: serde_json::Value,
    instances: serde_json::Value,
) {
    let runtime = options.build(&schema).expect("valid schema");
    for instance in instances.as_array().expect("instance list") {
        assert_validate_parity(is_valid(instance), validate(instance), &runtime, instance);
        assert_iter_errors_parity(iter_errors(instance), &runtime, instance);
    }
}
#[jsonschema::validator(
    schema = r##"{"properties": {"a": {"$id": "http://example.com/a.json", "$recursiveAnchor": true, "minProperties": 5, "required": ["q"], "additionalProperties": {"$recursiveRef": "#"}}}}"##,
    draft = referencing::Draft::Draft201909
)]
struct RequiredBesideFailingKeywordUnderRecursiveRef;
#[jsonschema::validator(
    schema = r##"{"properties": {"a": {"$id": "json-schema:///a.json", "$dynamicAnchor": "node", "minProperties": 5, "anyOf": [{"maxProperties": 0}, {"required": ["q"]}], "additionalProperties": {"$dynamicRef": "#node"}}}}"##,
    draft = referencing::Draft::Draft202012
)]
struct AnyOfBesideFailingKeywordUnderDynamicRef;

// Subschemas reached in place or through a reference report every error, not only their first:
// `anyOf` and `oneOf` too when a keyword beside them already failed.

#[test_case(RequiredBesideFailingKeywordUnderRecursiveRef::is_valid, RequiredBesideFailingKeywordUnderRecursiveRef::validate, RequiredBesideFailingKeywordUnderRecursiveRef::iter_errors, jsonschema::options().with_draft(referencing::Draft::Draft201909), serde_json::json!({"properties": {"a": {"$id": "http://example.com/a.json", "$recursiveAnchor": true, "minProperties": 5, "required": ["q"], "additionalProperties": {"$recursiveRef": "#"}}}}), serde_json::json!([{"a": {"x": {"y": 1}}}]) ; "required_under_recursive_ref_in_resource")]
#[test_case(AnyOfBesideFailingKeywordUnderDynamicRef::is_valid, AnyOfBesideFailingKeywordUnderDynamicRef::validate, AnyOfBesideFailingKeywordUnderDynamicRef::iter_errors, jsonschema::options().with_draft(referencing::Draft::Draft202012), serde_json::json!({"properties": {"a": {"$id": "json-schema:///a.json", "$dynamicAnchor": "node", "minProperties": 5, "anyOf": [{"maxProperties": 0}, {"required": ["q"]}], "additionalProperties": {"$dynamicRef": "#node"}}}}), serde_json::json!([{"a": {"x": {"y": 1}}}]) ; "any_of_under_dynamic_ref")]
fn test_errors_beside_failing_keyword_match_runtime(
    is_valid: IsValidFn,
    validate: ValidateFn,
    iter_errors: IterErrorsFn,
    options: jsonschema::ValidationOptions,
    schema: serde_json::Value,
    instances: serde_json::Value,
) {
    let runtime = options.build(&schema).expect("valid schema");
    for instance in instances.as_array().expect("instance list") {
        assert_validate_parity(is_valid(instance), validate(instance), &runtime, instance);
        assert_iter_errors_parity(iter_errors(instance), &runtime, instance);
    }
}

// Without the validation vocabulary `const` accepts every `kind`, so it cannot pick a branch.
#[jsonschema::validator(
    schema = r#"{"$schema": "json-schema:///meta/no-validation", "oneOf": [{"required": ["kind"], "properties": {"kind": {"const": "a"}}}, {"required": ["kind"], "properties": {"kind": {"const": "b"}}}]}"#,
    draft = referencing::Draft::Draft202012,
    resources = {
        "json-schema:///meta/no-validation" => { schema = r#"{"$id": "json-schema:///meta/no-validation", "$schema": "https://json-schema.org/draft/2020-12/schema", "$vocabulary": {"https://json-schema.org/draft/2020-12/vocab/core": true, "https://json-schema.org/draft/2020-12/vocab/applicator": true, "https://json-schema.org/draft/2020-12/vocab/validation": false, "https://json-schema.org/draft/2020-12/vocab/unevaluated": true, "https://json-schema.org/draft/2020-12/vocab/format-annotation": true}}"# },
    }
)]
struct NoValidationVocabularyOneOf;

#[test_case(serde_json::json!({"kind": "a"}) ; "first_branch_value")]
fn test_one_of_without_validation_vocabulary_matches_runtime(instance: serde_json::Value) {
    let runtime = build_runtime_without_vocabulary(
        "validation",
        serde_json::json!({"$schema": "json-schema:///meta/no-validation", "oneOf": [{"required": ["kind"], "properties": {"kind": {"const": "a"}}}, {"required": ["kind"], "properties": {"kind": {"const": "b"}}}]}),
    );
    assert_eq!(
        NoValidationVocabularyOneOf::is_valid(&instance),
        runtime.is_valid(&instance)
    );
}

#[jsonschema::validator(
    schema = r#"{"type": "string", "format": "empty"}"#,
    validate_formats = true,
    formats = {
        "empty" => ::core::primitive::str::is_empty,
    }
)]
struct CustomFormatAbsolutePath;

#[test_case(serde_json::json!("a") ; "not_empty")]
fn test_custom_format_by_absolute_path_matches_runtime(instance: serde_json::Value) {
    let runtime = jsonschema::options()
        .should_validate_formats(true)
        .with_format("empty", str::is_empty)
        .build(&serde_json::json!({"type": "string", "format": "empty"}))
        .expect("valid schema");
    assert_eq!(
        CustomFormatAbsolutePath::is_valid(&instance),
        runtime.is_valid(&instance)
    );
}

#[jsonschema::validator(schema = r#"{"type": "string", "minLength": 2}"#, backend = SerdeJson)]
struct ExplicitSerdeJsonBackend;

#[test_case(serde_json::json!("ab") ; "valid")]
fn test_explicit_serde_json_backend_matches_runtime(instance: serde_json::Value) {
    let runtime = jsonschema::validator_for(&serde_json::json!({"type": "string", "minLength": 2}))
        .expect("valid schema");
    assert_validate_parity(
        ExplicitSerdeJsonBackend::is_valid(&instance),
        ExplicitSerdeJsonBackend::validate(&instance),
        &runtime,
        &instance,
    );
}

#[jsonschema::validator(schema = r#"{"propertyNames": {"maxLength": 0}}"#)]
struct PropertyNamesLeaf;
#[jsonschema::validator(
    schema = r##"{"$defs": {"s": {"maxLength": 0}}, "propertyNames": {"$ref": "#/$defs/s"}}"##
)]
struct PropertyNamesRef;
#[jsonschema::validator(
    schema = r#"{"properties": {"a": {"type": "string"}}, "patternProperties": {"^a": {"type": "boolean"}}, "additionalProperties": false, "propertyNames": {"maxLength": 0}}"#
)]
struct PropertyNamesAfterApplicators;

// Each rejected name reports a `propertyNames` error wrapping the subschema's error, after the
// errors of `properties`, `patternProperties` and `additionalProperties`.
#[test_case(PropertyNamesLeaf::is_valid, PropertyNamesLeaf::validate, PropertyNamesLeaf::iter_errors, serde_json::json!({"propertyNames": {"maxLength": 0}}), serde_json::json!([{"a": 1, "bb": 2}]) ; "leaf")]
#[test_case(PropertyNamesRef::is_valid, PropertyNamesRef::validate, PropertyNamesRef::iter_errors, serde_json::json!({"$defs": {"s": {"maxLength": 0}}, "propertyNames": {"$ref": "#/$defs/s"}}), serde_json::json!([{"a": 1}]) ; "reference")]
#[test_case(PropertyNamesAfterApplicators::is_valid, PropertyNamesAfterApplicators::validate, PropertyNamesAfterApplicators::iter_errors, serde_json::json!({"properties": {"a": {"type": "string"}}, "patternProperties": {"^a": {"type": "boolean"}}, "additionalProperties": false, "propertyNames": {"maxLength": 0}}), serde_json::json!([{"a": 1, "bb": 2}]) ; "after_object_applicators")]
fn test_property_names_errors_match_runtime(
    is_valid: IsValidFn,
    validate: ValidateFn,
    iter_errors: IterErrorsFn,
    schema: serde_json::Value,
    instances: serde_json::Value,
) {
    let runtime = jsonschema::validator_for(&schema).expect("valid schema");
    for instance in instances.as_array().expect("instance list") {
        assert_validate_parity(is_valid(instance), validate(instance), &runtime, instance);
        assert_iter_errors_parity(iter_errors(instance), &runtime, instance);
    }
}

#[jsonschema::validator(
    schema = r##"{"$schema": "https://json-schema.org/draft/2020-12/schema", "$defs": {"s": {"type": "string"}}, "type": "array", "items": {"$dynamicRef": "#/$defs/s"}}"##
)]
struct DynamicRefItems;
#[jsonschema::validator(
    schema = r##"{"$schema": "https://json-schema.org/draft/2019-09/schema", "$id": "https://example.com/main.json", "properties": {"a": {"$id": "a.json", "$recursiveAnchor": true, "propertyNames": {"maxLength": 0}, "additionalProperties": {"$recursiveRef": "#"}}}}"##
)]
struct RecursiveAnchorInPlacePropertyNames;

// Errors reached through a reference carry the reference keyword in their evaluation path, and
// the location of their keyword in its own resource.
#[test_case(DynamicRefItems::is_valid, DynamicRefItems::validate, DynamicRefItems::iter_errors, serde_json::json!({"$schema": "https://json-schema.org/draft/2020-12/schema", "$defs": {"s": {"type": "string"}}, "type": "array", "items": {"$dynamicRef": "#/$defs/s"}}), serde_json::json!([[1, "a", 2]]) ; "dynamic_reference_for_every_item")]
#[test_case(RecursiveAnchorInPlacePropertyNames::is_valid, RecursiveAnchorInPlacePropertyNames::validate, RecursiveAnchorInPlacePropertyNames::iter_errors, serde_json::json!({"$schema": "https://json-schema.org/draft/2019-09/schema", "$id": "https://example.com/main.json", "properties": {"a": {"$id": "a.json", "$recursiveAnchor": true, "propertyNames": {"maxLength": 0}, "additionalProperties": {"$recursiveRef": "#"}}}}), serde_json::json!([{"a": {"x": {"y": 1}}}]) ; "recursive_anchor_in_place_property_names")]
fn test_error_locations_match_runtime(
    is_valid: IsValidFn,
    validate: ValidateFn,
    iter_errors: IterErrorsFn,
    schema: serde_json::Value,
    instances: serde_json::Value,
) {
    let runtime = jsonschema::validator_for(&schema).expect("valid schema");
    for instance in instances.as_array().expect("instance list") {
        assert_validate_parity(is_valid(instance), validate(instance), &runtime, instance);
        assert_iter_errors_parity(iter_errors(instance), &runtime, instance);
    }
}

// With the validation vocabulary disabled, every validation keyword family
// (numeric/string/array/object) must be dropped by codegen, matching the runtime.
#[jsonschema::validator(
    schema = r#"{"$schema":"json-schema:///meta/no-validation","type":["number","string","array","object"],"minimum":5,"minLength":2,"minItems":1,"required":["x"],"multipleOf":2}"#,
    draft = referencing::Draft::Draft202012,
    resources = {
        "json-schema:///meta/no-validation" => { schema = r#"{"$id":"json-schema:///meta/no-validation","$schema":"https://json-schema.org/draft/2020-12/schema","$vocabulary":{"https://json-schema.org/draft/2020-12/vocab/core":true,"https://json-schema.org/draft/2020-12/vocab/applicator":true,"https://json-schema.org/draft/2020-12/vocab/validation":false,"https://json-schema.org/draft/2020-12/vocab/unevaluated":true,"https://json-schema.org/draft/2020-12/vocab/format-annotation":true}}"# },
    }
)]
struct NoValidationVocabAllFamilies;

#[test_case(serde_json::json!(3) ; "number")]
fn test_no_validation_vocabulary_drops_all_keyword_families(instance: serde_json::Value) {
    let runtime = build_runtime_without_vocabulary(
        "validation",
        serde_json::json!({"$schema":"json-schema:///meta/no-validation","type":["number","string","array","object"],"minimum":5,"minLength":2,"minItems":1,"required":["x"],"multipleOf":2}),
    );
    // Validation vocab off -> no constraints enforced -> everything valid, codegen == runtime.
    assert!(NoValidationVocabAllFamilies::is_valid(&instance));
    assert_eq!(
        NoValidationVocabAllFamilies::is_valid(&instance),
        runtime.is_valid(&instance)
    );
}

#[jsonschema::validator(
    schema = r#"{"$schema":"json-schema:///meta/no-validation","type":"array","contains":{},"minItems":5}"#,
    draft = referencing::Draft::Draft202012,
    resources = {
        "json-schema:///meta/no-validation" => { schema = r#"{"$id":"json-schema:///meta/no-validation","$schema":"https://json-schema.org/draft/2020-12/schema","$vocabulary":{"https://json-schema.org/draft/2020-12/vocab/core":true,"https://json-schema.org/draft/2020-12/vocab/applicator":true,"https://json-schema.org/draft/2020-12/vocab/validation":false,"https://json-schema.org/draft/2020-12/vocab/unevaluated":true,"https://json-schema.org/draft/2020-12/vocab/format-annotation":true}}"# },
    }
)]
struct NoValidationVocabArrayApplicator;

#[test_case(serde_json::json!([1]) ; "below_dropped_min_items")]
fn test_no_validation_vocab_array_applicator(instance: serde_json::Value) {
    let runtime = build_runtime_without_vocabulary(
        "validation",
        serde_json::json!({"$schema":"json-schema:///meta/no-validation","type":"array","contains":{},"minItems":5}),
    );
    assert_eq!(
        NoValidationVocabArrayApplicator::is_valid(&instance),
        runtime.is_valid(&instance)
    );
}

// oneOf branches that are `$ref`s must be resolved for discriminator analysis
// (exercises the top-level `$ref` hop in refs.rs).
#[jsonschema::validator(
    schema = r##"{"$defs":{"a":{"type":"object","properties":{"kind":{"const":"a"},"x":{"type":"integer"}},"required":["kind","x"]},"b":{"type":"object","properties":{"kind":{"const":"b"},"y":{"type":"string"}},"required":["kind","y"]}},"oneOf":[{"$ref":"#/$defs/a"},{"$ref":"#/$defs/b"}]}"##,
    draft = Draft202012
)]
struct OneOfRefBranches;

#[test_case(serde_json::json!({"kind":"c"}) ; "no_branch")]
fn test_one_of_ref_branches_match_runtime(instance: serde_json::Value) {
    let schema = serde_json::json!({"$defs":{"a":{"type":"object","properties":{"kind":{"const":"a"},"x":{"type":"integer"}},"required":["kind","x"]},"b":{"type":"object","properties":{"kind":{"const":"b"},"y":{"type":"string"}},"required":["kind","y"]}},"oneOf":[{"$ref":"#/$defs/a"},{"$ref":"#/$defs/b"}]});
    assert_is_valid_parity(&schema, OneOfRefBranches::is_valid(&instance), &instance);
}

// Keywords in resources under the default base have no absolute location, even when a resource
// with one reaches them.
#[jsonschema::validator(
    schema = r##"{"$id": "http://example.com/root", "properties": {"a": {"$ref": "json-schema:///other"}, "b": {"$ref": "json-schema:///other#/$defs/s"}, "c": {"$ref": "json-schema:///never"}, "d": {"$id": "json-schema:///inner", "maxLength": 0}}}"##,
    resources = {
        "json-schema:///other" => { schema = r#"{"maxLength": 0, "$defs": {"s": {"minimum": 1}}}"# },
        "json-schema:///never" => { schema = "false" },
    }
)]
struct ResourcesUnderDefaultBase;

#[test_case(serde_json::json!({"a": "x"}) ; "reference")]
fn test_resources_under_default_base_match_runtime(instance: serde_json::Value) {
    let runtime = build_runtime_with_resources(
        serde_json::json!({"$id": "http://example.com/root", "properties": {"a": {"$ref": "json-schema:///other"}, "b": {"$ref": "json-schema:///other#/$defs/s"}, "c": {"$ref": "json-schema:///never"}, "d": {"$id": "json-schema:///inner", "maxLength": 0}}}),
        [
            (
                "json-schema:///other",
                serde_json::json!({"maxLength": 0, "$defs": {"s": {"minimum": 1}}}),
            ),
            ("json-schema:///never", serde_json::json!(false)),
        ],
    );
    assert_validate_parity(
        ResourcesUnderDefaultBase::is_valid(&instance),
        ResourcesUnderDefaultBase::validate(&instance),
        &runtime,
        &instance,
    );
    assert_iter_errors_parity(
        ResourcesUnderDefaultBase::iter_errors(&instance),
        &runtime,
        &instance,
    );
}

#[jsonschema::validator(
    schema = r##"{"$defs":{"b":true},"type":"array","allOf":[{"$ref":"#/$defs/b"}],"unevaluatedItems":false}"##,
    draft = Draft202012
)]
struct UnevalItemsRefBoolTarget;

#[test_case(serde_json::json!([]) ; "empty")]
fn test_uneval_items_ref_bool_target(instance: serde_json::Value) {
    let schema = serde_json::json!({"$defs":{"b":true},"type":"array","allOf":[{"$ref":"#/$defs/b"}],"unevaluatedItems":false});
    assert_validate_parity_for(
        &schema,
        UnevalItemsRefBoolTarget::is_valid(&instance),
        UnevalItemsRefBoolTarget::validate(&instance),
        &instance,
    );
}

#[jsonschema::validator(schema = r#"{"type":"object","properties":{},"additionalProperties":false}"#, draft = Draft202012)]
struct EmptyPropertiesAdditionalFalse;

#[test_case(serde_json::json!({"a":1}) ; "extra_key")]
fn test_empty_properties_additional_false(instance: serde_json::Value) {
    let schema = serde_json::json!({"type":"object","properties":{},"additionalProperties":false});
    assert_validate_parity_for(
        &schema,
        EmptyPropertiesAdditionalFalse::is_valid(&instance),
        EmptyPropertiesAdditionalFalse::validate(&instance),
        &instance,
    );
}

#[jsonschema::validator(
    schema = r#"{"$schema":"json-schema:///meta/no-applicator","type":"object","unevaluatedProperties":false}"#,
    draft = Draft202012,
    resources = {
        "json-schema:///meta/no-applicator" => { schema = r#"{"$id":"json-schema:///meta/no-applicator","$schema":"https://json-schema.org/draft/2020-12/schema","$vocabulary":{"https://json-schema.org/draft/2020-12/vocab/core":true,"https://json-schema.org/draft/2020-12/vocab/validation":true,"https://json-schema.org/draft/2020-12/vocab/unevaluated":true,"https://json-schema.org/draft/2020-12/vocab/format-annotation":true}}"# },
    }
)]
struct UnevalNoApplicatorVocabProps;

#[test_case(serde_json::json!({"a":1}) ; "any_property_unevaluated")]
fn test_uneval_no_applicator_vocab_props(instance: serde_json::Value) {
    let schema = serde_json::json!({"$schema":"json-schema:///meta/no-applicator","type":"object","unevaluatedProperties":false});
    let runtime = build_runtime_with_resources(
        schema,
        [(
            "json-schema:///meta/no-applicator",
            serde_json::json!({"$id":"json-schema:///meta/no-applicator","$schema":"https://json-schema.org/draft/2020-12/schema","$vocabulary":{"https://json-schema.org/draft/2020-12/vocab/core":true,"https://json-schema.org/draft/2020-12/vocab/validation":true,"https://json-schema.org/draft/2020-12/vocab/unevaluated":true,"https://json-schema.org/draft/2020-12/vocab/format-annotation":true}}),
        )],
    );
    assert_eq!(
        UnevalNoApplicatorVocabProps::is_valid(&instance),
        runtime.is_valid(&instance)
    );
}

#[jsonschema::validator(
    schema = r#"{"$schema":"json-schema:///meta/no-applicator","type":"array","unevaluatedItems":false}"#,
    draft = Draft202012,
    resources = {
        "json-schema:///meta/no-applicator" => { schema = r#"{"$id":"json-schema:///meta/no-applicator","$schema":"https://json-schema.org/draft/2020-12/schema","$vocabulary":{"https://json-schema.org/draft/2020-12/vocab/core":true,"https://json-schema.org/draft/2020-12/vocab/validation":true,"https://json-schema.org/draft/2020-12/vocab/unevaluated":true,"https://json-schema.org/draft/2020-12/vocab/format-annotation":true}}"# },
    }
)]
struct UnevalNoApplicatorVocabItems;

#[test_case(serde_json::json!([1]) ; "any_item_unevaluated")]
fn test_uneval_no_applicator_vocab_items(instance: serde_json::Value) {
    let schema = serde_json::json!({"$schema":"json-schema:///meta/no-applicator","type":"array","unevaluatedItems":false});
    let runtime = build_runtime_with_resources(
        schema,
        [(
            "json-schema:///meta/no-applicator",
            serde_json::json!({"$id":"json-schema:///meta/no-applicator","$schema":"https://json-schema.org/draft/2020-12/schema","$vocabulary":{"https://json-schema.org/draft/2020-12/vocab/core":true,"https://json-schema.org/draft/2020-12/vocab/validation":true,"https://json-schema.org/draft/2020-12/vocab/unevaluated":true,"https://json-schema.org/draft/2020-12/vocab/format-annotation":true}}),
        )],
    );
    assert_eq!(
        UnevalNoApplicatorVocabItems::is_valid(&instance),
        runtime.is_valid(&instance)
    );
}

#[jsonschema::validator(
    schema = r##"{"$schema":"json-schema:///meta/no-unevaluated","$id":"json-schema:///tree-no-uneval","$dynamicAnchor":"node","type":"object","properties":{"children":{"type":"array","items":{"$dynamicRef":"#node"}}}}"##,
    draft = Draft202012,
    resources = {
        "json-schema:///meta/no-unevaluated" => { schema = r#"{"$id":"json-schema:///meta/no-unevaluated","$schema":"https://json-schema.org/draft/2020-12/schema","$vocabulary":{"https://json-schema.org/draft/2020-12/vocab/core":true,"https://json-schema.org/draft/2020-12/vocab/applicator":true,"https://json-schema.org/draft/2020-12/vocab/validation":true,"https://json-schema.org/draft/2020-12/vocab/format-annotation":true}}"# },
    }
)]
struct DynamicRefNoUnevaluatedVocab;

#[test_case(serde_json::json!({"children":[{"children":[{}]}]}) ; "deep")]
fn test_dynamic_ref_no_unevaluated_vocab(instance: serde_json::Value) {
    let schema = serde_json::json!({"$schema":"json-schema:///meta/no-unevaluated","$id":"json-schema:///tree-no-uneval","$dynamicAnchor":"node","type":"object","properties":{"children":{"type":"array","items":{"$dynamicRef":"#node"}}}});
    let runtime = build_runtime_with_resources(
        schema,
        [(
            "json-schema:///meta/no-unevaluated",
            serde_json::json!({"$id":"json-schema:///meta/no-unevaluated","$schema":"https://json-schema.org/draft/2020-12/schema","$vocabulary":{"https://json-schema.org/draft/2020-12/vocab/core":true,"https://json-schema.org/draft/2020-12/vocab/applicator":true,"https://json-schema.org/draft/2020-12/vocab/validation":true,"https://json-schema.org/draft/2020-12/vocab/format-annotation":true}}),
        )],
    );
    assert_eq!(
        DynamicRefNoUnevaluatedVocab::is_valid(&instance),
        runtime.is_valid(&instance)
    );
    assert_eq!(
        evaluation_outputs(&DynamicRefNoUnevaluatedVocab::evaluate(&instance)),
        evaluation_outputs(&runtime.evaluate(&instance)),
    );
}

#[jsonschema::validator(schema = r#"{"type":["number","string"],"minLength":1}"#, draft = Draft202012)]
struct MultiTypeNumberFallbackWithStringKeyword;

#[test_case(serde_json::json!(3.5) ; "number")]
fn test_multi_type_number_fallback(instance: serde_json::Value) {
    let schema = serde_json::json!({"type":["number","string"],"minLength":1});
    assert_validate_parity_for(
        &schema,
        MultiTypeNumberFallbackWithStringKeyword::is_valid(&instance),
        MultiTypeNumberFallbackWithStringKeyword::validate(&instance),
        &instance,
    );
}

#[jsonschema::validator(schema = r#"{"type":42,"minLength":1}"#, draft = Draft202012)]
struct TypeNonStringArrayValue;

#[test_case(serde_json::json!(5) ; "number_rejected")]
fn test_type_non_string_array_value(instance: serde_json::Value) {
    // A `type` whose value is neither a string nor an array is malformed; codegen emits a
    // reject-everything validator rather than a compile error.
    assert!(!TypeNonStringArrayValue::is_valid(&instance));
    assert!(TypeNonStringArrayValue::validate(&instance).is_err());
    assert!(!TypeNonStringArrayValue::evaluate(&instance).flag().valid);
}

#[jsonschema::validator(
    schema = r##"{"$schema":"http://json-schema.org/draft-06/schema#","definitions":{"a":{"properties":{"resourceType":{"const":"A"},"x":{"type":"integer"}},"required":["resourceType"],"additionalProperties":false},"b":{"properties":{"resourceType":{"const":"B"},"y":{"type":"string"}},"required":["resourceType"],"additionalProperties":false}},"oneOf":[{"$ref":"#/definitions/a"},{"$ref":"#/definitions/b"}]}"##
)]
struct OneOfVacuousRefBranches;

#[test_case(serde_json::json!({"resourceType":"A","x":"bad"}) ; "branch_a_body_mismatch")]
#[test_case(serde_json::json!("text") ; "string_matches_both_vacuously")]
fn test_one_of_vacuous_ref_branches(instance: serde_json::Value) {
    let schema = serde_json::json!({"$schema":"http://json-schema.org/draft-06/schema#","definitions":{"a":{"properties":{"resourceType":{"const":"A"},"x":{"type":"integer"}},"required":["resourceType"],"additionalProperties":false},"b":{"properties":{"resourceType":{"const":"B"},"y":{"type":"string"}},"required":["resourceType"],"additionalProperties":false}},"oneOf":[{"$ref":"#/definitions/a"},{"$ref":"#/definitions/b"}]});
    assert_validate_parity_for(
        &schema,
        OneOfVacuousRefBranches::is_valid(&instance),
        OneOfVacuousRefBranches::validate(&instance),
        &instance,
    );
}

#[jsonschema::validator(
    schema = r#"{"oneOf":[{"properties":{"k":{"const":"a"}},"required":["k"]},{"type":"object","properties":{"k":{"const":"b"}},"required":["k"]}]}"#
)]
struct OneOfSingleVacuousBranch;

#[test_case(serde_json::json!("text") ; "string_valid_via_vacuous_branch")]
fn test_one_of_single_vacuous_branch(instance: serde_json::Value) {
    let schema = serde_json::json!({"oneOf":[{"properties":{"k":{"const":"a"}},"required":["k"]},{"type":"object","properties":{"k":{"const":"b"}},"required":["k"]}]});
    assert_is_valid_parity(
        &schema,
        OneOfSingleVacuousBranch::is_valid(&instance),
        &instance,
    );
}

#[jsonschema::validator(
    schema = r#"{"oneOf":[{"properties":{"k":{"const":"a"}},"required":["k"]},{"properties":{"k":{"const":"b"}},"required":["k"]},{"type":"string"}]}"#
)]
struct OneOfVacuousWithStringBranch;

#[test_case(serde_json::json!("text") ; "string_matches_three_branches")]
fn test_one_of_vacuous_with_string_branch(instance: serde_json::Value) {
    let schema = serde_json::json!({"oneOf":[{"properties":{"k":{"const":"a"}},"required":["k"]},{"properties":{"k":{"const":"b"}},"required":["k"]},{"type":"string"}]});
    assert_is_valid_parity(
        &schema,
        OneOfVacuousWithStringBranch::is_valid(&instance),
        &instance,
    );
}

#[jsonschema::validator(
    schema = r#"{"oneOf":[{"properties":{"k":{"const":"a"}},"required":["k"]},{"properties":{"k":{"const":"b"}},"required":["k"]},{"properties":{"z":{"type":"integer"}}}]}"#
)]
struct OneOfVacuousUncoveredBranch;

struct StringGateKeyword {
    allow_strings: bool,
}

impl<'i> jsonschema::Keyword<'i> for StringGateKeyword {
    fn validate(
        &self,
        instance: &'i serde_json::Value,
    ) -> Result<(), jsonschema::ValidationError<'i>> {
        if self.is_valid(instance) {
            Ok(())
        } else {
            Err(jsonschema::ValidationError::custom("strings rejected"))
        }
    }

    fn is_valid(&self, instance: &'i serde_json::Value) -> bool {
        !instance.is_string() || self.allow_strings
    }
}

// The Result wrapping is required by the keyword factory signature.
#[allow(clippy::unnecessary_wraps)]
fn string_gate_factory<'a>(
    _parent: &'a serde_json::Map<String, serde_json::Value>,
    value: &'a serde_json::Value,
    _path: jsonschema::paths::Location,
) -> Result<Box<dyn for<'i> jsonschema::Keyword<'i>>, jsonschema::ValidationError<'a>> {
    Ok(Box::new(StringGateKeyword {
        allow_strings: value.as_str() == Some("strings-ok"),
    }))
}

#[jsonschema::validator(
    schema = r#"{"oneOf":[{"properties":{"k":{"const":"a"}},"required":["k"],"description":"strings-ok"},{"properties":{"k":{"const":"b"}},"required":["k"],"description":"strings-bad"}]}"#,
    keywords = { "description" => crate::string_gate_factory }
)]
struct OneOfVacuousWithCustomKeyword;

#[test_case(serde_json::json!("text") ; "string_valid_via_custom_keyword_gate")]
fn test_one_of_vacuous_with_custom_keyword(instance: serde_json::Value) {
    let schema = serde_json::json!({"oneOf":[{"properties":{"k":{"const":"a"}},"required":["k"],"description":"strings-ok"},{"properties":{"k":{"const":"b"}},"required":["k"],"description":"strings-bad"}]});
    let runtime = jsonschema::options()
        .with_keyword("description", string_gate_factory)
        .build(&schema)
        .expect("valid schema");
    assert_eq!(
        OneOfVacuousWithCustomKeyword::is_valid(&instance),
        runtime.is_valid(&instance),
        "codegen/runtime mismatch for {instance}"
    );
}

#[test_case(serde_json::json!(7) ; "number_matches_three_branches")]
fn test_one_of_vacuous_uncovered_branch(instance: serde_json::Value) {
    let schema = serde_json::json!({"oneOf":[{"properties":{"k":{"const":"a"}},"required":["k"]},{"properties":{"k":{"const":"b"}},"required":["k"]},{"properties":{"z":{"type":"integer"}}}]});
    assert_is_valid_parity(
        &schema,
        OneOfVacuousUncoveredBranch::is_valid(&instance),
        &instance,
    );
}

#[jsonschema::validator(
    schema = r#"{"type":"object","required":["a","b"],"properties":{"a":{"type":"string"}}}"#
)]
struct RequiredFusedIntoProperties;

#[test_case(serde_json::json!({"a":"x","b":1,"extra":true}) ; "extra_key")]
fn test_required_fused_into_properties(instance: serde_json::Value) {
    let schema = serde_json::json!({"type":"object","required":["a","b"],"properties":{"a":{"type":"string"}}});
    assert_validate_parity_for(
        &schema,
        RequiredFusedIntoProperties::is_valid(&instance),
        RequiredFusedIntoProperties::validate(&instance),
        &instance,
    );
}

#[jsonschema::validator(
    schema = r##"{"$defs":{"a":{"properties":{"k":{"const":"a"}},"required":["k"]},"b":{"properties":{"k":{"const":"b"}},"required":["k"]}},"oneOf":[{"$ref":"#/$defs/a","type":"string"},{"$ref":"#/$defs/b"}]}"##,
    draft = Draft202012
)]
struct OneOfRefBranchWithSibling;

#[test_case(serde_json::json!(5) ; "number_matches_bare_ref_branch_only")]
fn test_one_of_ref_branch_with_sibling(instance: serde_json::Value) {
    let schema = serde_json::json!({"$defs":{"a":{"properties":{"k":{"const":"a"}},"required":["k"]},"b":{"properties":{"k":{"const":"b"}},"required":["k"]}},"oneOf":[{"$ref":"#/$defs/a","type":"string"},{"$ref":"#/$defs/b"}]});
    assert_is_valid_parity(
        &schema,
        OneOfRefBranchWithSibling::is_valid(&instance),
        &instance,
    );
}

#[cfg(not(target_arch = "wasm32"))]
#[path = "generation/mod.rs"]
mod generation;

#[cfg(not(target_arch = "wasm32"))]
#[jsonschema::validator(
    schema = r##"{"$defs":{"circle":{"type":"object","required":["kind","radius"],"properties":{"kind":{"const":"circle"},"radius":{"type":"number","minimum":0}}},"square":{"type":"object","required":["kind","side"],"properties":{"kind":{"const":"square"},"side":{"type":"number","minimum":0}}}},"oneOf":[{"$ref":"#/$defs/circle"},{"$ref":"#/$defs/square"}]}"##
)]
struct ParityShapeValidator;

#[cfg(not(target_arch = "wasm32"))]
#[jsonschema::validator(
    schema = r#"{"type":"array","minItems":3,"items":{"type":"integer","multipleOf":3}}"#
)]
struct ParityGridArrayValidator;

#[cfg(not(target_arch = "wasm32"))]
#[jsonschema::validator(schema = r#"{"type":"string","minLength":5,"maxLength":8}"#)]
struct ParityWindowStringValidator;

#[cfg(not(target_arch = "wasm32"))]
#[jsonschema::validator(
    schema = r#"{"anyOf":[{"type":"integer","minimum":10},{"type":"string","minLength":3}]}"#
)]
struct ParityAnyOfValidator;

#[cfg(not(target_arch = "wasm32"))]
#[jsonschema::validator(schema = r#"{"type":"integer","minimum":100,"multipleOf":7}"#)]
struct ParitySparseIntegerValidator;

#[cfg(not(target_arch = "wasm32"))]
#[jsonschema::validator(
    schema = r#"{"type":"object","required":["a"],"properties":{"a":{"type":"integer","minimum":0}},"additionalProperties":{"type":"string"}}"#
)]
struct ParityShieldedObjectValidator;

#[cfg(not(target_arch = "wasm32"))]
#[jsonschema::validator(
    schema = r#"{"type":"object","patternProperties":{"^a":{"type":"integer"}},"propertyNames":{"maxLength":3}}"#
)]
struct ParityPatternObjectValidator;

#[cfg(not(target_arch = "wasm32"))]
#[jsonschema::validator(
    schema = r#"{"type":"number","exclusiveMinimum":0,"multipleOf":0.5,"maximum":4}"#
)]
struct ParityFractionalGridValidator;

#[cfg(not(target_arch = "wasm32"))]
#[jsonschema::validator(
    schema = r#"{"type":"array","prefixItems":[{"const":"tag"},{"type":"integer","minimum":1}],"items":{"type":"string","minLength":1}}"#
)]
struct ParityPrefixArrayValidator;

#[cfg(not(target_arch = "wasm32"))]
#[jsonschema::validator(schema = r#"{"enum":[[1,2],{"a":true},"x",3.5]}"#)]
struct ParityEnumValidator;

#[cfg(not(target_arch = "wasm32"))]
struct ParityTarget {
    source: &'static str,
    generated_is_valid: fn(&serde_json::Value) -> bool,
    generated_validate: fn(&serde_json::Value) -> Result<(), jsonschema::ValidationError<'_>>,
}

#[cfg(not(target_arch = "wasm32"))]
fn parity_targets() -> Vec<ParityTarget> {
    vec![
        ParityTarget {
            source: r##"{"$defs":{"circle":{"type":"object","required":["kind","radius"],"properties":{"kind":{"const":"circle"},"radius":{"type":"number","minimum":0}}},"square":{"type":"object","required":["kind","side"],"properties":{"kind":{"const":"square"},"side":{"type":"number","minimum":0}}}},"oneOf":[{"$ref":"#/$defs/circle"},{"$ref":"#/$defs/square"}]}"##,
            generated_is_valid: ParityShapeValidator::is_valid,
            generated_validate: ParityShapeValidator::validate,
        },
        ParityTarget {
            source: r#"{"type":"array","minItems":3,"items":{"type":"integer","multipleOf":3}}"#,
            generated_is_valid: ParityGridArrayValidator::is_valid,
            generated_validate: ParityGridArrayValidator::validate,
        },
        ParityTarget {
            source: r#"{"type":"string","minLength":5,"maxLength":8}"#,
            generated_is_valid: ParityWindowStringValidator::is_valid,
            generated_validate: ParityWindowStringValidator::validate,
        },
        ParityTarget {
            source: r#"{"anyOf":[{"type":"integer","minimum":10},{"type":"string","minLength":3}]}"#,
            generated_is_valid: ParityAnyOfValidator::is_valid,
            generated_validate: ParityAnyOfValidator::validate,
        },
        ParityTarget {
            source: r#"{"type":"integer","minimum":100,"multipleOf":7}"#,
            generated_is_valid: ParitySparseIntegerValidator::is_valid,
            generated_validate: ParitySparseIntegerValidator::validate,
        },
        ParityTarget {
            source: r#"{"type":"object","required":["a"],"properties":{"a":{"type":"integer","minimum":0}},"additionalProperties":{"type":"string"}}"#,
            generated_is_valid: ParityShieldedObjectValidator::is_valid,
            generated_validate: ParityShieldedObjectValidator::validate,
        },
        ParityTarget {
            source: r#"{"type":"object","patternProperties":{"^a":{"type":"integer"}},"propertyNames":{"maxLength":3}}"#,
            generated_is_valid: ParityPatternObjectValidator::is_valid,
            generated_validate: ParityPatternObjectValidator::validate,
        },
        ParityTarget {
            source: r#"{"type":"number","exclusiveMinimum":0,"multipleOf":0.5,"maximum":4}"#,
            generated_is_valid: ParityFractionalGridValidator::is_valid,
            generated_validate: ParityFractionalGridValidator::validate,
        },
        ParityTarget {
            source: r#"{"type":"array","prefixItems":[{"const":"tag"},{"type":"integer","minimum":1}],"items":{"type":"string","minLength":1}}"#,
            generated_is_valid: ParityPrefixArrayValidator::is_valid,
            generated_validate: ParityPrefixArrayValidator::validate,
        },
        ParityTarget {
            source: r#"{"enum":[[1,2],{"a":true},"x",3.5]}"#,
            generated_is_valid: ParityEnumValidator::is_valid,
            generated_validate: ParityEnumValidator::validate,
        },
    ]
}

// The generated validator agrees with the runtime one on values aimed inside each schema, where a
// blind draw almost never lands.
#[cfg(not(target_arch = "wasm32"))]
#[hegel::test(test_cases = 2_000)]
fn codegen_agrees_with_runtime_on_drawn_instances(tc: hegel::TestCase) {
    let targets = parity_targets();
    let index = tc.draw(
        hegel::generators::integers::<usize>()
            .min_value(0)
            .max_value(targets.len() - 1),
    );
    let target = &targets[index];
    let schema: serde_json::Value = serde_json::from_str(target.source).expect("valid schema JSON");
    let canonical = jsonschema::canonical::options()
        .canonicalize(&schema)
        .expect("the schema canonicalizes");
    let runtime = jsonschema::validator_for(&schema).expect("valid schema");
    let modeled = jsonschema::validator_for(&canonical.to_json_schema())
        .expect("the canonical form compiles");
    let mut values = vec![tc.draw(generation::arbitrary_instance())];
    if let Some(instance) = generation::draw_valid_instance(&tc, &canonical, &modeled) {
        values.push(instance);
    }
    for value in &values {
        assert_validate_parity(
            (target.generated_is_valid)(value),
            (target.generated_validate)(value),
            &runtime,
            value,
        );
    }
}

// `methods` drops generated methods; the ones that remain must still compile against the shared
// helpers and agree with the runtime validator. `anyOf` exercises the branch helpers, `$ref` the
// per-target helpers, `$ref: "#"` the recursive stacks.
#[jsonschema::validator(
    schema = r##"{"type":"object","properties":{"a":{"anyOf":[{"type":"string"},{"type":"number"}]},"b":{"$ref":"#/properties/a"}}}"##,
    methods = { is_valid = false }
)]
struct MethodsIsValidOff;

#[jsonschema::validator(
    schema = r##"{"type":"object","properties":{"a":{"anyOf":[{"type":"string"},{"type":"number"}]},"b":{"$ref":"#/properties/a"}}}"##,
    methods = { validate = false }
)]
struct MethodsValidateOff;

#[jsonschema::validator(
    schema = r##"{"type":"object","properties":{"a":{"anyOf":[{"type":"string"},{"type":"number"}]},"b":{"$ref":"#/properties/a"}}}"##,
    methods = { iter_errors = false }
)]
struct MethodsIterErrorsOff;

#[jsonschema::validator(
    schema = r##"{"type":"object","properties":{"a":{"anyOf":[{"type":"string"},{"type":"number"}]},"b":{"$ref":"#/properties/a"}}}"##,
    methods = { validate = false, iter_errors = false }
)]
struct MethodsOnlyIsValid;

fn methods_schema() -> serde_json::Value {
    serde_json::json!({"type":"object","properties":{"a":{"anyOf":[{"type":"string"},{"type":"number"}]},"b":{"$ref":"#/properties/a"}}})
}

#[test_case(serde_json::json!({"a":[],"b":true}) ; "invalid_both")]
fn test_methods_subsets(instance: serde_json::Value) {
    let runtime = jsonschema::validator_for(&methods_schema()).expect("valid schema");
    assert_validate_parity(
        runtime.is_valid(&instance),
        MethodsIsValidOff::validate(&instance),
        &runtime,
        &instance,
    );
    assert_iter_errors_parity(
        MethodsIsValidOff::iter_errors(&instance),
        &runtime,
        &instance,
    );
    assert_eq!(
        MethodsValidateOff::is_valid(&instance),
        runtime.is_valid(&instance)
    );
    assert_iter_errors_parity(
        MethodsValidateOff::iter_errors(&instance),
        &runtime,
        &instance,
    );
    assert_validate_parity(
        MethodsIterErrorsOff::is_valid(&instance),
        MethodsIterErrorsOff::validate(&instance),
        &runtime,
        &instance,
    );
    assert_eq!(
        MethodsOnlyIsValid::is_valid(&instance),
        runtime.is_valid(&instance)
    );
}

// `$recursiveRef` and `$dynamicRef` push per-target `validate`/`collect` helpers onto their
// stacks; with those helpers dropped the pushes must go too.
#[jsonschema::validator(
    schema = r##"{"$id":"https://ex/m","$recursiveAnchor":true,"type":["object","boolean"],"properties":{"allOf":{"type":"array","items":{"$recursiveRef":"#"}}}}"##,
    draft = Draft201909,
    methods = { validate = false, iter_errors = false }
)]
struct MethodsRecursiveRefOnlyIsValid;

#[jsonschema::validator(
    schema = r##"{"$id":"https://ex/d","$dynamicAnchor":"node","type":["object","boolean"],"properties":{"allOf":{"type":"array","items":{"$dynamicRef":"#node"}}}}"##,
    draft = Draft202012,
    methods = { validate = false, iter_errors = false }
)]
struct MethodsDynamicRefOnlyIsValid;

#[test_case(serde_json::json!({"allOf":[true, {"allOf":[false]}]}) ; "valid")]
fn test_methods_stack_refs_only_is_valid(instance: serde_json::Value) {
    let recursive = serde_json::json!({"$id":"https://ex/m","$recursiveAnchor":true,"type":["object","boolean"],"properties":{"allOf":{"type":"array","items":{"$recursiveRef":"#"}}}});
    let runtime = jsonschema::options()
        .with_draft(jsonschema::Draft::Draft201909)
        .build(&recursive)
        .expect("valid schema");
    assert_eq!(
        MethodsRecursiveRefOnlyIsValid::is_valid(&instance),
        runtime.is_valid(&instance)
    );
    let dynamic = serde_json::json!({"$id":"https://ex/d","$dynamicAnchor":"node","type":["object","boolean"],"properties":{"allOf":{"type":"array","items":{"$dynamicRef":"#node"}}}});
    let runtime = jsonschema::options()
        .with_draft(jsonschema::Draft::Draft202012)
        .build(&dynamic)
        .expect("valid schema");
    assert_eq!(
        MethodsDynamicRefOnlyIsValid::is_valid(&instance),
        runtime.is_valid(&instance)
    );
}

#[jsonschema::validator(
    schema = r#"{"not":{"pattern":"(?<=x)c"}}"#,
    pattern_options = {
        engine = fancy_regex,
        backtrack_limit = 1,
    }
)]
struct UnfinishedNotOverMissValidator;

#[jsonschema::validator(
    schema = r#"{"if":{"pattern":"(?<=ab)c"},"then":{"maxLength":1}}"#,
    pattern_options = {
        engine = fancy_regex,
        backtrack_limit = 1,
    }
)]
struct UnfinishedIfPicksBranchValidator;

#[jsonschema::validator(
    schema = r#"{"pattern":"(?<=ab)c","maxLength":1}"#,
    pattern_options = {
        engine = fancy_regex,
        backtrack_limit = 1,
    }
)]
struct UnfinishedSharedErrorValidator;

// With `backtrack_limit = 1` the engine cannot finish matching these patterns against "abc"
const UNDECIDED: &str = "Error executing regex: Max limit for backtracking count exceeded";

fn undecided() -> (bool, Result<(), String>, Vec<String>) {
    (false, Err(UNDECIDED.to_owned()), vec![UNDECIDED.to_owned()])
}

macro_rules! unfinished_match {
    ($name:ident, $validator:ty, $instance:expr, $expected:expr) => {
        #[test]
        fn $name() {
            let instance = $instance;
            assert_eq!(
                (
                    <$validator>::is_valid(&instance),
                    <$validator>::validate(&instance).map_err(|error| error.to_string()),
                    <$validator>::iter_errors(&instance)
                        .map(|error| error.to_string())
                        .collect::<Vec<_>>(),
                ),
                $expected
            );
        }
    };
}
unfinished_match!(
    test_unfinished_not_over_miss,
    UnfinishedNotOverMissValidator,
    serde_json::json!("abc"),
    undecided()
);
unfinished_match!(
    test_unfinished_if_picks_branch,
    UnfinishedIfPicksBranchValidator,
    serde_json::json!("abc"),
    undecided()
);

#[jsonschema::validator(
    schema = r#"{"properties":{"x":{"pattern":"(?<=ab)c"}}}"#,
    pattern_options = {
        engine = fancy_regex,
        backtrack_limit = 1,
    }
)]
struct UnfinishedNestedPatternValidator;

macro_rules! unfinished_match_location {
    ($name:ident, $validator:ty, $schema:literal, $instance:expr) => {
        #[test]
        fn $name() {
            let schema: serde_json::Value =
                serde_json::from_str($schema).expect("valid schema json");
            let runtime = jsonschema::options()
                .with_pattern_options(jsonschema::PatternOptions::fancy_regex().backtrack_limit(1))
                .build(&schema)
                .expect("valid schema");
            let instance = $instance;
            let locations = |error: jsonschema::ValidationError<'_>| {
                (
                    error.schema_path().to_string(),
                    error.evaluation_path().to_string(),
                    error.absolute_keyword_location().map(ToString::to_string),
                    error.instance_path().to_string(),
                    error.instance().clone().into_owned(),
                    error.to_string(),
                )
            };
            assert_eq!(
                <$validator>::validate(&instance).map_err(locations),
                runtime.validate(&instance).map_err(locations)
            );
            assert_eq!(
                serde_json::json!(<$validator>::evaluate(&instance).list()),
                serde_json::json!(runtime.evaluate(&instance).list())
            );
        }
    };
}

// 30 `a`s and a `!` need more than 5,000 backtracking steps for this pattern.
#[jsonschema::validator(
    schema = r#"{"items":{"pattern":"^(a|a)*\\1b"}}"#,
    pattern_options = {
        engine = fancy_regex,
        backtrack_limit = 5_000,
    }
)]
struct UnfinishedCostlyItemsValidator;

thread_local! {
    static COUNTED_FORMAT_CALLS: Cell<usize> = const { Cell::new(0) };
}

fn counted_format(_: &str) -> bool {
    COUNTED_FORMAT_CALLS.set(COUNTED_FORMAT_CALLS.get() + 1);
    true
}

#[jsonschema::validator(
    schema = r#"{"properties":{"x":{"pattern":"(?<=ab)c"},"y":{"format":"counted"}}}"#,
    pattern_options = {
        engine = fancy_regex,
        backtrack_limit = 1,
    },
    formats = {
        "counted" => crate::counted_format,
    },
    validate_formats = true
)]
struct UnfinishedBesideCountedFormatValidator;

#[test_case(|instance| { let _ = UnfinishedBesideCountedFormatValidator::evaluate(instance); } ; "evaluate")]
fn test_instance_after_an_unfinished_match_is_checked_once(run: fn(&serde_json::Value)) {
    run(&serde_json::json!({"x":"abc"}));
    COUNTED_FORMAT_CALLS.set(0);
    run(&serde_json::json!({"y":"a"}));
    assert_eq!(COUNTED_FORMAT_CALLS.get(), 1);
}

fn is_unfinished_in_another_validator(value: &str) -> bool {
    let number = serde_json::json!(1);
    !UnfinishedNestedPatternValidator::is_valid(&serde_json::json!({"x":value}))
        && UnfinishedNestedPatternValidator::is_valid(&number)
        && UnfinishedNestedPatternValidator::validate(&number).is_ok()
        && UnfinishedNestedPatternValidator::iter_errors(&number).count() == 0
        && UnfinishedNestedPatternValidator::evaluate(&number)
            .flag()
            .valid
}

#[jsonschema::validator(
    schema = r#"{"properties":{"x":{"not":{"pattern":"(?<=ab)c"}},"y":{"format":"nested"}}}"#,
    pattern_options = {
        engine = fancy_regex,
        backtrack_limit = 1,
    },
    formats = {
        "nested" => crate::is_unfinished_in_another_validator,
    },
    validate_formats = true
)]
struct UnfinishedBesideAnotherValidator;

unfinished_match!(
    test_unfinished_match_before_another_validator_runs,
    UnfinishedBesideAnotherValidator,
    serde_json::json!({"x":"abc","y":"abc"}),
    undecided()
);

// Matching each costly string again in every run hits the backtrack limit once per run.
#[test]
fn test_unfinished_matches_are_not_matched_again_in_later_runs() {
    let instance: serde_json::Value = (0..300)
        .map(|index| serde_json::Value::String(format!("{}!", "a".repeat(30 + index))))
        .collect();
    let errors: Vec<String> = UnfinishedCostlyItemsValidator::iter_errors(&instance)
        .map(|error| error.to_string())
        .collect();
    assert_eq!(
        errors,
        vec!["Error executing regex: Max limit for backtracking count exceeded".to_owned()]
    );
}

#[jsonschema::validator(
    schema = r#"{"properties":{"o":{"patternProperties":{"(?<=ab)c":true},"additionalProperties":false}}}"#,
    pattern_options = {
        engine = fancy_regex,
        backtrack_limit = 1,
    }
)]
struct UnfinishedNestedAdditionalPropertiesValidator;
unfinished_match_location!(
    test_unfinished_match_location_additional_properties,
    UnfinishedNestedAdditionalPropertiesValidator,
    r#"{"properties":{"o":{"patternProperties":{"(?<=ab)c":true},"additionalProperties":false}}}"#,
    serde_json::json!({"o":{"abc":1}})
);

#[jsonschema::validator(
    schema = r##"{"$id":"https://example.com/root","$defs":{"s":{"if":{"pattern":"(?<=ab)c"},"then":{"maxLength":1}}},"items":{"$ref":"#/$defs/s"}}"##,
    pattern_options = {
        engine = fancy_regex,
        backtrack_limit = 1,
    }
)]
struct UnfinishedIfValidator;

#[jsonschema::validator(
    schema = r##"{"$id":"https://example.com/root","$defs":{"t":{"patternProperties":{"(?<=ab)c":true}}},"properties":{"q":{"$ref":"#/$defs/t","unevaluatedProperties":false}}}"##,
    pattern_options = {
        engine = fancy_regex,
        backtrack_limit = 1,
    }
)]
struct UnfinishedUnevaluatedThroughReferenceValidator;
unfinished_match_location!(
    test_unfinished_match_location_if,
    UnfinishedIfValidator,
    r##"{"$id":"https://example.com/root","$defs":{"s":{"if":{"pattern":"(?<=ab)c"},"then":{"maxLength":1}}},"items":{"$ref":"#/$defs/s"}}"##,
    serde_json::json!(["abc"])
);
unfinished_match_location!(
    test_unfinished_match_location_unevaluated_properties_through_reference,
    UnfinishedUnevaluatedThroughReferenceValidator,
    r##"{"$id":"https://example.com/root","$defs":{"t":{"patternProperties":{"(?<=ab)c":true}}},"properties":{"q":{"$ref":"#/$defs/t","unevaluatedProperties":false}}}"##,
    serde_json::json!({"q":{"abc":1}})
);

#[jsonschema::validator(
    schema = r##"{"$ref":"#/$defs/node","$defs":{"node":{"allOf":[{"if":{"required":["next"],"properties":{"next":{"$ref":"#/$defs/node"}}},"then":{"required":["end"]}}],"anyOf":[{"properties":{"s":{"pattern":"(?<=ab)c"}}}]}}}"##,
    pattern_options = {
        engine = fancy_regex,
        backtrack_limit = 1,
    }
)]
struct UnfinishedConditionBehindReferenceValidator;

unfinished_match_location!(
    test_unfinished_match_location_condition_behind_reference,
    UnfinishedConditionBehindReferenceValidator,
    r##"{"$ref":"#/$defs/node","$defs":{"node":{"allOf":[{"if":{"required":["next"],"properties":{"next":{"$ref":"#/$defs/node"}}},"then":{"required":["end"]}}],"anyOf":[{"properties":{"s":{"pattern":"(?<=ab)c"}}}]}}}"##,
    serde_json::json!({"next":{"s":"abc"}})
);

#[jsonschema::validator(
    schema = r#"{"pattern":"^\\d+$"}"#,
    pattern_options = { syntax = engine }
)]
struct EngineSyntaxFancyRegexValidator;

#[jsonschema::validator(
    schema = r#"{"pattern":"^\\d+$"}"#,
    pattern_options = { engine = regex, syntax = ecma262 }
)]
struct EcmaSyntaxRegexValidator;

#[jsonschema::validator(
    schema = r#"{"pattern":"^\\S*$"}"#,
    pattern_options = { engine = regex, syntax = engine }
)]
struct EngineSyntaxNonWhitespaceValidator;

#[jsonschema::validator(
    schema = r#"{"format":"regex"}"#,
    validate_formats = true,
    pattern_options = { engine = regex, syntax = engine }
)]
struct EngineSyntaxRegexFormatValidator;

#[jsonschema::validator(
    schema = r#"{"format":"regex"}"#,
    validate_formats = true,
    pattern_options = { syntax = engine }
)]
struct EngineSyntaxFancyRegexFormatValidator;

fn engine_syntax_validator(schema: &serde_json::Value, fancy: bool) -> jsonschema::Validator {
    let options = jsonschema::options().should_validate_formats(true);
    if fancy {
        options.with_pattern_options(
            jsonschema::PatternOptions::fancy_regex().syntax(jsonschema::PatternSyntax::Engine),
        )
    } else {
        options.with_pattern_options(
            jsonschema::PatternOptions::regex().syntax(jsonschema::PatternSyntax::Engine),
        )
    }
    .build(schema)
    .expect("valid schema")
}

#[test_case(serde_json::json!({"pattern": r"^\d+$"}), true, serde_json::json!("٣"), EngineSyntaxFancyRegexValidator::is_valid, true; "fancy regex digit class")]
#[test_case(serde_json::json!({"pattern": r"^\S*$"}), false, serde_json::json!("\u{feff}"), EngineSyntaxNonWhitespaceValidator::is_valid, true; "non-whitespace class")]
#[test_case(serde_json::json!({"format": "regex"}), false, serde_json::json!("(?P<name>a)"), EngineSyntaxRegexFormatValidator::is_valid, true; "regex format named group")]
#[test_case(serde_json::json!({"format": "regex"}), true, serde_json::json!("(?<=a)b"), EngineSyntaxFancyRegexFormatValidator::is_valid, true; "fancy regex format lookbehind")]
fn test_engine_syntax_matches_runtime(
    schema: serde_json::Value,
    fancy: bool,
    instance: serde_json::Value,
    is_valid: fn(&serde_json::Value) -> bool,
    expected: bool,
) {
    let runtime = engine_syntax_validator(&schema, fancy);
    assert_eq!(runtime.is_valid(&instance), expected);
    assert_eq!(is_valid(&instance), expected);
}

#[test]
fn test_ecma_syntax_key() {
    assert!(!EcmaSyntaxRegexValidator::is_valid(&serde_json::json!("٣")));
    assert!(EcmaSyntaxRegexValidator::is_valid(&serde_json::json!("3")));
}

// One thread asks both engines about the same string.
#[test]
fn test_engine_syntax_regex_format_is_checked_per_engine() {
    let instance = serde_json::json!("(?<=a)b");
    for _ in 0..2 {
        assert!(EngineSyntaxFancyRegexFormatValidator::is_valid(&instance));
        assert!(!EngineSyntaxRegexFormatValidator::is_valid(&instance));
    }
}

#[jsonschema::validator(
    schema = r#"{"maxLength": 3, "minLength": 2, "type": "string"}"#,
    methods = { is_valid = false, validate = false, iter_errors = false, evaluate = true }
)]
struct EvaluateOnly;

#[jsonschema::validator(
    schema = r#"{"maximum": 5, "exclusiveMaximum": true, "minimum": 1, "exclusiveMinimum": true}"#,
    draft = Draft4
)]
struct EvaluateDraft4Bounds;

#[jsonschema::validator(
    schema = r#"{"required": ["a"], "maxProperties": 2, "minProperties": 1, "pattern": "^a"}"#
)]
struct EvaluateObjectsAndPattern;

#[jsonschema::validator(schema = r#"{"contentMediaType": "text/x-unknown"}"#, draft = Draft7)]
struct EvaluateUnknownMediaTypeDraft7;

#[jsonschema::validator(schema = r#"{"contentEncoding": "rot13"}"#, draft = Draft7)]
struct EvaluateUnknownEncodingDraft7;

#[jsonschema::validator(schema = r#"{"contentEncoding": "rot13", "contentMediaType": "application/json"}"#, draft = Draft7)]
struct EvaluateUnknownEncodingJsonDraft7;

#[jsonschema::validator(
    schema = r#"{"type": "object", "properties": {"b": {"type": "integer"}, "a": {}}, "required": ["a", "b"]}"#
)]
struct EvaluatePropertiesRequired;

#[jsonschema::validator(
    schema = r#"{"type": "array", "minItems": 1, "items": {}, "additionalProperties": true}"#
)]
struct EvaluateAdditionalTrueBesideArray;

#[jsonschema::validator(
    schema = r#"{"patternProperties": {"^a/b~": {"type": "integer"}, "^ ": {}}, "additionalProperties": {"properties": {"a": false}}}"#,
    base_uri = "https://example.com/root.json"
)]
struct EvaluatePatternsWithBase;

#[jsonschema::validator(schema = r#"{"propertyNames": {"maxLength": 1}, "minProperties": 1}"#, draft = Draft4)]
struct EvaluatePropertyNamesDraft4;

#[jsonschema::validator(schema = r#"{"prefixItems": [{"type": "integer"}, true], "items": {"type": "string"}}"#, draft = Draft202012)]
struct EvaluatePrefixItems;

#[jsonschema::validator(schema = r#"{"items": [{}, {}], "additionalItems": {"type": "string"}}"#, draft = Draft201909)]
struct EvaluateTupleDraft201909;

// Without array-form `items`, the runtime compiles nothing below `additionalItems`, `$id` included.
#[jsonschema::validator(schema = r#"{"items": {"type": "integer"}, "additionalItems": {"$id": "http://a b"}}"#, draft = Draft202012)]
struct EvaluateAdditionalItemsBesideSchemaItems;

#[jsonschema::validator(schema = r#"{"prefixItems": [{"type": "integer"}], "items": {"type": "string"}}"#, draft = Draft201909)]
struct EvaluatePrefixItemsDraft201909;

#[jsonschema::validator(schema = r#"{"items": {"minimum": 1, "maximum": 5}}"#, draft = Draft202012)]
struct EvaluateItemsRange;

#[jsonschema::validator(schema = r##"{"$defs": {"list": {"items": {"type": "number"}}}, "properties": {"a": {"$ref": "#/$defs/list"}, "b": {"$ref": "#/$defs/list"}}}"##, draft = Draft202012)]
struct EvaluateLeafItemsBelowTwoRefs;

#[jsonschema::validator(schema = r#"{"contains": {"type": "integer"}, "minContains": 2, "maxContains": 3}"#, draft = Draft202012)]
struct EvaluateContainsBounds;

#[jsonschema::validator(schema = r#"{"contains": {"type": "integer"}, "maxContains": 1}"#, draft = Draft202012)]
struct EvaluateContainsMax;

#[test_case(serde_json::json!(["a"]); "no match")]
fn test_contains_beside_max_contains_validate_parity(instance: serde_json::Value) {
    let schema = serde_json::json!({"contains": {"type": "integer"}, "maxContains": 1});
    assert_validate_parity_for(
        &schema,
        EvaluateContainsMax::is_valid(&instance),
        EvaluateContainsMax::validate(&instance),
        &instance,
    );
}

#[jsonschema::validator(schema = r#"{"contains": {"const": 1}, "minContains": 0}"#, draft = Draft201909)]
struct EvaluateContainsMinZeroDraft201909;

#[jsonschema::validator(schema = r#"{"contains": {"minimum": 2}, "minContains": 5}"#, draft = Draft7)]
struct EvaluateContainsDraft7;

#[jsonschema::validator(schema = r#"{"contains": {"type": "integer"}, "minItems": 1}"#, draft = Draft4)]
struct EvaluateContainsDraft4;

#[jsonschema::validator(schema = r##"{"title": "R", "if": {"$ref": "#"}, "maximum": 1}"##, draft = Draft202012)]
struct EvaluateRefCycleThroughRootAndIfAlone;

#[jsonschema::validator(schema = r##"{"properties": {"b": {"$ref": "#/$defs/a"}, "c": {"$ref": "#/$defs/b"}}, "$defs": {"a": {"minimum": 1, "if": {"$ref": "#/$defs/b"}}, "b": {"maximum": 1, "allOf": [{"$ref": "#/$defs/a"}]}}}"##, draft = Draft202012)]
struct EvaluateMutualRefCycleThroughIfAlone;

#[jsonschema::validator(schema = r##"{"$recursiveAnchor": true, "title": "R", "if": {"$recursiveRef": "#"}}"##, draft = Draft201909)]
struct EvaluateRecursiveRefInIfAlone;

// Without `if`, the runtime ignores `then` and `else`, leaving these references unresolved.
#[jsonschema::validator(schema = r##"{"then": {"$ref": "#/$defs/missing"}, "else": {"$ref": "#/$defs/missing"}, "minLength": 1}"##, draft = Draft202012)]
struct EvaluateBranchesWithoutIf;

#[jsonschema::validator(schema = r#"{"then": {"$ref": "https://example.invalid/schema"}, "else": {"$ref": "https://example.invalid/schema"}, "minLength": 1}"#, draft = Draft202012)]
struct EvaluateExternalBranchesWithoutIf;

#[jsonschema::validator(schema = r##"{"$recursiveAnchor": true, "propertyNames": {"additionalProperties": {}, "unevaluatedProperties": {"$recursiveRef": "#"}}}"##, draft = Draft201909)]
struct EvaluateRecursiveRefOnlyInPropertyNames;
#[jsonschema::validator(schema = r##"{"items": {"$ref": "#/$defs/a"}, "$defs": {"a": {"type": "integer"}}}"##, draft = Draft202012)]
struct EvaluateRefBelowItems;
#[jsonschema::validator(schema = r##"{"maximum": 1, "anyOf": [{"$ref": "#"}, {"type": "string"}]}"##, draft = Draft202012)]
struct EvaluateRefCycleThroughRootAndAnyOf;
#[jsonschema::validator(schema = r##"{"additionalProperties": false, "unevaluatedProperties": false}"##, draft = Draft202012)]
struct EvaluateUnevaluatedBesideAdditionalPropertiesFalse;
#[jsonschema::validator(schema = r##"{"prefixItems": [{"type": "integer"}], "unevaluatedItems": false}"##, draft = Draft202012)]
struct EvaluateUnevaluatedItemsFalse;
#[jsonschema::validator(schema = r##"{"anyOf": [{"properties": {"kind": {"const": "a"}, "v": {"type": "integer"}}, "required": ["kind"]}, {"properties": {"kind": {"const": "b"}, "v": {"type": "string"}}, "required": ["kind"]}, {"properties": {"kind": {"enum": ["c", "d"]}}, "required": ["kind"], "minProperties": 3}]}"##, draft = Draft202012)]
struct EvaluateDiscriminatedAnyOf;
#[jsonschema::validator(schema = r##"{"$schema": "https://json-schema.org/draft/2019-09/schema", "$id": "https://example.com/condition", "$recursiveAnchor": true, "properties": {"marker": {"type": "boolean"}, "t": {"$ref": "tree"}}, "$defs": {"tree": {"$id": "tree", "$recursiveAnchor": true, "if": {"properties": {"child": {"$recursiveRef": "#"}}}, "then": {"required": ["ok"]}}}}"##, draft = Draft201909)]
struct EvaluateRecursiveRefInIf;
#[jsonschema::validator(schema = r##"{"$schema": "https://json-schema.org/draft/2020-12/schema", "$id": "https://example.com/derived", "$ref": "base", "$defs": {"derived": {"$dynamicAnchor": "addons", "properties": {"bar": {"type": "string"}}}, "base": {"$id": "base", "unevaluatedProperties": false, "type": "object", "properties": {"foo": {"type": "string"}}, "$dynamicRef": "#addons", "$defs": {"defaultAddons": {"$dynamicAnchor": "addons"}}}}}"##, draft = Draft202012)]
struct EvaluateDynamicRefUnevaluatedProperties;
#[jsonschema::validator(schema = r#"{"properties":{"a":{"multi":true}},"multi":true}"#, keywords = { "multi" => crate::multi_error_factory })]
struct EvaluateCustomKeywordErrors;
#[jsonschema::validator(schema = r#"{"description":"strings-bad","title":"t"}"#, keywords = { "description" => crate::string_gate_factory })]
struct EvaluateCustomKeywordKnownName;
#[jsonschema::validator(schema = r#"{"$id":"http://example.com/root","properties":{"a":{"$id":"inner","multi/a~b":true}},"multi/a~b":true}"#, keywords = { "multi/a~b" => crate::multi_error_factory })]
struct EvaluateCustomKeywordEscapedName;
#[jsonschema::validator(schema = r#"{"type":"string","format":"currency"}"#, draft = Draft7, formats = { "currency" => crate::is_currency_format })]
struct EvaluateCustomFormat;
#[jsonschema::validator(schema = r#"{"format":"even","items":{"format":"even"}}"#, draft = Draft7, formats = { "even" => number(crate::is_even_number) })]
struct EvaluateNumberFormat;
#[jsonschema::validator(
    schema = r#"{"$schema":"json-schema:///meta/no-validation","properties":{"a":{"minimum":10,"type":"string"},"b":false},"minLength":2,"required":["c"]}"#,
    draft = Draft202012,
    resources = { "json-schema:///meta/no-validation" => { schema = r#"{"$id":"json-schema:///meta/no-validation","$schema":"https://json-schema.org/draft/2020-12/schema","$vocabulary":{"https://json-schema.org/draft/2020-12/vocab/core":true,"https://json-schema.org/draft/2020-12/vocab/applicator":true}}"# } }
)]
struct EvaluateNoValidationVocabulary;
#[jsonschema::validator(
    schema = r#"{"$schema":"json-schema:///meta/no-applicator","type":["array","object"],"items":{"type":"string"},"contains":{"type":"integer"},"properties":{"a":false},"if":{"title":"T"}}"#,
    draft = Draft202012,
    resources = { "json-schema:///meta/no-applicator" => { schema = r#"{"$id":"json-schema:///meta/no-applicator","$schema":"https://json-schema.org/draft/2020-12/schema","$vocabulary":{"https://json-schema.org/draft/2020-12/vocab/core":true,"https://json-schema.org/draft/2020-12/vocab/validation":true}}"# } }
)]
struct EvaluateNoApplicatorVocabulary;
#[jsonschema::validator(
    schema = r#"{"$schema":"json-schema:///meta/no-unevaluated","properties":{"a":{"type":"string"},"b":{"unevaluatedProperties":true,"unevaluatedItems":true}},"unevaluatedProperties":false,"unevaluatedItems":false}"#,
    draft = Draft202012,
    resources = { "json-schema:///meta/no-unevaluated" => { schema = r#"{"$id":"json-schema:///meta/no-unevaluated","$schema":"https://json-schema.org/draft/2020-12/schema","$vocabulary":{"https://json-schema.org/draft/2020-12/vocab/core":true,"https://json-schema.org/draft/2020-12/vocab/applicator":true,"https://json-schema.org/draft/2020-12/vocab/validation":true}}"# } }
)]
struct EvaluateNoUnevaluatedVocabulary;
#[jsonschema::validator(
    schema = r#"{"$schema":"json-schema:///meta/no-content","type":"string","contentEncoding":"base64","contentMediaType":"application/json","contentSchema":{"type":"integer"}}"#,
    draft = Draft202012,
    resources = { "json-schema:///meta/no-content" => { schema = r#"{"$id":"json-schema:///meta/no-content","$schema":"https://json-schema.org/draft/2020-12/schema","$vocabulary":{"https://json-schema.org/draft/2020-12/vocab/core":true,"https://json-schema.org/draft/2020-12/vocab/applicator":true,"https://json-schema.org/draft/2020-12/vocab/validation":true}}"# } }
)]
struct EvaluateNoContentVocabulary;
#[jsonschema::validator(
    schema = r##"{"$id": "http://example.com/root", "properties": {"a": {"$ref": "json-schema:///other"}, "b": {"$ref": "json-schema:///other#/$defs/s"}, "c": {"$ref": "json-schema:///never"}, "d": {"$id": "json-schema:///inner", "maxLength": 0}}, "propertyNames": {"$ref": "json-schema:///names"}}"##,
    resources = {
        "json-schema:///other" => { schema = r#"{"maxLength": 0, "$defs": {"s": {"minimum": 1}}}"# },
        "json-schema:///never" => { schema = "false" },
        "json-schema:///names" => { schema = r#"{"maxLength": 1}"# },
    },
    draft = Draft202012
)]
struct EvaluateResourcesUnderDefaultBase;

fn evaluation_outputs(evaluation: &jsonschema::Evaluation) -> [serde_json::Value; 6] {
    let annotations = evaluation
        .iter_annotations()
        .map(|entry| {
            serde_json::json!([
                entry.schema_location,
                entry.absolute_keyword_location.map(jsonschema::Uri::as_str),
                entry.instance_location.as_str(),
                format!("{:?}", segments(entry.instance_location)),
                entry.annotations.value()
            ])
        })
        .collect();
    let errors = evaluation
        .iter_errors()
        .map(|entry| {
            serde_json::json!([
                entry.schema_location,
                entry.absolute_keyword_location.map(jsonschema::Uri::as_str),
                entry.instance_location.as_str(),
                format!("{:?}", segments(entry.instance_location)),
                entry.error.to_string()
            ])
        })
        .collect();
    [
        serde_json::to_value(evaluation.list()).expect("list output serializes"),
        serde_json::to_value(evaluation.hierarchical()).expect("hierarchical output serializes"),
        serde_json::Value::Bool(evaluation.flag().valid),
        serde_json::Value::Array(annotations),
        serde_json::Value::Array(errors),
        output_units(evaluation.root()),
    ]
}

// Every unit below `unit`, read through `OutputUnit` accessors.
fn output_units(unit: jsonschema::OutputUnit<'_>) -> serde_json::Value {
    serde_json::json!({
        "valid": unit.valid(),
        "evaluationPath": unit.evaluation_path().as_str(),
        "schemaLocation": unit.schema_location(),
        "instanceLocation": unit.instance_location().as_str(),
        "annotations": unit.annotations().map(jsonschema::output::Annotations::value),
        "droppedAnnotations": unit.dropped_annotations().map(jsonschema::output::Annotations::value),
        "errors": unit
            .errors()
            .iter()
            .map(|error| [error.keyword(), error.message()])
            .collect::<Vec<_>>(),
        "details": unit.children().map(output_units).collect::<Vec<_>>(),
    })
}

type EvaluateFn = fn(&serde_json::Value) -> jsonschema::Evaluation;

#[test_case(EvaluateOnly::evaluate, serde_json::json!({"maxLength": 3, "minLength": 2, "type": "string"}), None, Draft::Draft202012 ; "evaluate_only")]
#[test_case(EvaluateDraft4Bounds::evaluate, serde_json::json!({"maximum": 5, "exclusiveMaximum": true, "minimum": 1, "exclusiveMinimum": true}), None, Draft::Draft4 ; "draft4_bounds")]
#[test_case(EvaluateUnknownMediaTypeDraft7::evaluate, serde_json::json!({"contentMediaType": "text/x-unknown"}), None, Draft::Draft7 ; "unknown_media_type_draft7")]
#[test_case(EvaluateUnknownEncodingDraft7::evaluate, serde_json::json!({"contentEncoding": "rot13"}), None, Draft::Draft7 ; "unknown_encoding_draft7")]
#[test_case(EvaluateUnknownEncodingJsonDraft7::evaluate, serde_json::json!({"contentEncoding": "rot13", "contentMediaType": "application/json"}), None, Draft::Draft7 ; "unknown_encoding_json_draft7")]
#[test_case(EvaluateObjectsAndPattern::evaluate, serde_json::json!({"required": ["a"], "maxProperties": 2, "minProperties": 1, "pattern": "^a"}), None, Draft::Draft202012 ; "objects_and_pattern")]
#[test_case(EvaluatePropertiesRequired::evaluate, serde_json::json!({"type": "object", "properties": {"b": {"type": "integer"}, "a": {}}, "required": ["a", "b"]}), None, Draft::Draft202012 ; "properties_required")]
#[test_case(EvaluateAdditionalTrueBesideArray::evaluate, serde_json::json!({"type": "array", "minItems": 1, "items": {}, "additionalProperties": true}), None, Draft::Draft202012 ; "additional_true_beside_array")]
#[test_case(EvaluatePatternsWithBase::evaluate, serde_json::json!({"patternProperties": {"^a/b~": {"type": "integer"}, "^ ": {}}, "additionalProperties": {"properties": {"a": false}}}), Some("https://example.com/root.json"), Draft::Draft202012 ; "patterns_with_base")]
#[test_case(EvaluatePropertyNamesDraft4::evaluate, serde_json::json!({"propertyNames": {"maxLength": 1}, "minProperties": 1}), None, Draft::Draft4 ; "property_names_draft4")]
#[test_case(EvaluatePrefixItems::evaluate, serde_json::json!({"prefixItems": [{"type": "integer"}, true], "items": {"type": "string"}}), None, Draft::Draft202012 ; "prefix_items")]
#[test_case(EvaluateTupleDraft201909::evaluate, serde_json::json!({"items": [{}, {}], "additionalItems": {"type": "string"}}), None, Draft::Draft201909 ; "tuple_draft2019")]
#[test_case(EvaluateAdditionalItemsBesideSchemaItems::evaluate, serde_json::json!({"items": {"type": "integer"}, "additionalItems": {"$id": "http://a b"}}), None, Draft::Draft202012 ; "additional_items_beside_schema_items")]
#[test_case(EvaluatePrefixItemsDraft201909::evaluate, serde_json::json!({"prefixItems": [{"type": "integer"}], "items": {"type": "string"}}), None, Draft::Draft201909 ; "prefix_items_draft2019")]
#[test_case(EvaluateItemsRange::evaluate, serde_json::json!({"items": {"minimum": 1, "maximum": 5}}), None, Draft::Draft202012 ; "items_range")]
#[test_case(EvaluateLeafItemsBelowTwoRefs::evaluate, serde_json::json!({"$defs": {"list": {"items": {"type": "number"}}}, "properties": {"a": {"$ref": "#/$defs/list"}, "b": {"$ref": "#/$defs/list"}}}), None, Draft::Draft202012 ; "leaf_items_below_two_refs")]
#[test_case(EvaluateContainsBounds::evaluate, serde_json::json!({"contains": {"type": "integer"}, "minContains": 2, "maxContains": 3}), None, Draft::Draft202012 ; "contains_bounds")]
#[test_case(EvaluateContainsMinZeroDraft201909::evaluate, serde_json::json!({"contains": {"const": 1}, "minContains": 0}), None, Draft::Draft201909 ; "contains_min_zero_draft2019")]
#[test_case(EvaluateContainsDraft7::evaluate, serde_json::json!({"contains": {"minimum": 2}, "minContains": 5}), None, Draft::Draft7 ; "contains_draft7")]
#[test_case(EvaluateContainsDraft4::evaluate, serde_json::json!({"contains": {"type": "integer"}, "minItems": 1}), None, Draft::Draft4 ; "contains_draft4")]
#[test_case(EvaluateRefCycleThroughRootAndIfAlone::evaluate, serde_json::json!({"title": "R", "if": {"$ref": "#"}, "maximum": 1}), None, Draft::Draft202012 ; "ref_cycle_through_root_and_if_alone")]
#[test_case(EvaluateMutualRefCycleThroughIfAlone::evaluate, serde_json::json!({"properties": {"b": {"$ref": "#/$defs/a"}, "c": {"$ref": "#/$defs/b"}}, "$defs": {"a": {"minimum": 1, "if": {"$ref": "#/$defs/b"}}, "b": {"maximum": 1, "allOf": [{"$ref": "#/$defs/a"}]}}}), None, Draft::Draft202012 ; "mutual_ref_cycle_through_if_alone")]
#[test_case(EvaluateRecursiveRefInIfAlone::evaluate, serde_json::json!({"$recursiveAnchor": true, "title": "R", "if": {"$recursiveRef": "#"}}), None, Draft::Draft201909 ; "recursive_ref_in_if_alone")]
#[test_case(EvaluateBranchesWithoutIf::evaluate, serde_json::json!({"then": {"$ref": "#/$defs/missing"}, "else": {"$ref": "#/$defs/missing"}, "minLength": 1}), None, Draft::Draft202012 ; "branches_without_if")]
#[test_case(EvaluateExternalBranchesWithoutIf::evaluate, serde_json::json!({"then": {"$ref": "https://example.invalid/schema"}, "else": {"$ref": "https://example.invalid/schema"}, "minLength": 1}), None, Draft::Draft202012 ; "external_branches_without_if")]
#[test_case(EvaluateRecursiveRefOnlyInPropertyNames::evaluate, serde_json::json!({"$recursiveAnchor": true, "propertyNames": {"additionalProperties": {}, "unevaluatedProperties": {"$recursiveRef": "#"}}}), None, Draft::Draft201909 ; "recursive_ref_only_in_property_names")]
#[test_case(EvaluateRefBelowItems::evaluate, serde_json::json!({"items": {"$ref": "#/$defs/a"}, "$defs": {"a": {"type": "integer"}}}), None, Draft::Draft202012 ; "ref_below_items")]
#[test_case(EvaluateUnevaluatedBesideAdditionalPropertiesFalse::evaluate, serde_json::json!({"additionalProperties": false, "unevaluatedProperties": false}), None, Draft::Draft202012 ; "unevaluated_properties_beside_additional_properties_false")]
#[test_case(EvaluateUnevaluatedItemsFalse::evaluate, serde_json::json!({"prefixItems": [{"type": "integer"}], "unevaluatedItems": false}), None, Draft::Draft202012 ; "unevaluated_items_false")]
#[test_case(EvaluateRecursiveRefInIf::evaluate, serde_json::json!({"$schema": "https://json-schema.org/draft/2019-09/schema", "$id": "https://example.com/condition", "$recursiveAnchor": true, "properties": {"marker": {"type": "boolean"}, "t": {"$ref": "tree"}}, "$defs": {"tree": {"$id": "tree", "$recursiveAnchor": true, "if": {"properties": {"child": {"$recursiveRef": "#"}}}, "then": {"required": ["ok"]}}}}), None, Draft::Draft201909 ; "recursive_ref_in_if")]
#[test_case(EvaluateDynamicRefUnevaluatedProperties::evaluate, serde_json::json!({"$schema": "https://json-schema.org/draft/2020-12/schema", "$id": "https://example.com/derived", "$ref": "base", "$defs": {"derived": {"$dynamicAnchor": "addons", "properties": {"bar": {"type": "string"}}}, "base": {"$id": "base", "unevaluatedProperties": false, "type": "object", "properties": {"foo": {"type": "string"}}, "$dynamicRef": "#addons", "$defs": {"defaultAddons": {"$dynamicAnchor": "addons"}}}}}), None, Draft::Draft202012 ; "dynamic_ref_unevaluated_properties")]
#[test_case(EvaluateDiscriminatedAnyOf::evaluate, serde_json::json!({"anyOf": [{"properties": {"kind": {"const": "a"}, "v": {"type": "integer"}}, "required": ["kind"]}, {"properties": {"kind": {"const": "b"}, "v": {"type": "string"}}, "required": ["kind"]}, {"properties": {"kind": {"enum": ["c", "d"]}}, "required": ["kind"], "minProperties": 3}]}), None, Draft::Draft202012 ; "discriminated_any_of")]
#[test_case(EvaluateRefCycleThroughRootAndAnyOf::evaluate, serde_json::json!({"maximum": 1, "anyOf": [{"$ref": "#"}, {"type": "string"}]}), None, Draft::Draft202012 ; "ref_cycle_through_root_and_any_of")]
fn test_evaluate_matches_runtime(
    evaluate: EvaluateFn,
    schema: serde_json::Value,
    base_uri: Option<&str>,
    draft: Draft,
) {
    let mut options = jsonschema::options().with_draft(draft);
    if let Some(base_uri) = base_uri {
        options = options.with_base_uri(base_uri);
    }
    let runtime = options.build(&schema).expect("valid schema");
    assert_evaluations_match(evaluate, &runtime);
}

#[test_case(EvaluateNoValidationVocabulary::evaluate, serde_json::json!({"$schema": "json-schema:///meta/no-validation", "properties": {"a": {"minimum": 10, "type": "string"}, "b": false}, "minLength": 2, "required": ["c"]}), &[("json-schema:///meta/no-validation", r#"{"$id":"json-schema:///meta/no-validation","$schema":"https://json-schema.org/draft/2020-12/schema","$vocabulary":{"https://json-schema.org/draft/2020-12/vocab/core":true,"https://json-schema.org/draft/2020-12/vocab/applicator":true}}"#)], Draft::Draft202012 ; "no_validation_vocabulary")]
#[test_case(EvaluateNoApplicatorVocabulary::evaluate, serde_json::json!({"$schema": "json-schema:///meta/no-applicator", "type": ["array", "object"], "items": {"type": "string"}, "contains": {"type": "integer"}, "properties": {"a": false}, "if": {"title": "T"}}), &[("json-schema:///meta/no-applicator", r#"{"$id":"json-schema:///meta/no-applicator","$schema":"https://json-schema.org/draft/2020-12/schema","$vocabulary":{"https://json-schema.org/draft/2020-12/vocab/core":true,"https://json-schema.org/draft/2020-12/vocab/validation":true}}"#)], Draft::Draft202012 ; "no_applicator_vocabulary")]
#[test_case(EvaluateNoUnevaluatedVocabulary::evaluate, serde_json::json!({"$schema": "json-schema:///meta/no-unevaluated", "properties": {"a": {"type": "string"}, "b": {"unevaluatedProperties": true, "unevaluatedItems": true}}, "unevaluatedProperties": false, "unevaluatedItems": false}), &[("json-schema:///meta/no-unevaluated", r#"{"$id":"json-schema:///meta/no-unevaluated","$schema":"https://json-schema.org/draft/2020-12/schema","$vocabulary":{"https://json-schema.org/draft/2020-12/vocab/core":true,"https://json-schema.org/draft/2020-12/vocab/applicator":true,"https://json-schema.org/draft/2020-12/vocab/validation":true}}"#)], Draft::Draft202012 ; "no_unevaluated_vocabulary")]
#[test_case(EvaluateNoContentVocabulary::evaluate, serde_json::json!({"$schema": "json-schema:///meta/no-content", "type": "string", "contentEncoding": "base64", "contentMediaType": "application/json", "contentSchema": {"type": "integer"}}), &[("json-schema:///meta/no-content", r#"{"$id":"json-schema:///meta/no-content","$schema":"https://json-schema.org/draft/2020-12/schema","$vocabulary":{"https://json-schema.org/draft/2020-12/vocab/core":true,"https://json-schema.org/draft/2020-12/vocab/applicator":true,"https://json-schema.org/draft/2020-12/vocab/validation":true}}"#)], Draft::Draft202012 ; "no_content_vocabulary")]
#[test_case(EvaluateResourcesUnderDefaultBase::evaluate, serde_json::json!({"$id": "http://example.com/root", "properties": {"a": {"$ref": "json-schema:///other"}, "b": {"$ref": "json-schema:///other#/$defs/s"}, "c": {"$ref": "json-schema:///never"}, "d": {"$id": "json-schema:///inner", "maxLength": 0}}, "propertyNames": {"$ref": "json-schema:///names"}}), &[("json-schema:///other", r#"{"maxLength": 0, "$defs": {"s": {"minimum": 1}}}"#), ("json-schema:///never", "false"), ("json-schema:///names", r#"{"maxLength": 1}"#)], Draft::Draft202012 ; "resources_under_default_base")]
fn test_evaluate_with_resources_matches_runtime(
    evaluate: EvaluateFn,
    schema: serde_json::Value,
    resources: &[(&str, &str)],
    draft: Draft,
) {
    let contents: Vec<(&str, serde_json::Value)> = resources
        .iter()
        .map(|(uri, schema)| (*uri, serde_json::from_str(schema).expect("valid JSON")))
        .collect();
    let mut registry = jsonschema::Registry::new();
    for (uri, schema) in &contents {
        registry = registry
            .add(*uri, schema)
            .expect("resource should be accepted");
    }
    let registry = registry.prepare().expect("registry builds");
    let runtime = jsonschema::options()
        .with_draft(draft)
        .with_registry(&registry)
        .build(&schema)
        .expect("valid schema");
    assert_evaluations_match(evaluate, &runtime);
}

#[test_case(EvaluateCustomKeywordErrors::evaluate, serde_json::json!({"properties": {"a": {"multi": true}}, "multi": true}), |options| options.with_keyword("multi", multi_error_factory) ; "custom_keyword_errors")]
#[test_case(EvaluateCustomKeywordKnownName::evaluate, serde_json::json!({"description": "strings-bad", "title": "t"}), |options| options.with_keyword("description", string_gate_factory) ; "custom_keyword_known_name")]
#[test_case(EvaluateCustomKeywordEscapedName::evaluate, serde_json::json!({"$id": "http://example.com/root", "properties": {"a": {"$id": "inner", "multi/a~b": true}}, "multi/a~b": true}), |options| options.with_keyword("multi/a~b", multi_error_factory) ; "custom_keyword_escaped_name")]
#[test_case(EvaluateCustomFormat::evaluate, serde_json::json!({"type": "string", "format": "currency"}), |options| options.with_draft(Draft::Draft7).with_format("currency", is_currency_format) ; "custom_format")]
#[test_case(EvaluateNumberFormat::evaluate, serde_json::json!({"format": "even", "items": {"format": "even"}}), |options| options.with_draft(Draft::Draft7).with_number_format("even", is_even_number) ; "number_format")]
fn test_evaluate_with_options_matches_runtime(
    evaluate: EvaluateFn,
    schema: serde_json::Value,
    configure: fn(jsonschema::ValidationOptions) -> jsonschema::ValidationOptions,
) {
    let runtime = configure(jsonschema::options())
        .build(&schema)
        .expect("valid schema");
    assert_evaluations_match(evaluate, &runtime);
}

// Enough units below the same `$ref`s to cache their evaluation paths, each `$ref` below two others.
#[jsonschema::validator(
    schema = r##"{"$defs": {"node": {"properties": {"v": {"$ref": "#/$defs/leaf"}, "w": {"$ref": "#/$defs/node/$defs/inner"}}, "$defs": {"inner": {"$ref": "#/$defs/leaf"}}}, "leaf": {"type": "integer", "minimum": 0}}, "items": {"allOf": [{"$ref": "#/$defs/node"}, {"$ref": "#/$defs/node"}]}}"##
)]
struct EvaluateManyRefVisits;

#[test]
fn test_evaluate_matches_runtime_with_cached_evaluation_paths() {
    let schema = serde_json::json!({"$defs": {"node": {"properties": {"v": {"$ref": "#/$defs/leaf"}, "w": {"$ref": "#/$defs/node/$defs/inner"}}, "$defs": {"inner": {"$ref": "#/$defs/leaf"}}}, "leaf": {"type": "integer", "minimum": 0}}, "items": {"allOf": [{"$ref": "#/$defs/node"}, {"$ref": "#/$defs/node"}]}});
    let runtime = jsonschema::validator_for(&schema).expect("valid schema");
    let instance = serde_json::Value::Array(
        (0..3000_i64)
            .map(|index| serde_json::json!({"v": index % 7 - 1, "w": index % 5 - 1}))
            .collect(),
    );
    assert_eq!(
        evaluation_outputs(&EvaluateManyRefVisits::evaluate(&instance)),
        evaluation_outputs(&runtime.evaluate(&instance)),
    );
}

// `dependencies` takes the errors of the generated `iter_errors`: more than a few, and items with
// none.
#[jsonschema::validator(
    schema = r#"{"dependencies": {"a": ["b"]}, "items": {"minimum": 10}}"#,
    draft = Draft7
)]
struct EvaluateManyErrorsBesideDependencies;

#[test]
fn test_evaluate_matches_runtime_with_many_errors_beside_dependencies() {
    let schema = serde_json::json!({"dependencies": {"a": ["b"]}, "items": {"minimum": 10}});
    let runtime = jsonschema::draft7::new(&schema).expect("valid schema");
    let instance = serde_json::Value::Array((0..20_i64).map(serde_json::Value::from).collect());
    assert_eq!(
        evaluation_outputs(&EvaluateManyErrorsBesideDependencies::evaluate(&instance)),
        evaluation_outputs(&runtime.evaluate(&instance)),
    );
}

#[jsonschema::validator(schema = r#"{"properties": {"a": true, "b": {"type": "integer"}}}"#)]
struct EvaluatePropertiesAnnotation;

// The names `properties` annotates read the same however the annotation is first used.
#[test]
fn test_evaluate_properties_annotation_matches_runtime() {
    let runtime = jsonschema::validator_for(
        &serde_json::json!({"properties": {"a": true, "b": {"type": "integer"}}}),
    )
    .expect("valid schema");
    let instance = serde_json::json!({"a": 1, "b": 2, "c": 3});
    let names = serde_json::json!(["a", "b"]);
    let runtime_evaluation = runtime.evaluate(&instance);
    let expected: Vec<_> = runtime_evaluation
        .iter_annotations()
        .map(|entry| entry.annotations)
        .collect();

    let evaluation = EvaluatePropertiesAnnotation::evaluate(&instance);
    let serialized: Vec<_> = evaluation
        .iter_annotations()
        .map(|entry| entry.annotations)
        .collect();
    assert_eq!(
        serde_json::to_value(&serialized).expect("serializable"),
        serde_json::to_value(&expected).expect("serializable")
    );

    let evaluation = EvaluatePropertiesAnnotation::evaluate(&instance);
    let compared: Vec<_> = evaluation
        .iter_annotations()
        .map(|entry| entry.annotations.clone())
        .collect();
    assert_eq!(compared.iter().collect::<Vec<_>>(), expected);
    assert_eq!(
        format!("{:?}", compared.iter().collect::<Vec<_>>()),
        format!("{expected:?}")
    );
    let shared = compared.clone();
    let while_shared: Vec<_> = compared
        .into_iter()
        .map(jsonschema::output::Annotations::into_inner)
        .collect();
    assert_eq!(while_shared, std::slice::from_ref(&names));
    let once_unique: Vec<_> = shared
        .into_iter()
        .map(jsonschema::output::Annotations::into_inner)
        .collect();
    assert_eq!(once_unique, std::slice::from_ref(&names));

    let unread: Vec<_> = EvaluatePropertiesAnnotation::evaluate(&instance)
        .iter_annotations()
        .map(|entry| entry.annotations.clone().into_inner())
        .collect();
    assert_eq!(unread, std::slice::from_ref(&names));

    let outliving_the_evaluation: Vec<_> = EvaluatePropertiesAnnotation::evaluate(&instance)
        .iter_annotations()
        .map(|entry| entry.annotations.clone())
        .collect();
    let outliving_the_evaluation: Vec<_> = outliving_the_evaluation
        .into_iter()
        .map(jsonschema::output::Annotations::into_inner)
        .collect();
    assert_eq!(outliving_the_evaluation, [names]);
}

fn assert_evaluations_match(evaluate: EvaluateFn, runtime: &jsonschema::Validator) {
    for instance in [
        serde_json::json!(null),
        serde_json::json!({"a": [1, "x"]}),
        serde_json::json!(5),
        serde_json::json!("a"),
        serde_json::json!("ab"),
        serde_json::json!("abcd"),
        serde_json::json!(0),
        serde_json::json!(1),
        serde_json::json!(2),
        serde_json::json!(6),
        serde_json::json!([1, 1]),
        serde_json::json!([1, 2, 3]),
        serde_json::json!({}),
        serde_json::json!({"a": 1, "b": 2, "c": 3}),
        serde_json::json!("a@b.c"),
        serde_json::json!("MQ=="),
        serde_json::json!("ew=="),
        serde_json::json!("!!"),
        serde_json::json!({"a": "x", "b": 1, "c": 2, "d": null, "e~/f": "", "s p": 1, "^a": {"b": 1}}),
        serde_json::json!({"^a": {"b": 3, "c": 1}, "s p": "x", "e~/f": "y"}),
        serde_json::json!({"a": 1, "b": "x", "xy": "q", "x": "", "c": 2, "ab": "3", "12": 1, "3": 5, "a/b~": "n", " ": 0}),
        serde_json::json!({"c": "x", "ca": 1, "d": {"a": 1}, "e": {"b": 2}}),
        serde_json::json!({"a": {"bb": 1, "c": 2}, "x@y.z": 1, "B": 2}),
        serde_json::json!({"a": 1, "c": 2, "e": 3}),
        serde_json::json!({"a": 1, "x": 1, "d": 1, "f": 1}),
        serde_json::json!([]),
        serde_json::json!(["x"]),
        serde_json::json!([1, "a", 3]),
        serde_json::json!([1, 2, "a", "b"]),
        serde_json::json!([{"a": 1}, {"a": "x"}, 5]),
        serde_json::json!([1, 1, 1, 1, "x"]),
        serde_json::json!([{"a": 2}, {"b": 1}, {"a": 3}]),
        serde_json::json!({"a": 1, "b": 1}),
        serde_json::json!({"b": 2}),
        serde_json::json!(true),
        serde_json::json!({"foo": "x"}),
        serde_json::json!({"next": {"next": {"v": "x"}}}),
        serde_json::json!({"next": {"v": 1}, "v": 2}),
        serde_json::json!({"a": 1, "b": "x"}),
        serde_json::json!({"abcd": 1, "ab": 2}),
        serde_json::json!({"a": 1, "c": {"a": 1, "c": {"b": 2, "c": 5}}}),
        serde_json::json!({"a": 1, "c": {"b": 1, "c": {"a": 1, "c": "x"}}}),
        // More members than the runtime scans before looking declared names up instead.
        serde_json::json!({"a": 1, "b": "x", "c": 1, "d": 1, "e": 1, "f": 1, "g": 1, "h": 1, "i": 1, "j": 1}),
        serde_json::json!({"foo": {"bar": 1}}),
        serde_json::json!({"foo": {"bar": 5}}),
        serde_json::json!({"a": {"n": 1}, "b": 2}),
        serde_json::json!({"a": {"n": "s"}, "b": "x"}),
        serde_json::json!({"a": {"y": "x", "b": 1}}),
        serde_json::json!({"a": {"b": 4}}),
        serde_json::json!({"x1": 1, "x2": 5, "a": 1}),
        serde_json::json!({"o": {"p": 1, "q": 2}}),
        serde_json::json!({"a": "s", "b": 1, "c": 2}),
        serde_json::json!({"a": 1, "c": 1}),
        serde_json::json!(["s", 1, 2]),
        serde_json::json!([1, "a", "b"]),
        serde_json::json!(["a", "b", 3]),
        serde_json::json!({"list": [1, 2]}),
        serde_json::json!({"list": ["a"]}),
        serde_json::json!(["foo", 42]),
        serde_json::json!(["foo", "bar"]),
        serde_json::json!({"t": {"child": {"marker": 1}}}),
        serde_json::json!({"t": {"child": {"marker": true}}}),
        serde_json::json!({"t": {"child": {"t": {"child": {"marker": "x"}}}}}),
        serde_json::json!({"t": {"child": {"marker": 1, "ok": 1}, "ok": 1}}),
        serde_json::json!({"foo": "x", "bar": "y"}),
        serde_json::json!({"foo": "x", "bar": "y", "baz": 1}),
        serde_json::json!({"l": [1]}),
        serde_json::json!({"l": [{}]}),
        serde_json::json!({"foo": 1, "bar": 2}),
        serde_json::json!({"a": "xyzw"}),
        serde_json::json!({"a": 1}),
        serde_json::json!({"a": {"b": 1}}),
        serde_json::json!({"kind": "a", "v": 1}),
        serde_json::json!({"kind": "a", "v": "x"}),
        serde_json::json!({"kind": "b", "v": "x"}),
        serde_json::json!({"kind": "c", "v": 1, "w": 2}),
        serde_json::json!({"kind": "a", "v": 1, "w": 2}),
        serde_json::json!({"kind": "z"}),
        serde_json::json!({"kind": 1}),
        serde_json::json!(3),
        serde_json::json!(200),
        serde_json::json!("$12"),
        serde_json::json!("$"),
        serde_json::json!("x"),
        serde_json::json!("a@b"),
        serde_json::json!("0aF"),
        serde_json::json!("zz"),
        serde_json::json!("p:{}"),
        serde_json::json!("p:{"),
        serde_json::json!("q"),
        serde_json::json!({"c": {"d": {"next": {"marker": 1}}}}),
        serde_json::json!({"c": {"d": {"next": {"marker": true}}, "x": 1}}),
        serde_json::json!([1, 2.5, 3]),
        serde_json::json!([1, "x", 3, 4]),
        serde_json::json!(["x", 1, 2, "y"]),
        serde_json::json!(["a", 1, "b", 3]),
        serde_json::json!([1, 2, 7, 3]),
        serde_json::json!([1, "a", "b", 2, "c"]),
        serde_json::json!([1, 2, 0, 3, 4]),
        serde_json::json!(["a@b.c", "x"]),
        serde_json::json!([[1, 2], [], [3, "x", 4]]),
        serde_json::json!([[1, 2], [3, 4, 5], [6, "x"]]),
        serde_json::json!({"a": [1, 2], "b": [3, "x", 4]}),
        serde_json::json!({"a": [1, 2], "b": [3, 4]}),
    ] {
        assert_eq!(
            evaluation_outputs(&evaluate(&instance)),
            evaluation_outputs(&runtime.evaluate(&instance)),
        );
    }
}

// `inner` is the schema every reference below names; `outer` is the outermost `item` in scope.
#[jsonschema::validator(
    schema = r##"{"$schema":"https://json-schema.org/draft/2020-12/schema","$id":"https://example.com/root","$ref":"inner#item","$defs":{"outer":{"$dynamicAnchor":"item","type":"null"},"inner":{"$id":"inner","$dynamicAnchor":"item","type":"string"}}}"##
)]
struct RefToDynamicAnchorValidator;

#[test_case(RefToDynamicAnchorValidator::is_valid, serde_json::json!("a"), serde_json::json!(null); "ref is static")]
fn ref_to_dynamic_anchor_ignores_dynamic_scope(
    is_valid: fn(&serde_json::Value) -> bool,
    valid: serde_json::Value,
    invalid: serde_json::Value,
) {
    assert!(is_valid(&valid));
    assert!(!is_valid(&invalid));
}

#[jsonschema::validator(
    schema = r##"{"$schema":"http://json-schema.org/draft-07/schema#","$id":"https://example.com/root#main","properties":{"child":{"$ref":"#main"},"count":{"$ref":"count#own"}},"definitions":{"count":{"$id":"count#own","items":{"$ref":"#/definitions/item"},"definitions":{"item":{"type":"integer"}}}},"type":"object"}"##
)]
struct IdentifierWithFragmentValidator;

#[test_case(serde_json::json!({"count": ["x"]}), false; "reference below a nested identifier rejects")]
fn references_below_an_identifier_with_a_fragment(instance: serde_json::Value, expected: bool) {
    assert_eq!(
        IdentifierWithFragmentValidator::is_valid(&instance),
        expected
    );
}

#[jsonschema::validator(path = "tests/many_same_length_names.json")]
struct ManySameLengthNamesValidator;

#[test_case(&[] ; "every member matches its own property")]
#[test_case(&[("name_000", serde_json::json!(1))] ; "first property rejects")]
fn many_same_length_names_match_runtime(changes: &[(&str, serde_json::Value)]) {
    let schema: serde_json::Value =
        serde_json::from_str(include_str!("many_same_length_names.json")).expect("valid JSON");
    let mut members: serde_json::Map<String, serde_json::Value> = (0..260)
        .map(|index| (format!("name_{index:03}"), serde_json::json!(index)))
        .collect();
    for (name, value) in changes {
        members.insert((*name).to_owned(), value.clone());
    }
    let instance = serde_json::Value::Object(members);
    let runtime = jsonschema::validator_for(&schema).expect("valid schema");
    assert_validate_parity(
        ManySameLengthNamesValidator::is_valid(&instance),
        ManySameLengthNamesValidator::validate(&instance),
        &runtime,
        &instance,
    );
    assert_iter_errors_parity(
        ManySameLengthNamesValidator::iter_errors(&instance),
        &runtime,
        &instance,
    );
}

// Property schemas that accept anything leave `additionalProperties: false` the only check.
#[jsonschema::validator(path = "tests/many_same_length_known_names.json")]
struct ManySameLengthKnownNamesValidator;

#[test_case(None ; "every member declared")]
#[test_case(Some("name_26") ; "undeclared member")]
fn many_same_length_known_names_match_runtime(extra: Option<&str>) {
    let schema: serde_json::Value =
        serde_json::from_str(include_str!("many_same_length_known_names.json"))
            .expect("valid JSON");
    let mut members: serde_json::Map<String, serde_json::Value> = (0..260)
        .map(|index| (format!("name_{index:03}"), serde_json::json!(index)))
        .collect();
    if let Some(name) = extra {
        members.insert(name.to_owned(), serde_json::Value::Null);
    }
    let instance = serde_json::Value::Object(members);
    let runtime = jsonschema::validator_for(&schema).expect("valid schema");
    assert_validate_parity(
        ManySameLengthKnownNamesValidator::is_valid(&instance),
        ManySameLengthKnownNamesValidator::validate(&instance),
        &runtime,
        &instance,
    );
    assert_iter_errors_parity(
        ManySameLengthKnownNamesValidator::iter_errors(&instance),
        &runtime,
        &instance,
    );
}

struct RunOnDrop(Box<dyn Fn()>);

impl Drop for RunOnDrop {
    fn drop(&mut self) {
        (self.0)();
    }
}

thread_local! {
    static AT_THREAD_EXIT: std::cell::RefCell<Option<RunOnDrop>> =
        const { std::cell::RefCell::new(None) };
}

// The results of `run` in a thread and in a destructor of that thread, which drops what `run` kept
// for the thread first.
fn before_and_at_thread_exit<T: Send + 'static>(run: impl Fn() -> T + Send + 'static) -> Vec<T> {
    let (sender, receiver) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let run = std::rc::Rc::new(move || sender.send(run()).expect("the test receives it"));
        AT_THREAD_EXIT.set(Some(RunOnDrop(Box::new({
            let run = std::rc::Rc::clone(&run);
            move || run()
        }))));
        run();
    })
    .join()
    .expect("the thread exits");
    receiver.iter().collect()
}

fn error_report(error: &jsonschema::ValidationError<'_>) -> serde_json::Value {
    serde_json::json!([
        error.to_string(),
        error.schema_path().as_str(),
        error.evaluation_path().as_str(),
        error.instance_path().as_str(),
    ])
}

#[jsonschema::validator(schema = r#"{"items":{"format":"uri"}}"#, draft = Draft7)]
struct UriFormats;

#[jsonschema::validator(schema = r#"{"format":"regex"}"#, draft = Draft7)]
struct RegexFormat;

#[test_case(UriFormats::is_valid, UriFormats::validate, UriFormats::iter_errors, UriFormats::evaluate, serde_json::json!(["https://example.com", "not a uri"]) ; "uri_formats")]
#[test_case(RegexFormat::is_valid, RegexFormat::validate, RegexFormat::iter_errors, RegexFormat::evaluate, serde_json::json!("[a") ; "regex_format")]
#[test_case(EngineSyntaxRegexFormatValidator::is_valid, EngineSyntaxRegexFormatValidator::validate, EngineSyntaxRegexFormatValidator::iter_errors, EngineSyntaxRegexFormatValidator::evaluate, serde_json::json!("(?<=a)b") ; "regex_format_of_the_engine")]
#[test_case(RefCycleUnderTwoDynamicScopes::is_valid, RefCycleUnderTwoDynamicScopes::validate, RefCycleUnderTwoDynamicScopes::iter_errors, RefCycleUnderTwoDynamicScopes::evaluate, serde_json::json!({"a": {"b": 1, "c": 2}}) ; "dynamic_scopes")]
#[test_case(UnfinishedSharedErrorValidator::is_valid, UnfinishedSharedErrorValidator::validate, UnfinishedSharedErrorValidator::iter_errors, UnfinishedSharedErrorValidator::evaluate, serde_json::json!("abc") ; "unfinished_match_with_a_shared_error")]
#[cfg_attr(feature = "arbitrary-precision", test_case(ArbitraryPrecisionMultipleOfBigFracValidator::is_valid, ArbitraryPrecisionMultipleOfBigFracValidator::validate, ArbitraryPrecisionMultipleOfBigFracValidator::iter_errors, ArbitraryPrecisionMultipleOfBigFracValidator::evaluate, serde_json::json!(0.25) ; "fractional_multiple_of"))]
#[cfg_attr(target_arch = "wasm32", ignore = "wasm targets have no threads")]
fn test_results_at_thread_exit(
    is_valid: IsValidFn,
    validate: ValidateFn,
    iter_errors: IterErrorsFn,
    evaluate: EvaluateFn,
    instance: serde_json::Value,
) {
    let report = move || {
        serde_json::json!([
            is_valid(&instance),
            validate(&instance).err().as_ref().map(error_report),
            iter_errors(&instance)
                .map(|error| error_report(&error))
                .collect::<Vec<_>>(),
            evaluation_outputs(&evaluate(&instance)),
        ])
    };
    let expected = report();
    assert_eq!(
        before_and_at_thread_exit(report),
        [expected.clone(), expected]
    );
}

// `either` runs `tree` on one instance under a scope binding `leaf` to strings, then to numbers.
#[jsonschema::validator(
    schema = r##"{"$schema":"https://json-schema.org/draft/2020-12/schema","$id":"https://example.com/root","$ref":"either","$defs":{"either":{"$id":"either","oneOf":[{"$ref":"strings"},{"$ref":"numbers"}],"properties":{"either":{"$ref":"#"}},"patternProperties":{"^either":{"$ref":"#"}}},"strings":{"$id":"strings","$ref":"tree","$defs":{"leaf":{"$dynamicAnchor":"leaf","type":"string"}}},"numbers":{"$id":"numbers","$ref":"tree","$defs":{"leaf":{"$dynamicAnchor":"leaf","type":"number"}}},"tree":{"$id":"tree","properties":{"c":{"$ref":"#"}},"patternProperties":{"^c":{"$ref":"#"}},"additionalProperties":{"$dynamicRef":"#leaf"},"$defs":{"leaf":{"$dynamicAnchor":"leaf"}}}}}"##
)]
struct RefCycleOverTwoDynamicScopes;

// Without the results kept for the run, the work grows by a constant factor at every level. Each
// result answers for its dynamic scope alone.

#[test_case(RecursiveScopeTwoPaths::is_valid, chain_of_c(64) ; "recursive_two_paths")]
#[test_case(SharedTargetsInAllOf::is_valid, serde_json::json!(1) ; "shared_targets_on_a_number")]
#[test_case(RefCycleOverTwoDynamicScopes::is_valid, chain_of_c_to(8, serde_json::json!("a")) ; "two_dynamic_scopes")]
#[cfg_attr(target_arch = "wasm32", ignore = "wasm targets have no threads")]
fn test_ref_cycle_keeps_results_at_thread_exit(is_valid: IsValidFn, instance: serde_json::Value) {
    assert_eq!(
        before_and_at_thread_exit(move || is_valid(&instance)),
        [true, true]
    );
}

// Every keyword validates the subschema below it and also checks what that one evaluates, so
// validating it each time never finishes.
#[jsonschema::validator(
    schema = r##"{"$schema":"https://json-schema.org/draft/2020-12/schema","anyOf":[{"properties":{"a":{"type":"integer"}},"anyOf":[{"anyOf":[{"anyOf":[{"anyOf":[{"anyOf":[{"anyOf":[{"anyOf":[{"anyOf":[{"anyOf":[{"anyOf":[{"anyOf":[{"anyOf":[{"anyOf":[{"anyOf":[{"anyOf":[{"anyOf":[{"anyOf":[{"anyOf":[{"anyOf":[{"anyOf":[{"anyOf":[{"anyOf":[{"anyOf":[{"anyOf":[{"anyOf":[{"anyOf":[{"anyOf":[{"anyOf":[{"anyOf":[{"anyOf":[{"anyOf":[{"anyOf":[{"anyOf":[{"anyOf":[{"anyOf":[{"anyOf":[{"anyOf":[{"anyOf":[{"anyOf":[{"anyOf":[{"properties":{"a":{"type":"integer"}}}],"unevaluatedProperties":false}],"unevaluatedProperties":false}],"unevaluatedProperties":false}],"unevaluatedProperties":false}],"unevaluatedProperties":false}],"unevaluatedProperties":false}],"unevaluatedProperties":false}],"unevaluatedProperties":false}],"unevaluatedProperties":false}],"unevaluatedProperties":false}],"unevaluatedProperties":false}],"unevaluatedProperties":false}],"unevaluatedProperties":false}],"unevaluatedProperties":false}],"unevaluatedProperties":false}],"unevaluatedProperties":false}],"unevaluatedProperties":false}],"unevaluatedProperties":false}],"unevaluatedProperties":false}],"unevaluatedProperties":false}],"unevaluatedProperties":false}],"unevaluatedProperties":false}],"unevaluatedProperties":false}],"unevaluatedProperties":false}],"unevaluatedProperties":false}],"unevaluatedProperties":false}],"unevaluatedProperties":false}],"unevaluatedProperties":false}],"unevaluatedProperties":false}],"unevaluatedProperties":false}],"unevaluatedProperties":false}],"unevaluatedProperties":false}],"unevaluatedProperties":false}],"unevaluatedProperties":false}],"unevaluatedProperties":false}],"unevaluatedProperties":false}],"unevaluatedProperties":false}],"unevaluatedProperties":false}],"unevaluatedProperties":false}],"unevaluatedProperties":false},true],"unevaluatedProperties":false}"##
)]
struct NestedUnevaluatedProperties;

#[jsonschema::validator(
    schema = r##"{"$schema":"https://json-schema.org/draft/2020-12/schema","anyOf":[{"prefixItems":[{"type":"integer"}],"anyOf":[{"anyOf":[{"anyOf":[{"anyOf":[{"anyOf":[{"anyOf":[{"anyOf":[{"anyOf":[{"anyOf":[{"anyOf":[{"anyOf":[{"anyOf":[{"anyOf":[{"anyOf":[{"anyOf":[{"anyOf":[{"anyOf":[{"anyOf":[{"anyOf":[{"anyOf":[{"anyOf":[{"anyOf":[{"anyOf":[{"anyOf":[{"anyOf":[{"anyOf":[{"anyOf":[{"anyOf":[{"anyOf":[{"anyOf":[{"anyOf":[{"anyOf":[{"anyOf":[{"anyOf":[{"anyOf":[{"anyOf":[{"anyOf":[{"anyOf":[{"anyOf":[{"anyOf":[{"prefixItems":[{"type":"integer"}]}],"unevaluatedItems":false}],"unevaluatedItems":false}],"unevaluatedItems":false}],"unevaluatedItems":false}],"unevaluatedItems":false}],"unevaluatedItems":false}],"unevaluatedItems":false}],"unevaluatedItems":false}],"unevaluatedItems":false}],"unevaluatedItems":false}],"unevaluatedItems":false}],"unevaluatedItems":false}],"unevaluatedItems":false}],"unevaluatedItems":false}],"unevaluatedItems":false}],"unevaluatedItems":false}],"unevaluatedItems":false}],"unevaluatedItems":false}],"unevaluatedItems":false}],"unevaluatedItems":false}],"unevaluatedItems":false}],"unevaluatedItems":false}],"unevaluatedItems":false}],"unevaluatedItems":false}],"unevaluatedItems":false}],"unevaluatedItems":false}],"unevaluatedItems":false}],"unevaluatedItems":false}],"unevaluatedItems":false}],"unevaluatedItems":false}],"unevaluatedItems":false}],"unevaluatedItems":false}],"unevaluatedItems":false}],"unevaluatedItems":false}],"unevaluatedItems":false}],"unevaluatedItems":false}],"unevaluatedItems":false}],"unevaluatedItems":false}],"unevaluatedItems":false}],"unevaluatedItems":false},true],"unevaluatedItems":false}"##
)]
struct NestedUnevaluatedItems;

#[jsonschema::validator(
    schema = r##"{"$schema":"https://json-schema.org/draft/2020-12/schema","$defs":{"d0":{"properties":{"a":{"type":"integer"}},"anyOf":[{"$ref":"#/$defs/d1"}],"unevaluatedProperties":false},"d1":{"anyOf":[{"$ref":"#/$defs/d2"}],"unevaluatedProperties":false},"d2":{"anyOf":[{"$ref":"#/$defs/d3"}],"unevaluatedProperties":false},"d3":{"anyOf":[{"$ref":"#/$defs/d4"}],"unevaluatedProperties":false},"d4":{"anyOf":[{"$ref":"#/$defs/d5"}],"unevaluatedProperties":false},"d5":{"anyOf":[{"$ref":"#/$defs/d6"}],"unevaluatedProperties":false},"d6":{"anyOf":[{"$ref":"#/$defs/d7"}],"unevaluatedProperties":false},"d7":{"anyOf":[{"$ref":"#/$defs/d8"}],"unevaluatedProperties":false},"d8":{"anyOf":[{"$ref":"#/$defs/d9"}],"unevaluatedProperties":false},"d9":{"anyOf":[{"$ref":"#/$defs/d10"}],"unevaluatedProperties":false},"d10":{"anyOf":[{"$ref":"#/$defs/d11"}],"unevaluatedProperties":false},"d11":{"anyOf":[{"$ref":"#/$defs/d12"}],"unevaluatedProperties":false},"d12":{"anyOf":[{"$ref":"#/$defs/d13"}],"unevaluatedProperties":false},"d13":{"anyOf":[{"$ref":"#/$defs/d14"}],"unevaluatedProperties":false},"d14":{"anyOf":[{"$ref":"#/$defs/d15"}],"unevaluatedProperties":false},"d15":{"anyOf":[{"$ref":"#/$defs/d16"}],"unevaluatedProperties":false},"d16":{"anyOf":[{"$ref":"#/$defs/d17"}],"unevaluatedProperties":false},"d17":{"anyOf":[{"$ref":"#/$defs/d18"}],"unevaluatedProperties":false},"d18":{"anyOf":[{"$ref":"#/$defs/d19"}],"unevaluatedProperties":false},"d19":{"anyOf":[{"$ref":"#/$defs/d20"}],"unevaluatedProperties":false},"d20":{"anyOf":[{"$ref":"#/$defs/d21"}],"unevaluatedProperties":false},"d21":{"anyOf":[{"$ref":"#/$defs/d22"}],"unevaluatedProperties":false},"d22":{"anyOf":[{"$ref":"#/$defs/d23"}],"unevaluatedProperties":false},"d23":{"anyOf":[{"$ref":"#/$defs/d24"}],"unevaluatedProperties":false},"d24":{"anyOf":[{"$ref":"#/$defs/d25"}],"unevaluatedProperties":false},"d25":{"anyOf":[{"$ref":"#/$defs/d26"}],"unevaluatedProperties":false},"d26":{"anyOf":[{"$ref":"#/$defs/d27"}],"unevaluatedProperties":false},"d27":{"anyOf":[{"$ref":"#/$defs/d28"}],"unevaluatedProperties":false},"d28":{"anyOf":[{"$ref":"#/$defs/d29"}],"unevaluatedProperties":false},"d29":{"anyOf":[{"$ref":"#/$defs/d30"}],"unevaluatedProperties":false},"d30":{"anyOf":[{"$ref":"#/$defs/d31"}],"unevaluatedProperties":false},"d31":{"anyOf":[{"$ref":"#/$defs/d32"}],"unevaluatedProperties":false},"d32":{"anyOf":[{"$ref":"#/$defs/d33"}],"unevaluatedProperties":false},"d33":{"anyOf":[{"$ref":"#/$defs/d34"}],"unevaluatedProperties":false},"d34":{"anyOf":[{"$ref":"#/$defs/d35"}],"unevaluatedProperties":false},"d35":{"anyOf":[{"$ref":"#/$defs/d36"}],"unevaluatedProperties":false},"d36":{"anyOf":[{"$ref":"#/$defs/d37"}],"unevaluatedProperties":false},"d37":{"anyOf":[{"$ref":"#/$defs/d38"}],"unevaluatedProperties":false},"d38":{"anyOf":[{"$ref":"#/$defs/d39"}],"unevaluatedProperties":false},"d39":{"anyOf":[{"$ref":"#/$defs/d40"}],"unevaluatedProperties":false},"d40":{"properties":{"a":{"type":"integer"}}}},"anyOf":[{"$ref":"#/$defs/d0"},true],"unevaluatedProperties":false}"##
)]
struct NestedUnevaluatedPropertiesThroughReferences;

#[jsonschema::validator(
    schema = r##"{"$schema":"https://json-schema.org/draft/2020-12/schema","anyOf":[{"properties":{"a":{"anyOf":[{"properties":{"a":{"anyOf":[{"properties":{"a":{"anyOf":[{"properties":{"a":{"anyOf":[{"properties":{"a":{"anyOf":[{"properties":{"a":{"anyOf":[{"properties":{"a":{"anyOf":[{"properties":{"a":{"anyOf":[{"properties":{"a":{"anyOf":[{"properties":{"a":{"anyOf":[{"properties":{"a":{"anyOf":[{"properties":{"a":{"anyOf":[{"properties":{"a":{"anyOf":[{"properties":{"a":{"anyOf":[{"properties":{"a":{"anyOf":[{"properties":{"a":{"anyOf":[{"properties":{"a":{"anyOf":[{"properties":{"a":{"anyOf":[{"properties":{"a":{"anyOf":[{"properties":{"a":{"anyOf":[{"properties":{"a":{"anyOf":[{"properties":{"a":{"anyOf":[{"properties":{"a":{"anyOf":[{"properties":{"a":{"anyOf":[{"properties":{"a":{"anyOf":[{"properties":{"a":{"anyOf":[{"properties":{"a":{"anyOf":[{"properties":{"a":{"anyOf":[{"properties":{"a":{"anyOf":[{"properties":{"a":{"type":"integer"}}}],"unevaluatedProperties":false}}}],"unevaluatedProperties":false}}}],"unevaluatedProperties":false}}}],"unevaluatedProperties":false}}}],"unevaluatedProperties":false}}}],"unevaluatedProperties":false}}}],"unevaluatedProperties":false}}}],"unevaluatedProperties":false}}}],"unevaluatedProperties":false}}}],"unevaluatedProperties":false}}}],"unevaluatedProperties":false}}}],"unevaluatedProperties":false}}}],"unevaluatedProperties":false}}}],"unevaluatedProperties":false}}}],"unevaluatedProperties":false}}}],"unevaluatedProperties":false}}}],"unevaluatedProperties":false}}}],"unevaluatedProperties":false}}}],"unevaluatedProperties":false}}}],"unevaluatedProperties":false}}}],"unevaluatedProperties":false}}}],"unevaluatedProperties":false}}}],"unevaluatedProperties":false}}}],"unevaluatedProperties":false}}}],"unevaluatedProperties":false}}}],"unevaluatedProperties":false}}}],"unevaluatedProperties":false}}}],"unevaluatedProperties":false}}}],"unevaluatedProperties":false}}}],"unevaluatedProperties":false}"##
)]
struct NestedUnevaluatedPropertiesInProperties;

#[jsonschema::validator(
    schema = r##"{"$schema":"https://json-schema.org/draft/2020-12/schema","contains":{"contains":{"contains":{"contains":{"contains":{"contains":{"contains":{"contains":{"contains":{"contains":{"contains":{"contains":{"contains":{"contains":{"contains":{"contains":{"contains":{"contains":{"contains":{"contains":{"contains":{"contains":{"contains":{"contains":{"contains":{"contains":{"contains":{"contains":{"contains":{"contains":{"type":"integer"},"unevaluatedItems":false},"unevaluatedItems":false},"unevaluatedItems":false},"unevaluatedItems":false},"unevaluatedItems":false},"unevaluatedItems":false},"unevaluatedItems":false},"unevaluatedItems":false},"unevaluatedItems":false},"unevaluatedItems":false},"unevaluatedItems":false},"unevaluatedItems":false},"unevaluatedItems":false},"unevaluatedItems":false},"unevaluatedItems":false},"unevaluatedItems":false},"unevaluatedItems":false},"unevaluatedItems":false},"unevaluatedItems":false},"unevaluatedItems":false},"unevaluatedItems":false},"unevaluatedItems":false},"unevaluatedItems":false},"unevaluatedItems":false},"unevaluatedItems":false},"unevaluatedItems":false},"unevaluatedItems":false},"unevaluatedItems":false},"unevaluatedItems":false},"unevaluatedItems":false}"##
)]
struct NestedUnevaluatedItemsInContains;

fn in_properties(value: serde_json::Value) -> serde_json::Value {
    (0..30).fold(value, |inner, _| serde_json::json!({"a": inner}))
}

fn in_items(value: serde_json::Value) -> serde_json::Value {
    (0..30).fold(value, |inner, _| serde_json::json!([inner]))
}

#[test_case(NestedUnevaluatedProperties::is_valid, NestedUnevaluatedProperties::validate, NestedUnevaluatedProperties::iter_errors, NestedUnevaluatedProperties::evaluate, serde_json::json!({"a": 1}), serde_json::json!({"a": "x"}), 1 ; "properties")]
#[test_case(NestedUnevaluatedItems::is_valid, NestedUnevaluatedItems::validate, NestedUnevaluatedItems::iter_errors, NestedUnevaluatedItems::evaluate, serde_json::json!([1]), serde_json::json!(["x"]), 1 ; "items")]
#[test_case(NestedUnevaluatedPropertiesThroughReferences::is_valid, NestedUnevaluatedPropertiesThroughReferences::validate, NestedUnevaluatedPropertiesThroughReferences::iter_errors, NestedUnevaluatedPropertiesThroughReferences::evaluate, serde_json::json!({"a": 1}), serde_json::json!({"a": "x"}), 1 ; "properties_through_references")]
#[test_case(NestedUnevaluatedPropertiesInProperties::is_valid, NestedUnevaluatedPropertiesInProperties::validate, NestedUnevaluatedPropertiesInProperties::iter_errors, NestedUnevaluatedPropertiesInProperties::evaluate, in_properties(serde_json::json!(1)), in_properties(serde_json::json!("x")), 2 ; "in_properties")]
#[test_case(NestedUnevaluatedItemsInContains::is_valid, NestedUnevaluatedItemsInContains::validate, NestedUnevaluatedItemsInContains::iter_errors, NestedUnevaluatedItemsInContains::evaluate, in_items(serde_json::json!(1)), in_items(serde_json::json!("x")), 2 ; "in_contains")]
fn test_nested_unevaluated(
    is_valid: IsValidFn,
    validate: ValidateFn,
    iter_errors: IterErrorsFn,
    evaluate: EvaluateFn,
    accepted: serde_json::Value,
    rejected: serde_json::Value,
    errors: usize,
) {
    // Both values take turns at one address, so a result left from the previous call is a wrong one
    let mut instance = rejected.clone();
    assert!(!is_valid(&instance));
    instance.clone_from(&accepted);
    assert!(validate(&instance).is_ok());
    instance.clone_from(&rejected);
    assert_eq!(iter_errors(&instance).count(), errors);
    instance.clone_from(&accepted);
    assert!(evaluate(&instance).flag().valid);
    instance.clone_from(&rejected);
    assert!(validate(&instance).is_err());
    instance.clone_from(&accepted);
    assert!(is_valid(&instance));
    instance.clone_from(&rejected);
    assert!(!evaluate(&instance).flag().valid);
    instance.clone_from(&accepted);
    assert_eq!(iter_errors(&instance).count(), 0);
    instance.clone_from(&rejected);
    assert!(!is_valid(&instance));
}

#[jsonschema::validator(
    schema = r##"{"$schema":"https://json-schema.org/draft/2020-12/schema","unevaluatedItems":{"unevaluatedItems":{"unevaluatedItems":{"unevaluatedItems":{"unevaluatedItems":{"unevaluatedItems":{"unevaluatedItems":{"unevaluatedItems":{"unevaluatedItems":{"unevaluatedItems":{"unevaluatedItems":{"unevaluatedItems":{"unevaluatedItems":{"unevaluatedItems":{"unevaluatedItems":{"unevaluatedItems":{"unevaluatedItems":{"unevaluatedItems":{"unevaluatedItems":{"unevaluatedItems":{"unevaluatedItems":{"unevaluatedItems":{"unevaluatedItems":{"unevaluatedItems":{"unevaluatedItems":{"unevaluatedItems":{"unevaluatedItems":{"unevaluatedItems":{"unevaluatedItems":{"unevaluatedItems":{"type":"integer"}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}"##
)]
struct UnevaluatedItemsNestedInItself;

#[test_case(&serde_json::json!(1), 0 ; "accepted")]
#[test_case(&serde_json::json!("x"), 1 ; "rejected")]
fn test_unevaluated_items_nested_in_itself(value: &serde_json::Value, errors: usize) {
    let instance = (0..30).fold(value.clone(), |inner, _| serde_json::json!([inner]));
    let expected = errors == 0;
    assert_eq!(
        UnevaluatedItemsNestedInItself::is_valid(&instance),
        expected
    );
    assert_eq!(
        UnevaluatedItemsNestedInItself::validate(&instance).is_ok(),
        expected
    );
    assert_eq!(
        UnevaluatedItemsNestedInItself::iter_errors(&instance).count(),
        errors
    );
    assert_eq!(
        UnevaluatedItemsNestedInItself::evaluate(&instance)
            .flag()
            .valid,
        expected
    );
}
