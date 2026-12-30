#![cfg(not(target_arch = "wasm32"))]

use jsonschema::{
    paths::Location, validator_for, Draft, Evaluation, Keyword, PatternOptions, Registry,
    RegistryBuilder, Retrieve, Uri, ValidationError, Validator,
};
use locations::Problem;
use serde_json::{json, Map, Value};
use std::sync::OnceLock;
use test_case::test_case;
use testsuite::{output_suite, EvaluateOutputs, OutputRemote, OutputTest, BASE_URI};

mod locations;

#[output_suite(
    path = "crates/jsonschema/tests/output-extra",
    drafts = [
        "v1"
    ]
)]
fn output_suite(test: OutputTest) {
    run_output_case(test);
}

#[output_suite(
    path = "crates/jsonschema/tests/output-extra",
    drafts = [
        "v1-extra"
    ]
)]
fn output_suite_extra(test: OutputTest) {
    run_output_case(test);
}

#[allow(clippy::print_stderr)]
fn run_output_case(test: OutputTest) {
    let OutputTest {
        version,
        file,
        schema,
        case,
        description,
        data,
        outputs,
        remotes,
        evaluate,
    } = test;

    let prepared_schema = prepare_schema_for_version(&schema, version);
    let validator = build_validator(&prepared_schema, version, file);
    let evaluation = validator.evaluate(&data);
    if let Some(generated) = evaluate {
        assert_eq!(
            generated(&data),
            evaluate_outputs(&evaluation),
            "Generated `evaluate` differs for {file} (case: `{case}`, test: `{description}`)"
        );
    }
    let draft = version_draft_override(version).unwrap_or_default();
    let problems = locations::one_per_line(&location_problems(
        draft,
        &prepared_schema,
        &data,
        &validator,
    ));
    assert!(
        problems.is_empty(),
        "Wrong locations for {file} (case: `{case}`, test: `{description}`):\n{problems}"
    );
    let retriever = output_schema_retriever(remotes);

    for expected in outputs {
        let format = expected.format;
        let schema = expected.schema;
        let mut expected_schema = prepare_schema_for_version(&schema, version);
        let mut actual_output = produce_output(&evaluation, format).unwrap_or_else(|| {
            panic!(
                "Output format `{format}` is not supported (file: {file}, case: `{case}`, test: `{description}`)"
            )
        });
        normalize_output(&mut actual_output);
        normalize_const_values(&mut expected_schema);
        validate_against_output_spec(&actual_output);
        let mut options = jsonschema::options().with_retriever(retriever);
        if let Some(draft) = version_draft_override(version) {
            options = options.with_draft(draft);
        }
        let output_validator = options.build(&expected_schema).unwrap_or_else(|err| {
            panic!("Invalid output schema for {file} format {format}: {err}")
        });
        if let Err(error) = output_validator.validate(&actual_output) {
            eprintln!("Output validation error: {error:?}");
            panic!(
                "Output format `{format}` failed for {file} (case: `{case}`, test: `{description}`): {error}"
            );
        }
    }
}

fn location_problems(
    draft: Draft,
    schema: &Value,
    instance: &Value,
    validator: &Validator,
) -> Vec<Problem> {
    let base_uri = schema[draft.id_keyword()].as_str().unwrap_or(BASE_URI);
    let registry = Registry::new()
        .draft(draft)
        .add(base_uri, schema)
        .and_then(RegistryBuilder::prepare)
        .expect("Valid schema");
    locations::check(&registry, base_uri, validator, instance)
}

struct RejectsAll;

impl<'i> Keyword<'i> for RejectsAll {
    fn validate(&self, _: &'i Value) -> Result<(), ValidationError<'i>> {
        Err(ValidationError::custom("rejected"))
    }

    fn is_valid(&self, _: &'i Value) -> bool {
        false
    }
}

#[allow(clippy::unnecessary_wraps)]
fn rejects_all<'a>(
    _: &'a Map<String, Value>,
    _: &'a Value,
    _: Location,
) -> Result<Box<dyn for<'i> Keyword<'i>>, ValidationError<'a>> {
    Ok(Box::new(RejectsAll))
}

