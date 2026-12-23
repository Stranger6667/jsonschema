#![cfg(not(target_arch = "wasm32"))]

use ahash::HashMap;
use jsonschema::{uri, Registry, RegistryBuilder};
use referencing::{pointer, Resolver};
use serde::Deserialize;
use serde_json::Value;
use std::{fs, path::Path};
use testsuite::{annotation_suite, EvaluateOutputs};

#[derive(Debug, Deserialize)]
struct AnnotationTestFile {
    suite: Vec<SuiteCase>,
}

#[derive(Debug, Deserialize)]
struct SuiteCase {
    description: String,
    compatibility: Option<String>,
    schema: Value,
    tests: Vec<TestCase>,
}

// Cases run under the newest dialect this crate implements; a `compatibility` of `9999` marks a
// future release.
const LATEST_DIALECT: u32 = 2020;

fn runs_under_latest_dialect(compatibility: &str) -> bool {
    compatibility.split(',').all(|constraint| {
        if let Some(release) = constraint.strip_prefix("<=") {
            LATEST_DIALECT <= parse_release(release)
        } else if let Some(release) = constraint.strip_prefix('=') {
            LATEST_DIALECT == parse_release(release)
        } else {
            LATEST_DIALECT >= parse_release(constraint)
        }
    })
}

fn parse_release(release: &str) -> u32 {
    release.parse().expect("a dialect release number")
}

#[derive(Debug, Deserialize)]
struct TestCase {
    instance: Value,
    assertions: Vec<Assertion>,
}

#[derive(Debug, Deserialize)]
struct Assertion {
    location: String,
    keyword: String,
    expected: HashMap<String, Value>,
}

/// An annotation, with the schema that has its keyword.
struct Annotation<'r> {
    instance_location: String,
    keyword: String,
    schema: &'r Value,
    value: Value,
}

fn collect_annotations<'r>(
    evaluation: &jsonschema::Evaluation,
    root: &Resolver<'r>,
) -> Vec<Annotation<'r>> {
    let mut result = Vec::new();
    for entry in evaluation.iter_annotations() {
        let annotations = entry.annotations.value();
        let location = entry.schema_location;
        let keyword = keyword_from_schema_location(location);
        let mut push = |location: &str, keyword: &str, value: &Value| {
            result.push(Annotation {
                instance_location: entry.instance_location.to_string(),
                keyword: keyword.to_owned(),
                schema: schema_at(root, location),
                value: value.clone(),
            });
        };
        match annotations.as_object() {
            Some(bundle) if !is_schema_valued_keyword(keyword) => {
                for (keyword, value) in bundle {
                    push(location, keyword, value);
                }
            }
            _ => {
                let parent = &location[..location.len() - keyword.len() - 1];
                push(parent, keyword, annotations);
            }
        }
    }
    result
}

/// The schema at a pointer into the root resource, or at an absolute location.
fn schema_at<'r>(root: &Resolver<'r>, location: &str) -> &'r Value {
    if location.contains('#') {
        root.lookup(location).expect("a schema").contents()
    } else {
        let root = root.lookup("#").expect("the root schema").contents();
        pointer(root, location).expect("a schema")
    }
}

fn keyword_from_schema_location(schema_location: &str) -> &str {
    schema_location
        .rsplit('/')
        .next()
        .unwrap_or(schema_location)
}

fn is_schema_valued_keyword(keyword: &str) -> bool {
    keyword == "contentSchema"
}

fn evaluate_outputs(evaluation: &jsonschema::Evaluation) -> EvaluateOutputs {
    EvaluateOutputs {
        list: serde_json::to_value(evaluation.list()).expect("list output serializable"),
        hierarchical: serde_json::to_value(evaluation.hierarchical())
            .expect("hierarchical output serializable"),
    }
}

#[annotation_suite(path = "crates/jsonschema/tests/suite/annotations/tests")]
fn generated_evaluate(file: &str, case: &str) -> Option<fn(&Value) -> EvaluateOutputs> {}

