#[cfg(test)]
mod tests {
    use jsonschema::json::{Node, Pyo3};
    use proc_macro2::TokenStream;
    use pyo3::Python;
    use quote::quote;
    use serde_json::{to_value, Value};
    use test_case::test_case;

    fn parse(text: &str) -> Value {
        serde_json::from_str(text).expect("valid JSON")
    }

    // Deep enough that `uniqueItems` compares `leaf` from the heap.
    fn nested(leaf: &str) -> String {
        format!("{}{leaf}{}", "[".repeat(100), "]".repeat(100))
    }

    // `serde_json` keeps numbers past `f64` here, so checking JSON text must accept them too.
    #[test_case("1e400")]
    #[test_case("[-1e400]")]
    #[test_case(&format!("1{}", "0".repeat(400)))]
    #[test_case(&format!("{{\"a\": 1{}.5}}", "0".repeat(400)))]
    fn json_text_parses_numbers_past_f64(text: &str) {
        let expected = parse(text);
        let document = jsonschema::json::JsonText::parse(text.as_bytes()).expect("valid JSON");
        assert_eq!(document.root().to_value().into_owned(), expected);
    }

    #[test_case(r#"{"const": 1e400}"#, "1", false)]
    #[test_case(r#"{"enum": [1e400]}"#, "1", false)]
    #[test_case(r#"{"minimum": 1e400}"#, "1", false)]
    #[test_case(r#"{"minimum": -1e400}"#, "1", true)]
    #[test_case(r#"{"maximum": 1e400}"#, "1", true)]
    #[test_case(r#"{"maximum": -1e400}"#, "1", false)]
    #[test_case(r#"{"exclusiveMinimum": 1e400}"#, "1", false)]
    #[test_case(r#"{"exclusiveMaximum": -1e400}"#, "1", false)]
    #[test_case(r#"{"type": "integer"}"#, &format!("1{}", "0".repeat(400)), true)]
    #[test_case(r#"{"type": "integer"}"#, &format!("-1{}.000", "0".repeat(400)), true)]
    #[test_case(r#"{"type": "integer"}"#, &format!("1{}.5", "0".repeat(400)), false)]
    #[test_case(r#"{"const": 1e400}"#, "1e400", true)]
    #[test_case(r#"{"const": 1e400}"#, "1e401", false)]
    #[test_case(r#"{"enum": [1, 1e400]}"#, "10e399", true)]
    #[test_case(r#"{"minimum": 1e401}"#, "1e400", false)]
    #[test_case(r#"{"exclusiveMaximum": 1e401}"#, "1e400", true)]
    #[test_case(r#"{"exclusiveMaximum": 0.1}"#, "0.09999999999999999999999", true)]
    #[test_case(r#"{"uniqueItems": true}"#, "[1e400, 10e399]", false)]
    #[test_case(r#"{"uniqueItems": true}"#, "[1e400, 1e401]", true)]
    #[test_case(r#"{"type": "integer"}"#, "1e400", true)]
    #[test_case(r#"{"type": "integer"}"#, "4503599627370496.5", false)]
    #[test_case(r#"{"multipleOf": 1e400}"#, "1", false)]
    #[test_case(r#"{"multipleOf": 1e400}"#, "0", true)]
    #[test_case(r#"{"multipleOf": 1e400}"#, "1e401", true)]
    #[test_case(r#"{"multipleOf": 1e401}"#, "1e400", false)]
    #[test_case(r#"{"multipleOf": 1e-400}"#, "3e-401", false)]
    #[test_case(r#"{"multipleOf": 9007199254740993.0}"#, "9007199254740993.0", true)]
    fn number_past_f64(schema: &str, instance: &str, expected: bool) {
        let validator = jsonschema::validator_for(&parse(schema)).expect("valid schema");
        let instance = parse(instance);
        assert_eq!(validator.is_valid(&instance), expected);
        assert_eq!(validator.validate(&instance).is_ok(), expected);
        assert_eq!(validator.iter_errors(&instance).next().is_none(), expected);
        assert_eq!(validator.evaluate(&instance).flag().valid, expected);
    }