fn located_validator(draft: Draft, base_uri: &str, schema: &Value) -> Validator {
    jsonschema::options()
        .with_draft(draft)
        .with_base_uri(base_uri)
        .with_keyword("rejectsAll", rejects_all)
        // A match with a lookbehind does not finish
        .with_pattern_options(PatternOptions::fancy_regex().backtrack_limit(1))
        .build(schema)
        .expect("Valid schema")
}

#[test_case("https://example.com/base.json", &json!({"$id": "https://example.com/other/id.json", "$ref": "#/$defs/a", "$defs": {"a": {"type": "string"}}}), &json!(1); "base URI unlike the identifier")]
#[test_case(BASE_URI, &json!({"$ref": "nested", "$defs": {"a b": {"$id": "nested", "properties": {"a%b/c~d": {"type": "string"}}}}}), &json!({"a%b/c~d": 1}); "encoded name below an identifier")]
#[test_case(BASE_URI, &json!({"$ref": "#/$defs/a", "$defs": {"a": {"rejectsAll": true}}}), &json!(1); "custom keyword through a reference")]
#[test_case(BASE_URI, &json!({"$ref": "#/$defs/a", "$defs": {"a": {"$ref": "#/$defs/a/properties/x", "properties": {"x": {"properties": {"y": {"$ref": "#/$defs/s"}}}}}, "s": {"type": "string"}}}), &json!({"y": 1, "x": {"y": 1}}); "subschema in place and through a reference")]
#[test_case(BASE_URI, &json!({"$ref": "json-schema:///inner", "$defs": {"a": {"$id": "json-schema:///inner", "type": "string"}}}), &json!(1); "resource without an absolute location")]
#[test_case(BASE_URI, &json!({"properties": {"x": {"$id": "json-schema:///inner", "items": false, "allOf": [{"minItems": 2}]}}}), &json!({"x": [1]}); "keywords without an absolute location")]
#[test_case(BASE_URI, &json!({"contains": {"type": "string"}, "maxContains": 1}), &json!([1]); "no match beside max contains")]
#[test_case(BASE_URI, &json!({"contains": {"type": "string"}, "minContains": 2}), &json!(["a"]); "too few matches")]
#[test_case(BASE_URI, &json!({"$ref": "#/$defs/a", "$defs": {"a": {"contains": {"type": "string"}, "maxContains": 1}}}), &json!(["a", "b"]); "too many matches through a reference")]
#[test_case(BASE_URI, &json!({"propertyNames": false}), &json!({"a": 1, "b": 2}); "false property names")]
#[test_case(BASE_URI, &json!({"propertyNames": {"$ref": "#/$defs/s"}, "$defs": {"s": {"pattern": "^a"}}}), &json!({"b": 1}); "property names through a reference")]
#[test_case(BASE_URI, &json!({"$ref": "#/$defs/a", "$defs": {"a": {"$schema": "http://json-schema.org/draft-04/schema#", "minimum": 1, "exclusiveMinimum": true}}}), &json!(1); "boolean exclusive minimum")]
#[test_case(BASE_URI, &json!({"$ref": "#/$defs/a", "$defs": {"a": {"$schema": "http://json-schema.org/draft-04/schema#", "maximum": 1, "exclusiveMaximum": true}}}), &json!(2); "above boolean exclusive maximum")]
#[test_case(BASE_URI, &json!({"$ref": "#/$defs/a", "$defs": {"a": {"$schema": "http://json-schema.org/draft-07/schema#", "contentEncoding": "base64", "contentMediaType": "application/json"}}}), &json!("!!!"); "content encoding beside media type")]
#[test_case(BASE_URI, &json!({"properties": {"+1": {"properties": {"01": {"type": "string"}}}}}), &json!({"+1": {"01": 1}}); "names with a leading zero or plus")]
#[test_case(BASE_URI, &json!({"properties": {"200": {"type": "string"}}}), &json!({"200": 1}); "number as name")]
#[test_case(BASE_URI, &json!({"properties": {"0": {"prefixItems": [{"properties": {"007": {"type": "string"}}}]}}}), &json!({"0": [{"007": 1}]}); "numbers as names and indices")]
#[test_case(BASE_URI, &json!({"properties": {"1": {"$ref": "#/$defs/200"}}, "$defs": {"200": {"items": {"$ref": "#/$defs/leaf/properties/0"}}, "leaf": {"properties": {"0": {"type": "string"}}}}}), &json!({"1": [1]}); "references to numbers as names")]
#[test_case(BASE_URI, &json!({"$ref": "nested#/properties/0", "$defs": {"200": {"$id": "nested", "properties": {"0": {"properties": {"1": {"type": "string"}}}}}}}), &json!({"1": 1}); "numbers as names in an embedded resource")]
#[test_case(BASE_URI, &json!({"$ref": "#/$defs/a~", "$defs": {"a~": {"properties": {"1": {"type": "string"}}}}}), &json!({"1": 1}); "reference with a lone tilde")]
#[test_case(BASE_URI, &chain_into_embedded_resource(), &json!(1); "long reference chain into an embedded resource")]
#[test_case(BASE_URI, &json!({"pattern": "(?<=ab)c"}), &json!("abc"); "unfinished match")]
#[test_case(BASE_URI, &json!({"$ref": "#/$defs/a", "$defs": {"a": {"additionalProperties": true, "properties": {"x": {}}, "patternProperties": {"^y": {}}, "required": ["w"]}}}), &json!({"x": 1, "y": 1, "z": 1}); "additional properties true through a reference")]
#[test_case(BASE_URI, &json!({"items": true, "prefixItems": [{}], "minItems": 3}), &json!([1, 2]); "items true")]
#[test_case(BASE_URI, &json!({"properties": {"x": {"not": {"pattern": "(?<=ab)c"}}}}), &json!({"x": "abc"}); "unfinished match under not")]
#[test_case(BASE_URI, &json!({"properties": {"x": {"anyOf": [{"type": "integer"}, {"pattern": "(?<=ab)c"}]}}}), &json!({"x": "abc"}); "unfinished match under any of")]
#[test_case(BASE_URI, &json!({"properties": {"x": {"if": {"pattern": "(?<=ab)c"}, "then": {"maxLength": 1}}}}), &json!({"x": "abc"}); "unfinished match under if")]
#[test_case(BASE_URI, &json!({"properties": {"x": {"propertyNames": {"pattern": "(?<=ab)c"}}}}), &json!({"x": {"abc": 1}}); "unfinished match under property names")]
#[test_case(BASE_URI, &json!({"items": {"$ref": "nested"}, "$defs": {"a": {"$id": "nested", "not": {"$ref": "#/$defs/b"}, "$defs": {"b": {"pattern": "(?<=ab)c"}}}}}), &json!(["abc"]); "unfinished match in an embedded resource")]
#[test_case(BASE_URI, &json!({"properties": {"x": {"$ref": "nested", "unevaluatedProperties": false}}, "$defs": {"a": {"$id": "nested", "patternProperties": {"(?<=ab)c": true}}}}), &json!({"x": {"abc": 1}}); "unfinished match in another resource than unevaluated properties")]
#[test_case(BASE_URI, &json!({"contains": {"pattern": "(?<=ab)c"}}), &json!(["abc"]); "unfinished match under contains")]
#[test_case(BASE_URI, &json!({"type": "string", "properties": {"a": {}}, "unevaluatedProperties": true}), &json!({"a": 1, "b": 2}); "true under unevaluated properties")]
#[test_case(BASE_URI, &json!({"type": "string", "prefixItems": [{}], "unevaluatedItems": true}), &json!([1, 2]); "true under unevaluated items")]
#[test_case(BASE_URI, &json!({"type": "string", "if": {"title": "T"}}), &json!(1); "if without then and else")]
fn location_problems_outside_the_suite(base_uri: &str, schema: &Value, instance: &Value) {
    let draft = Draft::Draft202012;
    let validator = located_validator(draft, base_uri, schema);
    assert!(validator.validate(instance).is_err());
    let problems = location_problems(draft, schema, instance, &validator);
    assert_eq!(locations::one_per_line(&problems), "");
}

