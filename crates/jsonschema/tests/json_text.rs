#![cfg(feature = "json-text")]
use jsonschema::{
    error::ValidationErrorKind,
    json::{JsonText, JsonTextNode, Node, Object},
    paths::LocationSegment,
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

#[test]
fn instance_path_distinguishes_indices_from_numeric_names() {
    let validator = jsonschema::options_for::<JsonText>()
        .build(&json!({"items": {"properties": {"0": false}}}))
        .expect("valid schema");
    let document = JsonText::parse(br#"[{"0": 1}]"#).expect("valid JSON");
    let error = validator.validate(document.root()).unwrap_err();
    assert_eq!(
        error.instance_path().segments().collect::<Vec<_>>(),
        [LocationSegment::Index(0), LocationSegment::from("0")]
    );
}

fn assert_held_instances(error: &ValidationError<'_>, root: &Value) {
    let expected = root.pointer(error.instance_path().as_str());
    assert_eq!(Some(error.instance().as_ref()), expected);
    if let ValidationErrorKind::AnyOf { context } = error.kind() {
        for held in context.iter().flatten() {
            assert_held_instances(held, root);
        }
    }
}

#[test_case(r#"[[["text", 1], {"a": ["text"]}], "text"]"#; "nested")]
#[test_case(r#"[{"a": [["text"]], "b": 1}]"#; "members")]
fn held_errors_report_their_instances(text: &str) {
    let validator = jsonschema::options_for::<JsonText>()
        .build(&json!({"anyOf": [
            {"type": "null"},
            {"type": ["array", "object"], "items": {"$ref": "#"}, "additionalProperties": {"$ref": "#"}}
        ]}))
        .expect("valid schema");
    let document = JsonText::parse(text.as_bytes()).expect("valid JSON");
    let root: Value = serde_json::from_str(text).expect("valid JSON");
    let errors: Vec<_> = validator.iter_errors(document.root()).collect();
    assert_eq!(errors.len(), 1);
    for error in errors {
        assert_held_instances(&error, &root);
        assert_held_instances(&error.to_owned(), &root);
    }
}

// More names than the bit scan covers.
#[test_case(&[] ; "all present")]
#[test_case(&["n3"] ; "one missing")]
#[test_case(&["n0", "n7", "n19"] ; "several missing")]
#[test_case(&["n0", "n1", "n2", "n3", "n4", "n5", "n6", "n7", "n8", "n9", "n10", "n11", "n12", "n13", "n14", "n15", "n16", "n17", "n18", "n19"] ; "all missing")]
fn many_required_names_read_json_text(missing: &[&str]) {
    let required: Vec<String> = (0..20).map(|index| format!("n{index}")).collect();
    let schema = json!({"required": required});
    let mut members: Vec<String> = (0..20)
        .map(|index| format!("n{index}"))
        .filter(|name| !missing.contains(&name.as_str()))
        .map(|name| format!(r#""{name}": 1"#))
        .collect();
    members.extend((0..30).map(|index| format!(r#""other{index}": 1"#)));
    // A repeated key counts once.
    members.push(r#""other0": 2"#.to_string());
    let text = format!("{{{}}}", members.join(", "));
    let instance: serde_json::Value = serde_json::from_str(&text).expect("valid JSON");
    let expected = jsonschema::validator_for(&schema).expect("valid schema");
    let validator = jsonschema::options_for::<JsonText>()
        .build(&schema)
        .expect("valid schema");
    let document = JsonText::parse(text.as_bytes()).expect("valid JSON");
    assert_eq!(validator.is_valid(document.root()), missing.is_empty());
    assert_eq!(
        validator
            .validate(document.root())
            .err()
            .map(|error| error.to_string()),
        expected
            .validate(&instance)
            .err()
            .map(|error| error.to_string())
    );
    let errors: Vec<String> = validator
        .iter_errors(document.root())
        .map(|error| error.to_string())
        .collect();
    let expected: Vec<String> = expected
        .iter_errors(&instance)
        .map(|error| error.to_string())
        .collect();
    assert_eq!(errors, expected);
    assert_eq!(errors.len(), missing.len());
}