#[test]
fn test_annotation_suite() {
    let suite_path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("suite")
        .join("annotations")
        .join("tests");

    let mut failures: Vec<String> = Vec::new();

    let mut entries: Vec<_> = fs::read_dir(&suite_path)
        .expect("Failed to read annotation test directory")
        .filter_map(Result::ok)
        .filter(|e| e.path().extension().is_some_and(|ext| ext == "json"))
        .collect();
    entries.sort_by_key(std::fs::DirEntry::path);

    for entry in entries {
        let filepath = entry.path();
        let filename = filepath.file_name().unwrap().to_str().unwrap();

        let content = fs::read_to_string(&filepath)
            .unwrap_or_else(|err| panic!("Failed to read {}: {err}", filepath.display()));

        let test_file: AnnotationTestFile = serde_json::from_str(&content)
            .unwrap_or_else(|err| panic!("Failed to parse {}: {err}", filepath.display()));

        for suite_case in &test_file.suite {
            if suite_case
                .compatibility
                .as_deref()
                .is_some_and(|compatibility| !runs_under_latest_dialect(compatibility))
            {
                continue;
            }
            let description = &suite_case.description;
            let schema = &suite_case.schema;

            let validator = match jsonschema::options().build(schema) {
                Ok(v) => v,
                Err(e) => {
                    let test_id = format!("{filename} / {description} / 0");
                    failures.push(format!(
                        "FAILED to build schema for {test_id}: {e}\nSchema: {}",
                        serde_json::to_string_pretty(schema).unwrap()
                    ));
                    continue;
                }
            };

            let base_uri = schema["$id"].as_str().unwrap_or("json-schema:///");
            let registry = Registry::new()
                .add(base_uri, schema)
                .and_then(RegistryBuilder::prepare)
                .expect("Valid schema");
            let root = registry.resolver(uri::from_str(base_uri).expect("Valid base URI"));

            let generated = generated_evaluate(filename, description);
            for (test_idx, test_case) in suite_case.tests.iter().enumerate() {
                let test_id = format!("{filename} / {description} / {test_idx}");

                let evaluation = validator.evaluate(&test_case.instance);
                if let Some(generated) = generated {
                    if generated(&test_case.instance) != evaluate_outputs(&evaluation) {
                        failures.push(format!("FAILED: {test_id}\nGenerated `evaluate` differs"));
                    }
                }
                let collected = collect_annotations(&evaluation, &root);

                let mut test_failed = false;
                let mut test_errors: Vec<String> = Vec::new();

                for assertion in &test_case.assertions {
                    let location = &assertion.location;
                    let keyword = &assertion.keyword;
                    let expected = &assertion.expected;
                    let actual: Vec<_> = collected
                        .iter()
                        .filter(|found| {
                            found.instance_location == *location && found.keyword == *keyword
                        })
                        .collect();
                    let expected: Vec<_> = expected
                        .iter()
                        .map(|(location, value)| (schema_at(&root, location), value))
                        .collect();
                    let is_same = |found: &Annotation<'_>, (schema, value): &(&Value, &Value)| {
                        std::ptr::eq(found.schema, *schema) && found.value == **value
                    };
                    let has_all = expected
                        .iter()
                        .all(|expected| actual.iter().any(|found| is_same(found, expected)));
                    let has_no_other = actual
                        .iter()
                        .all(|found| expected.iter().any(|expected| is_same(found, expected)));
                    if !has_all || !has_no_other {
                        let actual: Vec<_> = actual
                            .iter()
                            .map(|found| format!("{} in {}", found.value, found.schema))
                            .collect();
                        test_failed = true;
                        test_errors.push(format!(
                            "  Keyword: {keyword:?}\n  Instance: {location:?}\n  Expected: {:?}\n  Got: {actual:?}",
                            assertion.expected
                        ));
                    }
                }

                if test_failed {
                    failures.push(format!(
                        "FAILED: {test_id}\nInstance: {}\n{}",
                        serde_json::to_string(&test_case.instance).unwrap(),
                        test_errors.join("\n")
                    ));
                }
            }
        }
    }

    assert!(
        failures.is_empty(),
        "\n{} annotation test(s) failed:\n\n{}",
        failures.len(),
        failures.join("\n\n")
    );
}