#[test_case(Draft::Draft4, &json!({"uniqueItems": false}), &json!([1, 1]), &json!([["", null], ["/uniqueItems", null]]); "unique items false")]
#[test_case(Draft::Draft201909, &json!({"$ref": "#/x", "x": {"items": []}}), &json!([1]), &json!([["", {"x": {"items": []}}], ["/$ref", null], ["/$ref/items", null]]); "items without schemas")]
#[test_case(Draft::Draft202012, &json!({"$ref": "#/x", "x": {"prefixItems": []}}), &json!([1]), &json!([["", {"x": {"prefixItems": []}}], ["/$ref", null], ["/$ref/prefixItems", null]]); "prefix items without schemas")]
#[test_case(Draft::Draft7, &json!({"format": "color"}), &json!("red"), &json!([["", null], ["/format", "color"]]); "unknown format")]
#[test_case(Draft::Draft7, &json!({"format": "color"}), &json!(1), &json!([["", null], ["/format", null]]); "unknown format and a number")]
#[test_case(Draft::Draft7, &json!({"contentEncoding": "base64"}), &json!("YQ=="), &json!([["", null], ["/contentEncoding", "base64"]]); "content encoding")]
#[test_case(Draft::Draft7, &json!({"contentMediaType": "application/json"}), &json!("{"), &json!([["", null], ["/contentMediaType", "application/json"]]); "content media type of another content")]
#[test_case(Draft::Draft7, &json!({"contentMediaType": "text/plain"}), &json!(1), &json!([["", null], ["/contentMediaType", null]]); "unknown content media type and a number")]
#[test_case(Draft::Draft7, &json!({"contentEncoding": "rot13", "contentMediaType": "application/json"}), &json!("{"), &json!([["", null], ["/contentEncoding", "rot13"], ["/contentMediaType", "application/json"]]); "unknown content encoding")]
#[test_case(Draft::Draft7, &json!({"$comment": "c", "title": "t"}), &json!(1), &json!([["", {"title": "t"}]]); "comment")]
#[test_case(Draft::Draft201909, &json!({"$vocabulary": {}, "title": "t"}), &json!(1), &json!([["", {"title": "t"}]]); "vocabulary")]
#[test_case(Draft::Draft202012, &json!({"additionalItems": false, "$recursiveRef": "#", "$recursiveAnchor": "a"}), &json!([1]), &json!([["", {"additionalItems": false, "$recursiveRef": "#", "$recursiveAnchor": "a"}]]); "keywords of draft 2019-09")]
fn units_and_annotations(draft: Draft, schema: &Value, instance: &Value, expected: &Value) {
    let validator = jsonschema::options()
        .with_draft(draft)
        .build(schema)
        .expect("Valid schema");
    assert_eq!(&annotated_units(&validator, instance), expected);
}

