#![cfg(feature = "json-text")]
use jsonschema::{
    json::{JsonText, JsonTextNode, Node, Object},
    Keyword, ValidationError,
};
use serde_json::{json, Number, Value};
use test_case::test_case;

struct EvenLength;

impl<'i> Keyword<'i, JsonText> for EvenLength {
    fn validate(&self, instance: JsonTextNode<'i>) -> Result<(), ValidationError<'i>> {
        if self.is_valid(instance) {
            Ok(())
        } else {
            Err(ValidationError::custom("odd number of members"))
        }
    }

    fn is_valid(&self, instance: JsonTextNode<'i>) -> bool {
        instance
            .as_object()
            .is_none_or(|object| object.len() % 2 == 0)
    }
}

#[test_case(r#"{"a": 1, "b": 2}"#, true ; "even")]
#[test_case(r#"{"a": 1}"#, false ; "odd")]
#[test_case(r#"{"a": 1, "a": 2}"#, false ; "a repeated key counts once")]
#[test_case("[1]", true ; "not an object")]
fn custom_keywords_read_json_text(text: &str, valid: bool) {
    let validator = jsonschema::options_for::<JsonText>()
        .with_keyword("evenLength", |_, _, _| Ok(Box::new(EvenLength)))
        .build(&json!({"evenLength": true}))
        .expect("valid schema");
    let document = JsonText::parse(text.as_bytes()).expect("valid JSON");
    assert_eq!(validator.is_valid(document.root()), valid);
    assert_eq!(validator.validate(document.root()).is_ok(), valid);
    let errors: Vec<String> = validator
        .iter_errors(document.root())
        .map(|error| error.to_string())
        .collect();
    let expected: Vec<String> = if valid {
        vec![]
    } else {
        vec!["odd number of members".to_string()]
    };
    assert_eq!(errors, expected);
}

#[test_case("42", true ; "integer in range")]
#[test_case("2147483648", false ; "integer out of range")]
#[test_case(r#""text""#, true ; "string")]
fn number_formats_read_json_text(text: &str, valid: bool) {
    let validator = jsonschema::options_for::<JsonText>()
        .with_number_format("int32", |number: &Number| {
            number
                .as_i64()
                .is_some_and(|value| i32::try_from(value).is_ok())
        })
        .should_validate_formats(true)
        .build(&json!({"format": "int32"}))
        .expect("valid schema");
    let document = JsonText::parse(text.as_bytes()).expect("valid JSON");
    assert_eq!(validator.is_valid(document.root()), valid);
    assert_eq!(validator.validate(document.root()).is_ok(), valid);
}

#[test_case(
    r##"{"$defs": {"low": {"minimum": 1}}, "allOf": [{"$ref": "#/$defs/low"}, {"maximum": 5}]}"##,
    &Ok(json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "anyOf": [
            {"type": ["null", "boolean", "string", "array", "object"]},
            {"type": "number", "minimum": 1, "maximum": 5}
        ]
    }))
    ; "reference into the document"
)]
#[test_case(r#"{"type": 1}"#, &Err("schema validation failed: 1 is not valid under any of the schemas listed in the 'anyOf' keyword".to_string()) ; "invalid schema")]
fn canonicalize_reads_json_text(text: &str, expected: &Result<Value, String>) {
    let document = JsonText::parse(text.as_bytes()).expect("valid JSON");
    let canonical = jsonschema::canonical::options()
        .canonicalize_for::<JsonText>(document.root())
        .map(|schema| schema.to_json_schema())
        .map_err(|error| error.to_string());
    assert_eq!(&canonical, expected);
}