    // The float prints as 1.152921504606847e18.
    #[test]
    fn python_float_equals_the_integer_it_holds() {
        let validator = jsonschema::options_for::<Pyo3>()
            .build(&parse(r#"{"uniqueItems": true}"#))
            .expect("valid schema");
        Python::attach(|py| {
            let instance = py.eval(c"[float(2**60), 2**60]", None, None);
            let instance = instance.expect("a Python expression");
            assert!(!validator.is_valid(instance.as_borrowed()));
        });
    }

    #[test_case(r#"{"const": -9223372036854775809}"#, "-9223372036854775809", true)]
    #[test_case(r#"{"const": -9223372036854775809}"#, "-9223372036854775808", false)]
    #[test_case(r#"{"const": 9007199254740993.0}"#, "9007199254740992", false)]
    #[test_case(r#"{"const": 1e2}"#, "100", true)]
    #[test_case(
        r#"{"enum": [1e20, 100000000000000000001]}"#,
        "100000000000000000001",
        true
    )]
    #[test_case(r#"{"enum": [10e399, 1e400]}"#, "1e400", true)]
    #[test_case(r#"{"minimum": -9223372036854775809}"#, "-9223372036854775809", true)]
    #[test_case(
        r#"{"type": "integer", "minimum": -9223372036854775809}"#,
        "-9223372036854775809",
        true
    )]
    #[test_case(
        r#"{"type": "integer", "minimum": 9007199254740992.5}"#,
        "9007199254740992",
        false
    )]
    #[test_case(
        r#"{"type": "integer", "minimum": 9007199254740992.5}"#,
        "9007199254740993",
        true
    )]
    #[test_case(
        r#"{"type": "integer", "maximum": 9007199254740993.5}"#,
        "9007199254740994",
        false
    )]
    #[test_case(
        r#"{"type": "integer", "maximum": 9007199254740993.5}"#,
        "9007199254740993",
        true
    )]
    #[test_case(
        r#"{"type": "integer", "minimum": -9007199254740993.5}"#,
        "-9007199254740994",
        false
    )]
    #[test_case(
        r#"{"type": "integer", "minimum": -9007199254740993.5}"#,
        "-9007199254740993",
        true
    )]
    #[test_case(
        r#"{"type": "integer", "maximum": -9007199254740992.5}"#,
        "-9007199254740992",
        false
    )]
    #[test_case(
        r#"{"type": "integer", "maximum": -9007199254740992.5}"#,
        "-9007199254740993",
        true
    )]
    #[test_case(
        r#"{"allOf": [{"type": "integer", "minimum": 0}, {"const": 1e400}]}"#,
        "1e400",
        true
    )]
    #[test_case(
        r#"{"allOf": [{"type": "integer", "maximum": 0}, {"const": 1e400}]}"#,
        "1e400",
        false
    )]
    #[test_case(r#"{"multipleOf": 1e-400}"#, "0.5", true)]
    #[test_case(r#"{"multipleOf": 1e-400}"#, "1e-401", false)]
    #[test_case(r#"{"multipleOf": 9007199254740992.5}"#, "9007199254740992.5", true)]
    #[test_case(r#"{"multipleOf": 1e400}"#, "1e401", true)]
    #[test_case(r#"{"multipleOf": 1e400}"#, "1", false)]
    #[test_case(
        r#"{"allOf": [{"const": 1e20}, {"const": 100000000000000000000}]}"#,
        "1e20",
        true
    )]
    #[test_case(r#"{"allOf": [{"const": 0.10}, {"const": 1e-1}]}"#, "0.1", true)]
    #[test_case(
        r#"{"allOf": [{"enum": [1e400, 2]}, {"const": 10e399}]}"#,
        "1e400",
        true
    )]
    #[test_case(r#"{"const": 1e1048577}"#, "10e1048576", true)]
    #[test_case(r#"{"const": 1e1048577}"#, "1e1048578", false)]
    #[test_case(r#"{"minLength": 9007199254740993.0}"#, r#""""#, false)]
    fn canonical_form_accepts_the_same_numbers(schema: &str, instance: &str, expected: bool) {
        let schema = parse(schema);
        let canonical = jsonschema::canonicalize(&schema)
            .expect("valid schema")
            .to_json_schema();
        for schema in [&schema, &canonical] {
            let validator = jsonschema::validator_for(schema).expect("valid schema");
            assert_eq!(validator.is_valid(&parse(instance)), expected, "{schema}");
        }
    }

    #[jsonschema::validator(
        schema = r#"{"oneOf": [{"type": "object", "required": ["tag"], "properties": {"tag": {"const": 1}}}, {"type": "object", "required": ["tag"], "properties": {"tag": {"const": 2}}}]}"#
    )]
    struct Tagged;

    #[test_case(r#"{"tag": 1.0}"#, true)]
    #[test_case(r#"{"tag": 1.00000000000000000000001}"#, false)]
    fn generated_branch_choice_reads_the_digits(instance: &str, expected: bool) {
        assert_eq!(Tagged::is_valid(&parse(instance)), expected);
    }

    #[jsonschema::validator(schema = r#"{"maximum": 1e20}"#)]
    struct Maximum;

    #[jsonschema::validator(schema = r#"{"exclusiveMaximum": 0.1}"#)]
    struct ExclusiveMaximum;

    #[jsonschema::validator(schema = r#"{"minimum": -1e20}"#)]
    struct Minimum;

    #[jsonschema::validator(schema = r#"{"exclusiveMinimum": 1.2345678901234567e19}"#)]
    struct ExclusiveMinimum;

    #[jsonschema::validator(schema = r#"{"maximum": 9007199254740993.0}"#)]
    struct MaximumPastFloat;

    #[jsonschema::validator(schema = r#"{"exclusiveMaximum": 18446744073709551616}"#)]
    struct ExclusiveMaximumPastFloat;

    #[jsonschema::validator(schema = r#"{"multipleOf": 0.1}"#)]
    struct MultipleOf;

    #[jsonschema::validator(schema = r#"{"multipleOf": 1e23}"#)]
    struct MultipleOfInteger;

    // The float holds 22734393525036408.
    #[jsonschema::validator(schema = r#"{"multipleOf": 2.273439352503641e16}"#)]
    struct MultipleOfPrinted;

    #[jsonschema::validator(schema = r#"{"multipleOf": 9007199254740993.0}"#)]
    struct MultipleOfPastFloat;

    #[jsonschema::validator(schema = r#"{"const": [9007199254740993.0]}"#)]
    struct Const;

    #[jsonschema::validator(schema = r#"{"required": ["9007199254740993.0"]}"#)]
    struct NumberInString;

    #[jsonschema::validator(schema = r#"{"enum": [-0, -1e-400]}"#)]
    struct NegativeZero;

    // All but the first number have the same `f64`.
    #[jsonschema::validator(
        schema = r#"{"enum": [0.5, 9007199254740992.0, 9007199254740993.0, 9007199254740992.75]}"#
    )]
    struct Enum;

    #[jsonschema::validator(
        schema = r#"{"$ref": "other"}"#,
        resources = {
            "json-schema:///other" => { schema = r#"{"const": 9007199254740993.0}"# },
        }
    )]
    struct Resource;

    #[jsonschema::validator(path = "src/schema.json")]
    struct File;

    #[test_case(Maximum::is_valid, "100000000000000000001", false)]
    #[test_case(Maximum::is_valid, "100000000000000000000", true)]
    #[test_case(Maximum::is_valid, "1e400", false)]
    #[test_case(ExclusiveMaximum::is_valid, "0.09999999999999999999999", true)]
    #[test_case(ExclusiveMaximum::is_valid, "0.10", false)]
    #[test_case(Minimum::is_valid, "-100000000000000000001", false)]
    #[test_case(Minimum::is_valid, "-1e20", true)]
    #[test_case(ExclusiveMinimum::is_valid, "12345678901234567001", true)]
    #[test_case(ExclusiveMinimum::is_valid, "12345678901234567000", false)]
    #[test_case(MaximumPastFloat::is_valid, "9007199254740993", true)]
    #[test_case(MaximumPastFloat::is_valid, "9007199254740993.5", false)]
    #[test_case(ExclusiveMaximumPastFloat::is_valid, "18446744073709551615", true)]
    #[test_case(ExclusiveMaximumPastFloat::is_valid, "18446744073709551616", false)]
    #[test_case(MultipleOf::is_valid, "1.00000000000000000000001", false)]
    #[test_case(MultipleOf::is_valid, "0.30", true)]
    #[test_case(MultipleOfInteger::is_valid, "99999999999999991611392", false)]
    #[test_case(MultipleOfInteger::is_valid, "2e23", true)]
    #[test_case(MultipleOfPrinted::is_valid, "22734393525036410", true)]
    #[test_case(MultipleOfPrinted::is_valid, "22734393525036408", false)]
    #[test_case(MultipleOfPastFloat::is_valid, "9007199254740992", false)]
    #[test_case(MultipleOfPastFloat::is_valid, "18014398509481986", true)]
    #[test_case(Const::is_valid, "[9007199254740992]", false)]
    #[test_case(Const::is_valid, "[9007199254740993]", true)]
    #[test_case(Enum::is_valid, "9007199254740992", true)]
    #[test_case(Enum::is_valid, "9007199254740993", true)]
    #[test_case(Enum::is_valid, "9007199254740992.75", true)]
    #[test_case(Enum::is_valid, "9007199254740992.5", false)]
    #[test_case(NumberInString::is_valid, r#"{"9007199254740993.0": 1}"#, true)]
    #[test_case(NegativeZero::is_valid, "0", true)]
    #[test_case(NegativeZero::is_valid, "-1e-400", true)]
    #[test_case(NegativeZero::is_valid, "-2e-400", false)]
    #[test_case(Resource::is_valid, "9007199254740992", false)]
    #[test_case(Resource::is_valid, "9007199254740993", true)]
    #[test_case(File::is_valid, "9007199254740992", false)]
    #[test_case(File::is_valid, "9007199254740993", true)]
    fn generated_code_reads_the_digits(
        is_valid: fn(&Value) -> bool,
        instance: &str,
        expected: bool,
    ) {
        assert_eq!(is_valid(&parse(instance)), expected);
    }

    const ANNOTATED: &str = r#"{"title": "a \" 9007199254740993.0", "default": 9007199254740993.0, "examples": [9007199254740993]}"#;

    #[jsonschema::validator(
        schema = r#"{"title": "a \" 9007199254740993.0", "default": 9007199254740993.0, "examples": [9007199254740993]}"#
    )]
    struct Annotated;

    #[test]
    fn generated_evaluate_keeps_the_digits() {
        let schema = parse(ANNOTATED);
        let instance = parse("2");
        let validator = jsonschema::validator_for(&schema).expect("valid schema");
        assert_eq!(
            to_value(Annotated::evaluate(&instance).list()).expect("output"),
            to_value(validator.evaluate(&instance).list()).expect("output")
        );
    }

    #[test_case("1.0", "1")]
    #[test_case("-0.0", "0")]
    #[test_case("1e2", "100")]
    #[test_case("0.10", "0.1")]
    #[test_case("-9223372036854775809", "-9223372036854775809")]
    fn canonical_json_has_one_text_per_number(number: &str, expected: &str) {
        let canonical = jsonschema::canonical::json::to_string(&parse(number));
        assert_eq!(canonical.expect("valid JSON"), expected);
    }

    #[test_case(
        r##"schema = r#"{"minimum": 1e400}"#"##,
        "Invalid JSON: number out of range at /minimum"
    )]
    #[test_case(
        r##"schema = r#"{"exclusiveMaximum": -1e400}"#"##,
        "Invalid JSON: number out of range at /exclusiveMaximum"
    )]
    #[test_case(
        r##"schema = r#"{"multipleOf": 1e400}"#"##,
        "Invalid JSON: number out of range at /multipleOf"
    )]
    #[test_case(
        r##"schema = r#"{"const": 1e400}"#"##,
        "Invalid JSON: number out of range at /const"
    )]
    #[test_case(
        r##"schema = r#"{"enum": [1, 1e400]}"#"##,
        "Invalid JSON: number out of range at /enum/1"
    )]
    #[test_case(
        r##"schema = r#"{"$ref": "json-schema:///a"}"#, resources = { "json-schema:///a" => { schema = r#"{"maximum": 1e400}"# } }"##,
        "Invalid JSON for resource 'json-schema:///a': number out of range at /maximum"
    )]
    fn macro_rejects_number_past_f64(attr: &str, message: &str) {
        let attr: TokenStream = attr.parse().expect("valid tokens");
        let expanded = jsonschema_macros_core::expand(
            attr,
            quote!(
                struct Validator;
            ),
        );
        assert_eq!(
            expanded.to_string(),
            quote!(::core::compile_error! { #message }).to_string()
        );
    }

    #[test_case(r#"{"const": {"a": 1, "b": 2}}"#, r#"{"b": 2, "a": 1}"#, true)]
    #[test_case(r#"{"const": {"a": 1, "b": 2}}"#, r#"{"b": 1, "a": 2}"#, false)]
    #[test_case(r#"{"enum": [{"a": 1, "b": 2}]}"#, r#"{"b": 2, "a": 1}"#, true)]
    #[test_case(
        r#"{"uniqueItems": true}"#,
        r#"[{"a": 1, "b": 2}, {"b": 2, "a": 1}]"#,
        false
    )]
    #[test_case(
        r#"{"uniqueItems": true}"#,
        r#"[{"a": 1, "b": 2}, {"b": 1, "a": 2}]"#,
        true
    )]
    #[test_case(
        r#"{"uniqueItems": true}"#,
        &format!("[{}, {}]", nested(r#"{"a": 1, "b": [2]}"#), nested(r#"{"b": [2], "a": 1}"#)),
        false
    )]
    #[test_case(
        r#"{"uniqueItems": true}"#,
        &format!("[{}, {}]", nested(r#"{"a": 1, "b": [2]}"#), nested(r#"{"b": [3], "a": 1}"#)),
        true
    )]
    #[test_case(
        r#"{"uniqueItems": true}"#,
        &format!("[{}, {}]", nested(r#"{"a": 1, "b": 2}"#), nested(r#"{"c": 2, "a": 1}"#)),
        true
    )]
    // More than 15 items are compared by hash.
    #[test_case(
        r#"{"uniqueItems": true}"#,
        &format!(
            "[0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, {}, {}]",
            nested(r#"{"a": 1, "b": [2]}"#),
            nested(r#"{"b": [2], "a": 1}"#)
        ),
        false
    )]
    fn object_key_order(schema: &str, instance: &str, expected: bool) {
        let validator = jsonschema::validator_for(&parse(schema)).expect("valid schema");
        assert_eq!(validator.is_valid(&parse(instance)), expected);
    }
}