#[test]
fn keywords_of_vocabularies_not_in_use_annotate_the_schema() {
    let registry = Registry::new()
        .add(
            "https://example.com/meta",
            json!({
                "$id": "https://example.com/meta",
                "$schema": "https://json-schema.org/draft/2020-12/schema",
                "$vocabulary": {"https://json-schema.org/draft/2020-12/vocab/core": true}
            }),
        )
        .and_then(RegistryBuilder::prepare)
        .expect("Valid meta-schema");
    let mut schema = json!({
        "$schema": "https://example.com/meta",
        "$defs": {},
        "minimum": 5,
        "minContains": 1,
        "then": false,
        "contentEncoding": "base64",
        "unevaluatedItems": false
    });
    let validator = jsonschema::options()
        .with_registry(&registry)
        .build(&schema)
        .expect("Valid schema");
    let units = annotated_units(&validator, &json!(1));
    let keywords = schema.as_object_mut().expect("an object");
    keywords.remove("$schema");
    keywords.remove("$defs");
    assert_eq!(units, json!([["", keywords]]));
}

/// The path of every output unit, with its annotations.
fn annotated_units(validator: &Validator, instance: &Value) -> Value {
    let output = serde_json::to_value(validator.evaluate(instance).list()).expect("list output");
    let units = output["details"].as_array().expect("units");
    units
        .iter()
        .map(|unit| {
            let annotations = unit
                .get("annotations")
                .or_else(|| unit.get("droppedAnnotations"));
            json!([unit["evaluationPath"], annotations])
        })
        .collect()
}

/// Nine references, the last one to a place inside a resource that is embedded in the schema.
fn chain_into_embedded_resource() -> Value {
    let mut schema = json!({
        "$ref": "#/$defs/0",
        "$defs": {
            "7": {"$ref": "#/$defs/leaf/properties/x"},
            "leaf": {"$id": "leaf", "properties": {"x": {"type": "string"}}}
        }
    });
    for index in 0..7 {
        schema["$defs"][index.to_string()] = json!({"$ref": format!("#/$defs/{}", index + 1)});
    }
    schema
}

fn evaluate_outputs(evaluation: &jsonschema::Evaluation) -> EvaluateOutputs {
    EvaluateOutputs {
        list: serde_json::to_value(evaluation.list()).expect("list output serializable"),
        hierarchical: serde_json::to_value(evaluation.hierarchical())
            .expect("hierarchical output serializable"),
    }
}

fn output_entry_sort_key(value: &Value) -> (&str, &str, &str) {
    let Some(entry) = value.as_object() else {
        return ("", "", "");
    };
    let evaluation_path = entry
        .get("evaluationPath")
        .and_then(Value::as_str)
        .unwrap_or("");
    let schema_location = entry
        .get("schemaLocation")
        .and_then(Value::as_str)
        .unwrap_or("");
    let instance_location = entry
        .get("instanceLocation")
        .and_then(Value::as_str)
        .unwrap_or("");
    (evaluation_path, schema_location, instance_location)
}

fn normalize_output(value: &mut Value) {
    match value {
        Value::Object(map) => {
            for nested in map.values_mut() {
                normalize_output(nested);
            }
            if let Some(details) = map.get_mut("details").and_then(Value::as_array_mut) {
                details.sort_by(|left, right| {
                    output_entry_sort_key(left).cmp(&output_entry_sort_key(right))
                });
            }
            for key in ["annotations", "droppedAnnotations"] {
                if let Some(items) = map.get_mut(key).and_then(Value::as_array_mut) {
                    if items.iter().all(Value::is_string) {
                        items.sort_by(|left, right| {
                            left.as_str()
                                .unwrap_or("")
                                .cmp(right.as_str().unwrap_or(""))
                        });
                    }
                }
            }

            let mut keys: Vec<_> = map.keys().cloned().collect();
            keys.sort_unstable();
            let mut sorted = serde_json::Map::new();
            for key in keys {
                if let Some(value) = map.remove(&key) {
                    sorted.insert(key, value);
                }
            }
            *map = sorted;
        }
        Value::Array(items) => {
            for item in items {
                normalize_output(item);
            }
        }
        _ => {}
    }
}

fn normalize_const_values(schema: &mut Value) {
    match schema {
        Value::Object(map) => {
            for nested in map.values_mut() {
                normalize_const_values(nested);
            }
            if let Some(const_value) = map.get_mut("const") {
                normalize_output(const_value);
            }
        }
        Value::Array(items) => {
            for item in items {
                normalize_const_values(item);
            }
        }
        _ => {}
    }
}

fn output_spec_validator() -> &'static Validator {
    static VALIDATOR: OnceLock<Validator> = OnceLock::new();
    VALIDATOR.get_or_init(|| {
        let mut schema: Value = serde_json::from_str(include_str!("output_spec_schema.json"))
            .expect("output spec schema JSON is valid");
        if let Value::Object(ref mut map) = schema {
            map.remove("$schema");
        }
        validator_for(&schema).expect("output spec schema must be valid")
    })
}

fn validate_against_output_spec(value: &Value) {
    if let Err(error) = output_spec_validator().validate(value) {
        panic!("Output does not match JSON Schema validation-output schema: {error}");
    }
}

fn build_validator(schema: &Value, version: &str, file: &str) -> Validator {
    match version_draft_override(version) {
        Some(draft) => jsonschema::options()
            .with_draft(draft)
            .build(schema)
            .unwrap_or_else(|err| panic!("Invalid schema in {file}: {err}")),
        None => {
            validator_for(schema).unwrap_or_else(|err| panic!("Invalid schema in {file}: {err}"))
        }
    }
}

fn produce_output(evaluation: &Evaluation, format: &str) -> Option<Value> {
    match format {
        "flag" => {
            let value = serde_json::to_value(evaluation.flag()).expect("flag output serializable");
            debug_output("flag", &value);
            Some(value)
        }
        "list" => {
            let value = serde_json::to_value(evaluation.list()).expect("list output serializable");
            debug_output("list", &value);
            Some(value)
        }
        "hierarchical" => {
            let value = serde_json::to_value(evaluation.hierarchical())
                .expect("hierarchical output serializable");
            debug_output("hierarchical", &value);
            Some(value)
        }
        _ => None,
    }
}

// Prints serialized output when `JSONSCHEMA_DEBUG_OUTPUT` is set.
#[allow(clippy::print_stderr)]
fn debug_output(format: &str, value: &Value) {
    if std::env::var("JSONSCHEMA_DEBUG_OUTPUT").is_ok() {
        eprintln!(
            "=== {format} ===\n{}",
            serde_json::to_string_pretty(value).expect("output to stringify")
        );
    }
}

fn prepare_schema_for_version(schema: &Value, version: &str) -> Value {
    if is_v1(version) {
        if let Value::Object(mut map) = schema.clone() {
            map.remove("$schema");
            map.into()
        } else {
            schema.clone()
        }
    } else {
        schema.clone()
    }
}

fn version_draft_override(version: &str) -> Option<Draft> {
    match version {
        v if is_v1(v) => Some(Draft::Draft202012),
        _ => None,
    }
}

fn is_v1(version: &str) -> bool {
    version == "v1" || version.starts_with("v1-")
}

fn output_schema_retriever(remotes: &'static [OutputRemote]) -> OutputSchemaRetriever {
    OutputSchemaRetriever { documents: remotes }
}

#[derive(Clone, Copy)]
struct OutputSchemaRetriever {
    documents: &'static [OutputRemote],
}

impl Retrieve for OutputSchemaRetriever {
    fn retrieve(
        &self,
        uri: &Uri<String>,
    ) -> Result<Value, Box<dyn std::error::Error + Send + Sync>> {
        self.documents
            .iter()
            .find(|doc| doc.uri == uri.as_str())
            .map(|doc| {
                serde_json::from_str(doc.contents).expect("Output schema must be valid JSON")
            })
            .ok_or_else(|| format!("Unknown output schema reference: {uri}").into())
    }
}
