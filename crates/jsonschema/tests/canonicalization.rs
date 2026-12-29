use std::{
    cmp::Ordering,
    collections::{hash_map::DefaultHasher, BTreeMap, BTreeSet, HashSet},
    hash::{Hash, Hasher},
    ptr, slice,
};

use jsonschema::{
    canonical::{
        options, AlwaysValid, CanonicalKind, CanonicalSchema, CanonicalView, CanonicalizeOptions,
        Cause, Containment, Distinctness, EncodedContentView, ObjectViolationView, OperandMismatch,
        PreparedDocument, RawReason, Satisfiability, StringView, UnknownContainmentReason,
        UnknownSatisfiabilityReason, UnsatisfiableReason,
    },
    canonicalize, validator_for, CanonicalizationError, Draft, JsonType, PatternOptions,
    PatternSyntax, Registry, Retrieve, Uri,
};
use serde_json::{json, Map, Number, Value};
use test_case::test_case;

#[test_case(
    &json!({
        "$ref": "#/$defs/node",
        "$defs": {"node": {"anyOf": [
            {"properties": {"p": {"contains": {
                "dependentSchemas": {"p": {"$ref": "#/$defs/node"}},
                "unevaluatedProperties": false
            }}}},
            {}
        ]}}
    });
    "unevaluated properties reaching itself through a reference"
)]
#[test_case(
    &json!({
        "$ref": "https://example.com/x",
        "$defs": {"x": {"$id": "https://example.com/x", "$schema": "https://example.com/unknown", "type": "string"}}
    });
    "a reference to an embedded resource of an unknown draft"
)]
#[test_case(
    &json!({
        "type": "object",
        "if": {"properties": {"k": {"const": "a"}}, "required": ["k"]},
        "then": {},
        "else": {"allOf": independent_conditions("e", 8)},
        "unevaluatedProperties": false
    });
    "unevaluated properties beside too many conditions under else"
)]
#[test_case(
    &json!({
        "oneOf": [
            {"required": ["u"], "allOf": independent_conditions("u", 6)},
            {"required": ["v"], "allOf": independent_conditions("v", 6)},
            {"required": ["w"], "allOf": independent_conditions("w", 6)}
        ],
        "unevaluatedProperties": false
    });
    "unevaluated properties beside oneOf branches of too many conditions"
)]
fn unsupported_document_round_trips_verbatim(schema: &Value) {
    let canonical = canonicalize(schema).expect("canonicalizes");
    assert_eq!(&canonical.to_json_schema(), schema);
    assert!(matches!(canonical.view(), CanonicalView::Raw(_)));
}

// Each condition doubles the cases `unevaluatedProperties` has to be read in.
fn independent_conditions(prefix: &str, count: usize) -> Vec<Value> {
    (0..count)
        .map(|index| {
            json!({
                "if": {"required": [format!("{prefix}{index}")]},
                "then": {"properties": {format!("{prefix}-then-{index}"): {}}}
            })
        })
        .collect()
}

#[test_case(
    &json!({
        "https://json-schema.org/draft/2020-12/vocab/core": true,
        "https://json-schema.org/draft/2020-12/vocab/applicator": true
    });
    "standard vocabularies left out"
)]
fn a_custom_vocabulary_reached_through_a_reference_stays_raw(vocabulary: &Value) {
    let dialect = "https://example.com/dialect";
    let registry = Registry::new()
        .add(
            dialect,
            json!({
                "$schema": "https://json-schema.org/draft/2020-12/schema",
                "$id": dialect,
                "$vocabulary": vocabulary
            }),
        )
        .expect("the dialect URI is valid")
        .prepare()
        .expect("the dialect registry prepares");
    let schema = json!({
        "$defs": {"value": {"minimum": 10}},
        "$ref": "#/$defs/value",
        "$schema": dialect
    });

    let canonical = options()
        .with_draft(Draft::Draft202012)
        .with_registry(&registry)
        .canonicalize(&schema)
        .expect("canonicalizes");

    assert_eq!(canonical.to_json_schema(), schema);
    assert!(matches!(canonical.view(), CanonicalView::Raw(_)));
}

#[test_case("https://json-schema.org/draft/2019-09/schema"; "draft 2019-09")]
fn a_reference_below_a_custom_meta_schema_reads_the_vocabularies_of_its_draft(draft: &str) {
    let dialect = "https://example.com/dialect";
    let registry = Registry::new()
        .add(dialect, json!({"$schema": draft, "$id": dialect}))
        .expect("the dialect URI is valid")
        .prepare()
        .expect("the dialect registry prepares");

    let canonicalize = |meta_schema: &str| {
        options()
            .with_registry(&registry)
            .canonicalize(&json!({
                "$schema": draft,
                "$defs": {"value": {"$schema": meta_schema, "allOf": [{"type": "string"}]}},
                "$ref": "#/$defs/value/allOf/0"
            }))
            .expect("canonicalizes")
            .to_json_schema()
    };

    assert_eq!(canonicalize(dialect), canonicalize(draft));
}

// A registry with `http://e.invalid/dialect`, a meta-schema building on `draft`.
fn dialect_registry(draft: &str, vocabulary: Option<Value>) -> Registry<'static> {
    let mut dialect = json!({"$schema": draft});
    if let Some(vocabulary) = vocabulary {
        dialect["$vocabulary"] = vocabulary;
    }
    Registry::new()
        .add("http://e.invalid/dialect", dialect)
        .expect("the dialect URI is valid")
        .prepare()
        .expect("the dialect registry prepares")
}

fn vocabularies_2020_12(others: &Value) -> Value {
    let mut vocabularies = json!({
        "https://json-schema.org/draft/2020-12/vocab/core": true,
        "https://json-schema.org/draft/2020-12/vocab/applicator": true,
        "https://json-schema.org/draft/2020-12/vocab/unevaluated": true,
        "https://json-schema.org/draft/2020-12/vocab/validation": true,
        "https://json-schema.org/draft/2020-12/vocab/meta-data": true,
        "https://json-schema.org/draft/2020-12/vocab/format-annotation": true,
        "https://json-schema.org/draft/2020-12/vocab/content": true
    });
    for (uri, required) in others.as_object().expect("vocabularies by URI") {
        vocabularies[uri] = required.clone();
    }
    vocabularies
}

#[test]
fn a_custom_meta_schema_reads_as_the_draft_it_builds_on() {
    let draft = "http://json-schema.org/draft-07/schema#";
    let registry = dialect_registry(draft, None);
    let schema = |meta_schema: &str| json!({"$schema": meta_schema, "if": {"type": "string"}, "then": {"minLength": 1}});

    let canonical = options()
        .with_registry(&registry)
        .canonicalize(&schema("http://e.invalid/dialect"))
        .expect("canonicalizes");

    assert_ne!(canonical.kind(), CanonicalKind::Raw);
    assert_eq!(
        canonical.to_json_schema(),
        canonicalize(&schema(draft))
            .expect("canonicalizes")
            .to_json_schema()
    );
}

#[test_case(
    &json!({
        "https://json-schema.org/draft/2020-12/vocab/core": true,
        "https://json-schema.org/draft/2020-12/vocab/applicator": true
    }),
    &json!({"properties": {"a": {"$schema": "http://e.invalid/dialect", "minimum": 1}}});
    "standard vocabularies left out in a subschema"
)]
#[test_case(
    &vocabularies_2020_12(&json!({"http://e.invalid/units": true})),
    &json!({"$schema": "http://e.invalid/dialect", "minimum": 1});
    "a vocabulary beside the standard ones"
)]
fn a_custom_meta_schema_with_other_vocabularies_stays_raw(vocabulary: &Value, schema: &Value) {
    let registry = dialect_registry(
        "https://json-schema.org/draft/2020-12/schema",
        Some(vocabulary.clone()),
    );

    let canonical = options()
        .with_registry(&registry)
        .canonicalize(schema)
        .expect("canonicalizes");

    assert_eq!(canonical.to_json_schema(), *schema);
    assert_eq!(canonical.kind(), CanonicalKind::Raw);
}

#[test_case(
    &json!({"properties": {"a": {"oneOf": [{"const": [1]}, {"type": "array"}]}}}),
    RawReason::Unmodeled,
    Some("/properties/a");
    "a oneOf whose shared values cannot be excluded names its node"
)]
#[test_case(
    &json!({
        "type": "object",
        "dependentSchemas": {
            "a": {"properties": {"a1": {}}}, "b": {"properties": {"b1": {}}},
            "c": {"properties": {"c1": {}}}, "d": {"properties": {"d1": {}}},
            "e": {"properties": {"e1": {}}}, "f": {"properties": {"f1": {}}},
            "g": {"properties": {"g1": {}}}, "h": {"properties": {"h1": {}}}
        },
        "unevaluatedProperties": false
    }),
    RawReason::OutgrewCases,
    None;
    "a conditional split past its case budget"
)]
#[test_case(
    &json!({"properties": {"a": {
        "if": {"required": ["x"]},
        "then": {"properties": {"b": {"$schema": "https://example.com/unknown-dialect"}}},
        "unevaluatedProperties": false
    }}}),
    RawReason::Unmodeled,
    Some("/properties/a");
    "a node the run rewrote names itself, not the rewrite"
)]
// Read as the document reads numbers, `k` accepts nothing and so does the resource. Read as Draft 4
// does, `k` accepts `1.0`, and the two objects need an intersection the form cannot write.
#[test_case(
    &draft4_resource_accepting_only_whole_floats(),
    RawReason::InexactIntersection,
    None;
    "a draft 4 resource that only the reading of its own integers leaves unwritable"
)]
fn a_raw_document_reports_what_stopped_it(
    schema: &Value,
    reason: RawReason,
    pointer: Option<&str>,
) {
    let canonical = canonicalize(schema).expect("canonicalizes");
    let CanonicalView::Raw(raw) = canonical.view() else {
        panic!("expected a raw document, got {:?}", canonical.kind());
    };
    assert_eq!(&raw.schema, schema);
    assert_eq!(raw.reason, reason);
    assert_eq!(raw.pointer.as_deref(), pointer);
}

#[test]
fn a_product_past_the_intersection_allowance_reports_it() {
    let branches: Vec<Value> = (0..20)
        .map(|index| {
            let mut then_properties = Map::new();
            then_properties.insert(format!("f{index}"), json!({"type": "string"}));
            json!({
                "if": {
                    "type": "object",
                    "properties": {"kind": {"const": format!("k{index}")}},
                    "required": ["kind"]
                },
                "then": {"type": "object", "properties": then_properties}
            })
        })
        .collect();
    let schema = json!({"allOf": branches});

    let canonical = canonicalize(&schema).expect("canonicalizes");

    let CanonicalView::Raw(raw) = canonical.view() else {
        panic!("expected a raw document, got {:?}", canonical.kind());
    };
    assert_eq!(raw.reason, RawReason::OutgrewIntersections);
    assert_eq!(raw.pointer, None);
}

// With `backtrack_limit(1)` the engine cannot finish matching `(?<=ab)c` against "abc", so the run
// commits to neither outcome and keeps the document as written.
#[test_case(&json!({"const": "abc", "pattern": "(?<=ab)c"}), &json!("abc"); "const under a pattern")]
fn an_unfinished_regex_match_keeps_the_document_raw(schema: &Value, instance: &Value) {
    let canonical = options()
        .with_pattern_options(PatternOptions::fancy_regex().backtrack_limit(1))
        .canonicalize(schema)
        .expect("canonicalizes");
    let emitted = canonical.to_json_schema();
    let finishing = |schema: &Value| {
        jsonschema::options()
            .with_pattern_options(PatternOptions::fancy_regex())
            .build(schema)
            .expect("schema compiles")
            .is_valid(instance)
    };
    assert_eq!(finishing(&emitted), finishing(schema));
    assert_eq!(&emitted, schema);
    assert!(matches!(canonical.view(), CanonicalView::Raw(_)));
}

// The match decides whether the first `k` lies inside the second, so the two branches stay apart.
#[test]
fn an_unfinished_regex_match_keeps_two_properties_apart() {
    let schema = json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "anyOf": [
            {"type": "object", "properties": {"k": {"type": "string", "pattern": "(?<=ab)c"}}},
            {"type": "object", "properties": {"k": {"const": "abc"}, "m": {"type": "integer"}}}
        ]
    });
    let canonical = options()
        .with_pattern_options(PatternOptions::fancy_regex().backtrack_limit(1))
        .canonicalize(&schema)
        .expect("canonicalizes");
    assert_eq!(canonical.to_json_schema(), schema);
}

const PET_DOCUMENT: &str = r##"{
    "$defs": {
        "Named": {"type": "object", "properties": {"name": {"type": "string"}}, "required": ["name"]},
        "Pet": {"allOf": [
            {"$ref": "#/$defs/Named"},
            {"properties": {"age": {"type": "integer", "minimum": 0}}}
        ]},
        "Tree": {"type": "object", "properties": {
            "kids": {"type": "array", "items": {"$ref": "#/$defs/Tree"}},
            "leaf": {"$ref": "#/$defs/Named"}
        }},
        "Dead": {"allOf": [{"type": "integer", "minimum": 5}, {"maximum": 3}]},
        "Opaque": {"dependencies": {}, "unevaluatedProperties": false}
    },
    "type": "object",
    "properties": {"pet": {"$ref": "#/$defs/Pet"}}
}"##;

fn canonicalize_at(
    document: &Value,
    pointer: &str,
) -> Result<CanonicalSchema, CanonicalizationError> {
    options().prepare(document)?.canonicalize_at(pointer)
}

fn pet_document() -> Value {
    serde_json::from_str(PET_DOCUMENT).expect("valid JSON")
}

// Its own subschema selected, so that the rewrite of `unevaluatedItems` reaches it again.
#[test_case(&json!({}); "no keywords")]
#[test_case(&json!(true); "true")]
fn an_unevaluated_properties_that_rejects_nothing_does_not_change_a_recursive_selection(
    accepting: &Value,
) {
    let mut document = json!({
        "$schema": "https://json-schema.org/draft/2019-09/schema",
        "$defs": {"Tree": {"additionalProperties": {
            "$ref": "#/$defs/Tree",
            "unevaluatedItems": {"const": "a"}
        }}}
    });
    let pointer = "/$defs/Tree/additionalProperties";
    let without = canonicalize_at(&document, pointer).expect("canonicalizes");
    document["$defs"]["Tree"]["additionalProperties"]["unevaluatedProperties"] = accepting.clone();
    let with = canonicalize_at(&document, pointer).expect("canonicalizes");
    assert_eq!(with.to_json_schema(), without.to_json_schema());
}
fn draft4_resource_accepting_only_whole_floats() -> Value {
    json!({
        "$ref": "https://example.com/old",
        "$defs": {"old": {
            "id": "https://example.com/old",
            "$schema": "http://json-schema.org/draft-04/schema#",
            "allOf": [
                {
                    "type": "object",
                    "required": ["k"],
                    "properties": {"k": {"type": "number", "not": {"type": "integer"}, "multipleOf": 1}},
                    "patternProperties": {"^a": {"type": "integer"}}
                },
                {"properties": {"a1": {"type": "number"}}, "additionalProperties": {"type": "string"}}
            ]
        }}
    })
}

fn document_with_embedded_resource(min_length: u64) -> Value {
    json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "properties": {
            "pet": {"$ref": "https://example.com/schemas/pet"},
            "name": {"$ref": "https://example.com/schemas/pet#/$defs/name"}
        },
        "$defs": {"Pet": {
            "$id": "https://example.com/schemas/pet",
            "$defs": {"name": {"type": "string", "minLength": min_length}},
            "properties": {"name": {"$ref": "#/$defs/name"}}
        }}
    })
}

#[test_case("/properties/pet"; "reference to the resource")]
fn selections_compare_across_documents_that_embed_one_resource_differently(pointer: &str) {
    let old = document_with_embedded_resource(1);
    let new = document_with_embedded_resource(5);
    let old = options()
        .with_base_uri("https://example.com/old.json")
        .prepare(&old)
        .expect("prepares")
        .canonicalize_at(pointer)
        .expect("canonicalizes");
    let new = options()
        .with_base_uri("https://example.com/new.json")
        .prepare(&new)
        .expect("prepares")
        .canonicalize_at(pointer)
        .expect("canonicalizes");
    assert!(matches!(old.covers(&new), Ok(Containment::Yes)));
    assert!(matches!(new.covers(&old), Ok(Containment::No)));
}

fn openapi_document() -> Value {
    json!({
        "openapi": "3.1.0",
        "type": 5,
        "paths": {"/users": {"get": {"responses": {"200": {"content": {"application/json": {
            "schema": {"$ref": "#user"}
        }}}}},
        "post": {"requestBody": {"content": {"application/json": {
            "schema": {"$ref": "https://example.com/schemas/pet"}
        }}}},
        "put": {"requestBody": {"content": {"application/json": {
            "schema": {"$ref": "https://example.com/schemas/pet#/$defs/name"}
        }}}}}},
        "components": {"schemas": {
            "User": {"$anchor": "user", "type": "object", "required": ["name"]},
            "Pet": {
                "$id": "https://example.com/schemas/pet",
                "$defs": {"name": {"type": "string", "minLength": 1}},
                "type": "object",
                "properties": {"name": {"$ref": "#/$defs/name"}}
            },
            "Broken": {"type": 5},
            "Number": 5,
            "List": [{"type": "string"}]
        }}
    })
}

#[test_case("/paths/~1users/get/responses/200/content/application~1json/schema", &json!({"type": "object", "required": ["name"]}); "reference by anchor")]
fn prepared_openapi_document_canonicalizes_schema_objects(pointer: &str, expected: &Value) {
    let document = openapi_document();
    let selected = options()
        .with_base_uri("https://example.com/openapi.json")
        .prepare_openapi(&document)
        .expect("prepares")
        .canonicalize_at(pointer)
        .expect("canonicalizes");
    let expected = canonicalize(expected).expect("canonicalizes");
    assert!(matches!(selected.covers(&expected), Ok(Containment::Yes)));
    assert!(matches!(expected.covers(&selected), Ok(Containment::Yes)));
}

fn draft7_schema_with_unapplied_pattern() -> Value {
    json!({
        "$schema": "http://json-schema.org/draft-07/schema#",
        "definitions": {"x": {"pattern": "["}}
    })
}

fn read_prepared_schema(
    validate_formats: bool,
    read: fn(&PreparedDocument<'_>) -> Result<(), CanonicalizationError>,
) -> Result<(), CanonicalizationError> {
    let schema = draft7_schema_with_unapplied_pattern();
    let prepared = options()
        .should_validate_formats(validate_formats)
        .prepare(&schema)
        .expect("prepares");
    read(&prepared)
}

fn canonicalize_prepared(validate_formats: bool) -> Result<(), CanonicalizationError> {
    read_prepared_schema(validate_formats, |prepared| {
        prepared.canonicalize().map(|_| ())
    })
}

fn canonicalize_schema_object(validate_formats: bool) -> Result<(), CanonicalizationError> {
    let document = json!({
        "openapi": "3.1.0",
        "components": {"schemas": {"Draft7": draft7_schema_with_unapplied_pattern()}}
    });
    let prepared = options()
        .should_validate_formats(validate_formats)
        .prepare_openapi(&document)
        .expect("prepares");
    prepared
        .canonicalize_at("/components/schemas/Draft7")
        .map(|_| ())
}

// A read that does not validate formats checks none in the schema either, as a build does: a
// pattern nothing applies is not read.
#[test_case(canonicalize_prepared; "prepared document")]
#[test_case(canonicalize_schema_object; "schema object")]
fn prepared_documents_check_meta_schema_formats_as_told(
    read: fn(bool) -> Result<(), CanonicalizationError>,
) {
    read(false).expect("reads without formats");
    assert_eq!(
        read(true).expect_err("formats validated").to_string(),
        r#"schema validation failed: "[" is not a "regex""#
    );
}

#[test]
fn prepared_openapi_document_takes_base_uri_with_empty_fragment() {
    let document = openapi_document();
    let selected = options()
        .with_base_uri("https://example.com/openapi.json#")
        .prepare_openapi(&document)
        .expect("prepares")
        .canonicalize_at("/paths/~1users/get/responses/200/content/application~1json/schema")
        .expect("canonicalizes");
    let expected =
        canonicalize(&json!({"type": "object", "required": ["name"]})).expect("canonicalizes");
    assert!(matches!(selected.covers(&expected), Ok(Containment::Yes)));
    assert!(matches!(expected.covers(&selected), Ok(Containment::Yes)));
}

#[test_case(""; "document")]
fn prepared_openapi_document_rejects_pointer_outside_schema_objects(pointer: &str) {
    let document = openapi_document();
    let prepared = options().prepare_openapi(&document).expect("prepares");
    let error = prepared
        .canonicalize_at(pointer)
        .expect_err("No Schema Object");
    assert!(matches!(
        &error,
        CanonicalizationError::OutsideSchemaObjects(rejected) if rejected == pointer
    ));
    assert_eq!(
        error.to_string(),
        format!("no Schema Object at pointer: {pointer}")
    );
}

#[test_case("https://example.com/openapi.json"; "uri it was added under")]
fn prepared_openapi_document_follows_a_dynamic_reference_from_its_base_uri(base_uri: &str) {
    let document = json!({
        "openapi": "3.2.0",
        "$self": "https://example.com/sub/openapi.json",
        "components": {"schemas": {
            "Node": {"$dynamicAnchor": "node", "$ref": "name.json"},
            "Tree": {"$dynamicRef": "#node"}
        }}
    });
    let name = json!({"type": "string"});
    let registry = Registry::new()
        .add("https://example.com/sub/name.json", &name)
        .expect("adds")
        .prepare()
        .expect("prepares");
    let selected = options()
        .with_registry(&registry)
        .with_base_uri(base_uri)
        .prepare_openapi(&document)
        .expect("prepares")
        .canonicalize_at("/components/schemas/Tree")
        .expect("canonicalizes");
    let expected = canonicalize(&name).expect("canonicalizes");
    assert!(matches!(selected.covers(&expected), Ok(Containment::Yes)));
    assert!(matches!(expected.covers(&selected), Ok(Containment::Yes)));
}

#[test_case("#/components/schemas/User", "User"; "json pointer")]
fn prepared_openapi_document_resolves_references_to_its_schema_objects(
    reference: &str,
    expected: &str,
) {
    let document = json!({
        "openapi": "3.2.0",
        "$self": "https://example.com/sub/openapi.json",
        "components": {"schemas": {
            "User": {"$id": "https://example.com/schemas/user", "type": "object"},
            "Name": {"$anchor": "name", "type": "string"}
        }}
    });
    let prepared = options()
        .with_base_uri("https://example.com/openapi.json")
        .prepare_openapi(&document)
        .expect("prepares");
    let resolved = prepared.resolver().lookup(reference).expect("resolves");
    assert!(ptr::eq(
        resolved.contents(),
        ptr::from_ref(&document["components"]["schemas"][expected])
    ));
}

#[test]
fn prepared_openapi_document_resolves_references_into_the_given_registry() {
    let document = json!({"openapi": "3.1.0"});
    let name = json!({"type": "string"});
    let registry = Registry::new()
        .add("https://example.com/name.json", &name)
        .expect("adds")
        .prepare()
        .expect("prepares");
    let prepared = options()
        .with_registry(&registry)
        .with_base_uri("https://example.com/openapi.json")
        .prepare_openapi(&document)
        .expect("prepares");
    let resolved = prepared.resolver().lookup("name.json").expect("resolves");
    assert!(ptr::eq(resolved.contents(), ptr::from_ref(&name)));
}

// In draft 7 the keywords beside `$ref` are ignored.
#[test_case(Draft::Draft7, &json!({"type": "number"}); "draft 7")]
fn prepared_openapi_document_reads_schema_objects_in_the_given_draft(
    draft: Draft,
    expected: &Value,
) {
    let document = json!({"openapi": "3.1.0", "components": {"schemas": {
        "Sized": {"$ref": "#/components/schemas/Number", "minimum": 5},
        "Number": {"type": "number"}
    }}});
    let selected = options()
        .with_draft(draft)
        .prepare_openapi(&document)
        .expect("prepares")
        .canonicalize_at("/components/schemas/Sized")
        .expect("canonicalizes");
    let expected = options()
        .with_draft(draft)
        .canonicalize(expected)
        .expect("canonicalizes");
    assert!(matches!(selected.covers(&expected), Ok(Containment::Yes)));
    assert!(matches!(expected.covers(&selected), Ok(Containment::Yes)));
}

#[test]
fn prepared_openapi_document_rejects_what_is_not_a_schema() {
    let document = openapi_document();
    let prepared = options().prepare_openapi(&document).expect("prepares");
    assert!(matches!(
        prepared.canonicalize_at("/components/schemas/Missing"),
        Err(CanonicalizationError::PointerNotFound(_))
    ));
    assert!(matches!(
        prepared.canonicalize_at("/components/schemas/Number"),
        Err(CanonicalizationError::InvalidSchemaType(_))
    ));
    assert!(matches!(
        prepared.canonicalize_at("/components/schemas/Broken"),
        Err(CanonicalizationError::ValidationError(_))
    ));
    assert!(matches!(
        options().prepare_openapi(&json!([])),
        Err(CanonicalizationError::InvalidSchemaType(_))
    ));
}

/// Every pointer in `document`, deepest first.
fn every_pointer(document: &Value) -> Vec<String> {
    fn walk(value: &Value, pointer: &str, out: &mut Vec<String>) {
        match value {
            Value::Object(map) => {
                for (key, child) in map {
                    let escaped = key.replace('~', "~0").replace('/', "~1");
                    walk(child, &format!("{pointer}/{escaped}"), out);
                }
            }
            Value::Array(items) => {
                for (index, child) in items.iter().enumerate() {
                    walk(child, &format!("{pointer}/{index}"), out);
                }
            }
            Value::Null | Value::Bool(_) | Value::Number(_) | Value::String(_) => {}
        }
        out.push(pointer.to_string());
    }
    let mut out = Vec::new();
    walk(document, "", &mut out);
    out
}

/// A document whose properties lead, in the order of `references`, to an item holding `value`: directly
/// or through a resource that binds the `T` of the item to a schema of its own.
fn reading_item(value: &Value, references: &[&str]) -> Value {
    let mut document = json!({
        "$id": "https://example.com/root",
        "$defs": {
            "Item": {
                "$id": "https://example.com/item",
                "$defs": {"T": {"$dynamicAnchor": "T"}},
                "properties": {"value": value}
            },
            "Strings": {
                "$id": "https://example.com/strings",
                "$defs": {"T": {"$dynamicAnchor": "T", "type": "string"}},
                "$ref": "item"
            },
            "Booleans": {
                "$id": "https://example.com/booleans",
                "$defs": {"T": {"$dynamicAnchor": "T", "type": "boolean"}},
                "$ref": "item"
            },
            "Nothing": {
                "$id": "https://example.com/nothing",
                "$defs": {"T": {"$dynamicAnchor": "T", "not": {}}},
                "$ref": "item"
            },
            "Integers": {
                "$id": "https://example.com/integers",
                "$defs": {"T": {
                    "$dynamicAnchor": "T",
                    "type": "integer",
                    "dependencies": {},
                    "unevaluatedProperties": false
                }},
                "$ref": "item"
            },
            "Conflict": {
                "$id": "https://example.com/conflict",
                "$defs": {
                    "S": {"type": "string"},
                    "T": {
                        "$dynamicAnchor": "T",
                        "allOf": [{"$ref": "#/$defs/S"}, {"type": "integer"}]
                    }
                },
                "$ref": "item"
            }
        },
        "properties": references_in_order(references)
    });
    document["$defs"]
        .as_object_mut()
        .expect("definitions are an object")
        .retain(|name, _| name == "Item" || references.contains(&name.to_lowercase().as_str()));
    document
}

/// The same for a tree whose `child` is the tree again, or a schema extending it that accepts
/// nothing.
fn reading_tree(references: &[&str]) -> Value {
    json!({
        "$schema": "https://json-schema.org/draft/2019-09/schema",
        "$id": "https://example.com/root",
        "$defs": {
            "Tree": {
                "$id": "https://example.com/tree",
                "$recursiveAnchor": true,
                "properties": {"child": {"$recursiveRef": "#"}}
            },
            "Never": {
                "$id": "https://example.com/never",
                "$recursiveAnchor": true,
                "$ref": "tree",
                "type": "string",
                "minLength": 2,
                "maxLength": 1
            }
        },
        "properties": references_in_order(references)
    })
}

fn references_in_order(references: &[&str]) -> Value {
    references
        .iter()
        .enumerate()
        .map(|(index, reference)| (index.to_string(), json!({"$ref": reference})))
        .collect()
}

fn cause(pointer: &str, keywords: &[&str]) -> Cause {
    Cause {
        pointer: pointer.to_string(),
        keywords: keywords
            .iter()
            .map(|keyword| (*keyword).to_string())
            .collect(),
    }
}

#[test_case(
    &json!({"properties": {"total": {"type": "integer", "minimum": 10, "maximum": 5}}}),
    &[("/properties/total", UnsatisfiableReason::Conflict(vec![
        cause("/properties/total", &["type"]),
        cause("/properties/total", &["minimum", "maximum"]),
    ]))];
    "crossed integer bounds"
)]
#[test_case(
    &json!({"type": "integer", "allOf": [{"enum": [1, "a"]}], "maximum": 0}),
    &[("", UnsatisfiableReason::Conflict(vec![
        cause("", &["type"]),
        cause("/allOf/0", &[]),
        cause("", &["maximum"]),
    ]))];
    "an integer bound and constants with a string between them"
)]
#[test_case(
    &json!({"allOf": [
        {"anyOf": [{"type": "string"}, {"type": "integer"}]},
        {"not": {"type": "string"}},
        {"not": {"type": "integer"}}
    ]}),
    &[("", UnsatisfiableReason::Conflict(vec![
        cause("/allOf/0", &[]),
        cause("/allOf/1", &[]),
        cause("/allOf/2", &[]),
    ]))];
    "branches that accept values pairwise but not together"
)]
#[test_case(
    &json!({"allOf": [{"type": "string"}, {"type": "integer"}], "unevaluatedProperties": false}),
    &[
        ("", UnsatisfiableReason::Conflict(vec![
            cause("/allOf/0", &["type"]),
            cause("/allOf/1", &["type"]),
        ])),
        ("/unevaluatedProperties", UnsatisfiableReason::Literal),
    ];
    "two branches whose types collide beside unevaluatedProperties"
)]
#[test_case(
    &json!({"properties": {"a": {"enum": [], "unevaluatedProperties": true}}}),
    &[("/properties/a", UnsatisfiableReason::Empty(cause("/properties/a", &["enum"])))];
    "a part empty by itself inside a node the parse rewrites"
)]
#[test_case(
    &json!({
        "$schema": "http://json-schema.org/draft-07/schema#",
        "type": "object",
        "required": ["a"],
        "dependencies": {"a": false}
    }),
    &[
        ("", UnsatisfiableReason::Conflict(vec![
            cause("", &["type"]),
            cause("", &["dependencies"]),
            cause("", &["required"]),
        ])),
        ("/dependencies/a", UnsatisfiableReason::Literal),
    ];
    "a required key whose dependency accepts nothing"
)]
#[test_case(
    &json!({
        "type": "object",
        "required": ["a"],
        "dependentRequired": {"a": ["b"]},
        "properties": {"b": false}
    }),
    &[
        ("", UnsatisfiableReason::Conflict(vec![
            cause("", &["type"]),
            cause("", &["dependentRequired"]),
            cause("", &["properties", "required"]),
        ])),
        ("/properties/b", UnsatisfiableReason::Literal),
    ];
    "a required key requiring a key that accepts nothing"
)]
// A reason names branches one level down: a branch inside the colliding branch is reported as
// that branch.
#[test_case(
    &json!({"allOf": [{"allOf": [{"type": "string"}]}, {"type": "integer"}]}),
    &[("", UnsatisfiableReason::Conflict(vec![
        cause("/allOf/0", &[]),
        cause("/allOf/1", &["type"]),
    ]))];
    "a nested branch inside a colliding branch"
)]
#[test_case(
    &json!({"properties": {
        "a": {"type": "string", "allOf": [{"$ref": "#/properties/a"}, {"type": "integer"}]},
        "b": {"$ref": "#/properties/a"}
    }}),
    &[
        ("/properties/a", conflict(&[
            cause("/properties/a", &["type"]),
            cause("/properties/a/allOf/1", &["type"]),
        ])),
        ("/properties/a/allOf/0", UnsatisfiableReason::Empty(cause("/properties/a/allOf/0", &["$ref"]))),
        ("/properties/b", UnsatisfiableReason::Empty(cause("/properties/b", &["$ref"]))),
    ];
    "a referenced property that refers to itself"
)]
#[test_case(
    &json!({
        "$defs": {"I": {"type": "integer"}},
        "$ref": "#/$defs/I",
        "type": "string",
        "if": {"required": ["x"]},
        "then": {"properties": {"y": {}}},
        "unevaluatedProperties": false
    }),
    &[
        ("", UnsatisfiableReason::Conflict(vec![
            cause("/$defs/I", &["type"]),
            cause("", &["type"]),
        ])),
        ("/unevaluatedProperties", UnsatisfiableReason::Literal),
    ];
    "a reference against its sibling keyword beside a conditional and unevaluatedProperties"
)]
#[test_case(
    &json!({
        "type": "object",
        "required": ["w"],
        "if": {"required": ["x"]},
        "then": {"properties": {"y": {}}},
        "else": {"properties": {"z": {}}},
        "unevaluatedProperties": false
    }),
    &[
        ("", UnsatisfiableReason::Conflict(vec![
            cause("", &["type"]),
            cause("", &["required", "unevaluatedProperties"]),
        ])),
        ("/unevaluatedProperties", UnsatisfiableReason::Literal),
    ];
    "a required key neither side of a conditional evaluates"
)]
#[test_case(
    &json!({
        "type": "object",
        "allOf": [{"required": ["w"]}],
        "if": {"required": ["x"]},
        "then": {"type": "string", "additionalProperties": true},
        "unevaluatedProperties": false
    }),
    &[
        ("", UnsatisfiableReason::Conflict(vec![
            cause("", &["type"]),
            cause("", &["unevaluatedProperties"]),
            cause("", &["if", "then"]),
            cause("/allOf/0", &[]),
        ])),
        ("/unevaluatedProperties", UnsatisfiableReason::Literal),
    ];
    "a conditional failing on one side and leaving a key unevaluated on the other"
)]
// Siblings the canonical form does not model leave the document raw, which reports nothing.
#[test_case(
    &json!({
        "type": "object",
        "allOf": [
            {"type": "string"},
            {"if": {"properties": {"t": {"const": "a"}}, "required": ["t"]}, "then": {"type": "integer"}},
            {"if": {"properties": {"t": {"const": "b"}}, "required": ["t"]}, "then": {"type": "null"}}
        ]
    }),
    &[("", UnsatisfiableReason::Conflict(vec![
        cause("", &["type"]),
        cause("/allOf/0", &["type"]),
    ]))];
    "a type conflict beside conditionals on one key"
)]
#[test_case(
    &json!({
        "$schema": "http://json-schema.org/draft-07/schema#",
        "type": "object",
        "maxProperties": 0,
        "unevaluatedItems": false,
        "allOf": [
            {"required": ["t"]},
            {"if": {"properties": {"t": {"const": "a"}}}, "then": {"minProperties": 1}},
            {"if": {"properties": {"t": {"const": "b"}}}, "then": {"minProperties": 2}}
        ]
    }),
    &[("", UnsatisfiableReason::Conflict(vec![
        cause("", &["type"]),
        cause("", &["maxProperties"]),
        cause("/allOf/0", &[]),
        cause("/allOf/1", &[]),
        cause("/allOf/2", &[]),
    ]))];
    "conditionals on one key beside unevaluatedItems in a draft without it"
)]
#[test_case(
    &json!({
        "type": "object",
        "required": ["a", "b"],
        "maxProperties": 3,
        "dependentSchemas": {
            "a": {"required": ["c"], "properties": {"x": true}},
            "b": {"required": ["d"], "properties": {"y": true}}
        },
        "unevaluatedProperties": {"type": "integer"}
    }),
    &[("", UnsatisfiableReason::Conflict(vec![
        cause("", &["type"]),
        cause("", &["required", "maxProperties", "unevaluatedProperties"]),
        cause("", &["dependentSchemas"]),
    ]))];
    "two dependencies that only fail together beside unevaluatedProperties"
)]
#[test_case(
    &json!({
        "$schema": "http://json-schema.org/draft-07/schema#",
        "type": "array",
        "minItems": 2,
        "maxItems": 1,
        "prefixItems": [{}],
        "contains": {},
        "minContains": 1,
        "unevaluatedItems": false
    }),
    &[
        ("", UnsatisfiableReason::Conflict(vec![
            cause("", &["type"]),
            cause("", &["contains", "minItems", "maxItems"]),
        ])),
    ];
    "array keywords in a draft without them"
)]
#[test_case(
    &json!({
        "type": "array",
        "minItems": 2,
        "maxItems": 1,
        "additionalItems": false,
        "minContains": 1
    }),
    &[
        ("", UnsatisfiableReason::Conflict(vec![
            cause("", &["type"]),
            cause("", &["minItems", "maxItems"]),
        ])),
    ];
    "array keywords that need another keyword to apply"
)]
#[test_case(
    &json!({"$defs": {"E": false}, "$ref": "#/$defs/E", "$recursiveRef": "#"}),
    &[
        ("", UnsatisfiableReason::Empty(cause("", &["$ref"]))),
        ("/$defs/E", UnsatisfiableReason::Literal),
    ];
    "a recursive reference in a draft without it"
)]
// The form of this `allOf` rejects `{"ab": "x"}`, which the `allOf` accepts.
#[test_case(
    &json!({
        "$defs": {"N": {
            "allOf": [
                {
                    "type": "object",
                    "properties": {"ab": {"type": "string"}},
                    "additionalProperties": {"type": "integer"}
                },
                {"type": "object", "patternProperties": {"^a": {"type": "string"}}}
            ]
        }},
        "properties": {"a": false},
        "additionalProperties": true,
        "items": {"minimum": 1},
        "unevaluatedItems": {"$ref": "#/$defs/N"},
        "unevaluatedProperties": {"$ref": "#/$defs/N", "type": "object", "required": ["ab"]}
    }),
    &[("/properties/a", UnsatisfiableReason::Literal)];
    "a definition without an exact form named twice in keywords that change nothing"
)]
#[test_case(
    &json!({
        "$defs": {"R": {"type": "object", "required": ["ab"]}},
        "properties": {"a": false, "r": {"$ref": "#/$defs/R"}},
        "additionalProperties": true,
        "unevaluatedProperties": {
            "$ref": "#/$defs/R",
            "allOf": [
                {
                    "type": "object",
                    "properties": {"ab": {"type": "string"}},
                    "additionalProperties": {"type": "integer"}
                },
                {"type": "object", "patternProperties": {"^a": {"type": "string"}}}
            ]
        }
    }),
    &[("/properties/a", UnsatisfiableReason::Literal)];
    "a reference beside an allOf without an exact form in a keyword that changes nothing"
)]
#[test_case(
    &reading_item(
        &json!({
            "$defs": {"P": {"$dynamicRef": "#T", "type": "integer"}},
            "additionalProperties": true,
            "unevaluatedProperties": {
                "allOf": [{"$dynamicRef": "#T"}],
                "properties": {
                    "x": {"$ref": "#/properties/value/$defs/P"},
                    "y": {"$dynamicRef": "#T", "type": "integer"}
                }
            }
        }),
        &["integers", "strings"]
    ),
    &[("/$defs/Integers/$defs/T/unevaluatedProperties", UnsatisfiableReason::Literal)];
    "an unevaluatedProperties that changes nothing without a form in one of two dynamic scopes"
)]
#[test_case(
    &reading_item(
        &json!({
            "$id": "https://example.com/inner",
            "$defs": {"T": {"$dynamicAnchor": "T", "type": "string"}},
            "properties": {"x": {"$dynamicRef": "#T", "type": "integer"}}
        }),
        &["item", "inner"]
    ),
    &[];
    "a resource inside another accepting nothing in the dynamic scope read last"
)]
#[test_case(
    &json!({"properties": {
        "a": {"$ref": "#/properties/b/unevaluatedProperties/properties/x"},
        "b": {
            "additionalProperties": true,
            "unevaluatedProperties": {
                "allOf": [
                    {
                        "type": "object",
                        "patternProperties": {"^a": {"type": "string"}},
                        "additionalProperties": {"type": "integer"}
                    },
                    {
                        "type": "object",
                        "patternProperties": {"^b": {"type": "string"}},
                        "additionalProperties": {"type": "integer"}
                    }
                ],
                "properties": {"x": {"allOf": [{"type": "string"}, {"type": "integer"}]}}
            }
        }
    }}),
    &[
        ("/properties/a", UnsatisfiableReason::Empty(cause("/properties/a", &["$ref"]))),
        ("/properties/b/unevaluatedProperties/properties/x", UnsatisfiableReason::Conflict(vec![
            cause("/properties/b/unevaluatedProperties/properties/x/allOf/0", &["type"]),
            cause("/properties/b/unevaluatedProperties/properties/x/allOf/1", &["type"]),
        ])),
    ];
    "a referenced subschema of an unevaluatedProperties that changes nothing and has no exact form"
)]
#[test_case(
    &json!({"$schema": "https://json-schema.org/draft/2020-12/schema", "$recursiveRef": "#", "properties": {"a": false}, "unevaluatedProperties": false}),
    &[
        ("/properties/a", UnsatisfiableReason::Literal),
        ("/unevaluatedProperties", UnsatisfiableReason::Literal),
    ];
    "unevaluated properties beside a recursive reference that the draft lacks"
)]
#[test_case(
    &json!({"$ref": "#/$defs/S", "$dynamicRef": "#/$defs/I", "$defs": {"S": {"type": "string"}, "I": {"type": "integer"}}}),
    &[("", UnsatisfiableReason::Conflict(vec![cause("/$defs/S", &["type"]), cause("/$defs/I", &["type"])]))];
    "two references whose targets collide"
)]
#[test_case(
    &json!({"$ref": "#/$defs/S", "$dynamicRef": "#/$defs/I", "minLength": 1, "$defs": {"S": {"type": "string"}, "I": {"type": "integer"}}}),
    &[("", UnsatisfiableReason::Conflict(vec![cause("/$defs/S", &["type"]), cause("/$defs/I", &["type"])]))];
    "two references whose targets collide beside another keyword"
)]
#[test_case(
    &json!({"$schema": "https://json-schema.org/draft/2019-09/schema", "$ref": "#/$defs/S", "$recursiveRef": "#", "type": ["string", "integer"], "minimum": 1, "$defs": {"S": {"type": "string", "enum": [1]}}}),
    &[
        ("", UnsatisfiableReason::Empty(cause("", &["$ref"]))),
        ("/$defs/S", UnsatisfiableReason::Empty(cause("/$defs/S", &["type", "enum"]))),
    ];
    "one of two references leading to a schema that accepts nothing"
)]
#[test_case(
    &json!({"$ref": "#/$defs/A", "$dynamicRef": "#/$defs/S", "type": "string", "$defs": {"A": {"type": ["string", "null"]}, "S": {"type": "string", "enum": [1]}}}),
    &[
        ("", UnsatisfiableReason::Empty(cause("", &["$dynamicRef"]))),
        ("/$defs/S", UnsatisfiableReason::Empty(cause("/$defs/S", &["type", "enum"]))),
    ];
    "a dynamic reference beside another leading to a schema that accepts nothing"
)]
#[test_case(
    &json!({
        "$schema": "https://json-schema.org/draft/2019-09/schema",
        "$ref": "https://example.com/r#/$defs/B",
        "$defs": {"R": {"$id": "https://example.com/r", "type": "string", "enum": [1], "$defs": {
            "A": {"type": ["string", "null"]},
            "B": {"$ref": "#/$defs/A", "$recursiveRef": "#", "type": "string"}
        }}}
    }),
    &[
        ("", UnsatisfiableReason::Empty(cause("", &["$ref"]))),
        ("/$defs/R", UnsatisfiableReason::Empty(cause("/$defs/R", &["type", "enum"]))),
        ("/$defs/R/$defs/B", UnsatisfiableReason::Empty(cause("/$defs/R/$defs/B", &["$recursiveRef"]))),
    ];
    "a recursive reference beside another leading to a schema that accepts nothing"
)]
#[test_case(
    &json!({"properties": {"a": {"not": {"not": {"minLength": 0}}}}}),
    &[("/properties/a/not", UnsatisfiableReason::Empty(cause("/properties/a/not", &["not"])))];
    "a negation under another"
)]
#[test_case(
    &json!({"not": {"not": {"$ref": "#/$defs/Any"}}, "$defs": {"Any": {"minLength": 0}}}),
    &[("/not", UnsatisfiableReason::Empty(cause("/not", &["not"])))];
    "a negated reference under another negation"
)]
#[test_case(
    &json!({"prefixItems": [true], "unevaluatedItems": {"type": "string"}, "contentSchema": false}),
    &[];
    "contentSchema beside unevaluatedItems"
)]
#[test_case(
    &json!({"$schema": "http://json-schema.org/draft-07/schema#", "items": {"type": "string"}, "additionalItems": false}),
    &[];
    "additionalItems without a tuple"
)]
#[test_case(
    &json!({"$schema": "https://json-schema.org/draft/2019-09/schema", "$ref": "#/$defs/A", "items": {"type": "string"}, "additionalItems": false, "$defs": {"A": {"type": "array"}}}),
    &[];
    "additionalItems without a tuple beside a reference"
)]
#[test_case(
    &json!({"type": "array", "minItems": 2, "maxItems": 1, "uniqueItems": false, "items": {"minLength": 0}}),
    &[("", UnsatisfiableReason::Conflict(vec![cause("", &["type"]), cause("", &["minItems", "maxItems"])]))];
    "keywords that accept every value"
)]
#[test_case(
    &json!({"$schema": "http://json-schema.org/draft-07/schema#", "type": "array", "items": [{}], "additionalItems": false, "minItems": 2, "uniqueItems": false}),
    &[
        ("", UnsatisfiableReason::Conflict(vec![cause("", &["type"]), cause("", &["items", "additionalItems", "minItems"])])),
        ("/additionalItems", UnsatisfiableReason::Literal),
    ];
    "a tuple that accepts every value beside additionalItems"
)]
#[test_case(
    &json!({"type": "array", "minItems": 1, "contains": {}, "minContains": 0, "maxContains": 0}),
    &[("", UnsatisfiableReason::Conflict(vec![cause("", &["type"]), cause("", &["contains", "maxContains", "minItems"])]))];
    "contains that accepts every value beside maxContains"
)]
#[test_case(
    &json!({
        "$defs": {"Any": {}},
        "$ref": "#/$defs/Any",
        "type": ["string", "integer"],
        "allOf": [{"type": ["string", "null"]}, {"type": ["integer", "null"]}]
    }),
    &[("", UnsatisfiableReason::Conflict(vec![cause("", &["type"]), cause("/allOf/0", &[]), cause("/allOf/1", &[])]))];
    "a reference that accepts every value beside three that conflict only together"
)]
#[test_case(
    &json!({"type": "object", "allOf": [{"properties": {"a": false}}], "maxItems": 2, "required": ["a"]}),
    &[
        ("", UnsatisfiableReason::Conflict(vec![cause("", &["type"]), cause("/allOf/0", &[]), cause("", &["required"])])),
        ("/allOf/0/properties/a", UnsatisfiableReason::Literal),
    ];
    "a keyword for another type beside three that conflict only together"
)]
#[test_case(
    &json!({"type": "object", "allOf": [{"maxLength": 1}, {"properties": {"a": false}}], "required": ["a"]}),
    &[
        ("", UnsatisfiableReason::Conflict(vec![cause("", &["type"]), cause("/allOf/1", &[]), cause("", &["required"])])),
        ("/allOf/1/properties/a", UnsatisfiableReason::Literal),
    ];
    "a subschema for another type beside three that conflict only together"
)]
#[test_case(
    &json!({"additionalProperties": {}, "unevaluatedProperties": {"dependencies": {}, "unevaluatedItems": false}}),
    &[("/unevaluatedProperties/unevaluatedItems", UnsatisfiableReason::Literal)];
    "a subschema of one without a form that changes nothing"
)]
#[test_case(
    &json!({"$schema": "http://json-schema.org/draft-07/schema#", "type": "object", "items": {}, "maxItems": 2, "unevaluatedItems": false, "allOf": [{"properties": {"a": false}}], "required": ["a"]}),
    &[
        ("", UnsatisfiableReason::Conflict(vec![cause("", &["type"]), cause("/allOf/0", &[]), cause("", &["required"])])),
        ("/allOf/0/properties/a", UnsatisfiableReason::Literal),
    ];
    "a keyword for another type beside unevaluatedItems in a draft without it"
)]
#[test_case(
    &json!({
        "$schema": "http://json-schema.org/draft-07/schema#",
        "type": "object",
        "maxProperties": 0,
        "maxItems": 2,
        "unevaluatedItems": false,
        "allOf": [
            {"required": ["t"]},
            {"if": {"properties": {"t": {"const": "a"}}}, "then": {"minProperties": 1}},
            {"if": {"properties": {"t": {"const": "b"}}}, "then": {"minProperties": 2}}
        ]
    }),
    &[("", UnsatisfiableReason::Conflict(vec![
        cause("", &["type"]),
        cause("", &["maxProperties"]),
        cause("/allOf/0", &[]),
        cause("/allOf/1", &[]),
        cause("/allOf/2", &[]),
    ]))];
    "a keyword for another type beside conditionals on one key and unevaluatedItems in a draft without it"
)]
#[test_case(
    &json!({"type": "object", "required": ["a"], "properties": {"a": {"$ref": "#"}}}),
    &[
        ("", UnsatisfiableReason::Conflict(vec![cause("", &["type"]), cause("", &["properties", "required"])])),
        ("/properties/a", UnsatisfiableReason::Empty(cause("/properties/a", &["$ref"]))),
    ];
    "a document root required inside itself"
)]
#[test_case(
    &json!({
        "$defs": {
            "a": {"type": "object", "required": ["b"], "properties": {"b": {"$ref": "#/$defs/b"}}},
            "b": {"type": "array", "minItems": 1, "items": {"$ref": "#/$defs/a"}}
        },
        "properties": {"optional": {"$ref": "#/$defs/a"}}
    }),
    &[
        ("/$defs/a", UnsatisfiableReason::Conflict(vec![cause("/$defs/a", &["type"]), cause("/$defs/a", &["properties", "required"])])),
        ("/$defs/a/properties/b", UnsatisfiableReason::Empty(cause("/$defs/a/properties/b", &["$ref"]))),
        ("/$defs/b", UnsatisfiableReason::Conflict(vec![cause("/$defs/b", &["type"]), cause("/$defs/b", &["items", "minItems"])])),
        ("/$defs/b/items", UnsatisfiableReason::Empty(cause("/$defs/b/items", &["$ref"]))),
        ("/properties/optional", UnsatisfiableReason::Empty(cause("/properties/optional", &["$ref"]))),
    ];
    "two definitions that require each other"
)]
#[test_case(
    &json!({"type": "array", "minItems": 1, "items": {"allOf": [{"$ref": "#"}, {"not": {"$ref": "#"}}]}}),
    &[
        ("", UnsatisfiableReason::Conflict(vec![cause("", &["type"]), cause("", &["items", "minItems"])])),
        ("/items", UnsatisfiableReason::Empty(cause("/items/allOf/0", &[]))),
        ("/items/allOf/0", UnsatisfiableReason::Empty(cause("/items/allOf/0", &["$ref"]))),
        ("/items/allOf/1/not", UnsatisfiableReason::Empty(cause("/items/allOf/1/not", &["$ref"]))),
    ];
    "a reference to a root that accepts nothing beside its negation"
)]
fn unsatisfiable_names_its_reason(document: &Value, expected: &[(&str, UnsatisfiableReason)]) {
    let prepared = options().prepare(document).expect("prepares");
    let expected: BTreeMap<String, UnsatisfiableReason> = expected
        .iter()
        .map(|(pointer, reason)| ((*pointer).to_string(), reason.clone()))
        .collect();

    assert_eq!(prepared.unsatisfiable().expect("reports"), expected);
}

fn conflict(causes: &[Cause]) -> UnsatisfiableReason {
    UnsatisfiableReason::Conflict(causes.to_vec())
}

#[test_case(
    &json!({"type": "string", "minLength": 5, "anyOf": [{"type": "integer"}, {"maxLength": 2}]}),
    "",
    &[
        ("/anyOf/0", conflict(&[cause("", &["type"]), cause("/anyOf/0", &["type"])])),
        ("/anyOf/1", conflict(&[
            cause("", &["type"]),
            cause("", &["minLength"]),
            cause("/anyOf/1", &["maxLength"]),
        ])),
    ];
    "one branch against one keyword and one against two"
)]
#[test_case(
    &json!({"type": "string", "minLength": 5, "anyOf": [{"maxLength": 2, "maximum": 3}]}),
    "",
    &[("/anyOf/0", conflict(&[
        cause("", &["type"]),
        cause("", &["minLength"]),
        cause("/anyOf/0", &["maxLength"]),
    ]))];
    "a keyword for another type inside a branch"
)]
#[test_case(
    &json!({"type": ["string", "number"], "minLength": 5, "minimum": 3, "anyOf": [
        {"anyOf": [{"enum": ["a", null]}]},
        {"maxLength": 2, "maximum": 1}
    ]}),
    "",
    &[
        ("/anyOf/0", conflict(&[
            cause("", &["type"]),
            cause("", &["minLength"]),
            cause("/anyOf/0", &["anyOf"]),
        ])),
        ("/anyOf/0/anyOf/0", conflict(&[
            cause("", &["type"]),
            cause("", &["minLength"]),
            cause("/anyOf/0/anyOf/0", &["enum"]),
        ])),
        ("/anyOf/1", conflict(&[
            cause("", &["type"]),
            cause("", &["minLength"]),
            cause("", &["minimum"]),
            cause("/anyOf/1", &["maxLength"]),
            cause("/anyOf/1", &["maximum"]),
        ])),
    ];
    "a keyword beside a union that the constants of one branch leave out"
)]
#[test_case(
    &json!({
        "type": "object",
        "anyOf": [{"type": "integer"}, {"type": "null"}],
        "allOf": [
            {"if": {"properties": {"t": {"const": "a"}}, "required": ["t"]}, "then": {"required": ["x"]}},
            {"if": {"properties": {"t": {"const": "b"}}, "required": ["t"]}, "then": {"required": ["y"]}}
        ]
    }),
    "",
    &[
        ("/anyOf/0", conflict(&[cause("", &["type"]), cause("/anyOf/0", &["type"])])),
        ("/anyOf/1", conflict(&[cause("", &["type"]), cause("/anyOf/1", &["type"])])),
    ];
    "beside conditionals on one key"
)]
// The first of the two ways to the branches gives their reasons.
#[test_case(
    &json!({
        "anyOf": [{"type": "string"}, {"type": "null"}],
        "oneOf": [{"type": "integer"}, {"type": "boolean"}]
    }),
    "",
    &[
        ("/anyOf/0", conflict(&[cause("", &["oneOf"]), cause("/anyOf/0", &["type"])])),
        ("/anyOf/1", conflict(&[cause("", &["oneOf"]), cause("/anyOf/1", &["type"])])),
        ("/oneOf/0", conflict(&[cause("", &["anyOf"]), cause("/oneOf/0", &["type"])])),
        ("/oneOf/1", conflict(&[cause("", &["anyOf"]), cause("/oneOf/1", &["type"])])),
    ];
    "two unions that conflict"
)]
#[test_case(
    &json!({
        "$defs": {"Either": {"anyOf": [{"type": "integer"}, {"type": "null"}]}},
        "type": "string",
        "anyOf": [{"$ref": "#/$defs/Either"}, {"$ref": "#/$defs/Either"}]
    }),
    "",
    &[
        ("/$defs/Either/anyOf/0", conflict(&[
            cause("", &["type"]),
            cause("/$defs/Either/anyOf/0", &["type"]),
        ])),
        ("/$defs/Either/anyOf/1", conflict(&[
            cause("", &["type"]),
            cause("/$defs/Either/anyOf/1", &["type"]),
        ])),
        ("/anyOf/0", conflict(&[cause("", &["type"]), cause("/$defs/Either", &["anyOf"])])),
        ("/anyOf/1", conflict(&[cause("", &["type"]), cause("/$defs/Either", &["anyOf"])])),
    ];
    "branches that two others lead to"
)]
#[test_case(
    &json!({"enum": ["abcdef", 1], "anyOf": [{"type": "string", "maxLength": 2}, {"type": "null"}]}),
    "",
    &[
        ("/anyOf/0", conflict(&[
            cause("", &["enum"]),
            cause("/anyOf/0", &["type"]),
            cause("/anyOf/0", &["maxLength"]),
        ])),
        ("/anyOf/1", conflict(&[cause("", &["enum"]), cause("/anyOf/1", &["type"])])),
    ];
    "a branch that conflicts only with all of its keywords together"
)]
#[test_case(
    &json!({"type": "string", "minLength": 5, "oneOf": [
        {"type": "string"},
        {"type": "string", "minLength": 3},
        {"type": "integer"}
    ]}),
    "",
    &[("/oneOf/2", conflict(&[cause("", &["type"]), cause("/oneOf/2", &["type"])]))];
    "a oneOf whose branches accept the same values beside two keywords"
)]
#[test_case(
    &reading_item(&json!({"type": "integer", "anyOf": [{"$dynamicRef": "#T"}, {"type": "null"}]}), &["strings", "booleans"]),
    "/$defs/Item/properties/value",
    &[
        ("/$defs/Item/properties/value/anyOf/0", conflict(&[cause("/$defs/Item/properties/value", &["type"]), cause("/$defs/Booleans/$defs/T", &["type"])])),
        ("/$defs/Item/properties/value/anyOf/1", conflict(&[cause("/$defs/Item/properties/value", &["type"]), cause("/$defs/Item/properties/value/anyOf/1", &["type"])])),
    ];
    "an anyOf whose branch fails for another reason in the dynamic scope read last"
)]
#[test_case(
    &reading_item(&json!({"type": "integer", "oneOf": [
        {"$dynamicRef": "#T", "type": "integer"},
        {"type": "integer"},
        {"type": ["integer", "null"]}
    ]}), &["item", "strings"]),
    "/$defs/Item/properties/value",
    &[];
    "a oneOf branch accepting values in the first of two dynamic scopes"
)]
#[test_case(
    &reading_item(&json!({"type": "integer", "oneOf": [
        {"$dynamicRef": "#T", "type": "integer"},
        {"type": "integer"},
        {"type": ["integer", "null"]}
    ]}), &["strings", "booleans"]),
    "/$defs/Item/properties/value",
    &[("/$defs/Item/properties/value/oneOf/0", UnsatisfiableReason::Empty(cause("/$defs/Item/properties/value/oneOf/0", &[])))];
    "a oneOf branch accepting nothing in two dynamic scopes"
)]
fn unsatisfiable_branches_names_why_each_branch_fails(
    document: &Value,
    pointer: &str,
    expected: &[(&str, UnsatisfiableReason)],
) {
    let prepared = options().prepare(document).expect("prepares");
    let reasons = prepared.unsatisfiable().expect("reports");
    let mut branches = prepared.unsatisfiable_branches().expect("reports");
    assert!(reasons.contains_key(pointer));
    assert_eq!(
        branches.remove(pointer).unwrap_or_default(),
        expected_reasons(expected)
    );
    for (branch, reason) in expected {
        if matches!(reason, UnsatisfiableReason::Empty(_)) {
            assert!(reasons.contains_key(*branch), "{branch}");
        }
    }
    assert_reported_alike_as_component(document);
}

const COMPONENT: &str = "/components/schemas/Component";

fn in_component(
    reasons: BTreeMap<String, UnsatisfiableReason>,
) -> BTreeMap<String, UnsatisfiableReason> {
    let move_cause = |cause: Cause| Cause {
        pointer: format!("{COMPONENT}{}", cause.pointer),
        ..cause
    };
    reasons
        .into_iter()
        .map(|(pointer, reason)| {
            let reason = match reason {
                UnsatisfiableReason::Empty(cause) => UnsatisfiableReason::Empty(move_cause(cause)),
                UnsatisfiableReason::Conflict(causes) => {
                    UnsatisfiableReason::Conflict(causes.into_iter().map(move_cause).collect())
                }
                UnsatisfiableReason::Literal => UnsatisfiableReason::Literal,
            };
            (format!("{COMPONENT}{pointer}"), reason)
        })
        .collect()
}

/// As a component of an Open API document, `schema` is reported on as it is by itself.
fn assert_reported_alike_as_component(schema: &Value) {
    let mut schema = schema.clone();
    // References lead into the schema, not into the document around it.
    schema["$id"] = json!("https://example.com/component");
    let document = json!({"openapi": "3.1.0", "components": {"schemas": {"Component": schema}}});
    let component = options().prepare_openapi(&document).expect("prepares");
    let alone = options().prepare(&schema).expect("prepares");
    assert_eq!(
        component.unsatisfiable(),
        in_component(alone.unsatisfiable().expect("reports"))
    );
    assert_eq!(
        component.unsatisfiable_branches(),
        alone
            .unsatisfiable_branches()
            .expect("reports")
            .into_iter()
            .map(|(pointer, branches)| (format!("{COMPONENT}{pointer}"), in_component(branches)))
            .collect()
    );
}

fn expected_reasons(
    expected: &[(&str, UnsatisfiableReason)],
) -> BTreeMap<String, UnsatisfiableReason> {
    expected
        .iter()
        .map(|(pointer, reason)| ((*pointer).to_string(), reason.clone()))
        .collect()
}

// The branches of a retrieved schema have no pointer in the document.
#[test]
fn unsatisfiable_branches_names_none_outside_the_document() {
    let external = json!({"anyOf": [{"type": "integer"}, {"type": "null"}]});
    let registry = Registry::new()
        .add("https://example.com/either", &external)
        .expect("resource URI is valid")
        .prepare()
        .expect("registry prepares");
    let document = json!({"allOf": [{"$ref": "https://example.com/either"}, {"type": "string"}]});
    let prepared = options()
        .with_registry(&registry)
        .prepare(&document)
        .expect("prepares");

    assert_eq!(
        prepared.unsatisfiable().expect("reports"),
        BTreeMap::from([(
            String::new(),
            conflict(&[cause("/allOf/0", &[]), cause("/allOf/1", &["type"])])
        )])
    );
    assert_eq!(
        prepared.unsatisfiable_branches().expect("reports"),
        BTreeMap::new()
    );
}

/// A document whose component `Name` accepts strings, with `schemas` beside it.
fn openapi_with_schemas(schemas: &Value) -> Value {
    let mut document = json!({
        "openapi": "3.1.0",
        "components": {"schemas": {"Name": {"type": "string"}}}
    });
    document["components"]["schemas"]
        .as_object_mut()
        .expect("a map of Schema Objects")
        .extend(schemas.as_object().expect("a map").clone());
    document
}

/// Components reading the `value` of `Item`: `Item` itself, where `T` is `own`, and one named `name`
/// that extends it, where `T` is `other`.
fn components_reading_item(value: &Value, own: &Value, name: &str, other: &Value) -> Value {
    let binding = |schema: &Value| {
        let mut schema = schema.clone();
        schema["$dynamicAnchor"] = json!("T");
        json!({"T": schema})
    };
    openapi_with_schemas(&json!({
        "Item": {
            "$id": "https://example.com/item",
            "$defs": binding(own),
            "properties": {"value": value}
        },
        name: {
            "$id": "https://example.com/extending",
            "$defs": binding(other),
            "$ref": "item"
        }
    }))
}

#[test_case(
    &openapi_with_schemas(&json!({"Never": false, "Uses": {"$ref": "#/components/schemas/Never"}})),
    &[
        ("/components/schemas/Never", UnsatisfiableReason::Literal),
        ("/components/schemas/Uses", UnsatisfiableReason::Empty(
            cause("/components/schemas/Uses", &["$ref"])
        )),
    ];
    "a component written as false"
)]
// The two maps of `Inexact` need an intersection the form cannot write.
#[test_case(
    &openapi_with_schemas(&json!({
        "Inexact": {"properties": {"a": false, "map": {"allOf": [
            {"additionalProperties": {"type": "string"}, "patternProperties": {"^a": {"minLength": 2}}},
            {"additionalProperties": {"type": "string"}, "patternProperties": {"^b": {"maxLength": 5}}}
        ]}}},
        "Uses": {"properties": {"inexact": {"$ref": "#/components/schemas/Inexact"}, "a": false}},
        "Object": {"properties": {"a": false}}
    })),
    &[("/components/schemas/Object/properties/a", UnsatisfiableReason::Literal)];
    "a schema object with an intersection the form cannot write"
)]
// Drafts 6 and 7 check `hostname` differently, so no draft writes `Mixed`.
#[test_case(
    &openapi_with_schemas(&json!({
        "Mixed": {
            "$schema": "http://json-schema.org/draft-07/schema#",
            "properties": {"a": false, "host": {"allOf": [
                {"type": "string", "format": "hostname"},
                {"$schema": "http://json-schema.org/draft-06/schema#", "$id": "https://example.com/earlier", "format": "hostname"}
            ]}}
        },
        "Object": {"properties": {"a": false}}
    })),
    &[("/components/schemas/Object/properties/a", UnsatisfiableReason::Literal)];
    "a schema object that no draft writes"
)]
#[test_case(
    &components_reading_item(&json!({"$dynamicRef": "#T", "type": "integer"}), &json!({"type": "string"}), "First", &json!({"type": "integer", "dependencies": {}, "unevaluatedProperties": false})),
    &[];
    "a dynamic reference to a schema without a form where a component read first extends the one holding it"
)]
#[test_case(
    &components_reading_item(
        &json!({"properties": {"a": false, "b": {"$dynamicRef": "#T"}}}),
        &json!({"type": "string"}),
        "First",
        &json!({"type": "integer", "dependencies": {}, "unevaluatedProperties": false}),
    ),
    &[("/components/schemas/Item/properties/value/properties/a", UnsatisfiableReason::Literal)];
    "a property accepting nothing where a component read first has no form because of the property after it"
)]
#[test_case(
    &openapi_with_schemas(&json!({
        "Node": {"type": "object", "required": ["next"], "properties": {"next": {"$ref": "#/components/schemas/Node"}}}
    })),
    &[
        ("/components/schemas/Node", conflict(&[
            cause("/components/schemas/Node", &["type"]),
            cause("/components/schemas/Node", &["properties", "required"]),
        ])),
        ("/components/schemas/Node/properties/next", UnsatisfiableReason::Empty(
            cause("/components/schemas/Node/properties/next", &["$ref"]),
        )),
    ];
    "a component required inside itself"
)]
fn prepared_openapi_document_names_why_schema_objects_accept_nothing(
    document: &Value,
    expected: &[(&str, UnsatisfiableReason)],
) {
    let prepared = options().prepare_openapi(document).expect("prepares");
    let reported = prepared.unsatisfiable();
    assert_eq!(reported, expected_reasons(expected));

    for pointer in every_pointer(document) {
        if let Ok(selected) = prepared.canonicalize_at(&pointer) {
            if selected.satisfiability() != Satisfiability::No {
                assert!(!reported.contains_key(&pointer), "{pointer}");
            }
        }
    }
}

struct ExtendingItem(Value);

impl Retrieve for ExtendingItem {
    fn retrieve(
        &self,
        _uri: &Uri<String>,
    ) -> Result<Value, Box<dyn std::error::Error + Send + Sync>> {
        Ok(self.0.clone())
    }
}

// `value` accepts nothing where `Item` is read by itself, as its `T` is a string, and integers where
// the retrieved schema reads it.
#[test_case(
    &json!({"properties": {
        "a": {"type": "integer", "dependencies": {}, "unevaluatedProperties": false},
        "item": {"$ref": "openapi.json#/components/schemas/Item"}
    }}),
    &[];
    "a property after one without a form"
)]
#[test_case(
    &json!({"properties": {
        "a": {"type": "integer", "dependencies": {}, "unevaluatedProperties": false},
        "item": {"$ref": "#/$defs/T"}
    }}),
    &[("/components/schemas/Item/properties/value", conflict(&[
        cause("/components/schemas/Item/$defs/T", &["type"]),
        cause("/components/schemas/Item/properties/value", &["type"]),
    ]))];
    "a schema that does not lead back"
)]
fn prepared_openapi_document_follows_references_through_a_retrieved_schema(
    retrieved: &Value,
    expected: &[(&str, UnsatisfiableReason)],
) {
    let mut retrieved = retrieved.clone();
    retrieved["$defs"] = json!({"T": {"$dynamicAnchor": "T", "type": "integer"}});
    let document = openapi_with_schemas(&json!({
        "Item": {
            "$id": "https://example.com/item",
            "$defs": {"T": {"$dynamicAnchor": "T", "type": "string"}},
            "properties": {"value": {"$dynamicRef": "#T", "type": "integer"}}
        },
        "Extending": {"$ref": "extending.json"}
    }));
    let prepared = options()
        .with_base_uri("https://example.com/openapi.json")
        .with_retriever(ExtendingItem(retrieved))
        .prepare_openapi(&document)
        .expect("prepares");

    assert_eq!(prepared.unsatisfiable(), expected_reasons(expected));
}

#[test_case(
    &json!({"items": false, "properties": {"outer": {"$ref": "#/components/schemas/Outer"}}});
    "a chain of references that ends nowhere"
)]
fn prepared_openapi_document_leaves_out_the_schema_objects_that_fail(schema: &Value) {
    let document = openapi_with_schemas(&json!({
        "Before": {"items": false},
        "Invalid": schema,
        "Inner": {"allOf": [{"$ref": "#/components/schemas/Missing"}]},
        "Outer": {"properties": {"inner": {"$ref": "#/components/schemas/Inner"}}},
        "Uses": {"items": false, "properties": {"outer": {"$ref": "#/components/schemas/Outer"}}},
        "ZLast": {"items": false}
    }));
    let prepared = options().prepare_openapi(&document).expect("prepares");
    prepared
        .canonicalize_at("/components/schemas/Invalid")
        .expect_err("rejects");
    assert_eq!(
        prepared.unsatisfiable(),
        expected_reasons(&[
            (
                "/components/schemas/Before/items",
                UnsatisfiableReason::Literal
            ),
            (
                "/components/schemas/ZLast/items",
                UnsatisfiableReason::Literal
            ),
        ])
    );
}

#[test_case(&reading_tree(&["tree", "never"]); "a recursive reference accepting values in the first of two dynamic scopes")]
#[test_case(&json!({
    "$defs": {"loop": {"allOf": [
        {"$ref": "#/$defs/loop"},
        {"type": "integer", "minimum": 5, "maximum": 3}
    ]}},
    "$ref": "#/$defs/loop"
}) ; "emptiness through a reference cycle")]
#[test_case(&json!({
    "$defs": {
        "S": {"type": "string"},
        "Node": {"type": "object", "properties": {"next": {"$ref": "#/$defs/Node"}}},
        "Holder": {"type": "object", "properties": {"node": {"$ref": "#/$defs/Node"}}},
        "Text": {"allOf": [{"$ref": "#/$defs/S"}, {"minLength": 1}]},
        "Either": {"anyOf": [{"$ref": "#/$defs/Node"}, {"$ref": "#/$defs/S"}]}
    },
    "properties": {
        "holder": {"allOf": [{"$ref": "#/$defs/Holder"}, {"required": ["node"]}]},
        "either": {"allOf": [{"$ref": "#/$defs/Either"}, {"type": "string"}]},
        "collision": {"allOf": [{"$ref": "#/$defs/Holder"}, {"type": "string"}]},
        "beside": {"allOf": [{"$ref": "#/$defs/S"}, {"type": "integer"}, {"$ref": "#/$defs/Node"}]},
        "text": {"$ref": "#/$defs/Text"}
    }
}) ; "definitions reaching a recursive one")]
#[test_case(&json!({
    "$defs": {
        "S": {"type": "string"},
        "Names": {"type": "object", "propertyNames": {"$ref": "#/$defs/S"}},
        "E": {"allOf": [{"$ref": "#/$defs/S"}, {"type": "integer"}]}
    },
    "properties": {
        "names": {"$ref": "#/$defs/Names"},
        "collision": {"allOf": [{"$ref": "#/$defs/Names"}, {"type": "string"}]},
        "a": {"$ref": "#/$defs/E"}
    }
}) ; "beside propertyNames holding a reference")]
#[test_case(&json!({
    "$defs": {"S": {"type": "string"}, "O": {"type": ["object", "null"]}},
    "anyOf": [
        {"$ref": "#/$defs/O"},
        {"allOf": [
            {"$ref": "#/$defs/O"},
            {"type": "string"},
            {"$ref": "#"},
            {"anyOf": [{"$ref": "#/$defs/S"}, {}]}
        ]}
    ]
}) ; "a branch that accepts nothing and holds a reference to the document root")]
#[test_case(&json!({
    "type": "string",
    "allOf": [{"type": "integer"}],
    "$defs": {
        "a": {"$ref": "#"},
        "b": {"$ref": "#/$defs/a"},
        "c": {"$ref": "#/$defs/b"}
    },
    "properties": {"x": {"$ref": "#/$defs/c"}, "y": {"$ref": "#/$defs/c"}, "z": {"$ref": "#/$defs/b"}}
}) ; "references that share a chain to a document root that accepts nothing")]
#[test_case(&json!({
    "$defs": {"Never": {"not": {}}, "Object": {"type": "object"}},
    "properties": {
        "a": {
            "properties": {
                "b": {
                    "$ref": "#/$defs/Never",
                    "allOf": [{
                        "if": {"type": "string"},
                        "then": {"$ref": "#/$defs/Object"},
                        "else": {"$ref": "#/$defs/Never"}
                    }]
                }
            },
            "unevaluatedProperties": {"unevaluatedProperties": {}}
        }
    }
}) ; "keywords beside a reference and an unevaluatedProperties inside another")]
fn unsatisfiable_agrees_with_selecting_each_pointer(document: &Value) {
    let prepared = options().prepare(document).expect("prepares");
    let reported = prepared.unsatisfiable().expect("reports");

    for pointer in every_pointer(document) {
        let Ok(selected) = prepared.canonicalize_at(&pointer) else {
            continue;
        };
        assert_eq!(
            reported.contains_key(pointer.as_str()),
            selected.satisfiability() == Satisfiability::No,
            "{pointer}"
        );
    }
}

#[test_case(
    &json!({"minLength": 0, "minItems": 0, "minProperties": 0.0, "required": [], "uniqueItems": false}),
    &[""],
    &["/minItems", "/minLength", "/minProperties", "/required", "/uniqueItems"];
    "zero counts"
)]
#[test_case(
    &json!({"pattern": "^[\\s\\S]*$"}),
    &[""],
    &["/pattern"];
    "an anchored pattern matching every string"
)]
#[test_case(
    &json!({"patternProperties": {"": {"type": "string"}}, "additionalProperties": false}),
    &[],
    &["/additionalProperties"];
    "additional properties beside a pattern of every name"
)]
#[test_case(
    &json!({"contains": {"type": "string"}, "minContains": 0}),
    &[""],
    &["/contains", "/minContains"];
    "contains without a minimum"
)]
#[test_case(
    &json!({"contains": false, "maxContains": 1}),
    &[],
    &["/maxContains"];
    "a maximum of items that never match"
)]
#[test_case(
    &json!({"then": false, "else": {"type": "string"}, "minContains": 1, "maxContains": 1}),
    &[""],
    &["/else", "/maxContains", "/minContains", "/then"];
    "keywords without the one they depend on"
)]
#[test_case(
    &json!({"dependentRequired": {"a": ["a"], "b": []}, "dependentSchemas": {"a": {"type": "object"}}}),
    &[""],
    &["/dependentRequired", "/dependentSchemas"];
    "dependencies on nothing new"
)]
#[test_case(
    &json!({"prefixItems": [{}, true], "items": {}, "unevaluatedItems": true, "unevaluatedProperties": {}}),
    &["", "/items", "/prefixItems/0", "/prefixItems/1", "/unevaluatedItems", "/unevaluatedProperties"],
    &["/items", "/prefixItems", "/unevaluatedItems", "/unevaluatedProperties"];
    "tuples accepting everything"
)]
#[test_case(
    &json!({"$defs": {"List": {"$id": "https://example.com/list", "items": {"$dynamicRef": "#item"}, "$defs": {"Item": {"$dynamicAnchor": "item"}}}}}),
    &["", "/$defs/List/$defs/Item"],
    &[];
    "a dynamic reference another resource may redirect"
)]
#[test_case(
    &json!({"$defs": {"Any": {}}, "$dynamicRef": "#/$defs/Any"}),
    &["", "/$defs/Any"],
    &["/$dynamicRef"];
    "a dynamic reference to a pointer"
)]
#[test_case(
    &json!({"$schema": "https://json-schema.org/draft/2019-09/schema", "properties": {"next": {"$recursiveRef": "#"}}}),
    &["", "/properties/next"],
    &["/properties", "/properties/next/$recursiveRef"];
    "a recursive reference"
)]
#[test_case(
    &json!({"$schema": "https://json-schema.org/draft/2019-09/schema", "$recursiveAnchor": true, "properties": {"next": {"$recursiveRef": "#"}}}),
    &[],
    &[];
    "a recursive reference another resource may redirect"
)]
#[test_case(
    &json!({
        "$defs": {"Any": {}, "Inner": {"$id": "https://example.com/inner", "$defs": {"Any": {"type": "string"}}, "items": {"$ref": "#/$defs/Any"}}},
        "items": {"$ref": "#/$defs/Any"}
    }),
    &["", "/$defs/Any", "/items"],
    &["/items", "/items/$ref"];
    "one reference in two resources"
)]
#[test_case(
    &json!({"$schema": "http://json-schema.org/draft-07/schema#", "definitions": {"Text": {"type": "string"}, "Any": {}}, "properties": {"a": {"$ref": "#/definitions/Text", "minLength": 0, "not": {}}, "b": {"$ref": "#/definitions/Any", "type": "string"}}}),
    &["/definitions/Any", "/properties/b"],
    &["/properties/b/$ref"];
    "keywords beside a reference in draft 7"
)]
#[test_case(
    &json!({"$schema": "http://json-schema.org/draft-06/schema#", "if": false, "then": false, "prefixItems": [false], "minContains": 0, "contains": {}}),
    &["/contains"],
    &[];
    "keywords a draft does not define"
)]
#[test_case(
    &json!({"$schema": "http://json-schema.org/draft-04/schema#", "minimum": 1, "exclusiveMinimum": false, "maximum": 5, "exclusiveMaximum": true}),
    &[],
    &["/exclusiveMinimum"];
    "exclusive bounds in draft 4"
)]
#[test_case(
    &json!({"$schema": "http://json-schema.org/draft-07/schema#", "items": {"type": "string"}, "additionalItems": false}),
    &[],
    &["/additionalItems"];
    "additional items without a tuple"
)]
#[test_case(
    &json!({"$schema": "http://json-schema.org/draft-07/schema#", "contentEncoding": "base64"}),
    &[],
    &[];
    "encoded content in draft 7"
)]
#[test_case(
    &json!({"contentEncoding": "base64"}),
    &[""],
    &[];
    "encoded content in draft 2020-12"
)]
#[test_case(
    &json!({"$defs": {"Integer": {"id": "https://example.com/integer", "$schema": "http://json-schema.org/draft-04/schema#", "type": "integer"}}, "anyOf": [{"$ref": "https://example.com/integer"}, {"not": {"type": "integer"}}]}),
    &[],
    &[];
    "an integer and its negation in different drafts"
)]
#[test_case(
    &json!({"anyOf": [{"enum": [null, true, false]}, {"type": ["number", "string", "array", "object"]}]}),
    &[""],
    &["/anyOf"];
    "an enum of the only null and booleans"
)]
#[test_case(
    &json!({"anyOf": [{"enum": [null, true]}, {"type": ["number", "string", "array", "object"]}]}),
    &[],
    &[];
    "an enum without one boolean"
)]
#[test_case(
    &json!({
        "$defs": {"Integer": {
            "id": "https://example.com/integer",
            "$schema": "http://json-schema.org/draft-04/schema#",
            "type": "integer"
        }},
        "anyOf": [
            {"$ref": "https://example.com/integer", "minimum": 5},
            {"not": {"type": "integer", "minimum": 5}}
        ]
    }),
    &[],
    &[];
    "a bounded integer and its negation in different drafts"
)]
#[test_case(
    &json!({
        "$defs": {"A": {"not": {"$ref": "#/$defs/A"}}},
        "anyOf": [{"$ref": "#/$defs/A"}, {"not": {"$ref": "#/$defs/A"}}]
    }),
    &[],
    &[];
    "a schema that is its own negation beside its negation"
)]
#[test_case(
    &json!({"propertyNames": {"type": "string"}, "patternProperties": {"(": {}}}),
    &["/patternProperties/("],
    &["/propertyNames"];
    "an invalid pattern of property names"
)]
#[test_case(
    &json!({"patternProperties": {"a**": false}, "additionalProperties": false}),
    &[],
    &[];
    "a pattern of property names that is invalid in the engine and would match every string"
)]
#[test_case(
    &json!({"additionalItems": {"$id": "http://[", "minLength": 0}, "minItems": 0}),
    &[""],
    &["/minItems"];
    "an identifier that is not a URI under a keyword the draft ignores"
)]
#[test_case(
    &json!({"anyOf": [{"minLength": 1}, {"maxLength": 0}, {"enum": Vec::from_iter(0..300)}]}),
    &[],
    &[];
    "branches too large to compare"
)]
#[test_case(
    &json!({"contains": {"type": "string"}, "unevaluatedItems": false}),
    &[],
    &[];
    "unevaluated items beside contains of strings"
)]
#[test_case(
    &json!({"$schema": "https://json-schema.org/draft/2019-09/schema", "contains": {}, "unevaluatedItems": false}),
    &["/contains"],
    &[];
    "unevaluated items beside contains in draft 2019-09"
)]
#[test_case(
    &json!({"$ref": "#/$defs/A", "$defs": {"A": {"contains": {}}}, "unevaluatedItems": false}),
    &["/$defs/A/contains"],
    &["/unevaluatedItems"];
    "unevaluated items beside a reference that rejects only the empty array"
)]
#[test_case(
    &json!({"allOf": [{"items": {}, "minItems": 1}], "unevaluatedItems": false}),
    &["/allOf/0/items"],
    &["/allOf/0/items", "/unevaluatedItems"];
    "unevaluated items beside a branch that asks for one item"
)]
#[test_case(
    &json!({"allOf": [{"items": {}, "minItems": 2}], "unevaluatedItems": false}),
    &["/allOf/0/items"],
    &["/allOf/0/items"];
    "unevaluated items beside a branch that asks for two items"
)]
#[test_case(
    &json!({"allOf": [{"additionalProperties": {}, "minProperties": 1}], "unevaluatedProperties": false}),
    &["/allOf/0/additionalProperties"],
    &["/allOf/0/additionalProperties", "/unevaluatedProperties"];
    "unevaluated properties beside a branch that asks for one property"
)]
#[test_case(
    &json!({"allOf": [{"additionalProperties": {}, "minProperties": 2}], "unevaluatedProperties": false}),
    &["/allOf/0/additionalProperties"],
    &["/allOf/0/additionalProperties"];
    "unevaluated properties beside a branch that asks for two properties"
)]
#[test_case(
    &json!({"$schema": "https://json-schema.org/draft/2019-09/schema", "items": [{}], "additionalItems": {}, "unevaluatedItems": false}),
    &["", "/additionalItems", "/items/0"],
    &["/additionalItems", "/items", "/unevaluatedItems"];
    "unevaluated items beside additional items"
)]
#[test_case(
    &json!({"$schema": "https://json-schema.org/draft/2019-09/schema", "additionalItems": {}, "unevaluatedItems": false}),
    &["/additionalItems"],
    &["/additionalItems"];
    "unevaluated items beside additional items without a tuple"
)]
#[test_case(
    &json!({"patternProperties": {"": {}}, "unevaluatedProperties": false}),
    &["", "/patternProperties/"],
    &["/patternProperties", "/unevaluatedProperties"];
    "unevaluated properties beside a pattern of every name"
)]
#[test_case(
    &json!({"$defs": {"Open": {"$schema": "http://json-schema.org/draft-07/schema#", "$id": "https://example.com/open", "items": {}}}, "$ref": "https://example.com/open", "unevaluatedItems": false}),
    &["/$defs/Open", "/$defs/Open/items"],
    &["/$defs/Open/items", "/$ref"];
    "unevaluated items beside a reference to draft 7"
)]
#[test_case(
    &json!({"oneOf": [false, {"items": {}}], "unevaluatedItems": false}),
    &["", "/oneOf/1", "/oneOf/1/items"],
    &["/oneOf", "/oneOf/1/items", "/unevaluatedItems"];
    "unevaluated items beside the only branch of oneOf that passes"
)]
#[test_case(
    &json!({"if": {"minItems": 1, "items": {}}, "else": {"items": {}}, "unevaluatedItems": false}),
    &["", "/else", "/else/items", "/if/items"],
    &["/else", "/else/items", "/if/items", "/unevaluatedItems"];
    "unevaluated items beside if and else"
)]
#[test_case(
    &json!({"dependentSchemas": {"a": {"additionalProperties": {}}}, "unevaluatedProperties": false}),
    &["/dependentSchemas/a", "/dependentSchemas/a/additionalProperties"],
    &["/dependentSchemas", "/dependentSchemas/a/additionalProperties"];
    "unevaluated properties beside a dependent schema"
)]
#[test_case(
    &json!({"type": "object", "properties": {"z": {"allOf": [{"anyOf": [{"items": {"$ref": "#"}}, {}]}], "unevaluatedItems": false}}}),
    &["/properties/z/allOf/0", "/properties/z/allOf/0/anyOf/1"],
    &["/properties/z/allOf", "/properties/z/allOf/0/anyOf"];
    "unevaluated items beside a branch that leads to a schema read later"
)]
#[test_case(
    &json!({"$defs": {"A": {"allOf": [{"$ref": "#/$defs/A"}]}}, "if": {"$ref": "#/$defs/A"}, "else": {"items": {}}, "unevaluatedItems": false}),
    &["/else", "/else/items"],
    &["/else", "/else/items"];
    "unevaluated items beside a condition that leads back to itself"
)]
#[test_case(
    &json!({"dependentSchemas": {"a": {"dependentSchemas": {"b": {"required": ["a", "b"]}}}}}),
    &[""],
    &["/dependentSchemas"];
    "dependent schemas in each other"
)]
#[test_case(
    &json!({"$schema": "http://json-schema.org/draft-07/schema#", "dependencies": {"a": {"required": ["a"]}, "b": ["b"]}}),
    &[""],
    &["/dependencies"];
    "dependencies that every object with the property passes"
)]
#[test_case(
    &json!({"$schema": "http://json-schema.org/draft-07/schema#", "anyOf": [{"pattern": "("}, {"type": "string"}], "items": {}}),
    &["/items"],
    &["/items"];
    "an invalid pattern in draft 7"
)]
#[test_case(
    &json!({"additionalItems": {"minLength": 0}, "minItems": 0}),
    &[""],
    &["/minItems"];
    "a subschema of a keyword the draft ignores"
)]
fn always_valid_lists_what_accepts_every_value(
    document: &Value,
    subschemas: &[&str],
    keywords: &[&str],
) {
    let found = options()
        .prepare(document)
        .expect("prepares")
        .always_valid();
    assert_eq!(Vec::from_iter(&found.subschemas), subschemas);
    assert_eq!(Vec::from_iter(&found.keywords), keywords);
}

#[test]
fn always_valid_reads_a_known_format_left_as_an_annotation() {
    let document = json!({"format": "date"});
    let found = options()
        .with_draft(Draft::Draft7)
        .should_validate_formats(false)
        .prepare(&document)
        .expect("prepares")
        .always_valid();
    assert_eq!(Vec::from_iter(&found.keywords), ["/format"]);
}

// `only-ok` and `uuid` have no check in Draft 7, and `date` has one there.
#[test_case(&json!({"format": "int32"}), &[], &[]; "a format that a custom check reads numbers of")]
#[test_case(&json!({"format": "only-ok"}), &[""], &["/format"]; "another format")]
#[test_case(&json!({"anyOf": [{"format": "int32"}, {"type": "string"}]}), &[], &[]; "numbers no branch accepts all of")]
fn always_valid_reads_custom_formats(document: &Value, subschemas: &[&str], keywords: &[&str]) {
    let found = options()
        .should_validate_formats(true)
        .should_ignore_unknown_formats(true)
        .with_custom_format("uuid")
        .with_custom_format("date")
        .with_custom_number_format("int32")
        .with_draft(Draft::Draft7)
        .prepare(document)
        .expect("prepares")
        .always_valid();
    assert_eq!(Vec::from_iter(&found.subschemas), subschemas);
    assert_eq!(Vec::from_iter(&found.keywords), keywords);
}

// The meta-schema turns the validation vocabulary off, so its keywords are not read as the draft
// defines them.
#[test]
fn always_valid_lists_nothing_under_a_custom_vocabulary() {
    let meta = json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "$id": "https://example.com/meta",
        "$vocabulary": {
            "https://json-schema.org/draft/2020-12/vocab/core": true,
            "https://json-schema.org/draft/2020-12/vocab/applicator": true
        }
    });
    let registry = Registry::new()
        .add("https://example.com/meta", &meta)
        .expect("resource URI is valid")
        .prepare()
        .expect("registry prepares");
    let document = json!({"$schema": "https://example.com/meta", "minLength": 0, "items": {}});
    let found = options()
        .with_registry(&registry)
        .prepare(&document)
        .expect("prepares")
        .always_valid();
    assert_eq!(found, AlwaysValid::default());
}

#[test]
fn always_valid_lists_schema_objects_of_an_openapi_document() {
    let document = json!({
        "openapi": "3.1.0",
        "info": {"title": "T", "version": "1", "minLength": 0},
        "paths": {"/a": {"get": {
            "parameters": [{"name": "q", "in": "query", "schema": {"type": "string", "minLength": 0}}],
            "responses": {"200": {"description": "OK", "content": {
                "application/json": {"schema": {"$ref": "#/components/schemas/Any"}, "example": {}}
            }}}
        }}},
        "components": {"schemas": {
            "Any": {},
            "Boolean": true,
            "Broken": {"minLength": "0", "exclusiveMinimum": false, "minItems": 0}
        }}
    });
    let found = options()
        .prepare_openapi(&document)
        .expect("prepares")
        .always_valid();
    let response = "/paths/~1a/get/responses/200/content/application~1json/schema";
    assert_eq!(
        found,
        AlwaysValid {
            subschemas: BTreeSet::from([
                "/components/schemas/Any".to_string(),
                "/components/schemas/Boolean".to_string(),
                response.to_string(),
            ]),
            keywords: BTreeSet::from([
                "/components/schemas/Broken/minItems".to_string(),
                "/paths/~1a/get/parameters/0/schema/minLength".to_string(),
                format!("{response}/$ref"),
            ]),
        }
    );
}

// The Schema Objects of an Open API document are not validated.
#[test_case(&json!({"type": "text", "minLength": 0}), &[], &["/minLength"]; "an unknown type")]
#[test_case(&json!({"allOf": {"a": {}}, "minLength": 0}), &[], &["/minLength"]; "branches in an object")]
#[test_case(
    &json!({"contains": {}, "minContains": "0", "minItems": 0}),
    &["/contains"],
    &["/minItems"];
    "a count in a string"
)]
fn always_valid_leaves_out_malformed_keywords_of_schema_objects(
    schema: &Value,
    subschemas: &[&str],
    keywords: &[&str],
) {
    let document = json!({
        "openapi": "3.1.0",
        "info": {"title": "T", "version": "1"},
        "components": {"schemas": {"A": schema}}
    });
    let found = options()
        .prepare_openapi(&document)
        .expect("prepares")
        .always_valid();
    let in_schema = |pointers: &[&str]| {
        pointers
            .iter()
            .map(|pointer| format!("/components/schemas/A{pointer}"))
            .collect()
    };
    assert_eq!(
        found,
        AlwaysValid {
            subschemas: in_schema(subschemas),
            keywords: in_schema(keywords),
        }
    );
}

#[test]
fn a_registry_does_not_turn_an_unknown_dialect_into_an_error() {
    let registry = Registry::new().prepare().expect("registry build failed");
    let schema = json!({"$schema": "https://example.com/not-a-dialect", "type": "string"});

    let canonical = options()
        .with_registry(&registry)
        .canonicalize(&schema)
        .expect("canonicalizes");

    assert_eq!(canonical.to_json_schema(), schema);
    let CanonicalView::Raw(raw) = canonical.view() else {
        panic!("expected a raw view");
    };
    assert_eq!(raw.reason, RawReason::UnknownDialect);
}

// An unknown draft leaves the document unresolvable, and every selection verbatim.
#[test]
fn prepared_document_of_an_unknown_draft_passes_selections_through() {
    let document = json!({
        "$schema": "https://example.com/unknown-meta-schema",
        "$defs": {"A": {"type": "string"}}
    });
    let prepared = options().prepare(&document).expect("prepares");

    assert_eq!(prepared.draft(), Draft::Unknown);
    assert_eq!(
        prepared
            .canonicalize_at("/$defs/A")
            .expect("canonicalizes")
            .kind(),
        CanonicalKind::Raw
    );
}

#[test]
fn a_selected_resource_of_an_unknown_draft_is_returned_as_written() {
    let resource = json!({
        "$id": "https://example.com/x",
        "$schema": "https://example.com/unknown",
        "type": "string"
    });
    let selected = canonicalize_at(&json!({"properties": {"x": resource}}), "/properties/x")
        .expect("canonicalizes");

    assert_eq!(selected.kind(), CanonicalKind::Raw);
    assert_eq!(selected.to_json_schema(), resource);
}

#[test_case("/$defs/Missing"; "no such definition")]
fn pointer_naming_nothing_is_rejected(pointer: &str) {
    let error = canonicalize_at(&pet_document(), pointer).expect_err("names nothing");
    assert!(matches!(error, CanonicalizationError::PointerNotFound(_)));
    assert_eq!(error.to_string(), format!("no value at pointer: {pointer}"));
}

#[test]
fn pointer_naming_a_non_schema_is_rejected() {
    assert!(matches!(
        canonicalize_at(&pet_document(), "/$defs/Named/required/0"),
        Err(CanonicalizationError::InvalidSchemaType(_))
    ));
}

#[test_case("http://e.invalid/x", "$ref", "", "https://json-schema.org/draft/2020-12/schema"; "empty")]
#[test_case("http://e.invalid/x", "$ref", "#", "https://json-schema.org/draft/2020-12/schema"; "empty fragment")]
fn a_resource_referring_to_itself_emits_one_definition(
    root: &str,
    keyword: &str,
    reference: &str,
    meta_schema: &str,
) {
    let registry = Registry::new()
        .add(
            "http://e.invalid/x",
            json!({
                "$schema": meta_schema,
                "type": "object",
                "properties": {"c": {keyword: reference}}
            }),
        )
        .expect("resource URI is valid")
        .prepare()
        .expect("registry prepares");

    let canonical = options()
        .with_registry(&registry)
        .canonicalize(&json!({"$schema": meta_schema, "$ref": root}))
        .expect("canonicalizes")
        .to_json_schema();

    assert_eq!(
        canonical,
        json!({
            "$schema": meta_schema,
            "$ref": "#/$defs/urn:jsonschema:canonical:http%253A%252F%252Fe.invalid%252Fx",
            "$defs": {
                "urn:jsonschema:canonical:http%3A%2F%2Fe.invalid%2Fx": {
                    "type": "object",
                    "properties": {
                        "c": {"$ref": "#/$defs/urn:jsonschema:canonical:http%253A%252F%252Fe.invalid%252Fx"}
                    }
                }
            }
        })
    );
    assert_eq!(
        canonicalize(&canonical)
            .expect("canonicalizes again")
            .to_json_schema(),
        canonical
    );
}

struct StaticRetriever;

impl Retrieve for StaticRetriever {
    fn retrieve(
        &self,
        uri: &Uri<String>,
    ) -> Result<Value, Box<dyn std::error::Error + Send + Sync>> {
        if uri.as_str() == "https://example.com/remote" {
            Ok(json!({"type": "string"}))
        } else {
            Err(format!("Unknown reference: {uri}").into())
        }
    }
}

#[test]
fn retriever_fetches_a_reference_absent_from_the_registry() {
    let canonical = options()
        .with_retriever(StaticRetriever)
        .canonicalize(&json!({"$ref": "https://example.com/remote"}))
        .expect("canonicalizes");

    let emitted = canonical.to_json_schema();
    let validator = validator_for(&emitted).expect("canonical output is self-contained");
    assert!(validator.is_valid(&json!("value")));
    assert!(!validator.is_valid(&json!(1)));
}

fn registry_of_items() -> Registry<'static> {
    Registry::new()
        .extend([
            ("https://example.com/item.json", json!({"type": "string"})),
            (
                "https://example.com/own/item.json",
                json!({"type": "integer"}),
            ),
            (
                "https://example.com/own/nested/item.json",
                json!({"type": "boolean"}),
            ),
        ])
        .expect("resource URIs are valid")
        .prepare()
        .expect("registry prepares")
}

#[test_case(
    &json!({"$schema": "http://json-schema.org/draft-04/schema#", "id": "https://example.com/own/", "allOf": [{"$ref": "item.json"}]}),
    "https://example.com/own/item.json"; "draft 4 absolute id"
)]
fn root_id_resolves_against_the_base_uri(schema: &Value, target: &str) {
    let registry = registry_of_items();
    let canonical = options()
        .with_registry(&registry)
        .with_base_uri("https://example.com/root.json")
        .canonicalize(schema)
        .expect("canonicalizes");
    let mut absolute = json!({"$ref": target});
    if let Some(dialect) = schema.get("$schema") {
        absolute["$schema"] = dialect.clone();
    }
    let expected = options()
        .with_registry(&registry)
        .canonicalize(&absolute)
        .expect("canonicalizes");
    assert_eq!(
        canonical.covers(&expected).expect("compares"),
        Containment::Yes
    );
    assert_eq!(
        expected.covers(&canonical).expect("compares"),
        Containment::Yes
    );

    let validator = jsonschema::options()
        .with_registry(&registry)
        .with_base_uri("https://example.com/root.json")
        .build(schema)
        .expect("builds");
    let emitted = validator_for(&canonical.to_json_schema()).expect("builds");
    for instance in [json!("a"), json!(1), json!(true)] {
        assert_eq!(
            emitted.is_valid(&instance),
            validator.is_valid(&instance),
            "{instance}"
        );
    }
}

fn assert_validation_parity(schema: &Value, instances: &[Value]) {
    let canonical = canonicalize(schema)
        .expect("canonicalizes")
        .to_json_schema();
    let raw = jsonschema::validator_for(schema).expect("raw builds");
    let canon = jsonschema::validator_for(&canonical).expect("canonical builds");
    for instance in instances {
        assert_eq!(
            raw.is_valid(instance),
            canon.is_valid(instance),
            "parity disagrees on {instance}\n  canonical = {canonical}"
        );
    }
}

// `accepts` takes the verdicts of `left` and `right` and returns the one `combined` must give.
#[track_caller]
fn assert_combination_parity(
    left: &Value,
    right: &Value,
    combined: &CanonicalSchema,
    accepts: fn(bool, bool) -> bool,
    instances: &[Value],
) {
    let combined = combined.to_json_schema();
    let left_validator = validator_for(left).expect("left builds");
    let right_validator = validator_for(right).expect("right builds");
    let combined_validator = validator_for(&combined).expect("combined builds");
    for instance in instances {
        assert_eq!(
            combined_validator.is_valid(instance),
            accepts(
                left_validator.is_valid(instance),
                right_validator.is_valid(instance)
            ),
            "disagrees on {instance}\n  left = {left}\n  right = {right}\n  combined = {combined}"
        );
    }
}

#[test]
fn dynamic_ref_to_a_schema_with_a_directory_id() {
    assert_validation_parity(
        &json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "$id": "https://example.com/root.json",
            "$ref": "tree/",
            "$defs": {"tree": {
                "$id": "tree/",
                "$dynamicAnchor": "node",
                "type": ["array", "string"],
                "items": {"$dynamicRef": "#node"}
            }}
        }),
        &[json!([["a"]]), json!([[1]])],
    );
}

// The root stays in the dynamic scope below an anchored resource it holds inline, so a
// `$recursiveRef` reached back through that resource lands on the root, the outermost one.
#[test]
fn back_reference_through_an_anchored_resource_lands_on_the_root() {
    let schema = json!({
        "$schema": "https://json-schema.org/draft/2019-09/schema",
        "$id": "https://example.com/back/root",
        "$recursiveAnchor": true,
        "properties": {
            "wrap": {
                "$id": "x",
                "$recursiveAnchor": true,
                "maxProperties": 1,
                "properties": {"back": {"$ref": "https://example.com/back/root"}}
            },
            "k": {"$recursiveRef": "#"}
        }
    });
    assert_validation_parity(
        &schema,
        &[
            json!({"k": {"q": 1, "r": 2}}),
            json!({"wrap": {"back": {"k": {"q": 1, "r": 2}}}}),
            json!({"wrap": {"back": {"k": {}}}}),
        ],
    );
}

// A relative `$id` beside `$ref` shifts the base once; the sibling reparse must not apply it again.
#[test]
fn relative_id_beside_ref_with_assertion_siblings_canonicalizes() {
    let canonical = canonicalize(&json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "$id": "https://example.com/root.json",
        "properties": {
            "a": {
                "$id": "nested/inner.json",
                "$ref": "other.json",
                "type": "object",
                "properties": {
                    "b": {"$ref": "sibling.json"}
                }
            }
        },
        "$defs": {
            "o": {"$id": "nested/other.json", "minProperties": 1},
            "s": {"$id": "nested/sibling.json", "type": "integer"}
        }
    }))
    .expect("canonicalizes");

    let emitted = canonical.to_json_schema();
    let validator =
        jsonschema::validator_for(&emitted).expect("canonical output is self-contained");
    assert!(validator.is_valid(&json!({"a": {"b": 1}})));
    assert!(!validator.is_valid(&json!({"a": {"b": "s"}})));
    assert!(!validator.is_valid(&json!({"a": {}})));
}

#[test]
fn symbolic_reference_operations_have_distinct_views() {
    // Both targets are on cycles, which keeps the `allOf` symbolic: a merge never reads through
    // such a body.
    let intersection = canonicalize(&json!({
        "allOf": [
            {"$ref": "#/$defs/left"},
            {"$ref": "#/$defs/right"}
        ],
        "$defs": {
            "left": {"type": "object", "properties": {"next": {"$ref": "#/$defs/left"}}},
            "right": {"minProperties": 1, "properties": {"next": {"$ref": "#/$defs/right"}}}
        }
    }))
    .expect("canonicalizes");

    let CanonicalView::AllOf(branches) = intersection.view() else {
        panic!("expected an AllOf view");
    };
    assert!(branches
        .iter()
        .all(|branch| matches!(branch.view(), CanonicalView::Reference(_))));

    let negation = canonicalize(&json!({
        "not": {"$ref": "#/$defs/other"},
        "$defs": {"other": {"type": "object", "properties": {"child": {"$ref": "#/$defs/other"}}}}
    }))
    .expect("canonicalizes");
    let CanonicalView::Not(inner) = negation.view() else {
        panic!("expected a Not view");
    };
    assert!(matches!(inner.view(), CanonicalView::Reference(_)));
}

#[test]
fn string_view_exposes_keywords() {
    let CanonicalView::String(view) =
        canonicalize(&json!({"type": "string", "minLength": 2, "pattern": "^a"}))
            .unwrap()
            .view()
    else {
        panic!("expected a String view");
    };
    assert_eq!(view.min_length, Some(Number::from(2u64)));
    assert_eq!(view.max_length, None);
    assert_eq!(view.patterns, vec!["^a".to_string()]);
}

#[test]
fn integer_view_exposes_bounds() {
    let CanonicalView::Integer(view) =
        canonicalize(&json!({"type": "integer", "minimum": 2, "maximum": 9}))
            .unwrap()
            .view()
    else {
        panic!("expected an Integer view");
    };
    assert_eq!(view.minimum, Some(Number::from(2)));
    assert_eq!(view.maximum, Some(Number::from(9)));
}

#[test]
fn array_view_exposes_bounds() {
    let CanonicalView::Array(view) =
        canonicalize(&json!({"type": "array", "minItems": 1, "maxItems": 3, "uniqueItems": true}))
            .unwrap()
            .view()
    else {
        panic!("expected an Array view");
    };
    assert_eq!(view.min_items, Some(Number::from(1u64)));
    assert_eq!(view.max_items, Some(Number::from(3u64)));
    assert_eq!(view.distinctness, Distinctness::AllDistinct);
    assert_eq!(view.prefix_items.len(), 0);
}

#[test]
fn array_view_exposes_a_repeat_requirement() {
    let CanonicalView::Array(view) = canonicalize(
        &json!({"type": "array", "allOf": [{"not": {"type": "array", "uniqueItems": true}}]}),
    )
    .unwrap()
    .view() else {
        panic!("expected an Array view");
    };
    assert_eq!(view.min_items, Some(Number::from(2u64)));
    assert_eq!(view.distinctness, Distinctness::SomeRepeated);
    assert_eq!(view.distinctness.as_str(), "some_repeated");
}

#[test]
fn array_view_exposes_prefix_items() {
    let CanonicalView::Array(view) = canonicalize(&json!({
        "type": "array",
        "prefixItems": [{"type": "integer"}, {"type": "string"}],
        "items": {"type": "boolean"}
    }))
    .unwrap()
    .view() else {
        panic!("expected an Array view");
    };
    let forms: Vec<_> = view
        .prefix_items
        .iter()
        .map(CanonicalSchema::to_json_schema)
        .collect();
    assert_eq!(
        forms,
        vec![
            json!({"$schema": "https://json-schema.org/draft/2020-12/schema", "type": "integer"}),
            json!({"$schema": "https://json-schema.org/draft/2020-12/schema", "type": "string"})
        ]
    );
    assert_eq!(
        view.items.unwrap().to_json_schema(),
        json!({"$schema": "https://json-schema.org/draft/2020-12/schema", "type": "boolean"})
    );
}

#[test]
fn object_view_exposes_bounds() {
    let CanonicalView::Object(view) = canonicalize(
        &json!({"type": "object", "minProperties": 1, "maxProperties": 3, "required": ["a"]}),
    )
    .unwrap()
    .view() else {
        panic!("expected an Object view");
    };
    // A required key already provides the one property `minProperties` asked for.
    assert_eq!(view.min_properties, None);
    assert_eq!(view.max_properties, Some(Number::from(3u64)));
    assert_eq!(view.required, vec!["a".to_string()]);
    assert!(view.property_names.is_none());
    assert!(view.properties.is_empty());
}

#[test]
fn object_view_exposes_properties() {
    let CanonicalView::Object(view) =
        canonicalize(&json!({"type": "object", "properties": {"a": {"type": "integer"}}}))
            .unwrap()
            .view()
    else {
        panic!("expected an Object view");
    };
    let schema = view.properties.get("a").expect("a property schema");
    assert_eq!(
        schema.to_json_schema(),
        json!({"$schema": "https://json-schema.org/draft/2020-12/schema", "type": "integer"})
    );
}

#[test]
fn object_view_exposes_property_names() {
    let CanonicalView::Object(view) =
        canonicalize(&json!({"type": "object", "propertyNames": {"maxLength": 4}}))
            .unwrap()
            .view()
    else {
        panic!("expected an Object view");
    };
    let names = view.property_names.expect("a key constraint");
    assert_eq!(
        names.to_json_schema(),
        json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "type": "string",
            "maxLength": 4
        })
    );
}

#[test]
fn object_view_exposes_name_fails_violation() {
    let CanonicalView::Object(view) = canonicalize(&json!({
        "type": "object",
        "minProperties": 1,
        "properties": {"filter": {"type": "string"}},
        "not": {"additionalProperties": false, "properties": {"filter": {"type": "string"}}}
    }))
    .unwrap()
    .view() else {
        panic!("expected an Object view");
    };
    let [ObjectViolationView::NameFails(schema)] = view.violations.as_slice() else {
        panic!(
            "expected a single NameFails violation, got {:?}",
            view.violations
        );
    };
    assert_eq!(
        schema.to_json_schema(),
        json!({"$schema": "https://json-schema.org/draft/2020-12/schema", "const": "filter"})
    );
}

#[test]
fn object_view_exposes_undeclared_value_fails_violation() {
    let CanonicalView::Object(view) = canonicalize(&json!({
        "type": "object",
        "properties": {"a": {}},
        "not": {"properties": {"a": {}}, "additionalProperties": {"type": "string"}}
    }))
    .unwrap()
    .view() else {
        panic!("expected an Object view");
    };
    let [ObjectViolationView::UndeclaredValueFails {
        names,
        patterns,
        additional,
    }] = view.violations.as_slice()
    else {
        panic!(
            "expected a single UndeclaredValueFails violation, got {:?}",
            view.violations
        );
    };
    assert_eq!(names, &vec!["a".to_string()]);
    assert_eq!(patterns, &Vec::<String>::new());
    assert_eq!(
        additional.to_json_schema(),
        json!({"$schema": "https://json-schema.org/draft/2020-12/schema", "type": "string"})
    );
}

// A format the canonicalizer cannot check may still be checked at validation, so a union must not
// drop a value as covered by a leaf that has such a format.
#[test_case(&json!({"type": "object", "properties": {"a": {"type": "object", "additionalProperties": {"format": "only-ok"}}}}), &json!({"a": {"b": "nope"}}); "additional properties schema")]
fn uncheckable_format_keeps_the_value_beside_the_leaf(leaf: &Value, instance: &Value) {
    let schema = json!({"anyOf": [{"const": instance}, leaf]});
    let canonical = options()
        .should_validate_formats(true)
        .canonicalize(&schema)
        .expect("canonicalizes");
    let build = |value: &Value| {
        ::jsonschema::options()
            .with_format("only-ok", |text: &str| text == "ok")
            .should_validate_formats(true)
            .build(value)
            .expect("builds")
    };
    assert!(build(&schema).is_valid(instance));
    assert!(build(&canonical.to_json_schema()).is_valid(instance));
}

#[test_case(&json!({"type": "array", "contains": {"type": "string", "format": "only-ok"}}), &json!(["nope"]); "array element")]
fn uncheckable_format_keeps_a_branch_two_siblings_would_take_together(
    entry: &Value,
    value: &Value,
) {
    let schema = json!({"anyOf": [
        {"type": "object", "required": ["b"]},
        {"type": "object", "properties": {"b": false, "c": entry}},
        {"type": "object", "required": ["a"], "properties": {"c": {"const": value}}}
    ]});
    let canonical = options()
        .should_validate_formats(true)
        .canonicalize(&schema)
        .expect("canonicalizes");
    let build = |value: &Value| {
        ::jsonschema::options()
            .with_format("only-ok", |text: &str| text == "ok")
            .should_validate_formats(true)
            .build(value)
            .expect("builds")
    };
    let instance = json!({"a": 1, "c": value});
    assert!(build(&schema).is_valid(&instance));
    assert!(build(&canonical.to_json_schema()).is_valid(&instance));
}

#[test_case("uri", "uri-reference"; "a URI is a URI reference")]
fn covers_a_format_inside_its_reference_format(absolute: &str, reference: &str) {
    let with_format = |format: &str| {
        options()
            .should_validate_formats(true)
            .canonicalize(&json!({"type": "string", "format": format}))
            .expect("canonicalizes")
    };
    let absolute = with_format(absolute);
    let reference = with_format(reference);
    assert_eq!(
        reference.covers(&absolute).expect("compares"),
        Containment::Yes
    );
    assert_eq!(
        absolute.covers(&reference).expect("compares"),
        Containment::No
    );
}

#[test_case(Draft::Draft4; "draft 4")]
fn pattern_with_identity_escapes(draft: Draft) {
    let schema = json!({
        "type": "string",
        "pattern": r"^(\-?\d+(\.\d+)?),\s*(\-?\d+(\.\d+)?)$"
    });
    let canonical = options()
        .with_draft(draft)
        .canonicalize(&schema)
        .expect("canonicalizes");
    let validator = ::jsonschema::options()
        .with_draft(draft)
        .build(&canonical.to_json_schema())
        .expect("builds");
    assert!(validator.is_valid(&json!("-1.5, 2")));
    assert!(!validator.is_valid(&json!("1-5, 2")));
}

#[test]
fn number_view_exposes_bounds() {
    let CanonicalView::Number(view) = canonicalize(&json!({
        "type": "number",
        "exclusiveMinimum": 1.5,
        "maximum": 9.5
    }))
    .unwrap()
    .view() else {
        panic!("expected a Number view");
    };
    assert_eq!(view.minimum, Number::from_f64(1.5));
    assert!(view.exclusive_minimum);
    assert_eq!(view.maximum, Number::from_f64(9.5));
    assert!(!view.exclusive_maximum);
}

#[cfg(feature = "arbitrary-precision")]
#[test_case(
    r#"{"not": {"type": "string", "maxLength": 99999999999999999999999}}"#,
    r#"{"anyOf": [{"type": ["null", "boolean", "number", "array", "object"]}, {"type": "string", "minLength": 100000000000000000000000}]}"#;
    "string length above a maximum"
)]
#[test_case(
    r#"{"not": {"type": "string", "minLength": 99999999999999999999999}}"#,
    r#"{"anyOf": [{"type": ["null", "boolean", "number", "array", "object"]}, {"type": "string", "maxLength": 99999999999999999999998}]}"#;
    "string length below a minimum"
)]
#[test_case(
    r#"{"type": "array", "contains": {"const": 1}, "minContains": 99999999999999999999999, "allOf": [{"contains": {"const": 2}}], "maxItems": 100000000000000000000000}"#,
    r#"{"type": "array", "contains": {"const": 1}, "minContains": 99999999999999999999999, "allOf": [{"contains": {"const": 2}}], "maxItems": 100000000000000000000000}"#;
    "maxItems leaving room for every element two contains ask for"
)]
#[test_case(
    r#"{"type": "array", "contains": {"const": 1}, "minContains": 99999999999999999999999, "allOf": [{"contains": {"const": 2}}], "maxItems": 99999999999999999999999}"#,
    r#"{"not": {}}"#;
    "maxItems one short of the elements two contains ask for"
)]
fn past_range_counts_are_computed_exactly(schema: &str, expected: &str) {
    let schema: Value = serde_json::from_str(schema).expect("valid schema JSON");
    let mut expected: Value = serde_json::from_str(expected).expect("valid schema JSON");
    expected["$schema"] = json!("https://json-schema.org/draft/2020-12/schema");
    assert_eq!(
        canonicalize(&schema)
            .expect("canonicalizes")
            .to_json_schema(),
        expected
    );
}

// A bound past the `f64` range must not swallow its exclusive partner on the same side: the
// canonical form would accept values the document rejects.
#[cfg(feature = "arbitrary-precision")]
#[test_case(r#"{"type": "number", "maximum": 1e400, "exclusiveMaximum": 0.1}"#, "exclusiveMaximum", "0.1"; "maximum past f64 range")]
fn past_range_bound_keeps_its_tighter_partner(text: &str, keyword: &str, bound: &str) {
    let schema: Value = serde_json::from_str(text).expect("valid schema JSON");
    let emitted = canonicalize(&schema)
        .expect("canonicalizes")
        .to_json_schema();
    assert_eq!(emitted[keyword].to_string(), bound, "{emitted}");
}

#[cfg(not(feature = "arbitrary-precision"))]
#[test_case("string", "minLength")]
#[test_case("string", "maxLength")]
#[test_case("array", "minItems")]
#[test_case("array", "maxItems")]
#[test_case("object", "minProperties")]
#[test_case("object", "maxProperties")]
fn huge_count_bound_stays_raw(ty: &str, keyword: &str) {
    let schema: Value = serde_json::from_str(&format!(
        r#"{{"type": "{ty}", "{keyword}": 99999999999999999999999}}"#
    ))
    .unwrap();
    assert_eq!(canonicalize(&schema).unwrap().kind(), CanonicalKind::Raw);
}

// Default build: the integers past `i64` that such a bound includes have no modeled form. They
// still satisfy the schema, so the document stays raw rather than collapsing to "nothing matches".
// A `number` interval has the same bound, and an `allOf` may put it against `integer` later.
#[cfg(not(feature = "arbitrary-precision"))]
#[test_case(r#"{"type": "integer", "minimum": 99999999999999999999999}"#; "integer minimum")]
#[test_case(r#"{"type": "integer", "maximum": 99999999999999999999999}"#; "integer maximum")]
#[test_case(r#"{"type": "number", "minimum": 99999999999999999999999}"#; "number minimum")]
#[test_case(r#"{"type": "number", "maximum": 99999999999999999999999}"#; "number maximum")]
#[test_case(r#"{"allOf": [{"type": "integer"}, {"minimum": 99999999999999999999999}]}"#; "interval intersected with integer")]
// No type keyword: the bound alone still projects onto the integers through a later `allOf`.
#[test_case(r#"{"maximum": 18446744073709551615}"#; "untyped maximum at u64 max")]
#[test_case(r#"{"minimum": -18446744073709551615}"#; "untyped minimum below negative i64")]
#[test_case(r#"{"maximum": -99999999999999999999999}"#; "untyped maximum below negative i64")]
// The `(i64::MAX, u64::MAX]` positive range and the mirror negative range both leave `i64`.
#[test_case(r#"{"type": "integer", "maximum": 18446744073709551615}"#; "integer maximum at u64 max")]
#[test_case(r#"{"type": "number", "maximum": 18446744073709551615}"#; "number maximum at u64 max")]
#[test_case(r#"{"type": "integer", "minimum": -99999999999999999999999}"#; "integer minimum below negative i64")]
fn huge_numeric_bound_stays_raw(text: &str) {
    let schema: Value = serde_json::from_str(text).expect("valid schema JSON");
    assert_eq!(canonicalize(&schema).unwrap().kind(), CanonicalKind::Raw);
}

// The representable integer range is exactly `i64`. Past `i64::MAX` the document parses as `u64` and
// stays raw. Past `i64::MIN` it parses as `f64`, so one step past rounds back to exactly `i64::MIN`
// and is still modeled; raw starts at the first float below it.
#[cfg(not(feature = "arbitrary-precision"))]
#[test_case(r#"{"maximum": 9223372036854775807}"#, false; "maximum at i64 max is modeled")]
#[test_case(r#"{"maximum": 9223372036854775808}"#, true; "maximum one past i64 max stays raw")]
#[test_case(r#"{"minimum": -9223372036854775808}"#, false; "minimum at i64 min is modeled")]
#[test_case(r#"{"minimum": -9223372036854775809}"#, false; "minimum one past i64 min rounds to i64 min")]
#[test_case(r#"{"minimum": -9223372036854777856}"#, true; "minimum at first float below i64 min stays raw")]
fn representable_range_boundary(text: &str, stays_raw: bool) {
    let schema: Value = serde_json::from_str(text).expect("valid schema JSON");
    let is_raw = canonicalize(&schema).unwrap().kind() == CanonicalKind::Raw;
    assert_eq!(is_raw, stays_raw);
}

// The values the pattern rejects leave the `enum`; `\d` matches ASCII digits only.
#[test_case(r"^(?<n>\d)\k<n>$"; "named backreference")]
fn pattern_with_a_backreference_canonicalizes(pattern: &str) {
    let schema = json!({"type": "string", "pattern": pattern, "enum": ["11", "12", "٣٣"]});
    let canonical = canonicalize(&schema).expect("canonicalizes");
    assert_eq!(
        canonical.to_json_schema(),
        json!({"$schema": "https://json-schema.org/draft/2020-12/schema", "const": "11"})
    );
}

// The suite checks only the error variant; the `Display` message is exercised here.
#[test_case(&json!(42), "schema must be a boolean or object, got: 42"; "invalid schema type")]
#[test_case(&json!({"pattern": "["}), "invalid regular expression: \"[\""; "invalid pattern")]
fn error_display(schema: &Value, message: &str) {
    assert_eq!(canonicalize(schema).unwrap_err().to_string(), message);
}

#[test]
fn unsupported_result_display() {
    let plain = canonicalize(&json!({"type": "array"})).expect("canonicalizes");
    let tuple = canonicalize(&json!({
        "type": "array",
        "prefixItems": [{"type": "string"}],
        "items": {"type": "integer"}
    }))
    .expect("canonicalizes");
    assert_eq!(
        plain.subtract(&tuple).unwrap_err().to_string(),
        "result is not supported in canonical form"
    );
}

// `view()` exposes each modeled node with its payload.
#[test_case(&json!({"type": ["string", "number"]}), &CanonicalView::MultiType(JsonType::String | JsonType::Number); "multi_type")]
#[test_case(&json!({"const": [1, "a"]}), &CanonicalView::Const(json!([1, "a"])); "const_value")]
#[test_case(&json!({"enum": [3, 1, 2]}), &CanonicalView::Enum(vec![json!(1), json!(2), json!(3)]); "enum_values")]
#[test_case(&json!(true), &CanonicalView::True; "boolean true")]
#[test_case(&json!({}), &CanonicalView::True; "empty object")]
#[test_case(&json!(false), &CanonicalView::False; "boolean false")]
fn view_matches_expected(schema: &Value, expected: &CanonicalView) {
    assert_eq!(&canonicalize(schema).unwrap().view(), expected);
}

// Default build: an integer past `i64` lies above the whole representable range, so it satisfies any
// minimum and violates any maximum - decided by overflow direction, without representing it.
#[cfg(not(feature = "arbitrary-precision"))]
#[test_case(r#"{"type":"integer","enum":[1,2,10000000000000000000],"minimum":2}"#, &json!({"enum":[2,10_000_000_000_000_000_000_u64]}); "minimum keeps oversized")]
#[test_case(r#"{"type":"integer","enum":[1,2,10000000000000000000],"maximum":5}"#, &json!({"enum":[1,2]}); "maximum drops oversized")]
#[test_case(r#"{"allOf":[{"type":"integer","minimum":2},{"enum":[1,2,10000000000000000000]}]}"#, &json!({"enum":[2,10_000_000_000_000_000_000_u64]}); "cross-branch minimum keeps oversized")]
#[test_case(r#"{"type":"integer","enum":[1,2,-10000000000000000000],"maximum":5}"#, &json!({"enum":[1,2,-1e19]}); "maximum keeps undersized")]
#[test_case(r#"{"type":"integer","enum":[1,2,-10000000000000000000],"minimum":0}"#, &json!({"enum":[1,2]}); "minimum drops undersized")]
fn oversized_integer_compares_by_overflow_direction(text: &str, expected: &Value) {
    let schema: Value = serde_json::from_str(text).expect("valid schema JSON");
    let canonical = canonicalize(&schema).expect("canonicalizes");
    let mut expected = expected.as_object().expect("object").clone();
    expected.insert(
        "$schema".into(),
        json!("https://json-schema.org/draft/2020-12/schema"),
    );
    assert_eq!(canonical.to_json_schema(), Value::Object(expected));
}

// Default build: a value past `i64` cannot lift into a window, so a covering interval drops it by
// overflow direction alone.
#[cfg(not(feature = "arbitrary-precision"))]
#[test_case(r#"{"anyOf":[{"type":"integer","minimum":2},{"const":1e30}]}"#, CanonicalKind::Integer; "covered above every maximum")]
#[test_case(r#"{"anyOf":[{"type":"integer","maximum":5},{"const":1e30}]}"#, CanonicalKind::AnyOf; "kept beyond the maximum")]
fn oversized_member_absorption(text: &str, kind: CanonicalKind) {
    let schema: Value = serde_json::from_str(text).expect("valid schema JSON");
    assert_eq!(canonicalize(&schema).expect("canonicalizes").kind(), kind);
}

// Draft 4 keeps a type guard on `integer` values because value equality cannot tell `1` from `1.0`.
#[test_case(&json!({"allOf": [{"enum": [1, 2, 3]}, {"type": "integer", "minimum": 2}]}); "value set intersected with a bound")]
fn draft4_integer_values_are_a_typed_group(schema: &Value) {
    let canonical = options()
        .with_draft(Draft::Draft4)
        .canonicalize(schema)
        .expect("canonicalizes");
    assert_eq!(canonical.kind(), CanonicalKind::TypedGroup);
    assert_eq!(canonical.kind().as_str(), "typed_group");
    let CanonicalView::TypedGroup(group) = canonical.view() else {
        panic!("expected a TypedGroup view");
    };
    assert_eq!(group.ty, JsonType::Integer);
    assert_eq!(group.body.kind(), CanonicalKind::Enum);
}

// Draft 4 gives `1` and `1.0` different types, so an element requirement taking only the first
// leaves the part of the member it takes rather than the whole member or nothing.
#[test]
fn draft4_an_element_requirement_keeps_the_member_form_it_takes() {
    let draft4 = || options().with_draft(Draft::Draft4);
    let member = draft4()
        .canonicalize(&json!({"enum": [[1]]}))
        .expect("canonicalizes");
    let elements = draft4()
        .canonicalize(&json!({
            "type": "array",
            "items": {"type": "number", "not": {"type": "integer"}}
        }))
        .expect("canonicalizes");
    let difference = member
        .subtract(&elements)
        .expect("subtracts")
        .to_json_schema();
    let validator = jsonschema::options()
        .with_draft(Draft::Draft4)
        .build(&difference)
        .expect("compiles");
    assert!(validator.is_valid(&json!([1])));
    assert!(!validator.is_valid(&json!([1.0])));
    // Only `Yes` reports containment, and the member holds a value the element requirement refuses.
    assert_ne!(
        elements.covers(&member).expect("compares"),
        Containment::Yes
    );
}

// An `anyOf` whose branches stay disjoint surfaces as an AnyOf view exposing each branch.
#[test]
fn view_exposes_anyof_branches() {
    let canonical =
        canonicalize(&json!({"anyOf": [{"type": "string"}, {"const": 1}]})).expect("canonicalizes");
    assert_eq!(canonical.kind(), CanonicalKind::AnyOf);
    assert_eq!(canonical.kind().as_str(), "any_of");
    let CanonicalView::AnyOf(branches) = canonical.view() else {
        panic!("expected an AnyOf view");
    };
    assert_eq!(
        branches
            .iter()
            .map(CanonicalSchema::view)
            .collect::<Vec<_>>(),
        vec![
            CanonicalView::MultiType(JsonType::String.into()),
            CanonicalView::Const(json!(1)),
        ]
    );
}

#[test]
fn validation_error_display_and_source() {
    let error = canonicalize(&json!({"type": 123})).expect_err("invalid schema must error");
    assert!(error.to_string().starts_with("schema validation failed:"));
    assert!(std::error::Error::source(&error).is_some());
}

// Numerals with no exact runtime comparison (huge exponents or digit counts) keep the document
// raw.
#[cfg(feature = "arbitrary-precision")]
#[test_case(r#"{"const":1e999999999999999999999}"#; "huge_exponent_const")]
#[test_case(r#"{"enum":[1e999999999999999999999]}"#; "huge_exponent_enum")]
#[test_case(r#"{"type":"number","minimum":1e999999999999999999999}"#; "huge_exponent_bound")]
#[test_case(r#"{"type":"number","multipleOf":1e999999999999999999999}"#; "huge_exponent_divisor")]
#[test_case(&format!(r#"{{"const":1{}}}"#, "0".repeat((1 << 20) + 1)); "huge_digit_count")]
#[test_case(&format!(r#"{{"const":0.{}1}}"#, "0".repeat(1 << 20)); "huge_fraction_digit_count")]
#[test_case(&format!(r#"{{"enum":[0.{}1]}}"#, "0".repeat(1 << 20)); "huge_fraction_digit_count_enum")]
fn numerals_without_exact_comparison_stay_raw(text: &str) {
    let schema: Value = serde_json::from_str(text).expect("valid schema JSON");
    let canonical = canonicalize(&schema).expect("canonicalizes");
    assert!(matches!(canonical.view(), CanonicalView::Raw(_)));
    assert_eq!(canonical.to_json_schema(), schema);
}

// The `f64` nearest to `1e-20000` is 0, a whole number, while `0.5` is a multiple of the divisor.
#[cfg(feature = "arbitrary-precision")]
#[test_case(&json!({}); "any number")]
#[test_case(&json!({"minimum": 0.25, "maximum": 0.75}); "numbers between two whole ones")]
fn a_divisor_with_too_many_digits_for_a_fraction_keeps_fractional_multiples(bounds: &Value) {
    let dividing_by = |divisor: &str| {
        let divisor: Value = serde_json::from_str(divisor).expect("valid number");
        with_keywords(json!({"type": "number", "multipleOf": divisor}), bounds)
    };
    let schema = dividing_by("1e-20000");
    let mut expected = dividing_by(&format!("0.{}1", "0".repeat(19_999)));
    expected["$schema"] = json!("https://json-schema.org/draft/2020-12/schema");

    let form = canonicalize(&schema)
        .expect("canonicalizes")
        .to_json_schema();

    assert_eq!(form, expected);
    assert_eq!(
        canonicalize(&form).expect("canonicalizes").to_json_schema(),
        form
    );
    for written in [&schema, &form] {
        let validator = validator_for(written).expect("the schema builds");
        assert!(validator.is_valid(&json!(0.5)));
    }
}

// A `contains` count bound with no modeled form keeps the document raw: past `u64` in the default
// build, a form without an exact integer reading under arbitrary precision.
#[cfg(not(feature = "arbitrary-precision"))]
#[test_case(&json!({"type": "array", "contains": {"type": "null"}, "minContains": 1e100}); "minimum past u64")]
#[test_case(&json!({"type": "array", "contains": {"type": "null"}, "maxContains": 1e100}); "maximum past u64")]
fn contains_counts_without_modeled_form_stay_raw(schema: &Value) {
    let canonical = canonicalize(schema).expect("canonicalizes");
    assert!(matches!(canonical.view(), CanonicalView::Raw(_)));
    assert_eq!(&canonical.to_json_schema(), schema);
}

#[cfg(feature = "arbitrary-precision")]
#[test_case("string", "minLength"; "minimum string length past the expansion cap")]
#[test_case("string", "maxLength"; "maximum string length past the expansion cap")]
#[test_case("array", "minItems"; "minimum array length past the expansion cap")]
#[test_case("array", "maxItems"; "maximum array length past the expansion cap")]
#[test_case("object", "minProperties"; "minimum object size past the expansion cap")]
#[test_case("object", "maxProperties"; "maximum object size past the expansion cap")]
#[test_case("array", "minContains"; "minimum contains count past the expansion cap")]
#[test_case("array", "maxContains"; "maximum contains count past the expansion cap")]
fn count_bound_without_modeled_form_stays_raw(ty: &str, keyword: &str) {
    // More digits than the canonical expansion cap, yet within the validator's exponent limit:
    // the count is meta-valid, but its canonical text stays scientific.
    let count = format!("1{}e1000000", "0".repeat(48_577));
    let contains = keyword
        .ends_with("Contains")
        .then_some(r#","contains":{"type":"null"}"#);
    let text = format!(
        r#"{{"type":"{ty}"{},"{keyword}":{count}}}"#,
        contains.unwrap_or_default()
    );
    let schema: Value = serde_json::from_str(&text).expect("valid schema JSON");
    let canonical = canonicalize(&schema).expect("canonicalizes");
    assert!(matches!(canonical.view(), CanonicalView::Raw(_)));
    assert_eq!(canonical.to_json_schema(), schema);
}

// `const` compares by JSON value, so `1` and `1.0` share one canonical form; distinct values stay distinct.
#[test]
fn const_identity_is_value_identity() {
    let integer = canonicalize(&json!({"const": 1})).unwrap();
    let float = canonicalize(&json!({"const": 1.0})).unwrap();
    assert_eq!(integer, float);
    assert_ne!(integer, canonicalize(&json!({"const": "1"})).unwrap());
    assert_eq!(
        integer.to_json_schema(),
        json!({"$schema": "https://json-schema.org/draft/2020-12/schema", "const": 1})
    );
}

// `const` and `enum` together accept only the values in both.
#[test]
fn const_intersects_enum() {
    let canonical = canonicalize(&json!({"enum": [1, 2, 3], "const": 2})).expect("canonicalizes");
    assert_eq!(
        canonical.to_json_schema(),
        json!({"$schema": "https://json-schema.org/draft/2020-12/schema", "const": 2})
    );
}

// `CanonicalSchema` orders structurally: a schema equals itself and differs from a distinct one.
#[test]
fn canonical_schema_ordering() {
    let one = canonicalize(&json!({"const": 1})).unwrap();
    let two = canonicalize(&json!({"const": 2})).unwrap();
    assert_eq!(one.cmp(&one), Ordering::Equal);
    assert!(one < two);
    assert!(two > one);

    let raw = |text: &str| canonicalize(&serde_json::from_str(text).unwrap()).unwrap();
    let raw_one = raw(r#"{"dependencies":{},"unevaluatedProperties":{"const":1}}"#);
    let raw_two = raw(r#"{"dependencies":{},"unevaluatedProperties":{"const":2}}"#);
    assert_eq!(raw_one.kind(), CanonicalKind::Raw);
    assert_eq!(raw_one.partial_cmp(&raw_two), Some(Ordering::Less));
    assert!(raw_one < raw_two);

    #[cfg(feature = "arbitrary-precision")]
    assert!(
        raw(r#"{"dependencies":{},"unevaluatedProperties":{"const":1e400}}"#)
            < raw(r#"{"dependencies":{},"unevaluatedProperties":{"const":2e400}}"#)
    );
}

// Past `f64` precision a whole divisor keeps exact modulo only under arbitrary precision, so the
// forms below are default-build behaviour.
#[cfg(not(feature = "arbitrary-precision"))]
#[test_case(
    r#"{"type": "integer", "multipleOf": 9007199254740993}"#,
    &json!({"type": "integer", "multipleOf": 9_007_199_254_740_993_u64});
    "a divisor no decimal writes is kept as written"
)]
#[test_case(
    r#"{"type": "integer", "multipleOf": 4611686018427387903}"#,
    &json!({"type": "integer", "multipleOf": 4_611_686_018_427_387_903_u64});
    "a divisor past f64 precision is kept as written"
)]
#[test_case(
    r#"{"type": "integer", "multipleOf": 1e30}"#,
    &json!({"type": "integer", "multipleOf": 1e30});
    "a divisor past the integer range is kept as written"
)]
#[test_case(
    r#"{"allOf":[{"type":"integer","multipleOf":9007199254740992},{"type":"integer","multipleOf":9007199254740991}]}"#,
    &json!({"type": "integer", "allOf": [{"multipleOf": 9_007_199_254_740_991_u64}, {"multipleOf": 9_007_199_254_740_992_u64}]});
    "divisors with no exact common multiple stay apart"
)]
#[test_case(
    r#"{"allOf":[{"type":"integer","multipleOf":9007199254740992,"minimum":1},{"type":"integer","multipleOf":9007199254740991}]}"#,
    &json!({"type": "integer", "minimum": 9_007_199_254_740_992_u64, "allOf": [{"multipleOf": 9_007_199_254_740_991_u64}, {"multipleOf": 9_007_199_254_740_992_u64}]});
    "divisors with no exact common multiple keep a snapped bound"
)]
#[test_case(
    r#"{"allOf":[{"type":"number","multipleOf":3},{"type":"number","multipleOf":3002399751580331}]}"#,
    &json!({"type": "integer", "allOf": [{"multipleOf": 3}, {"multipleOf": 3_002_399_751_580_331_u64}]});
    "divisors whose common multiple no decimal writes stay apart"
)]
fn divisors_past_exact_precision(text: &str, expected: &Value) {
    let schema: Value = serde_json::from_str(text).expect("valid schema JSON");
    let mut form = canonicalize(&schema)
        .expect("canonicalizes")
        .to_json_schema();
    form.as_object_mut().expect("object").remove("$schema");
    assert_eq!(&form, expected);
}

// Divisors combine as the decimals they are written as, so the canonical form accepts what the
// pair accepts.
#[test_case(940_722_107_278_451.4, false; "a common multiple of a misread divisor")]
fn combined_fractional_divisors_keep_their_values(instance: f64, expected: bool) {
    let schema = json!({"allOf": [{"multipleOf": 37_628_884_291_138.055}, {"multipleOf": 0.1}]});
    let form = canonicalize(&schema)
        .expect("canonicalizes")
        .to_json_schema();
    let instance = json!(instance);
    assert_eq!(jsonschema::is_valid(&schema, &instance), expected);
    assert_eq!(jsonschema::is_valid(&form, &instance), expected);
}

// A common multiple past `f64` precision has no decimal the validator reads as it, so the divisors
// stay apart.
#[test_case(0.3, 2_257_733_057_468_283.5; "beside three tenths")]
fn divisors_whose_common_multiple_rounds_stay_apart(divisor: f64, instance: f64) {
    let schema =
        json!({"allOf": [{"multipleOf": 37_628_884_291_138.055}, {"multipleOf": divisor}]});
    let form = canonicalize(&schema)
        .expect("canonicalizes")
        .to_json_schema();
    let instance = json!(instance);
    assert!(!jsonschema::is_valid(&schema, &instance));
    assert!(!jsonschema::is_valid(&form, &instance));
}

// A multiple of the divisor survives even where the integer type cannot hold it.
#[cfg(not(feature = "arbitrary-precision"))]
#[test]
fn divisor_keeps_member_past_representable_range() {
    let schema = json!({"allOf": [{"type": "integer", "multipleOf": 2}, {"const": 1e30}]});
    let mut form = canonicalize(&schema)
        .expect("canonicalizes")
        .to_json_schema();
    form.as_object_mut().expect("object").remove("$schema");
    assert_eq!(form, json!({"const": 1e30}));
}

// Membership for a divisor is decided by the validator's own arithmetic, so every rewrite the
// algebra makes rests on this agreeing with a compiled `multipleOf`.
#[test_case("2")]
#[test_case("3")]
#[test_case("1")]
#[test_case("0.5")]
#[test_case("0.75")]
#[test_case("1.5")]
#[test_case("0.123456789")]
#[test_case("9007199254740992")]
#[test_case("9007199254740993")]
#[test_case("4503599627370496")]
#[test_case("1e300")]
#[test_case("1e-7")]
fn divisor_oracle_matches_the_validator(divisor: &str) {
    const INSTANCES: &[&str] = &[
        "0",
        "1",
        "2",
        "3",
        "6",
        "-4",
        "1.5",
        "2.5",
        "0.25",
        "9007199254740993",
        "12345678900000001",
        "27021597764222977",
        "1e30",
        "-9007199254740993",
    ];
    let divisor: serde_json::Number = divisor.parse().expect("divisor");
    let validator = jsonschema::validator_for(&json!({"multipleOf": divisor})).expect("compiles");
    for instance in INSTANCES {
        let instance: serde_json::Number = instance.parse().expect("instance");
        assert_eq!(
            jsonschema_value::numeric_check::satisfies_multiple_of(&divisor, &instance),
            validator.is_valid(&Value::Number(instance.clone())),
            "multipleOf {divisor} on {instance}"
        );
    }
}

// A divisor no `f64` writes still constrains, so the leaf keeps it instead of the document staying
// raw; only the arithmetic that would need its exact value is skipped.
#[cfg(not(feature = "arbitrary-precision"))]
#[test]
fn divisor_no_decimal_writes_is_modeled() {
    let schema = json!({"type": "number", "multipleOf": 9_007_199_254_740_993_u64});
    let canonical = canonicalize(&schema).expect("canonicalizes");
    assert_ne!(canonical.kind(), jsonschema::canonical::CanonicalKind::Raw);
    let mut form = canonical.to_json_schema();
    form.as_object_mut().expect("object").remove("$schema");
    // The validator reads the divisor as 2^53, whose multiples are all whole.
    assert_eq!(
        form,
        json!({"type": "integer", "multipleOf": 9_007_199_254_740_993_u64})
    );
}

// Bounds past `f64` precision: snapping must not move an end onto a value the validator reads
// differently, and a progression whose next multiple is unrepresentable is not empty.
#[cfg(not(feature = "arbitrary-precision"))]
#[test_case(
    r#"{"type":"number","minimum":9223372036854775807,"multipleOf":1}"#,
    &["9223372036854775807", "9223372036854775808"];
    "a bound with no representable multiple"
)]
#[test_case(
    r#"{"type":"number","minimum":-4,"maximum":9223372036854775807,"multipleOf":0.5}"#,
    &["9223372036854775808", "-4", "0.5"];
    "an upper end past exact precision"
)]
#[test_case(
    r#"{"type":"number","exclusiveMinimum":9007199254740992,"multipleOf":0.5}"#,
    &["9007199254740992", "9007199254740993"];
    "an excluded end past exact precision"
)]
#[test_case(
    r#"{"type":"integer","minimum":9223372036854775807,"multipleOf":2}"#,
    &["9223372036854775808", "1e30", "9223372036854775807"];
    "an integer bound with no representable multiple"
)]
fn wide_bounds_keep_validation(text: &str, instances: &[&str]) {
    let schema: Value = serde_json::from_str(text).expect("valid schema JSON");
    let emitted = canonicalize(&schema)
        .expect("canonicalizes")
        .to_json_schema();
    for instance in instances {
        let instance: Value = serde_json::from_str(instance).expect("instance");
        assert_eq!(
            jsonschema::is_valid(&schema, &instance),
            jsonschema::is_valid(&emitted, &instance),
            "{instance} against {emitted}"
        );
    }
}

// A divisor of one adds nothing beside a whole one, whose multiples are already whole. The wide
// divisor keeps its text only in the default build.
#[cfg(not(feature = "arbitrary-precision"))]
#[test]
fn identity_divisor_drops_beside_a_whole_one() {
    let schema = json!({"allOf": [
        {"type": "number", "multipleOf": 2},
        {"type": "number", "minimum": 0, "multipleOf": 1e30}
    ]});
    let mut form = canonicalize(&schema)
        .expect("canonicalizes")
        .to_json_schema();
    form.as_object_mut().expect("object").remove("$schema");
    assert_eq!(
        form,
        json!({"type": "integer", "minimum": 0, "multipleOf": 1e30})
    );
}

// Registry resources skip metaschema validation; only the referring document goes through it. A
// reference into a malformed one must degrade to `Raw` rather than error or panic.
#[test_case(&json!({"type": 5}); "type is not a name")]
#[test_case(&json!({"if": 5}); "subschema is not a schema")]
#[test_case(&json!({"dependencies": {"a": 5}}); "dependency is neither schema nor name list")]
#[test_case(&json!({"dependentRequired": {"a": ["x", 1]}}); "dependent requirement is not a name")]
#[test_case(&json!({"dependentSchemas": {"a": 5}}); "dependent schema is not a schema")]
#[test_case(
    &json!({"contains": 5, "unevaluatedItems": false});
    "contains beside unevaluated items is not a schema"
)]
#[test_case(
    &json!({"allOf": [5], "unevaluatedProperties": false});
    "property cover branch is not a schema"
)]
#[test_case(
    &json!({"allOf": [{"properties": {"a": true}}], "properties": 5, "unevaluatedProperties": false});
    "hoisted properties is not an object"
)]
#[test_case(
    &json!({"allOf": [{"prefixItems": [true]}], "prefixItems": 5, "unevaluatedItems": false});
    "padded tuple is not an array"
)]
fn unvalidated_registry_target_keeps_the_document_raw(target: &Value) {
    let registry = Registry::new()
        .add("https://example.com/target", target)
        .expect("resource URI is valid")
        .prepare()
        .expect("registry prepares");
    let document = json!({"$ref": "https://example.com/target"});
    let canonical = options()
        .with_draft(Draft::Draft202012)
        .with_registry(&registry)
        .canonicalize(&document)
        .expect("canonicalizes");

    assert_eq!(canonical.kind(), CanonicalKind::Raw);
    assert_eq!(canonical.to_json_schema(), document);
}

#[test_case(
    Draft::Draft7,
    &json!({
        "$schema": "https://json-schema.org/draft/2019-09/schema",
        "dependentRequired": {"a": ["b"]}
    }),
    &[json!({}), json!({"a": 1, "b": 2}), json!({"b": 1})],
    &[json!({"a": 1})];
    "a 2019-09 keyword draft 7 writes another way"
)]
#[test_case(
    Draft::Draft4,
    &json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "type": ["integer", "string"]
    }),
    &[json!(2), json!(2.0), json!("a")],
    &[json!(2.5), json!(null)];
    "a later integer beside another type under draft 4"
)]
#[test_case(
    Draft::Draft4,
    &json!({
        "$schema": "http://json-schema.org/draft-07/schema#",
        "type": "integer",
        "enum": [1, 2.5, "a"]
    }),
    &[json!(1), json!(1.0)],
    &[json!(2.5), json!("a"), json!(2)];
    "listed values of a later integer under draft 4"
)]
fn a_referenced_resource_is_read_under_its_own_draft(
    draft: Draft,
    target: &Value,
    accepted: &[Value],
    rejected: &[Value],
) {
    let registry = Registry::new()
        .add("https://example.com/target", target)
        .expect("resource URI is valid")
        .prepare()
        .expect("registry prepares");
    let document = json!({"$ref": "https://example.com/target"});
    let canonical = options()
        .with_draft(draft)
        .with_registry(&registry)
        .canonicalize(&document)
        .expect("canonicalizes");
    let written = jsonschema::options()
        .with_draft(draft)
        .with_registry(&registry)
        .build(&document)
        .expect("the document builds");
    assert_ne!(canonical.kind(), CanonicalKind::Raw);
    let reduced = jsonschema::options()
        .with_draft(draft)
        .with_registry(&registry)
        .build(&canonical.to_json_schema())
        .expect("the canonical form builds");

    for instance in accepted {
        assert!(written.is_valid(instance), "{instance}");
        assert!(reduced.is_valid(instance), "{instance}");
    }
    for instance in rejected {
        assert!(!written.is_valid(instance), "{instance}");
        assert!(!reduced.is_valid(instance), "{instance}");
    }
}

#[test_case(
    Draft::Draft7,
    "https://example.com/target",
    &json!({
        "$schema": "https://json-schema.org/draft/2019-09/schema",
        "contains": {"type": "string"},
        "minContains": 2
    });
    "a count of matching items under a draft without one"
)]
#[test_case(
    Draft::Draft6,
    "https://example.com/target",
    &json!({
        "$schema": "http://json-schema.org/draft-07/schema#",
        "allOf": [
            {"type": "string", "contentEncoding": "base64"},
            {
                "$schema": "http://json-schema.org/draft-06/schema#",
                "$id": "https://example.com/earlier",
                "format": "hostname"
            }
        ]
    });
    "encoded content under a format draft 7 checks differently"
)]
fn a_referenced_resource_the_document_draft_cannot_express_keeps_the_document_raw(
    draft: Draft,
    reference: &str,
    target: &Value,
) {
    let registry = Registry::new()
        .add("https://example.com/target", target)
        .expect("resource URI is valid")
        .prepare()
        .expect("registry prepares");
    let document = json!({"$ref": reference});
    let canonical = options()
        .with_draft(draft)
        .with_registry(&registry)
        .canonicalize(&document)
        .expect("canonicalizes");

    assert_eq!(canonical.kind(), CanonicalKind::Raw);
    assert_eq!(canonical.to_json_schema(), document);
}

#[test_case(
    &json!({
        "$schema": "https://json-schema.org/draft/2019-09/schema",
        "$id": "https://example.com/root",
        "properties": {
            "outer": {"$ref": "https://example.com/outer"},
            "tree": {"$ref": "https://example.com/tree"}
        },
        "$defs": {
            "outer": {
                "$schema": "http://json-schema.org/draft-07/schema#",
                "$id": "https://example.com/outer",
                "$recursiveAnchor": true,
                "anyOf": [{"type": "string"}, {"$ref": "https://example.com/tree"}]
            },
            "tree": {
                "$id": "https://example.com/tree",
                "$recursiveAnchor": true,
                "type": "object",
                "properties": {"child": {"$recursiveRef": "#"}}
            }
        }
    }),
    &[json!({"outer": {"child": {}}}), json!({"tree": {"child": {"child": {}}}})],
    &[json!({"outer": {"child": "a"}}), json!({"tree": {"child": "a"}})];
    "a recursive anchor written in a resource of a draft that does not read it"
)]
fn a_dynamic_scope_crossing_drafts_resolves_as_the_validator_does(
    document: &Value,
    accepted: &[Value],
    rejected: &[Value],
) {
    let original = jsonschema::validator_for(document).expect("the document builds");
    let canonical = canonicalize(document).expect("canonicalizes");
    assert_ne!(canonical.kind(), CanonicalKind::Raw);
    let form = canonical.to_json_schema();
    let reduced = jsonschema::validator_for(&form).expect("the canonical form builds");

    for instance in accepted {
        assert!(
            original.is_valid(instance),
            "the document rejects {instance}"
        );
        assert!(reduced.is_valid(instance), "{instance} against {form}");
    }
    for instance in rejected {
        assert!(
            !original.is_valid(instance),
            "the document accepts {instance}"
        );
        assert!(!reduced.is_valid(instance), "{instance} against {form}");
    }
}

#[test_case(
    Draft::Draft202012,
    Some(false),
    "https://json-schema.org/draft/2020-12/schema",
    "http://json-schema.org/draft-07/schema#",
    true;
    "told not to assert, in a resource whose draft asserts"
)]
#[test_case(
    Draft::Draft7,
    Some(true),
    "http://json-schema.org/draft-07/schema#",
    "https://json-schema.org/draft/2020-12/schema",
    false;
    "told to assert, in a resource whose draft does not"
)]
fn a_format_in_a_referenced_resource_is_asserted_as_that_resource_says(
    draft: Draft,
    validate_formats: Option<bool>,
    document_draft: &str,
    target_draft: &str,
    accepts_other_strings: bool,
) {
    let target = json!({"$schema": target_draft, "type": "string", "format": "ipv4"});
    let registry = Registry::new()
        .add("https://example.com/target", &target)
        .expect("resource URI is valid")
        .prepare()
        .expect("registry prepares");
    let document = json!({"$schema": document_draft, "$ref": "https://example.com/target"});
    let mut canonical_options = options().with_draft(draft).with_registry(&registry);
    let mut validator_options = jsonschema::options()
        .with_draft(draft)
        .with_registry(&registry);
    if let Some(enabled) = validate_formats {
        canonical_options = canonical_options.should_validate_formats(enabled);
        validator_options = validator_options.should_validate_formats(enabled);
    }
    let canonical = canonical_options
        .canonicalize(&document)
        .expect("canonicalizes");

    assert_ne!(canonical.kind(), CanonicalKind::Raw);
    let written = validator_options
        .build(&document)
        .expect("the document builds");
    let reduced = validator_options
        .build(&canonical.to_json_schema())
        .expect("the canonical form builds");
    for validator in [&written, &reduced] {
        assert!(validator.is_valid(&json!("127.0.0.1")));
        assert!(!validator.is_valid(&json!(5)));
        assert_eq!(validator.is_valid(&json!("nope")), accepts_other_strings);
    }
}

#[test_case(
    Draft::Draft202012,
    "https://example.com/target",
    &json!({
        "$schema": "http://json-schema.org/draft-04/schema#",
        "type": "integer",
        "enum": [1, 2.5]
    }),
    &[json!(1)],
    &[json!(1.0), json!(2.5)];
    "listed values of an integer"
)]
fn a_draft4_resource_under_a_later_draft_keeps_its_own_integers(
    draft: Draft,
    reference: &str,
    target: &Value,
    accepted: &[Value],
    rejected: &[Value],
) {
    let registry = Registry::new()
        .add("https://example.com/target", target)
        .expect("resource URI is valid")
        .prepare()
        .expect("registry prepares");
    let document = json!({"$ref": reference});
    let canonical = options()
        .with_draft(draft)
        .with_registry(&registry)
        .canonicalize(&document)
        .expect("canonicalizes");
    let written = jsonschema::options()
        .with_draft(draft)
        .with_registry(&registry)
        .build(&document)
        .expect("the document builds");
    assert_ne!(canonical.kind(), CanonicalKind::Raw);
    let form = canonical.to_json_schema();
    let reduced = jsonschema::options()
        .with_draft(draft)
        .build(&form)
        .expect("the canonical form builds");

    for instance in accepted {
        assert!(written.is_valid(instance), "{instance}");
        assert!(reduced.is_valid(instance), "{instance} against {form}");
    }
    for instance in rejected {
        assert!(!written.is_valid(instance), "{instance}");
        assert!(!reduced.is_valid(instance), "{instance} against {form}");
    }
}

#[test]
fn a_document_reaching_a_draft4_integer_compares_with_one_of_its_own_draft() {
    let target = json!({"$schema": "http://json-schema.org/draft-04/schema#", "type": "integer"});
    let registry = Registry::new()
        .add("https://example.com/target", &target)
        .expect("resource URI is valid")
        .prepare()
        .expect("registry prepares");
    let canonicalize = |document: &Value| {
        options()
            .with_draft(Draft::Draft202012)
            .with_registry(&registry)
            .canonicalize(document)
            .expect("canonicalizes")
    };
    let whole_number = canonicalize(&json!({"type": "integer"}));
    let written_as_integer = canonicalize(&json!({"$ref": "https://example.com/target"}));

    assert_eq!(
        whole_number
            .covers(&written_as_integer)
            .expect("comparable"),
        Containment::Yes
    );
    assert_eq!(
        written_as_integer
            .covers(&whole_number)
            .expect("comparable"),
        Containment::No
    );
    assert!(written_as_integer.excludes_integer_valued_floats());
    assert!(!whole_number.excludes_integer_valued_floats());
}

#[test_case(false; "the later document first")]
fn a_document_reaching_a_draft4_integer_combines_with_one_of_its_own_draft(swapped: bool) {
    let target = json!({"$schema": "http://json-schema.org/draft-04/schema#", "type": "integer"});
    let registry = Registry::new()
        .add("https://example.com/target", &target)
        .expect("resource URI is valid")
        .prepare()
        .expect("registry prepares");
    let canonicalize = |document: &Value| {
        options()
            .with_draft(Draft::Draft202012)
            .with_registry(&registry)
            .canonicalize(document)
            .expect("canonicalizes")
    };
    let whole_number = canonicalize(&json!({"type": "integer", "minimum": 0}));
    let written_as_integer = canonicalize(&json!({"$ref": "https://example.com/target"}));
    let (left, right) = if swapped {
        (&written_as_integer, &whole_number)
    } else {
        (&whole_number, &written_as_integer)
    };
    let validator = |schema: &CanonicalSchema| {
        jsonschema::validator_for(&schema.to_json_schema()).expect("the canonical form builds")
    };
    let both = validator(&left.intersect(right).expect("intersects"));
    let either = validator(&left.union(right).expect("unites"));

    assert!(both.is_valid(&json!(1)));
    assert!(!both.is_valid(&json!(1.0)));
    assert!(!both.is_valid(&json!(-1)));
    assert!(either.is_valid(&json!(1.0)));
    assert!(either.is_valid(&json!(-1)));
    assert!(!either.is_valid(&json!(-1.0)));
}

fn read_under_2020_12_with_formats(schema: &Value) -> CanonicalSchema {
    options()
        .with_draft(Draft::Draft202012)
        .should_validate_formats(true)
        .canonicalize(schema)
        .expect("canonicalizes")
}

fn encoded_content_of_a_draft7_resource() -> CanonicalSchema {
    read_under_2020_12_with_formats(&json!({
        "allOf": [{
            "$schema": "http://json-schema.org/draft-07/schema#",
            "$id": "https://example.com/encoded",
            "type": "string",
            "contentEncoding": "base64"
        }]
    }))
}

#[test_case(false; "the encoded content first")]
fn a_document_reaching_draft7_encoded_content_combines_with_one_of_its_own_draft(swapped: bool) {
    let encoded = encoded_content_of_a_draft7_resource();
    let short = read_under_2020_12_with_formats(
        &json!({"type": "string", "maxLength": 4, "contentEncoding": "base64"}),
    );
    let (left, right) = if swapped {
        (&short, &encoded)
    } else {
        (&encoded, &short)
    };

    assert_eq!(
        left.intersect(right).expect("intersects").to_json_schema(),
        json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "allOf": [{
                "$id": "urn:jsonschema:asserted-content:0",
                "$schema": "http://json-schema.org/draft-07/schema#",
                "type": "string",
                "maxLength": 4,
                "contentEncoding": "base64"
            }]
        })
    );
    assert_eq!(
        left.union(right).expect("unites").to_json_schema(),
        json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "anyOf": [
                {
                    "$id": "urn:jsonschema:asserted-content:0",
                    "$schema": "http://json-schema.org/draft-07/schema#",
                    "type": "string",
                    "contentEncoding": "base64"
                },
                {"type": "string", "maxLength": 4}
            ]
        })
    );
}

#[test_case("http://json-schema.org/draft-06/schema#", "http://json-schema.org/draft-07/schema#"; "the earlier draft first")]
fn a_union_of_strings_under_a_format_two_drafts_check_differently_does_not_negate(
    first: &str,
    second: &str,
) {
    let either = canonicalize(&json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "anyOf": [
            {"$id": "https://example.com/first", "$schema": first, "type": "string", "format": "hostname"},
            {"$id": "https://example.com/second", "$schema": second, "type": "string", "format": "hostname"}
        ]
    }))
    .expect("canonicalizes");

    assert_eq!(either.kind(), CanonicalKind::AnyOf);
    assert!(matches!(
        either.negate(),
        Err(CanonicalizationError::UnsupportedResult)
    ));
}

#[test_case(
    "/properties/value/definitions/whole",
    &[json!(1)],
    &[json!(1.0), json!("a")];
    "a schema inside the resource"
)]
fn a_selected_schema_is_read_under_the_draft_of_its_resource(
    pointer: &str,
    accepted: &[Value],
    rejected: &[Value],
) {
    let document = json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "$id": "https://example.com/root",
        "properties": {
            "value": {
                "$schema": "http://json-schema.org/draft-04/schema#",
                "id": "https://example.com/old",
                "not": {"type": "integer"},
                "enum": [1],
                "definitions": {
                    "whole": {"type": "integer"},
                    "named": {"$ref": "#/definitions/whole"}
                }
            },
            "address": {
                "$schema": "http://json-schema.org/draft-07/schema#",
                "$id": "https://example.com/address",
                "format": "ipv4"
            },
            "a/b%25c": {
                "$schema": "http://json-schema.org/draft-04/schema#",
                "id": "https://example.com/escaped",
                "type": "integer"
            }
        }
    });
    let prepared = options().prepare(&document).expect("prepares");
    let canonical = prepared.canonicalize_at(pointer).expect("canonicalizes");
    assert_ne!(canonical.kind(), CanonicalKind::Raw);
    let form = canonical.to_json_schema();
    let reduced = jsonschema::validator_for(&form).expect("the canonical form builds");

    for instance in accepted {
        assert!(reduced.is_valid(instance), "{instance} against {form}");
    }
    for instance in rejected {
        assert!(!reduced.is_valid(instance), "{instance} against {form}");
    }
}

#[test]
fn a_prepared_document_keeps_draft4_integers_in_every_read() {
    let document = json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "properties": {
            "first": {"$ref": "#/$defs/list"},
            "second": {"allOf": [{"$ref": "#/$defs/list"}]}
        },
        "$defs": {
            "list": {"items": {"$ref": "#/$defs/old"}},
            "old": {
                "$schema": "http://json-schema.org/draft-04/schema#",
                "id": "https://example.com/old",
                "type": "integer"
            }
        }
    });
    let prepared = options().prepare(&document).expect("prepares");
    let first = prepared
        .canonicalize_at("/properties/first")
        .expect("canonicalizes");
    let second = prepared
        .canonicalize_at("/properties/second")
        .expect("canonicalizes");
    let whole = prepared.canonicalize().expect("canonicalizes");

    for (canonical, accepted, rejected) in [
        (first, json!([1]), json!([1.0])),
        (second, json!([1]), json!([1.0])),
        (whole, json!({"first": [1]}), json!({"first": [1.0]})),
    ] {
        let form = canonical.to_json_schema();
        let reduced = jsonschema::validator_for(&form).expect("the canonical form builds");
        assert!(canonical.excludes_integer_valued_floats(), "{form}");
        assert!(reduced.is_valid(&accepted), "{form}");
        assert!(!reduced.is_valid(&rejected), "{form}");
    }
}

#[test]
fn a_draft4_resource_only_its_own_integers_leave_unwritable_is_not_reported_empty() {
    let document = draft4_resource_accepting_only_whole_floats();
    let prepared = options().prepare(&document).expect("prepares");
    assert_eq!(prepared.unsatisfiable().expect("reports"), BTreeMap::new());
}

#[test]
fn a_format_only_the_referenced_draft_has_keeps_the_document_raw() {
    let target = json!({
        "$schema": "https://json-schema.org/draft/2019-09/schema",
        "format": "duration"
    });
    let registry = Registry::new()
        .add("https://example.com/target", &target)
        .expect("resource URI is valid")
        .prepare()
        .expect("registry prepares");
    let document = json!({"$ref": "https://example.com/target"});
    let canonical = options()
        .with_draft(Draft::Draft7)
        .with_registry(&registry)
        .should_validate_formats(true)
        .canonicalize(&document)
        .expect("canonicalizes");

    assert_eq!(canonical.kind(), CanonicalKind::Raw);
}

// The suite pins the error variant; these pin what a caller reads off it.
#[test]
fn a_resolution_error_keeps_its_cause() {
    let error = canonicalize(&json!({"$ref": "#/$defs/%FF", "$defs": {"a": true}}))
        .expect_err("the pointer does not decode");

    assert!(error.to_string().contains("valid UTF-8"), "{error}");
    assert!(std::error::Error::source(&error).is_some());
}

#[test]
fn an_invalid_schema_type_error_has_no_cause() {
    let error = canonicalize(&json!([])).expect_err("an array is not a schema");

    assert!(std::error::Error::source(&error).is_none());
}

// The version-less meta-schema URI names whichever draft is current, so a document naming it
// models like one naming that draft outright.
#[test_case("http://json-schema.org/schema"; "http")]
fn the_version_less_meta_schema_uri_models(uri: &str) {
    let canonical = canonicalize(&json!({
        "$schema": uri,
        "type": "object",
        "properties": {"a": {"type": "string", "minLength": 2}}
    }))
    .expect("canonicalizes");
    assert_eq!(canonical.draft(), Draft::Draft202012);
    assert_eq!(
        canonical.to_json_schema(),
        json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "type": "object",
            "properties": {"a": {"type": "string", "minLength": 2}}
        })
    );
}

// The two objects of the `oneOf` share values the form cannot write, so the document keeps the
// pointer it would otherwise read as accepting everything.
#[test]
fn a_definition_naming_only_itself_has_no_known_satisfiability() {
    let schema = canonicalize(&json!({
        "oneOf": [
            {"$ref": "#/$defs/loop"},
            {"patternProperties": {"^a": {"type": "integer"}}},
            {"properties": {"a1": {"type": "number"}}, "additionalProperties": {"type": "string"}}
        ],
        "$defs": {"loop": {"$ref": "#/$defs/loop"}}
    }))
    .expect("canonicalizes");
    let target = schema.definition("#/$defs/loop").expect("one definition");
    assert_eq!(
        target.satisfiability(),
        Satisfiability::Unknown(UnknownSatisfiabilityReason::ExampleNotFound)
    );
}

// A target naming `#` keeps the document it was written in, so the pointer resolves to that
// document rather than to the target standing in for it.
#[test_case(
    &json!({
        "$ref": "#/$defs/A",
        "$defs": {"A": {"type": "object", "properties": {"child": {"$ref": "#"}}}}
    }),
    "#/$defs/A";
    "direct"
)]
fn definition_binds_a_target_naming_the_document_root(schema: &Value, uri: &str) {
    let canonical = canonicalize(schema).expect("canonicalizes");
    let target = canonical.definition(uri).expect("target");
    assert!(canonical.definitions().any(|(name, _)| name == uri));
    let document = target.definition("#").expect("document");
    assert_eq!(document.to_json_schema(), canonical.to_json_schema());
}

// The document takes a name of its own, so an entry already holding that name keeps it.
#[test]
fn emitting_a_target_names_the_document_around_a_taken_name() {
    let canonical = canonicalize(&json!({
        "type": "object",
        "properties": {"allOf": {"$ref": "#/$defs/schemaArray"}, "root": {"$ref": "#/$defs/root"}},
        "$defs": {
            "schemaArray": {"type": "array", "minItems": 1, "items": {"$ref": "#"}},
            "root": {"type": "string"}
        }
    }))
    .expect("canonicalizes");
    assert_eq!(
        canonical
            .definition("#/$defs/schemaArray")
            .expect("target")
            .to_json_schema(),
        json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "$defs": {
                "schemaArray": {"type": "array", "minItems": 1, "items": {"$ref": "#/$defs/root0"}},
                "root": {"type": "string"},
                "root0": {"type": "object", "properties": {
                    "allOf": {"$ref": "#/$defs/schemaArray"}, "root": {"$ref": "#/$defs/root"}
                }}
            },
            "type": "array",
            "minItems": 1,
            "items": {"$ref": "#/$defs/root0"}
        })
    );
}

// A key naming the document root is a pointer only where a schema sits; under `properties` it is a
// property name, and the schema it holds has pointers of its own.
#[test]
fn emitting_a_target_reaches_a_property_named_after_a_value_keyword() {
    let canonical = canonicalize(&json!({
        "type": "object",
        "properties": {"body": {"$ref": "#/$defs/body"}},
        "$defs": {"body": {"type": "object", "properties": {"const": {"$ref": "#"}}}}
    }))
    .expect("canonicalizes");
    assert_eq!(
        canonical
            .definition("#/$defs/body")
            .expect("target")
            .to_json_schema(),
        json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "$defs": {
                "body": {"type": "object", "properties": {"const": {"$ref": "#/$defs/root"}}},
                "root": {"type": "object", "properties": {"body": {"$ref": "#/$defs/body"}}}
            },
            "type": "object",
            "properties": {"const": {"$ref": "#/$defs/root"}}
        })
    );
}

// A `const` holds an instance, so a value written like a pointer stays the value it is.
#[test]
fn emitting_a_target_leaves_a_value_written_like_a_pointer() {
    let canonical = canonicalize(&json!({
        "type": "object",
        "properties": {"body": {"$ref": "#/$defs/body"}},
        "$defs": {"body": {"type": "object", "properties": {
            "kind": {"const": {"$ref": "#"}},
            "self": {"$ref": "#"}
        }}}
    }))
    .expect("canonicalizes");
    let emitted = canonical
        .definition("#/$defs/body")
        .expect("target")
        .to_json_schema();
    assert_eq!(
        emitted["properties"]["kind"],
        json!({"const": {"$ref": "#"}})
    );
    assert_eq!(
        emitted["properties"]["self"],
        json!({"$ref": "#/$defs/root"})
    );
}

// Same `Reference` root, different targets: unequal handles the hash no longer separates.
#[test]
fn hash_ignores_the_definition_map() {
    fn digest(schema: &jsonschema::canonical::CanonicalSchema) -> u64 {
        let mut hasher = DefaultHasher::new();
        schema.hash(&mut hasher);
        hasher.finish()
    }

    let string_target = canonicalize(&json!({
        "$id": "https://example.com/s",
        "$defs": {"A": {"type": "string"}},
        "$ref": "#/$defs/A"
    }))
    .expect("canonicalizes");
    let integer_target = canonicalize(&json!({
        "$id": "https://example.com/s",
        "$defs": {"A": {"type": "integer"}},
        "$ref": "#/$defs/A"
    }))
    .expect("canonicalizes");

    assert_ne!(string_target, integer_target);
    assert_eq!(digest(&string_target), digest(&integer_target));
}

// Both targets accept every value once read, which only the intersection reads.
#[test]
fn intersect_drops_an_entry_a_matching_pattern_leaves_accepting_everything() {
    let draft4 = || options().with_draft(Draft::Draft4);
    let left = draft4()
        .canonicalize(&json!({
            "$defs": {"raw": {"anyOf": [{}], "unevaluatedProperties": false}},
            "type": "object",
            "properties": {"a": {"$ref": "#/$defs/raw"}}
        }))
        .expect("canonicalizes");
    let right = draft4()
        .canonicalize(&json!({
            "$defs": {"any": {"if": {"required": ["k"]}, "then": {}, "else": {"maxLength": 1}}},
            "type": "object",
            "patternProperties": {"^a": {"$ref": "#/$defs/any"}}
        }))
        .expect("canonicalizes");
    assert_eq!(
        left.intersect(&right).expect("intersects").to_json_schema(),
        json!({
            "$schema": "http://json-schema.org/draft-04/schema#",
            "$defs": {"any": {}},
            "type": "object",
            "patternProperties": {"^a": {"$ref": "#/$defs/any"}}
        })
    );
}

// A pattern the canonical form does not support keeps the whole document raw.
fn unsupported() -> Value {
    json!({"dependencies": {}, "unevaluatedProperties": false})
}

#[test]
fn intersect_rejects_a_raw_root() {
    let raw = canonicalize(&unsupported()).expect("canonicalizes");
    let modeled = canonicalize(&json!({"type": "string"})).expect("canonicalizes");
    let error = raw.intersect(&modeled).expect_err("the left side is raw");
    assert!(matches!(error, CanonicalizationError::UnsupportedOperand));
    assert_eq!(
        error.to_string(),
        "operand is not supported in canonical form"
    );
    assert!(matches!(
        modeled.intersect(&raw),
        Err(CanonicalizationError::UnsupportedOperand)
    ));
}

// A result keeps the targets it still names and no others, whether or not the operands shared a
// document: `definitions()` describes the same schema `to_json_schema()` emits.
#[test]
fn a_result_keeps_exactly_the_targets_it_still_names() {
    let root = canonicalize(&json!({
        "type": "object",
        "$defs": {"A": {"type": "string"}, "B": {"minLength": 2}},
        "properties": {"a": {"$ref": "#/$defs/A"}, "b": {"$ref": "#/$defs/B"}}
    }))
    .expect("canonicalizes");
    let CanonicalView::Object(view) = root.view() else {
        panic!("expected an Object view");
    };
    let left = view.properties.get("a").expect("property a").clone();
    let right = view.properties.get("b").expect("property b").clone();

    // Both pointers are read through and the intersection merges into one leaf, naming neither.
    let merged = left.intersect(&right).expect("intersects");
    assert_eq!(merged.definitions().len(), 0);
    assert_eq!(merged.definition("#/$defs/A"), None);
    let emitted = merged.to_json_schema();
    assert!(emitted.get("$defs").is_none(), "emitted {emitted}");
    validator_for(&emitted).expect("the result resolves its own pointers");
}

// A `$ref` under `propertyNames` keeps the document's own merge from reading `#/$defs/r`; the
// intersection reads it,
// proves the `null` alternative covered by the first branch, and rebuilding the narrowed branch
// distributes over the union `r` holds.
#[test]
fn intersect_flattens_a_narrowed_branch_that_distributes_over_a_reference() {
    let left = canonicalize(&json!({
        "anyOf": [
            {"type": "object", "properties": {"a": {"type": "null"}}},
            {"allOf": [
                {"type": "object", "properties": {"a": {"anyOf": [{"type": "integer"}, {"$ref": "#/$defs/null"}]}}},
                {"$ref": "#/$defs/r"}
            ]},
            {"$ref": "#/$defs/names"}
        ],
        "$defs": {
            "names": {"type": "array", "items": {"propertyNames": {"$ref": "#/$defs/short"}}},
            "short": {"maxLength": 1},
            "null": {"type": "null"},
            "r": {"anyOf": [{"type": "object", "required": ["p"]}, {"type": "object", "required": ["q"]}]}
        }
    }))
    .expect("canonicalizes");
    let right = canonicalize(&json!({"type": "object"})).expect("canonicalizes");
    assert_eq!(
        left.intersect(&right).expect("intersects").to_json_schema(),
        json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "anyOf": [
                {"type": "object", "properties": {"a": {"type": "null"}}},
                {"type": "object", "properties": {"a": {"type": ["null", "integer"]}}, "required": ["p"]},
                {"type": "object", "properties": {"a": {"type": ["null", "integer"]}}, "required": ["q"]}
            ]
        })
    );
}

const PAYLOAD_TAGS: usize = 15;

fn payload_definitions() -> Value {
    let mut definitions = json!({});
    for tag in 0..PAYLOAD_TAGS {
        definitions[format!("Payload{tag}")] =
            json!({"type": "string", "pattern": format!("^a{{{}}}b+$", tag + 1)});
    }
    definitions
}

fn settings_chosen_by_kind(kinds: usize) -> Value {
    let conditionals: Vec<Value> = (0..kinds)
        .map(|index| {
            json!({
                "if": {"properties": {"kind": {"const": format!("kind{index}")}}},
                "then": {"properties": {"settings": {
                    "type": "object",
                    "properties": {format!("option{index}"): {"type": "string"}}
                }}}
            })
        })
        .collect();
    json!({
        "type": "object",
        "required": ["kind"],
        "additionalProperties": false,
        "properties": {"kind": {"type": "string"}, "settings": {"type": "object"}},
        "allOf": conditionals
    })
}

#[test_case(64; "sixty four kinds")]
#[test_case(125; "one hundred and twenty five kinds")]
#[test_case(200; "two hundred kinds")]
#[test_case(225; "two hundred and twenty five kinds")]
#[test_case(255; "two hundred and fifty five kinds")]
fn many_conditionals_on_one_key_are_modeled(kinds: usize) {
    let document = settings_chosen_by_kind(kinds);
    let canonical = canonicalize(&document).expect("canonicalizes");
    assert_ne!(canonical.kind(), CanonicalKind::Raw);
    let original = validator_for(&document).expect("compiles");
    let reduced = validator_for(&canonical.to_json_schema()).expect("the canonical form compiles");

    for instance in [
        json!({"kind": "kind3", "settings": {"option3": "a"}}),
        json!({"kind": "kind3", "settings": {"option3": 1}}),
        json!({"kind": "kind3", "settings": {"option4": 1}}),
        json!({"kind": "other", "settings": {"option3": 1}}),
        json!({"kind": "kind3"}),
        json!({"settings": {}}),
        json!({"kind": "kind3", "more": 1}),
        json!(1),
    ] {
        assert_eq!(
            reduced.is_valid(&instance),
            original.is_valid(&instance),
            "{instance}"
        );
    }
}

// Minimizing a union this wide costs more than one union may spend, so its branches are written
// as they came: none takes on a sibling's kinds.
#[test]
fn a_union_too_wide_to_minimize_keeps_its_branches() {
    const KINDS: usize = 125;
    let form = canonicalize(&settings_chosen_by_kind(KINDS))
        .expect("canonicalizes")
        .to_json_schema();

    let objects: Vec<&Value> = form["anyOf"]
        .as_array()
        .expect("a choice between kinds")
        .iter()
        .filter(|branch| branch["type"] == "object")
        .collect();
    assert_eq!(objects.len(), KINDS + 1);
    assert!(objects
        .iter()
        .all(|branch| branch["properties"]["kind"].get("anyOf").is_none()));
}

fn tagged_envelope_with_conditionals(condition: fn(&str) -> Value) -> Value {
    let tags: Vec<String> = (0..PAYLOAD_TAGS).map(|tag| format!("tag{tag}")).collect();
    let conditionals: Vec<Value> = tags
        .iter()
        .enumerate()
        .map(|(index, tag)| {
            json!({
                "if": condition(tag),
                "then": {"properties": {"v": {"$ref": format!("#/$defs/Payload{index}")}}}
            })
        })
        .collect();
    json!({
        "type": "object",
        "required": ["t", "v"],
        "additionalProperties": false,
        "properties": {"t": {"enum": tags}, "v": {}},
        "allOf": conditionals,
        "$defs": payload_definitions()
    })
}

fn tagged_envelope_with_alternatives() -> Value {
    let alternatives: Vec<Value> = (0..PAYLOAD_TAGS)
        .map(|tag| {
            json!({
                "type": "object",
                "required": ["t", "v"],
                "additionalProperties": false,
                "properties": {
                    "t": {"const": format!("tag{tag}")},
                    "v": {"$ref": format!("#/$defs/Payload{tag}")}
                }
            })
        })
        .collect();
    json!({"anyOf": alternatives, "$defs": payload_definitions()})
}

fn under_a_property(mut envelope: Value) -> Value {
    let definitions = envelope
        .as_object_mut()
        .expect("object")
        .remove("$defs")
        .expect("definitions");
    json!({"type": "object", "properties": {"envelope": envelope}, "$defs": definitions})
}

// One `if`/`then` per tag is one alternative per tag: both written forms reduce to one form.
#[test_case(|tag| json!({"required": ["t"], "properties": {"t": {"const": tag}}}), |envelope| envelope; "conditions requiring the tag")]
#[test_case(|tag| json!({"properties": {"t": {"const": tag}}}), under_a_property; "conditions on the tag alone under a property")]
fn conditionals_on_one_tag_reduce_to_one_alternative_per_tag(
    condition: fn(&str) -> Value,
    placed: fn(Value) -> Value,
) {
    let conditionals =
        canonicalize(&placed(tagged_envelope_with_conditionals(condition))).expect("canonicalizes");
    let alternatives =
        canonicalize(&placed(tagged_envelope_with_alternatives())).expect("canonicalizes");
    assert_ne!(conditionals.kind(), CanonicalKind::Raw);
    assert_eq!(conditionals.to_json_schema(), alternatives.to_json_schema());
}

// The proofs that a sibling covers each `null` alternative spend the difference's intersection
// allowance partway through; the branch is still narrowed, and rebuilding it gets `true` back.
#[test]
fn covers_refutes_where_narrowing_a_branch_spends_the_allowance() {
    let mut definitions = json!({
        "r": {"anyOf": [{"type": "object", "required": ["p"]}, {"type": "object", "required": ["q"]}]}
    });
    let mut alternatives = vec![json!({"type": "integer"})];
    for index in 0..64 {
        definitions[format!("null{index}")] = json!({"type": "null"});
        alternatives.push(json!({"$ref": format!("#/$defs/null{index}")}));
    }
    let mut branches = vec![
        json!({"type": "object", "properties": {"a": {"anyOf": alternatives}}}),
        json!({"$ref": "#/$defs/r"}),
    ];
    for index in 0..64 {
        definitions[format!("cycle{index}")] = json!({
            "type": "object",
            "properties": {"next": {"$ref": format!("#/$defs/cycle{index}")}}
        });
        branches.push(json!({"$ref": format!("#/$defs/cycle{index}")}));
    }
    let wide = canonicalize(&json!({
        "anyOf": [
            {"type": "object", "properties": {"a": {"type": "null"}}},
            {"allOf": branches}
        ],
        "$defs": definitions
    }))
    .expect("canonicalizes");
    let narrow =
        canonicalize(&json!({"type": "object", "required": ["zzz"]})).expect("canonicalizes");
    assert_eq!(narrow.covers(&wide).expect("covers"), Containment::No);
}

#[test]
fn intersect_rejects_operands_from_different_drafts() {
    let draft7 = options()
        .with_draft(Draft::Draft7)
        .canonicalize(&json!({"type": "string"}))
        .expect("canonicalizes");
    let latest = canonicalize(&json!({"type": "string"})).expect("canonicalizes");
    let error = draft7.intersect(&latest).expect_err("the drafts differ");
    assert!(matches!(
        error,
        CanonicalizationError::IncompatibleOperands(OperandMismatch::Drafts {
            left: Draft::Draft7,
            right: Draft::Draft202012
        })
    ));
    assert_eq!(
        error.to_string(),
        "operands canonicalized under Draft7 and Draft202012"
    );
}

// 2020-12 annotates formats by default, so asserting them is the deliberate mismatch.
#[test]
fn intersect_rejects_operands_with_different_format_assertion_policy() {
    let asserting = options()
        .should_validate_formats(true)
        .canonicalize(&json!({"type": "string"}))
        .expect("canonicalizes");
    let annotating = canonicalize(&json!({"type": "string"})).expect("canonicalizes");
    let error = asserting
        .intersect(&annotating)
        .expect_err("the format policies differ");
    assert!(matches!(
        error,
        CanonicalizationError::IncompatibleOperands(OperandMismatch::FormatAssertions)
    ));
    assert_eq!(
        error.to_string(),
        "operands disagree on whether `format` asserts"
    );
}

#[test]
fn intersect_rejects_operands_that_disagree_on_ignoring_unknown_formats() {
    let ignoring = options()
        .should_ignore_unknown_formats(true)
        .canonicalize(&json!({"type": "string"}))
        .expect("canonicalizes");
    let keeping = canonicalize(&json!({"type": "string"})).expect("canonicalizes");
    let error = ignoring
        .intersect(&keeping)
        .expect_err("the readings of unknown formats differ");
    assert!(matches!(
        error,
        CanonicalizationError::IncompatibleOperands(OperandMismatch::UnknownFormats)
    ));
}

#[test_case(options().with_custom_format("date"); "another custom format")]
fn intersect_rejects_operands_with_different_custom_formats(other: CanonicalizeOptions<'static>) {
    let schema = json!({"type": "string"});
    let custom = options()
        .with_custom_format("iri")
        .canonicalize(&schema)
        .expect("canonicalizes");
    let other = other.canonicalize(&schema).expect("canonicalizes");
    assert_ne!(custom, other);
    let error = custom
        .intersect(&other)
        .expect_err("the custom formats differ");
    assert!(matches!(
        error,
        CanonicalizationError::IncompatibleOperands(OperandMismatch::CustomFormats)
    ));
    assert_eq!(error.to_string(), "operands have different custom formats");
}

// `regex` is the deliberate mismatch against the default `fancy-regex` engine.
#[test]
fn intersect_rejects_operands_with_different_pattern_engines() {
    let regex_engine = options()
        .with_pattern_options(PatternOptions::regex())
        .canonicalize(&json!({"type": "string"}))
        .expect("canonicalizes");
    let fancy_engine = canonicalize(&json!({"type": "string"})).expect("canonicalizes");
    let error = regex_engine
        .intersect(&fancy_engine)
        .expect_err("the pattern engines differ");
    assert!(matches!(
        error,
        CanonicalizationError::IncompatibleOperands(OperandMismatch::PatternEngine)
    ));
    assert_eq!(
        error.to_string(),
        "operands canonicalized with different pattern engines"
    );
}

// An intersection the form could only approximate stays approximated wherever it is read again, so
// a check that discards it cannot leave the run believing the pair was exact.
#[test]
fn an_approximated_intersection_read_twice_keeps_the_document_unsupported() {
    let schema = json!({
        "anyOf": [
            {
                "type": "object",
                "patternProperties": {"^b": {"type": "number"}},
                "additionalProperties": {"type": "integer"}
            },
            {
                "type": "object",
                "patternProperties": {"^a": {"type": "string"}, "^b": {"type": "integer"}},
                "additionalProperties": {"type": "integer"}
            }
        ]
    });
    assert_validation_parity(
        &schema,
        &[
            json!({"a": "s"}),
            json!({"a": "s", "b": 1}),
            json!({"b": 1}),
            json!({"b": 1.5}),
            json!({}),
        ],
    );
}

// Renaming rebuilds the nodes that hold the renamed pointer, and a choice orders its branches by
// their bodies - a fresh name reorders them. Left unsorted the result no longer reads back as
// itself.
#[test]
fn a_renamed_choice_keeps_its_branches_sorted() {
    let document = |body: Value| {
        json!({
            "$defs": {"a": body, "a-1": {"type": "object", "required": ["y"]}},
            "type": "object",
            "properties": {"c": {"oneOf": [{"$ref": "#/$defs/a"}, {"$ref": "#/$defs/a-1"}]}}
        })
    };
    let left = canonicalize(&document(json!({"type": "object", "required": ["x"]})))
        .expect("canonicalizes");
    let right = canonicalize(&document(json!({"type": "object", "required": ["zzz"]})))
        .expect("canonicalizes");
    for (name, result) in [
        ("union", left.union(&right)),
        ("intersect", left.intersect(&right)),
    ] {
        let Ok(result) = result else { continue };
        let emitted = result.to_json_schema();
        assert_eq!(
            canonicalize(&emitted).expect("re-canonicalizes"),
            result,
            "{name} does not read back as itself: {emitted}"
        );
    }
}

// A `$defs` entry under a nested `$id` is keyed by a minted URI rather than by a `#/$defs/` name,
// and is private to the document all the same: two versions of it rename apart like any other.
#[test]
fn a_definition_under_a_nested_id_is_private_to_its_document() {
    let document = |body: Value| {
        json!({
            "$id": "https://example.com/root",
            "$defs": {"sub": {
                "$id": "https://example.com/sub",
                "$defs": {"User": body},
                "$ref": "#/$defs/User"
            }},
            "$ref": "#/$defs/sub"
        })
    };
    let old = canonicalize(&document(json!({"type": "object"}))).expect("canonicalizes");
    let new = canonicalize(&document(json!({"type": "object", "minProperties": 1})))
        .expect("canonicalizes");
    // The empty object is what the edit took away.
    assert_eq!(
        old.subtract(&new).expect("subtracts").to_json_schema(),
        latest(json!({"const": {}}).as_object().expect("an object").clone())
    );
}

// `schema` with the keywords of `extra` added, replacing any it already holds.
fn with_keywords(mut schema: Value, extra: &Value) -> Value {
    schema
        .as_object_mut()
        .expect("an object")
        .extend(extra.as_object().expect("an object").clone());
    schema
}

fn definition_reading_the_document_root(restriction: &Value) -> Value {
    let node = with_keywords(
        json!({"type": "object", "properties": {"parent": {"$ref": "#"}}}),
        restriction,
    );
    json!({
        "type": "object",
        "properties": {"child": {"$ref": "#/$defs/Node"}},
        "$defs": {"Node": node}
    })
}

fn canonical_draft4(schema: &Value) -> CanonicalSchema {
    options()
        .with_draft(Draft::Draft4)
        .canonicalize(schema)
        .expect("canonicalizes")
}

// The document root is the target of its own `#`. Reading itself back through `not` on the same
// value, it accepts other values than a copy of its body does, so it takes part in a combination as
// that target.
#[test_case(&json!({"not": {"$ref": "#"}}), |root, other| other.subtract(root), |root, other| other && !root; "difference from the root")]
#[test_case(
    &json!({"not": {"$ref": "#/definitions/x"}, "definitions": {"x": {"anyOf": [{"$ref": "#"}, {"type": "null"}]}}}),
    CanonicalSchema::union,
    |root, other| root || other;
    "union through a definition"
)]
fn a_root_reading_itself_through_a_negation_combines_as_its_own_target(
    root: &Value,
    combine: fn(
        &CanonicalSchema,
        &CanonicalSchema,
    ) -> Result<CanonicalSchema, CanonicalizationError>,
    accepts: fn(bool, bool) -> bool,
) {
    let other = json!({"type": "integer"});
    let build = |schema: &Value| {
        jsonschema::options()
            .with_draft(Draft::Draft4)
            .build(schema)
            .expect("builds")
    };
    let combined = combine(&canonical_draft4(root), &canonical_draft4(&other))
        .expect("combines")
        .to_json_schema();
    let (root_validator, other_validator, combined_validator) =
        (build(root), build(&other), build(&combined));
    for instance in [json!(null), json!(1), json!("a")] {
        assert_eq!(
            combined_validator.is_valid(&instance),
            accepts(
                root_validator.is_valid(&instance),
                other_validator.is_valid(&instance)
            ),
            "disagrees on {instance}\n  combined = {combined}"
        );
    }
}

// Without a cycle on one value through `not` or `oneOf`, a copy of the root's body accepts what
// the root does, so a combination holds that copy.
#[test_case(
    &json!({"allOf": [{"$ref": "#"}, {"type": "integer"}]}),
    &json!({"type": "string"}),
    &json!({
        "$schema": "http://json-schema.org/draft-04/schema#",
        "anyOf": [
            {"type": "string"},
            {"allOf": [{"type": "integer"}, {"$ref": "#/definitions/root"}]}
        ],
        "definitions": {"root": {"allOf": [{"type": "integer"}, {"$ref": "#/definitions/root"}]}}
    });
    "in place without a negation"
)]
fn a_root_reading_itself_without_an_inverting_cycle_unites_as_its_body(
    root: &Value,
    other: &Value,
    expected: &Value,
) {
    let union = canonical_draft4(root)
        .union(&canonical_draft4(other))
        .expect("unites");
    assert_eq!(&union.to_json_schema(), expected);
}

// The difference is written exactly as the root's own body, yet reads `#` as a copy of that body
// does, and a copy accepts other values than the root. A handle holding the root's node is the
// root, so the difference is declined rather than handed back as the root.
#[test_case(
    &json!({"not": {"anyOf": [{"$ref": "#"}, {"type": "null"}]}}),
    &json!({"not": {"type": "null"}});
    "under not over anyOf"
)]
fn a_difference_written_as_a_root_reading_itself_through_a_negation_declines(
    root: &Value,
    other: &Value,
) {
    assert!(matches!(
        canonical_draft4(other).subtract(&canonical_draft4(root)),
        Err(CanonicalizationError::UnsupportedResult)
    ));
}

// Taking part as its own target, the root still comes back whole from an operation that leaves it
// as it was.
#[test_case(&json!(false), CanonicalSchema::union; "union with nothing")]
fn a_root_reading_itself_through_a_negation_comes_back_as_itself(
    other: &Value,
    combine: fn(
        &CanonicalSchema,
        &CanonicalSchema,
    ) -> Result<CanonicalSchema, CanonicalizationError>,
) {
    let root = canonical_draft4(&json!({"not": {"$ref": "#"}}));
    assert_eq!(
        combine(&root, &canonical_draft4(other))
            .expect("combines")
            .to_json_schema(),
        root.to_json_schema()
    );
}

// A schema wide at every level multiplies width by depth, so the walk that looks for an example
// value has to give up rather than build the number of values the keywords ask for.
#[test]
fn a_deep_and_wide_schema_gives_up_rather_than_building_every_example() {
    let mut schema = json!({"type": "string"});
    for _ in 0..6 {
        schema = json!({"type": "array", "minItems": 64, "uniqueItems": true, "items": schema});
    }
    assert_eq!(
        canonicalize(&schema)
            .expect("canonicalizes")
            .satisfiability(),
        Satisfiability::Unknown(UnknownSatisfiabilityReason::ExampleNotFound)
    );
}

// A choice between pointers naming targets that are not disjoint stays a choice: weighing the
// bodies would cost as much as canonicalizing them. A key renamed elsewhere in the document leaves
// its branches as they were, and the walk hands the node back untouched.
#[test]
fn intersect_renames_around_a_choice_it_leaves_alone() {
    // Held by a property entry, where a pointer stands rather than merging into the node.
    let document = |bound: Value| {
        json!({
            "$defs": {
                "K": bound,
                "P": {"type": "string"},
                "T": {"type": "string", "minLength": 1}
            },
            "type": "object",
            "properties": {
                "k": {"$ref": "#/$defs/K"},
                "choice": {"oneOf": [{"$ref": "#/$defs/P"}, {"$ref": "#/$defs/T"}]}
            }
        })
    };
    let left =
        canonicalize(&document(json!({"type": "integer", "minimum": 0}))).expect("canonicalizes");
    let right =
        canonicalize(&document(json!({"type": "integer", "minimum": 1}))).expect("canonicalizes");
    let intersection = left.intersect(&right).expect("intersects");
    let emitted = intersection.to_json_schema();
    // The disagreeing key is renamed apart; the choice keeps the two names it was written with.
    assert!(intersection.definition("#/$defs/K-2").is_some());
    assert_eq!(
        emitted["properties"]["choice"],
        json!({"oneOf": [{"$ref": "#/$defs/P"}, {"$ref": "#/$defs/T"}]})
    );
    // Exactly one branch may match, so only the empty string is left for `choice`.
    let validator = validator_for(&emitted).expect("builds");
    assert!(validator.is_valid(&json!({"k": 1, "choice": ""})));
    for rejected in [
        json!({"k": 0, "choice": ""}),
        json!({"k": 1, "choice": "a"}),
        json!({"k": "x", "choice": ""}),
    ] {
        assert!(!validator.is_valid(&rejected), "accepted {rejected}");
    }
}

fn nested_under_required_properties(leaf: Value, depth: usize) -> Value {
    (0..depth).fold(
        leaf,
        |child, _| json!({"type": "object", "properties": {"child": child}, "required": ["child"]}),
    )
}

fn multiple_of_three() -> Value {
    json!({"type": "integer", "multipleOf": 3})
}

// No number lies between `1` and the next one a float can hold.
fn between_adjacent_floats() -> Value {
    json!({"type": "number", "exclusiveMinimum": 1, "exclusiveMaximum": 1.000_000_000_000_000_2})
}

#[test_case(8, &json!({"type": "object", "required": ["a"], "patternProperties": {"^a": between_adjacent_floats()}}), Satisfiability::Unknown(UnknownSatisfiabilityReason::ExampleNotFound); "a required key a pattern describes")]
#[test_case(8, &json!({"type": "object", "required": ["a"], "properties": {"a": multiple_of_three()}, "additionalProperties": between_adjacent_floats(), "minProperties": 2}), Satisfiability::Unknown(UnknownSatisfiabilityReason::ExampleNotFound); "more keys asked for than required")]
#[test_case(8, &json!({"type": "object", "required": ["a"], "properties": {"a": multiple_of_three()}, "not": {"additionalProperties": {"type": "integer"}}}), Satisfiability::Yes; "a rule a key beyond the required ones breaks")]
#[test_case(69, &multiple_of_three(), Satisfiability::Yes; "a leaf within the depth")]
#[test_case(70, &multiple_of_three(), Satisfiability::Unknown(UnknownSatisfiabilityReason::ExampleNotFound); "a leaf past the depth")]
fn satisfiability_under_nested_required_properties(
    depth: usize,
    schema: &Value,
    expected: Satisfiability,
) {
    let nested = canonicalize(&nested_under_required_properties(schema.clone(), depth))
        .expect("canonicalizes");
    assert_eq!(nested.satisfiability(), expected);
}

fn recursive_node(restriction: &Value) -> Value {
    let node = with_keywords(
        json!({"type": "object", "properties": {"child": {"$ref": "#/$defs/Node"}}}),
        restriction,
    );
    json!({"$defs": {"Node": node}, "$ref": "#/$defs/Node"})
}

#[test_case(&json!({"allOf": [{"type": "object", "properties": {"span": false}}, {"$ref": "#/$defs/Node"}]}); "beside another restriction")]
fn satisfiability_reads_a_value_against_a_recursive_definition(schema: &Value) {
    let mut document = recursive_node(&json!({}));
    document.as_object_mut().expect("an object").remove("$ref");
    let canonical = canonicalize(&with_keywords(document, schema)).expect("canonicalizes");
    assert_eq!(canonical.satisfiability(), Satisfiability::Yes);
}

// Both definitions of a level point at both of the next one, so the paths from the first level to
// the last double per level while the targets a value reaches stay two per level.
#[test]
fn satisfiability_reads_a_value_against_definitions_every_level_shares() {
    let mut definitions = Map::new();
    for level in 0..20 {
        let next = level + 1;
        let both = json!({"allOf": [
            {"$ref": format!("#/$defs/left{next}")},
            {"$ref": format!("#/$defs/right{next}")}
        ]});
        definitions.insert(format!("left{level}"), both.clone());
        definitions.insert(format!("right{level}"), both);
    }
    definitions.insert(
        "left20".to_string(),
        json!({"properties": {"child": {"$ref": "#/$defs/left20"}}}),
    );
    definitions.insert(
        "right20".to_string(),
        json!({"properties": {"other": {"type": ["string", "null"]}}}),
    );
    let canonical = canonicalize(
        &json!({"$defs": definitions, "$ref": "#/$defs/left0", "required": ["child"]}),
    )
    .expect("canonicalizes");
    assert_eq!(canonical.satisfiability(), Satisfiability::Yes);
}

fn any_of_objects_requiring_one_key_each(alternatives: usize, prefix: &str) -> Value {
    let alternatives: Vec<Value> = (0..alternatives)
        .map(|index| {
            let key = format!("{prefix}{index}");
            json!({"type": "object", "required": [key]})
        })
        .collect();
    json!({"anyOf": alternatives})
}

fn expression_tree(choice: &str, required: &[&str]) -> Value {
    json!({
        "$ref": "#/$defs/Root",
        "$defs": {
            "Root": {
                "type": "object",
                "properties": {"expr": {"$ref": "#/$defs/Node"}, "span": {"type": "integer"}},
                "required": required
            },
            "Node": {choice: [
                {"type": "object", "properties": {"type": {"const": "leaf"}}, "required": ["type"]},
                {
                    "type": "object",
                    "properties": {"type": {"const": "branch"}, "operand": {"$ref": "#/$defs/Root"}},
                    "required": ["type", "operand"]
                }
            ]}
        }
    })
}

fn expression_tree_of_many_kinds(kinds: usize, required: &[&str], span: &Value) -> Value {
    let alternatives: Vec<Value> = (0..kinds)
        .map(|kind| {
            json!({
                "type": "object",
                "additionalProperties": false,
                "properties": {
                    "type": {"const": format!("kind{kind}")},
                    "operands": {"type": "array", "items": {"$ref": "#/$defs/Root"}}
                },
                "required": ["type"]
            })
        })
        .collect();
    json!({
        "$ref": "#/$defs/Root",
        "$defs": {
            "Root": {
                "type": "object",
                "properties": {"expr": {"$ref": "#/$defs/Node"}, "span": span},
                "required": required
            },
            "Node": {"oneOf": alternatives}
        }
    })
}

fn choice_between_two_kinds(first_value: &Value, second_value: &Value) -> Value {
    let kind = |name: &str, value: &Value| {
        json!({
            "type": "object",
            "properties": {
                "type": {"const": name},
                "value": value,
                "operands": {"type": "array", "items": {"$ref": "#/$defs/Root"}}
            },
            "required": ["type", "value"]
        })
    };
    json!({
        "$ref": "#/$defs/Root",
        "$defs": {
            "Root": {
                "type": "object",
                "properties": {"expr": {"$ref": "#/$defs/Node"}},
                "required": ["expr"]
            },
            "Node": {"oneOf": [kind("a", first_value), kind("b", second_value)]}
        }
    })
}

// A closed `message` object reached through two arrays, beside a definition with many typed
// properties that no edit touches.
fn report_beside_a_wide_definition(message_properties: &Value) -> Value {
    let kinds = [
        json!({"type": "string"}),
        json!({"type": "object"}),
        json!({"type": "array", "uniqueItems": true}),
        json!({"type": "boolean"}),
        json!({"uniqueItems": true}),
    ];
    let wide: Map<String, Value> = (0..48)
        .map(|index| (format!("p{index}"), kinds[index % kinds.len()].clone()))
        .collect();
    json!({
        "type": "object",
        "properties": {"runs": {"type": "array", "items": {"$ref": "#/$defs/run"}}},
        "$defs": {
            "run": {
                "type": "object",
                "properties": {
                    "results": {"type": "array", "items": {"$ref": "#/$defs/result"}},
                    "translations": {"type": "array", "items": {"$ref": "#/$defs/tool"}}
                }
            },
            "result": {"type": "object", "properties": {"message": {"$ref": "#/$defs/message"}}},
            "message": {
                "type": "object",
                "additionalProperties": false,
                "properties": message_properties
            },
            "tool": {"type": "object", "properties": wide, "required": ["name"]}
        }
    })
}

#[test_case(
    &json!({"type": "array", "uniqueItems": true, "contains": {"type": "integer"}, "minContains": 3, "items": {"enum": [1, 2, "a"]}}),
    &json!({"type": "array", "uniqueItems": true, "contains": {"type": "integer"}, "minContains": 3, "items": {"enum": [1, 2, "b"]}}),
    UnknownContainmentReason::DifferenceNotExpressible;
    "a contains requirement to negate"
)]
#[test_case(
    &json!({"type": "object", "maxProperties": 3, "required": ["choice"], "properties": {"size": {"type": "integer"}, "choice": undecided_choice()}}),
    &json!({"type": "object", "required": ["choice"], "properties": {"size": {"type": "integer"}, "choice": undecided_choice()}}),
    UnknownContainmentReason::DifferenceTooLarge;
    "a size limit next to a choice whose exclusion outgrows the allowance"
)]
#[test_case(
    &expression_tree_of_many_kinds(128, &["expr"], &json!({"type": "string", "pattern": "^(?=\\d)(\\d+(?:\\.\\d+)?)(ms|s|m)?$"})),
    &expression_tree_of_many_kinds(128, &["expr"], &json!({"type": "string", "pattern": "^(?=\\d)(\\d+)(s|m)$"})),
    UnknownContainmentReason::TooManyRecursiveReferences;
    "a recursive choice between more kinds than a proof may compare"
)]
#[test_case(
    &any_of_objects_requiring_one_key_each(1001, "first"),
    &any_of_objects_requiring_one_key_each(1001, "second"),
    UnknownContainmentReason::TooManyCombinations;
    "two choices with more pairs of alternatives than a comparison may intersect"
)]
// The receiver accepts every value the argument accepts in each of these, so no restriction taken from
// it may give `No`.
#[test_case(
    &json!({"type": "object", "required": ["k"], "not": {"$ref": "#/$defs/narrow"}, "$defs": {"narrow": {"type": "object", "properties": {"next": {"$ref": "#/$defs/narrow"}, "leaf": {"type": "string", "maxLength": 3}}}}}),
    &json!({"type": "object", "required": ["k"], "not": {"$ref": "#/$defs/wide"}, "$defs": {"wide": {"type": "object", "properties": {"next": {"$ref": "#/$defs/wide"}, "leaf": {"type": "string"}}}}}),
    UnknownContainmentReason::CounterexampleNotFound;
    "a negated recursive reference beside a required key"
)]
// The match of the pattern against the value takes more steps than the pattern engine allows.
#[test_case(
    &json!({"type": "string", "pattern": "^(a|aa)+\\1$"}),
    &json!({"const": format!("{}!", "a".repeat(40))}),
    UnknownContainmentReason::InexactKeywordCombination;
    "a pattern match that does not finish"
)]
// The key matches the pattern's second alternative, and trying the first takes more steps than the
// pattern engine allows.
#[test_case(
    &json!({"type": "array", "maxItems": 0}),
    &json!({
        "type": "array",
        "items": {"const": {format!("{}!c", "a".repeat(40)): 1}},
        "contains": {"$ref": "#/$defs/counted"},
        "$defs": {"counted": {
            "type": "object",
            "patternProperties": {"^(?:(a|aa)+\\1!b|a)": {"type": "integer"}},
            "additionalProperties": {"type": "string"}
        }}
    }),
    UnknownContainmentReason::CounterexampleNotFound;
    "a pointer under contains read against the items through a pattern match that does not finish"
)]
// No `f64` lies between the bounds `named` sets, so the search holds no value of that branch.
#[test_case(
    &json!({"oneOf": [{"$ref": "#/$defs/list"}, {"$ref": "#/$defs/named"}], "$defs": {"list": {"type": "array"}, "named": {"type": "array", "contains": between_adjacent_floats()}}}),
    &json!({"oneOf": [{"$ref": "#/$defs/list"}, {"$ref": "#/$defs/named"}], "$defs": {"list": {"type": "array", "items": {"type": "integer"}}, "named": {"type": "array", "contains": between_adjacent_floats()}}}),
    UnknownContainmentReason::CounterexampleNotFound;
    "array branches of a oneOf beside a branch no value is found for"
)]
fn covers_says_why_it_is_undecided(
    receiver: &Value,
    argument: &Value,
    expected: UnknownContainmentReason,
) {
    let receiver = canonicalize(receiver).expect("canonicalizes");
    let argument = canonicalize(argument).expect("canonicalizes");
    assert_eq!(
        receiver.covers(&argument).expect("compares"),
        Containment::Unknown(expected)
    );
}

// Whether `a` has a format nothing here knows is not decided, so neither is whether it can be a key.
#[test]
fn satisfiability_leaves_required_keys_to_key_names_it_cannot_check() {
    let schema = json!({
        "type": "object",
        "required": ["a"],
        "properties": {"a": multiple_of_three()},
        "propertyNames": {"format": "only-ok"}
    });
    let nested = options()
        .should_validate_formats(true)
        .canonicalize(&nested_under_required_properties(schema, 8))
        .expect("canonicalizes");
    assert_eq!(
        nested.satisfiability(),
        Satisfiability::Unknown(UnknownSatisfiabilityReason::ExampleNotFound)
    );
}

#[test_case(10, Satisfiability::Yes; "within the allowance")]
#[test_case(16, Satisfiability::Unknown(UnknownSatisfiabilityReason::ExampleSearchTooLarge); "past the allowance")]
fn satisfiability_reads_a_definition_once_per_required_key(
    levels: usize,
    expected: Satisfiability,
) {
    let mut definitions = Map::new();
    for level in 0..levels {
        let next = if level + 1 == levels {
            json!({"type": "string"})
        } else {
            json!({"$ref": format!("#/$defs/L{}", level + 1)})
        };
        definitions.insert(
            format!("L{level}"),
            json!({
                "type": "object",
                "required": ["a", "b"],
                "properties": {"a": next.clone(), "b": next}
            }),
        );
    }
    let document =
        canonicalize(&json!({"$defs": definitions, "$ref": "#/$defs/L0"})).expect("canonicalizes");
    assert_eq!(document.satisfiability(), expected);
}

// Refuting a value scans the receiver for pointers this run cannot read, and a choice holds its
// branches where no other node does.
#[test]
fn covers_reads_a_choice_before_refuting_a_value() {
    let choice = canonicalize(&json!({
        "$defs": {"P": {"type": "string"}, "T": {"type": "string", "minLength": 1}},
        "oneOf": [{"$ref": "#/$defs/P"}, {"$ref": "#/$defs/T"}]
    }))
    .expect("canonicalizes");
    let member = canonicalize(&json!({"const": "a"})).expect("canonicalizes");
    // `"a"` matches both branches, so the choice turns it away.
    assert_eq!(choice.covers(&member).expect("compares"), Containment::No);
    let validator = validator_for(&choice.to_json_schema()).expect("builds");
    assert!(!validator.is_valid(&json!("a")));
    assert!(validator.is_valid(&json!("")));
}

// A `oneOf` of pointers to form inputs told apart by a `kind` tag, two of them holding lists of
// differently described options. Without `type` every target also takes every value that is not
// an object.
fn one_of_references_to_form_inputs(typed: &[&str]) -> Value {
    let input = |kind: &str, option: Option<Value>| {
        let mut target = json!({
            "properties": {
                "kind": {"const": kind},
                "name": {"type": "string"},
                "label": {"$ref": "#/$defs/text"},
                "help": {"$ref": "#/$defs/text"},
                "default": {"type": "string"}
            },
            "required": ["kind", "name", "label"],
            "additionalProperties": false
        });
        if let Some(option) = option {
            target["properties"]["options"] = json!({"type": "array", "items": option});
        }
        if typed.contains(&kind) {
            target["type"] = json!("object");
        }
        target
    };
    let option = json!({
        "type": "object",
        "properties": {"value": {"type": "string"}, "label": {"$ref": "#/$defs/text"}}
    });
    let mut closed_option = option.clone();
    closed_option["additionalProperties"] = json!(false);
    json!({
        "$defs": {
            "text": {"oneOf": [
                {"type": "string"},
                {"type": "object", "properties": {"text": {"type": "string"}}, "required": ["text"], "additionalProperties": false}
            ]},
            "time": input("time", None),
            "radio": input("radio", Some(option)),
            "combo": input("combo", Some(closed_option))
        },
        "oneOf": [{"$ref": "#/$defs/time"}, {"$ref": "#/$defs/radio"}, {"$ref": "#/$defs/combo"}]
    })
}

// A `oneOf` over objects told apart by a `kind` tag. Without `type` every alternative also takes
// every value that is not an object.
fn one_of_tagged_objects(count: usize, typed: bool, by_reference: bool) -> Value {
    let alternatives: Vec<Value> = (0..count)
        .map(|index| {
            let mut alternative = json!({
                "properties": {"kind": {"const": format!("kind-{index}")}, "name": {"type": "string"}},
                "required": ["kind", "name"],
                "additionalProperties": false
            });
            if typed {
                alternative["type"] = json!("object");
            }
            alternative
        })
        .collect();
    if by_reference {
        let references: Vec<Value> = (0..count)
            .map(|index| json!({"$ref": format!("#/$defs/alternative-{index}")}))
            .collect();
        let definitions: Map<String, Value> = alternatives
            .into_iter()
            .enumerate()
            .map(|(index, alternative)| (format!("alternative-{index}"), alternative))
            .collect();
        json!({"$defs": definitions, "oneOf": references})
    } else {
        json!({"oneOf": alternatives})
    }
}

// A document of tagged nodes: a leaf, four holding a tagged literal, `nested` holding whole
// documents again under three required properties, and last `access`, holding one.
fn document_of_nested_documents(nested: usize, access_required: &[&str]) -> Value {
    let node = |kind: &str, properties: Value, required: &[&str]| {
        let mut node = json!({
            "type": "object",
            "additionalProperties": false,
            "properties": properties,
            "required": required
        });
        node["properties"]["kind"] = json!({"const": kind});
        node
    };
    let mut alternatives = vec![node(
        "leaf",
        json!({"raw": {"type": "string"}}),
        &["kind", "raw"],
    )];
    for tag in ["null", "bool", "integer", "text"] {
        alternatives.push(node(
            &format!("literal-{tag}"),
            json!({"value": {"allOf": [{"$ref": "#/$defs/Literal"}, {"properties": {"tag": {"enum": [tag]}}}]}}),
            &["kind", "value"],
        ));
    }
    for index in 0..nested {
        alternatives.push(node(
            &format!("branch-{index}"),
            json!({
                "condition": {"$ref": "#"},
                "then": {"$ref": "#"},
                "else": {"anyOf": [{"$ref": "#"}, {"type": "null"}]}
            }),
            &["kind", "condition", "then", "else"],
        ));
    }
    alternatives.push(node(
        "access",
        json!({"object": {"$ref": "#"}, "field": {"type": "string"}, "span": {"type": "integer"}}),
        access_required,
    ));
    json!({
        "type": "object",
        "additionalProperties": false,
        "properties": {"expression": {"$ref": "#/$defs/Node"}},
        "required": ["expression"],
        "$defs": {
            "Node": {"oneOf": alternatives},
            "Literal": {
                "type": "object",
                "properties": {"tag": {"enum": ["null", "bool", "integer", "text"]}, "payload": true},
                "required": ["tag", "payload"],
                "allOf": [
                    {"if": {"properties": {"tag": {"const": "null"}}}, "then": {"properties": {"payload": {"type": "null"}}}},
                    {"if": {"properties": {"tag": {"const": "bool"}}}, "then": {"properties": {"payload": {"type": "boolean"}}}},
                    {"if": {"properties": {"tag": {"const": "integer"}}}, "then": {"properties": {"payload": {"type": "string", "pattern": "^-?[0-9]+$"}}}},
                    {"if": {"properties": {"tag": {"const": "text"}}}, "then": {"properties": {"payload": {"type": "string"}}}}
                ]
            }
        }
    })
}

fn tree_of_tagged_nodes(choice: &str, branch_required: &[&str], kinds: &[&str]) -> Value {
    let tagged = |kind: &str| json!({"type": "object", "properties": {"kind": {"const": kind}}, "required": ["kind"]});
    let mut branch = tagged("branch");
    branch["properties"]["children"] = json!({"type": "array", "items": {"$ref": "#/$defs/Node"}});
    branch["required"] = json!(branch_required);
    let mut definitions = json!({"branch": branch});
    for kind in kinds {
        definitions[kind] = tagged(kind);
    }
    let mut alternatives = vec![json!({"$ref": "#/$defs/branch"})];
    for kind in kinds {
        alternatives.push(json!({"$ref": format!("#/$defs/{kind}")}));
    }
    definitions["Node"] = json!({choice: alternatives});
    json!({"$ref": "#/$defs/Node", "$defs": definitions})
}

// A format no checker covers is read as satisfied by the intersection, so nothing definite may rest on it.
#[test]
fn an_unchecked_format_decides_neither_coverage_nor_difference() {
    let canonical = |schema: &Value| {
        options()
            .should_validate_formats(true)
            .canonicalize(schema)
            .expect("canonicalizes")
    };
    let formatted = canonical(&json!({"type": "string", "format": "x-custom"}));
    let members = canonical(&json!({"enum": ["a", "b"]}));
    assert_ne!(
        formatted.covers(&members).expect("compares"),
        Containment::Yes
    );
    // Declining is sound; reporting that all members are kept is not.
    assert!(
        members
            .subtract(&formatted)
            .is_ok_and(|difference| difference.satisfiability() != Satisfiability::No)
            || members.subtract(&formatted).is_err()
    );
}

// The same unchecked keyword on both sides: every value either side accepts satisfies it already,
// so the merge rests on nothing undecided.
#[test]
fn one_unchecked_keyword_on_both_sides_does_not_block_the_intersection() {
    let additional = canonicalize(&json!({
        "type": "object",
        "properties": {"a": {"type": "string", "minLength": 5, "contentMediaType": "application/x-nope"}},
        "additionalProperties": {"type": "string", "contentMediaType": "application/x-nope"}
    }))
    .expect("canonicalizes");
    let patterned = canonicalize(&json!({
        "type": "object",
        "patternProperties": {"^a": {"type": "string"}}
    }))
    .expect("canonicalizes");
    additional.intersect(&patterned).expect("intersects");
    assert_eq!(
        canonicalize(&json!({"allOf": [
            {"type": "object", "properties": {"a": {"type": "string", "minLength": 5, "contentMediaType": "application/x-nope"}}, "additionalProperties": {"type": "string", "contentMediaType": "application/x-nope"}},
            {"type": "object", "patternProperties": {"^a": {"type": "string"}}}
        ]}))
        .expect("canonicalizes")
        .kind(),
        CanonicalKind::Object
    );
}

fn latest(mut schema: Map<String, Value>) -> Value {
    schema.insert(
        "$schema".into(),
        json!("https://json-schema.org/draft/2020-12/schema"),
    );
    Value::Object(schema)
}

// `#` names the document a node was read against, so two nodes written the same way in different
// documents are not the same schema.
#[test]
fn operands_naming_different_roots_do_not_cancel() {
    let outer = canonicalize(&json!({
        "type": "object",
        "properties": {"a": {"type": "object", "properties": {"self": {"$ref": "#"}}}}
    }))
    .expect("canonicalizes");
    let CanonicalView::Object(view) = outer.view() else {
        panic!("expected an Object view");
    };
    let nested = view.properties.get("a").expect("property a").clone();
    let standalone = canonicalize(&json!({
        "type": "object",
        "properties": {"self": {"$ref": "#"}}
    }))
    .expect("canonicalizes");
    assert!(matches!(
        nested.subtract(&standalone),
        Err(CanonicalizationError::IncompatibleOperands(
            OperandMismatch::DocumentRoots
        ))
    ));
    // The standalone node accepts `{"self": {"a": 1}}` and the nested one `{"self": {"self": 1}}`,
    // each rejected by the other.
    assert_ne!(
        nested.covers(&standalone).expect("compares"),
        Containment::Yes
    );
    assert_ne!(
        standalone.covers(&nested).expect("compares"),
        Containment::Yes
    );
}

// The pattern engine decides what a schema accepts, so two read under different engines are two
// schemas - the same result the operations give when they refuse to combine them.
#[test]
fn schemas_read_under_different_pattern_engines_are_not_equal() {
    let schema = json!({"type": "string", "pattern": "^a"});
    let fancy = options()
        .with_pattern_options(PatternOptions::fancy_regex())
        .canonicalize(&schema)
        .expect("canonicalizes");
    let standard = options()
        .with_pattern_options(PatternOptions::regex())
        .canonicalize(&schema)
        .expect("canonicalizes");
    assert_ne!(fancy, standard);
    assert!(matches!(
        fancy.intersect(&standard),
        Err(CanonicalizationError::IncompatibleOperands(
            OperandMismatch::PatternEngine
        ))
    ));
}

// A node naming `#` reads whatever the root reads, so two of them written the same way in
// documents whose roots read different targets are different schemas.
#[test]
fn nodes_naming_roots_that_read_different_targets_are_not_equal() {
    let document = |target: Value| {
        canonicalize(&json!({
            "$defs": {"Y": target},
            "type": "object",
            "properties": {"self": {"$ref": "#"}, "y": {"$ref": "#/$defs/Y"}}
        }))
        .expect("canonicalizes")
    };
    let child = |root: &CanonicalSchema| {
        let CanonicalView::Object(view) = root.view() else {
            panic!("expected an Object view");
        };
        view.properties.get("self").expect("property self").clone()
    };
    let strings = document(json!({"type": "string"}));
    let integers = document(json!({"type": "integer"}));
    assert_ne!(child(&strings), child(&integers));
    let mut seen = HashSet::new();
    seen.insert(child(&strings));
    seen.insert(child(&integers));
    assert_eq!(seen.len(), 2);
}

// Canonicalizing one document twice builds two maps that resolve every pointer the same way, so the
// handles stay combinable - `==` already reports them equal.
#[test]
fn operands_from_one_document_canonicalized_twice_combine() {
    let source = json!({
        "$defs": {"Id": {"type": "string"}},
        "type": "object",
        "properties": {"id": {"$ref": "#/$defs/Id"}}
    });
    let left = canonicalize(&source).expect("canonicalizes");
    let right = canonicalize(&source).expect("canonicalizes");
    assert_eq!(left, right);
    assert_eq!(left.intersect(&right).expect("intersects"), left);
    assert_eq!(left.union(&right).expect("unions"), left);
    assert_eq!(
        left.subtract(&right).expect("subtracts").satisfiability(),
        Satisfiability::No
    );
    assert_eq!(left.covers(&right).expect("compares"), Containment::Yes);
}

// A difference that is one of the operands, or empty, needs no negation - and these
// are schemas whose negation is not modeled, where asking for one would decline.
#[test_case(&json!({"type": "object", "properties": {"a": {"$ref": "#"}}}); "root self-reference")]
fn subtracting_a_schema_from_itself_needs_no_negation(schema: &Value) {
    let left = canonicalize(schema).expect("canonicalizes");
    let right = canonicalize(schema).expect("canonicalizes");
    assert!(
        left.negate().is_err(),
        "the negation must be the part that declines"
    );
    assert_eq!(
        left.subtract(&right).expect("subtracts").satisfiability(),
        Satisfiability::No
    );
}

#[test]
fn subtracting_the_trivial_bounds_needs_no_negation() {
    let hard =
        canonicalize(&json!({"type": "object", "patternProperties": {"^a": {"type": "string"}}}))
            .expect("canonicalizes");
    let empty = canonicalize(&json!(false)).expect("canonicalizes");
    let everything = canonicalize(&json!(true)).expect("canonicalizes");
    let string = canonicalize(&json!({"type": "string"})).expect("canonicalizes");
    assert_eq!(
        empty.subtract(&hard).expect("subtracts").satisfiability(),
        Satisfiability::No
    );
    assert_eq!(
        string
            .subtract(&everything)
            .expect("subtracts")
            .satisfiability(),
        Satisfiability::No
    );
    assert_eq!(string.subtract(&empty).expect("subtracts"), string);
}

// The bindings expose these labels verbatim.
#[test_case(Containment::Yes.as_str(), "yes")]
#[test_case(Containment::No.as_str(), "no")]
#[test_case(Containment::Unknown(UnknownContainmentReason::CounterexampleNotFound).as_str(), "unknown"; "unknown containment")]
#[test_case(Satisfiability::Yes.as_str(), "yes"; "satisfiable")]
#[test_case(Satisfiability::No.as_str(), "no"; "unsatisfiable")]
#[test_case(Satisfiability::Unknown(UnknownSatisfiabilityReason::ExampleNotFound).as_str(), "unknown"; "unknown satisfiability")]
#[test_case(UnknownContainmentReason::TooManyRecursiveReferences.as_str(), "too_many_recursive_references")]
#[test_case(UnknownContainmentReason::TooManyCombinations.as_str(), "too_many_combinations")]
#[test_case(UnknownContainmentReason::InexactKeywordCombination.as_str(), "inexact_keyword_combination")]
#[test_case(UnknownContainmentReason::DifferenceTooLarge.as_str(), "difference_too_large")]
#[test_case(UnknownContainmentReason::DifferenceNotExpressible.as_str(), "difference_not_expressible")]
#[test_case(UnknownContainmentReason::CounterexampleNotFound.as_str(), "counterexample_not_found")]
#[test_case(UnknownSatisfiabilityReason::UnsupportedSchema.as_str(), "unsupported_schema")]
#[test_case(UnknownSatisfiabilityReason::ExampleSearchTooLarge.as_str(), "example_search_too_large")]
#[test_case(UnknownSatisfiabilityReason::ExampleNotFound.as_str(), "example_not_found")]
fn unknown_reasons_have_stable_labels(label: &str, expected: &str) {
    assert_eq!(label, expected);
}

// Every mismatch says which part of a schema's identity the operands disagreed on.
#[test_case(
    OperandMismatch::FormatAssertions,
    "operands disagree on whether `format` asserts"
)]
#[test_case(
    OperandMismatch::UnknownFormats,
    "operands disagree on whether to ignore unknown formats"
)]
#[test_case(
    OperandMismatch::PatternEngine,
    "operands canonicalized with different pattern engines"
)]
#[test_case(
    OperandMismatch::Definitions,
    "operands resolve one external resource to different schemas"
)]
#[test_case(
    OperandMismatch::DocumentRoots,
    "operands read `#` in different documents"
)]
fn an_operand_mismatch_says_what_disagreed(mismatch: OperandMismatch, expected: &str) {
    assert_eq!(mismatch.to_string(), expected);
}

#[test_case(&json!({"type": "string", "pattern": "a{100}"}), Satisfiability::Unknown(UnknownSatisfiabilityReason::ExampleNotFound); "a pattern with more repetitions than are written out is left undecided")]
#[test_case(&json!({"type": "string", "not": {"pattern": "^(|en|zh.*)$"}}), Satisfiability::Yes; "a string is found outside a pattern matching the empty string")]
#[test_case(&json!({"type": "array", "minItems": 65}), Satisfiability::Yes; "a long array of any elements")]
#[test_case(&json!({"type": "array", "minItems": 101, "items": {"type": "string", "pattern": "^a"}}), Satisfiability::Yes; "a long array of one repeated element")]
#[test_case(&json!({"type": "object", "minProperties": 65}), Satisfiability::Yes; "an object of many keys nothing names")]
#[test_case(&json!({"type": "object", "minProperties": 2, "propertyNames": {"enum": ["a", "b"]}}), Satisfiability::Yes; "an object whose keys are the names listed")]
#[test_case(
    &json!({"type": "array", "uniqueItems": true, "contains": {"type": ["null", "boolean"]}, "minContains": 3}),
    Satisfiability::Unknown(UnknownSatisfiabilityReason::ExampleNotFound);
    "distinct elements needing every value of two types"
)]
#[test_case(
    &json!({"type": "array", "uniqueItems": true, "contains": {"type": ["boolean", "array"]}, "minContains": 4}),
    Satisfiability::Unknown(UnknownSatisfiabilityReason::ExampleNotFound);
    "more distinct elements than there are booleans"
)]
#[test_case(
    &json!({
        "$ref": "#/$defs/T",
        "$defs": {"T": {
            "type": "object",
            "required": ["a"],
            "properties": {"b": {"$ref": "#/$defs/T"}},
            "not": {"type": "object", "propertyNames": {"pattern": "^a"}}
        }}
    }),
    Satisfiability::Yes;
    "a recursive object needing a key outside a pattern"
)]
fn satisfiability_results(schema: &Value, expected: Satisfiability) {
    assert_eq!(
        canonicalize(schema)
            .expect("canonicalizes")
            .satisfiability(),
        expected
    );
}

fn with_recursive_nodes(schema: &Value) -> Value {
    let mut schema = schema.clone();
    schema["$defs"] = json!({
        "node": {
            "type": "object",
            "properties": {"children": {"type": "array", "items": {"$ref": "#/$defs/node"}}}
        },
        "named": {
            "type": "object",
            "required": ["name"],
            "properties": {"children": {"type": "array", "items": {"$ref": "#/$defs/named"}}}
        },
        "named_list": {"type": "array", "items": {"$ref": "#/$defs/named"}}
    });
    schema
}

#[test]
fn a_value_is_found_outside_a_referenced_array_of_recursive_items() {
    let nodes = json!({"type": "array", "items": {"$ref": "#/$defs/node"}});
    let mut outside_named_list = nodes.clone();
    outside_named_list["not"] = json!({"$ref": "#/$defs/named_list"});
    assert_eq!(
        canonicalize(&with_recursive_nodes(&outside_named_list))
            .expect("canonicalizes")
            .satisfiability(),
        Satisfiability::Yes
    );
    let named_list = canonicalize(&with_recursive_nodes(
        &json!({"$ref": "#/$defs/named_list"}),
    ))
    .expect("canonicalizes");
    let nodes = canonicalize(&with_recursive_nodes(&nodes)).expect("canonicalizes");
    assert_eq!(
        named_list.covers(&nodes).expect("comparable"),
        Containment::No
    );
}

// `additionalProperties` applies to every key the other side's patterns match, so the intersection has to reach into those
// pattern entries; left alone, the result accepts values the `allOf` rejects.
#[test_case(
    &json!({"patternProperties": {"^a": {"type": "integer"}}, "additionalProperties": false}),
    &json!({"additionalProperties": {"type": "string"}});
    "closed pattern map intersected with additionalProperties"
)]
#[test_case(
    &json!({"additionalProperties": {"type": "string"}}),
    &json!({"patternProperties": {"^a": {"type": "integer"}}, "additionalProperties": false});
    "additionalProperties intersected with a closed pattern map"
)]
fn intersect_additional_and_patterns_keeps_validation_parity(left: &Value, right: &Value) {
    let merged = canonicalize(left)
        .expect("canonicalizes")
        .intersect(&canonicalize(right).expect("canonicalizes"))
        .expect("intersects");
    let document = canonicalize(&json!({"allOf": [left, right]})).expect("canonicalizes");

    for combined in [merged, document] {
        assert_combination_parity(
            left,
            right,
            &combined,
            |left, right| left && right,
            &[
                json!({"a1": 5}),
                json!({"a1": "s"}),
                json!({"b": "s"}),
                json!({"b": 5}),
                json!({}),
                json!(1),
            ],
        );
    }
}

// `a1` is outside the `additionalProperties` of the side that names it, so intersecting it into the `^a` entry would
// require of `a1` something neither side does.
#[test]
fn intersect_declines_an_additional_schema_naming_a_key_its_own_entry_leaves_the_pattern() {
    let patterns = canonicalize(&json!({"patternProperties": {"^a": {"type": "integer"}}}))
        .expect("canonicalizes");
    let additional = canonicalize(
        &json!({"properties": {"a1": {"type": "number"}}, "additionalProperties": {"type": "string"}}),
    )
    .expect("canonicalizes");

    assert!(matches!(
        patterns.intersect(&additional),
        Err(CanonicalizationError::UnsupportedResult)
    ));
}

// Matching pattern maps leave no key one side matches and the other does not, so neither
// `additionalProperties` reaches past the entries and the intersection needs no pattern-overlap reasoning.
#[test]
fn intersect_merges_pattern_maps_naming_the_same_patterns_beside_additional_schemas() {
    let additional =
        canonicalize(&json!({"additionalProperties": {"minLength": 2}})).expect("canonicalizes");
    let left = canonicalize(&json!({"patternProperties": {"^a": {"type": "string"}}}))
        .expect("canonicalizes")
        .intersect(&additional)
        .expect("intersects");
    let right = canonicalize(&json!({"patternProperties": {"^a": {"maxLength": 4}}}))
        .expect("canonicalizes")
        .intersect(&additional)
        .expect("intersects");
    let merged = left.intersect(&right).expect("intersects");

    assert_combination_parity(
        &left.to_json_schema(),
        &right.to_json_schema(),
        &merged,
        |left, right| left && right,
        &[
            json!({"a1": "abc"}),
            json!({"a1": "abcde"}),
            json!({"a1": "a"}),
            json!({"a1": 5}),
            json!({"b": "abc"}),
            json!({"b": "a"}),
            json!({}),
        ],
    );
}

fn draft4(body: &Value) -> Value {
    let mut map = body.as_object().expect("object").clone();
    map.insert(
        "$schema".into(),
        json!("http://json-schema.org/draft-04/schema#"),
    );
    Value::Object(map)
}

fn draft4_closed_pattern_map(pattern: &str) -> Value {
    draft4(&json!({
        "patternProperties": {pattern: {"type": "integer"}},
        "additionalProperties": false
    }))
}

// Draft 4 has no `propertyNames`, so intersecting two closed pattern maps must keep a form a Draft 4
// validator reads - a form it ignores would accept every key the intersection forbids.
#[test_case(&json!({"c": 1}); "key outside both patterns")]
#[test_case(&json!({"a1": 5}); "key inside one pattern only")]
#[test_case(&json!({}); "no key at all")]
fn intersect_draft4_closed_pattern_maps_keeps_validation_parity(instance: &Value) {
    let left = draft4_closed_pattern_map("^a");
    let right = draft4_closed_pattern_map("^b");
    let merged = canonicalize(&left)
        .expect("canonicalizes")
        .intersect(&canonicalize(&right).expect("canonicalizes"))
        .expect("intersects");

    assert_combination_parity(
        &left,
        &right,
        &merged,
        |left, right| left && right,
        slice::from_ref(instance),
    );
}

fn draft4_closed_key_pattern(pattern: &str) -> Value {
    draft4(&json!({
        "patternProperties": {pattern: {}},
        "additionalProperties": false
    }))
}

#[test_case(&json!({"ab": 1}); "key inside both patterns")]
#[test_case(&json!({"a1": 1}); "key inside one pattern only")]
#[test_case(&json!({"c": 1}); "key outside both patterns")]
#[test_case(&json!({}); "no key at all")]
#[test_case(&json!(5); "not an object")]
fn negate_intersected_draft4_closed_pattern_maps_keeps_validation_parity(instance: &Value) {
    let left = draft4_closed_key_pattern("^a");
    let right = draft4_closed_key_pattern("b$");
    let negation = canonicalize(&left)
        .expect("canonicalizes")
        .intersect(&canonicalize(&right).expect("canonicalizes"))
        .expect("intersects")
        .negate()
        .expect("negates");

    assert_combination_parity(
        &left,
        &right,
        &negation,
        |left, right| !(left && right),
        slice::from_ref(instance),
    );
}

// A union of many object branches looks for a value one branch takes and its siblings miss, and
// that search negates property schemas, which builds unions of its own.
// Spawning a thread with a set stack size is unsupported on wasm targets.
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn covers_fits_a_default_stack_for_a_recursive_object_with_many_properties() {
    let document = json!({
        "$ref": "#/$defs",
        "required": ["b", "ref"],
        "additionalProperties": false,
        "anyOf": [
            {"required": ["first"]},
            {"required": ["second"]},
            {"required": ["third"]}
        ],
        "properties": {
            "b": {},
            "e": {"pattern": " "},
            "ref": {},
            "c": {"type": "array"},
            "first": {},
            "fourth": {"type": "object"},
            "a": {"$ref": "#/$defs/node"},
            "third": {"type": "array"},
            "second": {"type": "array"},
            "d": {"$ref": ""}
        },
        "$defs": {
            "node": {
                "$ref": "#/$defs",
                "additionalProperties": false,
                "properties": {
                    "third": {"type": "object"},
                    "first": {"type": "object"},
                    "b": {"$ref": "#/$defs/leaf"}
                }
            },
            "leaf": {
                "additionalProperties": false,
                "properties": {
                    "second": {"type": "array"},
                    "fourth": {"type": "object"},
                    "third": {"type": "array"},
                    "first": {"type": "array"},
                    "e": {"type": "object", "additionalProperties": {"$ref": "#/$defs/leaf"}},
                    "a": {},
                    "b": {}
                },
                "dependentSchemas": {
                    "second": {"properties": {"a": false, "b": false}}
                }
            }
        }
    });
    let (narrower, wider) = std::thread::Builder::new()
        .stack_size(2 * 1024 * 1024)
        .spawn(move || {
            let recursive = canonicalize(&document).expect("canonicalizes");
            let anything = canonicalize(&json!({})).expect("canonicalizes");
            (
                anything.covers(&recursive).expect("compares"),
                recursive.covers(&anything).expect("compares"),
            )
        })
        .expect("spawns")
        .join()
        .expect("returns");
    assert_eq!(narrower, Containment::Yes);
    // The empty object lacks the required keys.
    assert_ne!(wider, Containment::Yes);
}

#[test_case(&json!({"type": "integer"}), &json!({"const": "x"}), Containment::No; "a constant outside the type refutes")]
// `{"z": true}`: the argument's target leaves `z` to `additionalProperties`, the receiver's requires an integer.
#[test_case(
    &json!({
        "allOf": [{"$ref": "#/$defs/target"}, {"additionalProperties": {"type": "boolean"}, "properties": {"a": {"type": "null"}}}],
        "$defs": {"target": {"properties": {"z": {"type": "integer"}}}}
    }),
    &json!({
        "allOf": [{"$ref": "#/$defs/target"}, {"additionalProperties": {"type": "boolean"}, "properties": {"a": {"type": "null"}}}],
        "$defs": {"target": {"patternProperties": {"^a": {"type": "null"}}}}
    }),
    Containment::No;
    "a target whose pattern overlaps a property beside additionalProperties"
)]
#[test_case(
    &json!({"type": "array", "minItems": 1, "contains": {"type": "string"}, "maxContains": 2}),
    &json!({"type": "array", "minItems": 1, "contains": {"type": "string"}, "minContains": 0, "maxContains": 2}),
    Containment::No;
    "minContains of zero removed beside minItems and maxContains"
)]
#[test_case(
    &json!({"type": "array", "uniqueItems": true, "contains": {"enum": ["a", "b"]}, "maxContains": 1}),
    &json!({"type": "array", "uniqueItems": true, "contains": {"enum": ["a", "b"]}}),
    Containment::No;
    "maxContains added beside uniqueItems"
)]
#[test_case(
    &json!({"type": "array", "uniqueItems": true, "contains": {"type": "string"}, "maxContains": 1}),
    &json!({"type": "array", "uniqueItems": true, "contains": {"type": "string"}}),
    Containment::No;
    "maxContains added beside uniqueItems over strings"
)]
#[test_case(
    &json!({"type": "array", "uniqueItems": true, "contains": {"type": "integer"}, "maxContains": 2}),
    &json!({"type": "array", "uniqueItems": true, "contains": {"type": "integer"}}),
    Containment::No;
    "maxContains added beside uniqueItems over integers"
)]
#[test_case(
    &json!({"type": "array", "maxItems": 1, "contains": {"type": "string"}, "maxContains": 1}),
    &json!({"type": "array", "maxItems": 1, "contains": {"type": "string"}}),
    Containment::Unknown(UnknownContainmentReason::DifferenceNotExpressible);
    "maxContains no longer than maxItems allows"
)]
#[test_case(
    &json!({"type": "array", "contains": {"type": "object", "properties": {"value": {"type": "string"}}, "additionalProperties": false}, "minContains": 0, "maxContains": 1}),
    &json!({"type": "array", "contains": {"type": "object", "additionalProperties": false}, "minContains": 0, "maxContains": 1}),
    Containment::No;
    "maxContains reached sooner once contains is widened by an optional property"
)]
#[test_case(
    &json!({"type": "array", "contains": {"const": 1}, "minContains": 2}),
    &json!({"type": "array", "contains": {"type": "integer"}, "minContains": 2}),
    Containment::No;
    "minContains over a narrower contains"
)]
#[test_case(
    &union_of_two_records(&json!({"properties": {"sizes": {"type": "array", "items": {"type": "number"}, "maxItems": 1}}})),
    &union_of_two_records(&json!({"properties": {"sizes": {"type": "array", "items": {"type": "integer"}}}})),
    Containment::No;
    "elements narrowed in a branch of a union of pointers that takes more of them"
)]
#[test_case(
    &json!({"type": "array", "prefixItems": [{}], "items": {"type": "string"}}),
    &json!({"type": "array", "maxItems": 1, "items": {"type": "integer"}}),
    Containment::Unknown(UnknownContainmentReason::DifferenceNotExpressible);
    "elements past an open first element narrowed for arrays of at most one element"
)]
#[test_case(
    &expression_tree_of_many_kinds(128, &["expr"], &json!({"type": "integer"})),
    &expression_tree_of_many_kinds(128, &["expr", "span"], &json!({"type": "integer"})),
    Containment::Yes;
    "a required property added beside a recursive oneOf between more kinds than one proof on the two targets may compare"
)]
#[test_case(
    &records_with_one_of_details(&json!({"type": "object", "properties": {}})),
    &records_with_one_of_details(&json!({"type": "object", "properties": {"note": {"type": "string"}}})),
    Containment::No;
    "a branch narrowed inside a oneOf beside a branch that still accepts what it stops accepting"
)]
#[test_case(
    &details_with_two_choices(&json!({"properties": {"rank": {"properties": {"meta": {"type": "array"}}}}}), &json!({})),
    &details_with_two_choices(&json!({"properties": {"rank": {"properties": {"meta": {"type": "array"}}}, "note": {"type": "string"}}}), &json!({})),
    Containment::No;
    "a branch narrowed inside a oneOf beside branches that accept what it stops accepting once their required keys are added"
)]
#[test_case(
    &details_with_two_choices(&json!({"properties": {"rank": {"properties": {"meta": {"type": "array"}}}}}), &json!({"not": {"required": ["note"]}})),
    &details_with_two_choices(&json!({"properties": {"rank": {"properties": {"meta": {"type": "array"}}}, "note": {"type": "string"}}}), &json!({"not": {"required": ["note"]}})),
    Containment::Unknown(UnknownContainmentReason::DifferenceTooLarge);
    "a branch narrowed inside a oneOf beside branches that reject what it stops accepting whatever keys are added"
)]
#[test_case(
    &records_with_overlapping_kinds(true, 12, &["key"]),
    &records_with_overlapping_kinds(true, 12, &["key", "extra"]),
    Containment::Yes;
    "a property made required in a branch of a wide oneOf that lies inside two branches both sides hold"
)]
#[test_case(
    &records_with_overlapping_kinds(false, 1, &["key"]),
    &records_with_overlapping_kinds(false, 1, &["key", "extra"]),
    Containment::No;
    "a property made required in a branch of a wide oneOf that lies inside one branch both sides hold"
)]
#[test_case(
    &records_with_overlapping_kinds(false, 1, &["key", "extra"]),
    &records_with_overlapping_kinds(false, 1, &["key"]),
    Containment::Unknown(UnknownContainmentReason::CounterexampleNotFound);
    "a property no longer required in a branch of a wide oneOf that lies inside one branch both sides hold"
)]
#[test_case(
    &json!({"type": "object", "propertyNames": {"pattern": "^[a-z]+$"}}),
    &json!({"type": "object"}),
    Containment::No;
    "key names restricted by a pattern"
)]
#[test_case(
    &properties_sharing_one_union(72, 128, &json!({"type": "number"})),
    &properties_sharing_one_union(72, 128, &json!({"type": "integer"})),
    Containment::Yes;
    "a branch narrowed in a union that more properties point at than one proof may compare"
)]
#[test_case(
    &properties_sharing_one_union(72, 128, &json!({"type": "integer"})),
    &properties_sharing_one_union(72, 128, &json!({"type": "number"})),
    Containment::No;
    "a branch widened in a union that more properties point at than one proof may compare"
)]
#[test_case(
    &json!({"anyOf": [
        {"type": "object", "properties": {"next": {"$ref": "#/$defs/strict"}, "size": {"type": "number"}}, "maxProperties": 4},
        {"$ref": "#/$defs/after"}
    ], "$defs": {
        "after": {"type": "object", "properties": {"next": {"$ref": "#/$defs/middle"}, "size": {"type": "number"}}},
        "loose": {"type": "object", "properties": {"next": {"$ref": "#/$defs/loose"}, "size": {"type": "number"}}},
        "strict": {"type": "object", "properties": {"next": {"$ref": "#/$defs/middle"}, "size": {"type": "integer"}}},
        "middle": {"type": "object", "properties": {"next": {"$ref": "#/$defs/back"}, "size": {"type": "number"}}},
        "back": {"type": "object", "properties": {"next": {"$ref": "#/$defs/strict"}, "size": {"type": "number"}}}
    }}),
    &json!({"$ref": "#/$defs/loose", "$defs": {
        "loose": {"type": "object", "properties": {"next": {"$ref": "#/$defs/loose"}, "size": {"type": "number"}}}
    }}),
    Containment::Unknown(UnknownContainmentReason::CounterexampleNotFound);
    "a recursive target that covers its counterpart only while a narrower target two pointers up is assumed to"
)]
#[test_case(
    &json!({"type": "array", "prefixItems": [{"type": "string"}, {"type": "string", "maxLength": 1}], "items": {"type": "string"}}),
    &json!({"type": "array", "items": {"type": "string"}}),
    Containment::No;
    "a second position narrowed by prefixItems beside items"
)]
#[test_case(
    &nested_under_required_properties(json!({"type": "string", "maxLength": 3}), 40),
    &nested_under_required_properties(json!({"type": "string"}), 40),
    Containment::No;
    "a length limit forty properties deep"
)]
#[test_case(
    &recursive_tree_beside_a_choice("number", &json!({"oneOf": [{"$ref": "#/$defs/text"}, {"$ref": "#/$defs/count"}]})),
    &recursive_tree_beside_a_choice("integer", &json!({"anyOf": [{"$ref": "#/$defs/short"}, {"$ref": "#/$defs/positive"}]})),
    Containment::Yes;
    "a oneOf of disjoint references beside a recursive one, holding a union"
)]
#[test_case(
    &recursive_tree_beside_a_choice("number", &json!({"oneOf": [{"$ref": "#/$defs/text"}, {"$ref": "#/$defs/count"}]})),
    &recursive_tree_beside_a_choice("integer", &json!({"$ref": "#/$defs/short"})),
    Containment::Yes;
    "a oneOf of disjoint references beside a recursive one, holding one target"
)]
#[test_case(
    &json!({"type": "string", "pattern": "^[a-c]+$"}),
    &json!({"type": "string", "pattern": "^[a-z]+$"}),
    Containment::No;
    "a pattern with a narrower class"
)]
#[test_case(
    &json!({"allOf": [{"$ref": "#/$defs/node"}, {"type": "object", "required": ["p"]}], "$defs": {"node": {"type": "object", "properties": {"next": {"$ref": "#/$defs/node"}, "leaf": {"type": "string", "pattern": "^(\\d+(?:\\.\\d+)?)(ms|s|m)?$"}}}}}),
    &json!({"allOf": [{"$ref": "#/$defs/node"}, {"type": "object", "required": ["p"]}], "$defs": {"node": {"type": "object", "properties": {"next": {"$ref": "#/$defs/node"}, "leaf": {"type": "string", "pattern": "^(\\d+)(s|m)$"}}}}}),
    Containment::Yes;
    "a pattern inside a recursive reference"
)]
fn covers_decides(outer: &Value, inner: &Value, expected: Containment) {
    let outer = canonicalize(outer).expect("canonicalizes");
    let inner = canonicalize(inner).expect("canonicalizes");
    assert_eq!(outer.covers(&inner).expect("compares"), expected);
}

fn recursive_tree_beside_a_choice(size: &str, choice: &Value) -> Value {
    let requiring =
        |value: Value| json!({"type": "object", "required": ["k"], "properties": {"k": value}});
    json!({
        "type": "object",
        "properties": {"tree": {"$ref": "#/$defs/tree"}, "choice": choice},
        "$defs": {
            "tree": {"type": "object", "properties": {"next": {"$ref": "#/$defs/tree"}, "size": {"type": size}}},
            "text": requiring(json!({"type": "string"})),
            "count": requiring(json!({"type": "integer"})),
            "short": requiring(json!({"type": "string", "maxLength": 5})),
            "positive": requiring(json!({"type": "integer", "minimum": 0}))
        }
    })
}

// An array of records whose `detail` is exactly one of a removal, anything at all, a transfer or
// a rename.
fn records_with_one_of_details(removal: &Value) -> Value {
    json!({
        "items": {"$ref": "#/$defs/record"},
        "$defs": {
            "record": {"properties": {"detail": {"oneOf": [
                {"$ref": "#/$defs/removal"},
                {},
                {"$ref": "#/$defs/transfer"},
                {"$ref": "#/$defs/rename"}
            ]}}},
            "removal": removal,
            "transfer": {"required": ["from", "to", "amount"]},
            "rename": {"type": "object", "required": ["before", "after"]}
        }
    })
}

// A `detail` that is one of two `oneOf`s: exactly one of a named, a labelled or a `ranked`
// object, where the named and the labelled ones are also `beside`; or exactly one of two listed
// objects or a `ranked` one that is named as well.
fn details_with_two_choices(ranked: &Value, beside: &Value) -> Value {
    json!({
        "properties": {"detail": {"anyOf": [{"$ref": "#/$defs/choice"}, {"$ref": "#/$defs/alternative"}]}},
        "$defs": {
            "choice": {"oneOf": [
                {"allOf": [{"$ref": "#/$defs/named"}, {"$ref": "#/$defs/nested"}]},
                {"allOf": [{"$ref": "#/$defs/labelled"}, {"$ref": "#/$defs/nested"}]},
                {"$ref": "#/$defs/ranked"}
            ]},
            "alternative": {"oneOf": [
                {"$ref": "#/$defs/listed"},
                {"allOf": [{"$ref": "#/$defs/listed"}, {"$ref": "#/$defs/nested"}]},
                {"allOf": [{"required": ["zone", "site"]}, {"$ref": "#/$defs/ranked"}, {"$ref": "#/$defs/named"}, {"$ref": "#/$defs/nested"}]}
            ]},
            "named": {"allOf": [{"required": ["name"]}, beside]},
            "labelled": {"allOf": [{"required": ["meta"]}, beside]},
            "nested": {"properties": {"meta": {"properties": {"meta": {"type": "array"}}}}},
            "listed": {"properties": {"meta": {"properties": {"list": {"type": "array"}}}}, "required": ["list"]},
            "ranked": ranked
        }
    })
}

// An array of records whose `detail` is exactly one of: anything at all where
// `accepts_everything`, twelve kinds requiring `key` that each pin one property of their own to
// `null`, or a changed kind that requires `changed_required` and pins the first `pinned` of those
// properties.
fn records_with_overlapping_kinds(
    accepts_everything: bool,
    pinned: usize,
    changed_required: &[&str],
) -> Value {
    let mut definitions = Map::new();
    let mut branches = Vec::new();
    if accepts_everything {
        branches.push(json!({}));
    }
    let mut changed_properties = Map::new();
    changed_properties.insert("a".to_string(), json!({"type": "null"}));
    for index in 0..12 {
        let property = format!("p{index}");
        let name = format!("kind{index}");
        branches.push(json!({"$ref": format!("#/$defs/{name}")}));
        definitions.insert(
            name,
            json!({
                "properties": {"a": {"type": "null"}, property.as_str(): {"type": "null"}},
                "required": ["key"]
            }),
        );
        if index < pinned {
            changed_properties.insert(property, json!({"type": "null"}));
        }
    }
    branches.push(json!({"$ref": "#/$defs/changed"}));
    definitions.insert(
        "changed".to_string(),
        json!({"properties": changed_properties, "required": changed_required}),
    );
    definitions.insert(
        "record".to_string(),
        json!({"properties": {"detail": {"oneOf": branches}}}),
    );
    json!({"items": {"$ref": "#/$defs/record"}, "$defs": definitions})
}

// An object whose `count` properties each point at one union of `branches` records, each behind a
// pointer and requiring a key of its own; the middle record gives `size` the schema `size`.
fn properties_sharing_one_union(count: usize, branches: usize, size: &Value) -> Value {
    let mut definitions = Map::new();
    for index in 0..branches {
        let key = format!("key{index}");
        let size = if index == branches / 2 {
            size.clone()
        } else {
            json!({"type": "number"})
        };
        definitions.insert(
            format!("record{index}"),
            json!({
                "type": "object",
                "properties": {key.as_str(): {"type": "string"}, "size": size},
                "required": [key]
            }),
        );
    }
    let records: Vec<Value> = (0..branches)
        .map(|index| json!({"$ref": format!("#/$defs/record{index}")}))
        .collect();
    definitions.insert("entry".to_string(), json!({"anyOf": records}));
    let properties: Map<String, Value> = (0..count)
        .map(|index| (format!("field{index}"), json!({"$ref": "#/$defs/entry"})))
        .collect();
    json!({"type": "object", "properties": properties, "$defs": definitions})
}

// An array whose elements are a record or a note, each behind a pointer.
fn union_of_two_records(record: &Value) -> Value {
    json!({
        "items": {"$ref": "#/$defs/entry"},
        "$defs": {
            "entry": {"anyOf": [{"$ref": "#/$defs/record"}, {"$ref": "#/$defs/note"}]},
            "record": record,
            "note": {"type": "object", "required": ["text", "author"]}
        }
    })
}

// A choice whose exclusion `covers` cannot finish within its allowance.
fn undecided_choice() -> Value {
    json!({"oneOf": [
        {"properties": {"a": {"type": "string"}, "kind": {"enum": ["first"]}}},
        {"properties": {"b": {"maxLength": 10}, "kind": {"enum": ["second"]}}},
        {"properties": {"b": {"maxLength": 12}, "c": {"type": "string"}, "kind": {"enum": ["third"]}}, "required": ["kind", "b", "d", "e"]}
    ]})
}

// One restriction the argument breaks refutes the coverage, whatever the choice next to it says.
#[test_case(
    &json!({"type": "object", "properties": {"inner": {"type": "object", "required": ["key"]}}}),
    &json!({"type": "object", "properties": {"inner": {"type": "object"}}});
    "a required key of a property"
)]
#[test_case(
    &json!({"type": "object", "required": ["b", "c"], "properties": {"c": nested_under_required_properties(json!({"type": "integer"}), 10)}}),
    &json!({"type": "object", "required": ["c"], "properties": {"c": nested_under_required_properties(json!({"type": "integer"}), 10)}});
    "a required key beside deeply nested objects both sides share"
)]
fn covers_refutes_through_one_restriction_next_to_an_undecided_choice(
    outer: &Value,
    inner: &Value,
) {
    let with_choice = |schema: &Value| {
        let mut schema = schema.clone();
        schema["properties"]["choice"] = undecided_choice();
        schema
    };
    let outer = canonicalize(&with_choice(outer)).expect("canonicalizes");
    let inner = canonicalize(inner).expect("canonicalizes");
    assert_eq!(outer.covers(&inner).expect("compares"), Containment::No);
}

// Both sides choose a target by `version`, and differ in one target and in the type they accept,
// so the refutation rests on a restriction taken where their choices differ.
#[test]
fn covers_refutes_where_two_choices_between_targets_differ() {
    let chosen_by_version = |pattern: &str, target: &str| json!({"if": {"properties": {"version": {"pattern": pattern}}}, "then": {"$ref": target}});
    let any_value = json!({
        "allOf": [
            chosen_by_version("^1", "#/$defs/first"),
            chosen_by_version("^2", "#/$defs/third"),
            chosen_by_version("^3", "#/$defs/second")
        ],
        "$defs": {
            "first": {"properties": {"version": {"$ref": "#/$defs/first"}}},
            "second": {},
            "third": {}
        }
    });
    let objects_only = json!({
        "type": "object",
        "allOf": [
            chosen_by_version("^1", "#/$defs/first"),
            chosen_by_version("^2", "#"),
            chosen_by_version("^3", "#/$defs/second")
        ],
        "$defs": {
            "first": {"properties": {"version": {"$ref": "#/$defs/first"}}},
            "second": {}
        }
    });
    let covered = canonicalize(&any_value).expect("canonicalizes");
    let covering = canonicalize(&objects_only).expect("canonicalizes");

    assert_eq!(
        covering.covers(&covered).expect("compares"),
        Containment::No
    );
    let number = json!(5);
    assert!(validator_for(&any_value)
        .expect("compiles")
        .is_valid(&number));
    assert!(!validator_for(&objects_only)
        .expect("compiles")
        .is_valid(&number));
}

// The covering side accepts every value: its one `then` target holds a format no checker knows.
// A restriction taken from the branch that differs has to keep the branches next to it.
#[test_case(&json!({"version": 0, "name": "a"}); "the version the covered side constrains")]
fn covers_does_not_refute_a_side_accepting_every_value(instance: &Value) {
    let chosen_by_version = |version: u64, release: Value| {
        json!({
            "$schema": "http://json-schema.org/draft-07/schema#",
            "allOf": [{
                "if": {"properties": {"version": {"const": version}}},
                "then": {"$ref": "#/$defs/release"}
            }],
            "$defs": {"release": release}
        })
    };
    let any_value = chosen_by_version(1, json!({"properties": {"version": {"format": "custom"}}}));
    let named = chosen_by_version(0, json!({"properties": {"name": {"type": "string"}}}));
    let covering = canonicalize(&any_value).expect("canonicalizes");
    let covered = canonicalize(&named).expect("canonicalizes");

    assert_ne!(
        covering.covers(&covered).expect("compares"),
        Containment::No
    );
    assert!(validator_for(&any_value)
        .expect("compiles")
        .is_valid(instance));
}

// The argument leaves the key of the choice unrestricted, so a value the choice rejects under that
// key refutes the coverage without the exclusion being worked out.
#[test_case(&json!({"type": "object", "required": ["choice", "size"], "properties": {"size": {"const": 1}}}); "narrower restrictions")]
fn covers_refutes_through_a_value_an_undecided_choice_rejects(inner: &Value) {
    let outer = json!({"type": "object", "required": ["choice"], "properties": {"size": {"type": "integer"}, "choice": undecided_choice()}});
    let outer = canonicalize(&outer).expect("canonicalizes");
    let inner = canonicalize(inner).expect("canonicalizes");
    assert_eq!(outer.covers(&inner).expect("compares"), Containment::No);
}

// `snowflake` has no checker, so a value holding a string under `id` proves nothing either way
// unless such formats are ignored.
#[test_case(&[], false, Containment::No; "a refuting value that leaves the key out")]
#[test_case(&["id"], false, Containment::Unknown(UnknownContainmentReason::CounterexampleNotFound); "every refuting value holds the key")]
fn covers_refutes_only_with_a_value_that_reaches_no_format_without_a_checker(
    required: &[&str],
    ignore_unknown_formats: bool,
    expected: Containment,
) {
    let read = |button_required: &[&str]| {
        options()
            .should_validate_formats(true)
            .should_ignore_unknown_formats(ignore_unknown_formats)
            .canonicalize(&json!({
                "$defs": {
                    "button": {"properties": {"custom_id": {"type": "string"}, "label": {"type": "string"}, "style": {"type": "string"}, "url": {"type": "string"}}, "required": button_required},
                    "menu": {"required": ["id", "label", "name", "style", "url"]}
                },
                "required": required,
                "properties": {
                    "id": {"type": "string", "format": "snowflake"},
                    "accessory": {"oneOf": [{"$ref": "#/$defs/button"}, {}, {"$ref": "#/$defs/menu"}]}
                }
            }))
            .expect("canonicalizes")
    };
    assert_eq!(
        read(&[]).covers(&read(&["custom_id"])).expect("compares"),
        expected
    );
}

// `snowflake` has no checker, and only the pointer to the document root says a value holds it.
#[test]
fn covers_stays_undecided_where_the_document_root_may_hold_a_format_without_a_checker() {
    let read = |schema: &Value| {
        options()
            .should_validate_formats(true)
            .canonicalize(schema)
            .expect("canonicalizes")
    };
    let outer = read(&json!({
        "type": "object",
        "properties": {"child": {"$ref": "#"}, "id": {"type": "string", "format": "snowflake"}}
    }));
    let inner = read(&json!({
        "type": "object",
        "required": ["child"],
        "properties": {"child": {"type": "object", "required": ["id"], "properties": {"id": {"type": "string"}}}}
    }));
    assert_eq!(
        outer.covers(&inner).expect("compares"),
        Containment::Unknown(UnknownContainmentReason::DifferenceNotExpressible)
    );
}

// A cycle closing in place re-enters its target on the same value, so assuming one target inside
// the other there proves nothing.
#[test]
fn covers_stays_unknown_across_an_in_place_cycle() {
    let cycle = |leaf: Value| json!({"$ref": "#/$defs/T", "$defs": {"T": {"anyOf": [{"$ref": "#/$defs/T"}, leaf]}}});
    let wide = canonicalize(&cycle(json!({"type": "integer"}))).expect("canonicalizes");
    let narrow =
        canonicalize(&cycle(json!({"type": "integer", "minimum": 0}))).expect("canonicalizes");
    assert_eq!(
        (
            wide.covers(&narrow).expect("compares"),
            narrow.covers(&wide).expect("compares")
        ),
        (
            Containment::Unknown(UnknownContainmentReason::CounterexampleNotFound),
            Containment::Unknown(UnknownContainmentReason::CounterexampleNotFound)
        )
    );
}

#[test_case(&json!(["x", "y"]), &json!(["x"]), Containment::Yes; "the leaf of the receiver is wider")]
#[test_case(&json!(["x"]), &json!(["x", "y"]), Containment::No; "the leaf of the receiver is narrower")]
fn covers_decides_a_target_holding_itself_under_many_keys(
    receiver_leaf: &Value,
    argument_leaf: &Value,
    expected: Containment,
) {
    let node = |leaf: &Value| {
        let mut properties: Map<String, Value> = (0..16)
            .map(|index| {
                (
                    format!("a{index:02}"),
                    json!({"anyOf": [{"type": "string"}, {"$ref": "#/$defs/node"}]}),
                )
            })
            .collect();
        properties.insert("z".into(), json!({"type": "string", "enum": leaf}));
        json!({"$ref": "#/$defs/node", "$defs": {"node": {"type": "object", "properties": properties}}})
    };
    let receiver = canonicalize(&node(receiver_leaf)).expect("canonicalizes");
    let argument = canonicalize(&node(argument_leaf)).expect("canonicalizes");
    assert_eq!(receiver.covers(&argument).expect("compares"), expected);
}
#[test_case(
    &json!({"$ref": "#/$defs/0", "$defs": {"0": {"properties": {"0": {"type": "string"}}}}}),
    &json!({"$ref": "#/$defs/0", "$defs": {"0": {"$ref": "#/$defs/a", "properties": {"": {"$ref": "#/$defs/0"}}}, "a": {"required": ["a"]}}});
    "a reference beside the recursion"
)]
#[test_case(
    &json!({"properties": {"0": {"type": "string"}}}),
    &json!({"$ref": "#/$defs/0", "$defs": {"0": {"allOf": [{"$ref": "#/$defs/a"}, {"properties": {"x": {"$ref": "#/$defs/0"}}}]}, "a": {"required": ["a"]}}});
    "a reference in allOf beside the recursion"
)]
#[test_case(
    &json!({"$ref": "#/$defs/T", "$defs": {"T": {"allOf": [
        {"$ref": "#/$defs/Named"},
        {"type": "object", "properties": {"related": {"type": "array", "items": {"$ref": "#/$defs/T"}}, "badge": {"type": "string"}}}
    ]}, "Named": {"type": "object", "required": ["name"]}}}),
    &json!({"$ref": "#/$defs/T", "$defs": {"T": {"allOf": [
        {"$ref": "#/$defs/Named"},
        {"type": "object", "properties": {"related": {"type": "array", "items": {"$ref": "#/$defs/T"}}}}
    ]}, "Named": {"type": "object", "required": ["name"]}}});
    "a property removed beside the recursion"
)]
#[test_case(
    &json!({"allOf": [
        {"$ref": "#/$defs/Named"},
        {"type": "object", "properties": {"related": {"type": "array", "items": {"$ref": "#"}}, "badge": {"type": "string"}}}
    ], "$defs": {"Named": {"type": "object", "required": ["name"]}}}),
    &json!({"allOf": [
        {"$ref": "#/$defs/Named"},
        {"type": "object", "properties": {"related": {"type": "array", "items": {"$ref": "#"}}}}
    ], "$defs": {"Named": {"type": "object", "required": ["name"]}}});
    "a property removed beside the recursion through the root"
)]
fn covers_refutes_through_a_reference_beside_a_recursive_one(covering: &Value, covered: &Value) {
    let covering = canonicalize(covering).expect("canonicalizes");
    let covered = canonicalize(covered).expect("canonicalizes");
    assert_eq!(
        covering.covers(&covered).expect("compares"),
        Containment::No
    );
}

// Every target may hold any of the others, so the union of pointers compares every pair of targets
// and each pair opens a nested proof of its own. Those stay within a thread's default stack.
// Spawning a thread with a set stack size is unsupported on wasm targets.
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn covers_and_subtract_fit_a_default_stack_where_every_target_names_every_other() {
    const TARGETS: usize = 5;
    const WRAPPING: usize = 12;
    let document = |narrow: bool| {
        let any: Vec<Value> = (0..TARGETS)
            .map(|index| json!({"$ref": format!("#/$defs/a{index}")}))
            .collect();
        let mut definitions = Map::new();
        for index in 0..TARGETS {
            let leaf = if narrow && index == TARGETS - 1 {
                json!({"type": "integer", "minimum": 0})
            } else {
                json!({"type": "integer"})
            };
            let mut body =
                json!({"type": "object", "properties": {"p": {"anyOf": any}, "v": leaf}});
            for _ in 0..WRAPPING {
                body = json!({"type": "object", "properties": {"q": body}});
            }
            definitions.insert(format!("a{index}"), body);
        }
        json!({"$ref": "#/$defs/a0", "$defs": definitions})
    };
    let (covered, left_over) = std::thread::Builder::new()
        .stack_size(2 * 1024 * 1024)
        .spawn(move || {
            let wide = canonicalize(&document(false)).expect("canonicalizes");
            let narrow = canonicalize(&document(true)).expect("canonicalizes");
            (
                wide.covers(&narrow).expect("compares"),
                narrow.subtract(&wide).expect("subtracts").satisfiability(),
            )
        })
        .expect("spawns")
        .join()
        .expect("returns");
    // Only one target narrows its leaf, so the narrow document takes no value the wide one rejects.
    assert_ne!(covered, Containment::No);
    assert_ne!(left_over, Satisfiability::Yes);
}

#[test_case(&json!({"type": "array", "contains": {"type": "null"}}); "single array leaf with contains")]
fn covers_proves_a_schema_covers_itself(schema: &Value) {
    let canonical = canonicalize(schema).expect("canonicalizes");
    assert_eq!(
        canonical.covers(&canonical).expect("compares"),
        Containment::Yes
    );
}

// Two documents holding one schema under different URIs name equal targets apart, and which name
// orders first decides nothing.
#[test_case(
    &json!({
        "S": {"additionalProperties": {"$ref": "#/components/schemas/C"}},
        "C": {"$ref": "#/components/schemas/X"},
        "X": {"type": "object", "properties": {"next": {"$ref": "#/components/schemas/X"}}}
    }),
    &json!({
        "S": {"additionalProperties": {"$ref": "#/components/schemas/X"}},
        "X": {"type": "object", "properties": {"next": {"$ref": "#/components/schemas/X"}}}
    }),
    "urn:a", "urn:b";
    "recursive target through a definition that is one reference, covering side orders first"
)]
fn covers_reads_equal_targets_under_two_base_uris_as_one(
    covering: &Value,
    covered: &Value,
    covering_uri: &str,
    covered_uri: &str,
) {
    let covering_resource = json!({"components": {"schemas": covering}});
    let covered_resource = json!({"components": {"schemas": covered}});
    let registry = Registry::new()
        .add(covering_uri, &covering_resource)
        .expect("resource URI is valid")
        .add(covered_uri, &covered_resource)
        .expect("resource URI is valid")
        .prepare()
        .expect("registry prepares");
    let canonical = |uri: &str| {
        options()
            .with_registry(&registry)
            .canonicalize(&json!({"$ref": format!("{uri}#/components/schemas/S")}))
            .expect("canonicalizes")
    };
    let (covering, covered) = (canonical(covering_uri), canonical(covered_uri));
    assert_eq!(
        covering.covers(&covered).expect("compares"),
        Containment::Yes
    );
    assert_eq!(
        covered
            .subtract(&covering)
            .expect("subtracts")
            .satisfiability(),
        Satisfiability::No
    );
}

// Two names for one target accept what either accepts alone, so their union is that target.
#[test]
fn covers_reads_a_union_of_two_names_for_one_target_as_that_target() {
    let both = canonicalize(&json!({
        "$defs": {"A": {"type": "string"}, "B": {"type": "string"}},
        "additionalProperties": {"anyOf": [{"$ref": "#/$defs/A"}, {"$ref": "#/$defs/B"}]}
    }))
    .expect("canonicalizes");
    let one = canonicalize(&json!({
        "$defs": {"A": {"type": "string"}},
        "additionalProperties": {"$ref": "#/$defs/A"}
    }))
    .expect("canonicalizes");
    assert_eq!(one.covers(&both).expect("compares"), Containment::Yes);
    assert_eq!(both.covers(&one).expect("compares"), Containment::Yes);
}

// A pointer and a copy of the schema it names accept the same values: each covers the other, and
// nothing is left once either is taken away from the other.
#[test_case(&json!({"type": "object", "additionalProperties": {"$ref": "#/$defs/D"}}), &json!({"type": "string"}); "additional properties")]
#[test_case(&json!({"type": "object", "propertyNames": {"$ref": "#/$defs/D"}}), &json!({"type": "string", "maxLength": 5}); "key names")]
#[test_case(&json!({"type": "object", "additionalProperties": {"$ref": "#/$defs/D"}}), &json!({}); "additional properties by a target accepting everything")]
#[test_case(&json!({"not": {"type": "object", "propertyNames": {"$ref": "#/$defs/D"}}}), &json!({"type": "string"}); "negated key names by a target accepting every string")]
#[test_case(&json!({"type": "object", "additionalProperties": {"type": "array", "items": {"$ref": "#/$defs/D"}}}), &json!({}); "items below an object by a target accepting everything")]
fn covers_and_subtract_read_a_pointer_as_the_schema_it_names(referenced: &Value, target: &Value) {
    let mut with_target = referenced.clone();
    with_target["$defs"] = json!({"D": target});
    let written = serde_json::to_string(referenced).expect("serializes");
    let inline: Value =
        serde_json::from_str(&written.replace(r##"{"$ref":"#/$defs/D"}"##, &target.to_string()))
            .expect("parses");
    let referenced = canonicalize(&with_target).expect("canonicalizes");
    let inline = canonicalize(&inline).expect("canonicalizes");
    assert_eq!(
        referenced.covers(&inline).expect("compares"),
        Containment::Yes
    );
    assert_eq!(
        inline.covers(&referenced).expect("compares"),
        Containment::Yes
    );
    assert_eq!(
        referenced
            .subtract(&inline)
            .expect("subtracts")
            .satisfiability(),
        Satisfiability::No
    );
    assert_eq!(
        inline
            .subtract(&referenced)
            .expect("subtracts")
            .satisfiability(),
        Satisfiability::No
    );
}

// Taking nothing away leaves the schema as it stands.
#[test]
fn subtract_of_nothing_keeps_pointers_that_share_no_value() {
    let schema = canonicalize(&json!({
        "$defs": {"integer_target": {"type": "integer"}, "string_target": {"type": "string"}},
        "allOf": [
            {"type": "object", "properties": {"self": {"$ref": "#"}}},
            {"$ref": "#/$defs/integer_target"},
            {"$ref": "#/$defs/string_target"}
        ]
    }))
    .expect("canonicalizes");
    let nothing = canonicalize(&json!(false)).expect("canonicalizes");
    assert_eq!(
        schema
            .subtract(&nothing)
            .expect("subtracts")
            .to_json_schema(),
        schema.to_json_schema()
    );
}

// A value one side takes and the other turns down refutes the coverage, whichever side names its
// property schema through a pointer.
#[test_case(
    &json!({
        "$defs": {"D": {"type": "string", "maxLength": 5}},
        "type": "object",
        "properties": {"a": {}},
        "required": ["a"],
        "maxProperties": 2,
        "additionalProperties": {"$ref": "#/$defs/D"}
    }),
    &json!({
        "type": "object",
        "properties": {"a": {}},
        "required": ["a"],
        "maxProperties": 2,
        "additionalProperties": {"type": "string"}
    }),
    Containment::No,
    Containment::Yes;
    "room for one undeclared key"
)]
#[test_case(
    &json!({"type": "object", "additionalProperties": {"type": "string", "maxLength": 5}}),
    &json!({"type": "object", "additionalProperties": {"type": "string"}}),
    Containment::No,
    Containment::Yes;
    "no pointer on either side"
)]
#[test_case(
    &json!({
        "$defs": {"D": {"type": "string", "maxLength": 5}},
        "type": "object",
        "propertyNames": {"$ref": "#/$defs/D"}
    }),
    &json!({"type": "object", "propertyNames": {"type": "string", "maxLength": 3}}),
    Containment::Yes,
    Containment::No;
    "property names pointer against a narrower copy"
)]
#[test_case(
    &json!({
        "$defs": {"D": {"type": "integer"}},
        "type": "object",
        "propertyNames": {"$ref": "#/$defs/D"}
    }),
    &json!({"type": "object"}),
    Containment::No,
    Containment::Yes;
    "property names pointer to a target no name satisfies"
)]
#[test_case(&definition_reading_the_document_root(&json!({})), &definition_reading_the_document_root(&json!({"required": ["span"]})), Containment::Yes, Containment::No; "a required property on a definition reading the document root")]
#[test_case(&expression_tree("anyOf", &["expr"]), &expression_tree("anyOf", &["expr", "span"]), Containment::Yes, Containment::No; "a required property above a recursive anyOf")]
#[test_case(&choice_between_two_kinds(&json!({}), &json!({})), &choice_between_two_kinds(&json!({"type": "string"}), &json!({})), Containment::Yes, Containment::No; "a value narrowed in the first kind of a required choice")]
#[test_case(&json!({"type": "object", "properties": {"name": {"type": "string"}}, "additionalProperties": {"type": "object", "additionalProperties": false, "properties": {"a": {}, "b": {}}}}), &json!({"type": "object", "properties": {"name": {"type": "string"}}, "additionalProperties": {"type": "object", "additionalProperties": false, "properties": {"b": {}}}}), Containment::Yes, Containment::No; "a property added to a closed object under additionalProperties")]
#[test_case(&json!({"type": "object", "properties": {"a": {"type": "integer"}}, "additionalProperties": {"type": "string"}}), &json!({"type": "object", "properties": {"a": {"type": "integer"}}, "patternProperties": {".*": {"type": "string"}}}), Containment::Yes, Containment::No; "a pattern matching every key over a named property")]
#[test_case(&report_beside_a_wide_definition(&json!({"text": {}})), &report_beside_a_wide_definition(&json!({})), Containment::Yes, Containment::No; "a property added to a closed object beside a wide definition")]
#[test_case(&json!({"additionalProperties": false, "properties": {"a": {}, "b": {}, "c": {}, "d": {}, "e": {}, "f": {}, "g": {}, "h": {}, "i": {}}}), &json!({"additionalProperties": false, "properties": {"a": {}, "b": {}, "c": {}, "d": {}, "e": {}, "f": {}, "g": {}, "h": {}}}), Containment::Yes, Containment::No; "a property added after eight others to a closed object")]
// A value that is no object matches every untyped branch, so the choice turns it away as the typed
// branches do.
#[test_case(&tree_of_tagged_nodes("anyOf", &["kind"], &["leaf", "note"]), &tree_of_tagged_nodes("anyOf", &["kind"], &["leaf"]), Containment::Yes, Containment::No; "an anyOf alternative removed")]
#[test_case(&tree_of_tagged_nodes("oneOf", &["kind"], &["leaf"]), &tree_of_tagged_nodes("oneOf", &["kind", "children"], &["leaf"]), Containment::Yes, Containment::No; "a required property added to a oneOf alternative")]
#[test_case(&one_of_tagged_objects(18, false, true), &one_of_tagged_objects(18, true, true), Containment::Yes, Containment::Yes; "type added to every referenced alternative of a wide oneOf")]
#[test_case(&one_of_references_to_form_inputs(&[]), &one_of_references_to_form_inputs(&["time"]), Containment::Yes, Containment::Yes; "type added to one referenced alternative of a oneOf")]
#[test_case(&document_of_nested_documents(20, &["kind", "object", "field"]), &document_of_nested_documents(20, &["kind", "object", "field", "span"]), Containment::Yes, Containment::No; "a required property added to a node of a document that many nodes hold again")]
#[test_case(&json!({"type": "object", "properties": {"child": {"$ref": "#"}}}), &json!({"type": "object", "properties": {"child": {"type": "string"}}}), Containment::No, Containment::No; "a property holding the root narrowed to a string")]
fn covers_results_in_both_directions(
    first: &Value,
    second: &Value,
    first_covers_second: Containment,
    second_covers_first: Containment,
) {
    let first = canonicalize(first).expect("canonicalizes");
    let second = canonicalize(second).expect("canonicalizes");
    assert_eq!(
        first.covers(&second).expect("compares"),
        first_covers_second
    );
    assert_eq!(
        second.covers(&first).expect("compares"),
        second_covers_first
    );
}

fn under(draft: Draft, schema: &Value) -> CanonicalSchema {
    options()
        .with_draft(draft)
        .canonicalize(schema)
        .expect("canonicalizes")
}

#[test_case(Draft::Draft4, Draft::Draft7, &json!({"type": ["string", "null"]}); "draft 4 and draft 7 over a type list without integer")]
fn covers_compares_one_schema_under_two_drafts_as_equal(
    first: Draft,
    second: Draft,
    schema: &Value,
) {
    let (first, second) = (under(first, schema), under(second, schema));
    assert_eq!(first.covers(&second).expect("comparable"), Containment::Yes);
    assert_eq!(second.covers(&first).expect("comparable"), Containment::Yes);
}

// Draft 4 rejects `1.0` as an integer and every later draft accepts it.
#[test_case(&json!({"type": "array", "items": {"type": "integer"}, "minItems": 1}); "an integer inside an array")]
#[test_case(&json!({"allOf": [{"$ref": "#/definitions/node"}, {"type": ["integer", "object"]}], "definitions": {"node": {"properties": {"next": {"$ref": "#/definitions/node"}}}}}); "an integer beside a recursive reference")]
fn covers_tells_a_draft_4_integer_from_a_later_one(schema: &Value) {
    let draft4 = under(Draft::Draft4, schema);
    let draft7 = under(Draft::Draft7, schema);
    assert_eq!(
        draft7.covers(&draft4).expect("comparable"),
        Containment::Yes
    );
    assert_eq!(draft4.covers(&draft7).expect("comparable"), Containment::No);
}

// No draft reads both formats as the difference holds them.
#[test_case(
    &under(Draft::Draft6, &json!({"type": "string", "format": "hostname"})),
    &under(Draft::Draft7, &json!({"type": "string", "format": "hostname"}));
    "a hostname of draft 6 that is none of draft 7"
)]
fn subtract_declines_a_format_no_draft_can_write(left: &CanonicalSchema, right: &CanonicalSchema) {
    assert!(matches!(
        left.subtract(right),
        Err(CanonicalizationError::UnsupportedResult)
    ));
}

#[test_case(&json!({"type": "string"}), Containment::Yes, Containment::No; "every string")]
#[test_case(&json!({"type": "string", "contentMediaType": "application/json"}), Containment::Unknown(UnknownContainmentReason::DifferenceNotExpressible), Containment::Unknown(UnknownContainmentReason::DifferenceNotExpressible); "the media type of the string itself")]
#[test_case(&json!({"const": "e30="}), Containment::Unknown(UnknownContainmentReason::CounterexampleNotFound), Containment::Yes; "an encoded document")]
#[test_case(&json!({"const": "{}"}), Containment::Unknown(UnknownContainmentReason::CounterexampleNotFound), Containment::No; "a document that is not encoded")]
fn encoded_content_compares_with_other_strings(
    schema: &Value,
    covers_encoded: Containment,
    covered_by_encoded: Containment,
) {
    let encoded = under(
        Draft::Draft7,
        &json!({
            "type": "string",
            "contentEncoding": "base64",
            "contentMediaType": "application/json"
        }),
    );
    let other = under(Draft::Draft7, schema);

    assert_eq!(other.covers(&encoded).expect("comparable"), covers_encoded);
    assert_eq!(
        encoded.covers(&other).expect("comparable"),
        covered_by_encoded
    );
}

#[test]
fn view_exposes_encoded_content_apart_from_the_keywords_of_the_string_itself() {
    let canonical = under(
        Draft::Draft7,
        &json!({"type": "string", "allOf": [
            {"contentMediaType": "application/json"},
            {"contentEncoding": "base64", "contentMediaType": "text/plain"},
            {"contentEncoding": "base64", "contentMediaType": "application/json"},
            {"contentEncoding": "base16"}
        ]}),
    );
    let CanonicalView::String(view) = canonical.view() else {
        panic!("expected a string, got {:?}", canonical.kind());
    };
    let encoded = |media_type: &str| EncodedContentView {
        encoding: "base64".to_owned(),
        media_type: media_type.to_owned(),
    };
    assert_eq!(
        view,
        StringView {
            min_length: None,
            max_length: None,
            patterns: Vec::new(),
            excluded_patterns: Vec::new(),
            formats: Vec::new(),
            excluded_formats: Vec::new(),
            content_media_types: vec!["application/json".to_owned()],
            content_encodings: vec!["base16".to_owned()],
            encoded_contents: vec![encoded("application/json"), encoded("text/plain")],
            excluded: Vec::new(),
        }
    );
}

// Draft 4 has no keyword for a length every key must keep, and Draft 7 none for how many elements
// may match `contains`, wherever the difference holds it.
#[test_case(
    Draft::Draft7, &json!({"type": "object", "propertyNames": {"maxLength": 3}}),
    Draft::Draft4, &json!({"type": "object", "required": ["a"]});
    "a limit on key length against draft 4"
)]
#[test_case(
    Draft::Draft202012, &json!({"type": "array", "prefixItems": [{"type": "array", "contains": {"type": "string"}, "minContains": 2}]}),
    Draft::Draft7, &json!({"type": "null"});
    "a count under prefixItems against draft 7"
)]
#[test_case(
    Draft::Draft202012, &json!({"type": "object", "properties": {"a": {"type": "array", "contains": {"type": "string"}, "minContains": 2}}}),
    Draft::Draft7, &json!({"type": "null"});
    "a count under a property against draft 7"
)]
#[test_case(
    Draft::Draft202012, &json!({"not": {"type": "object", "additionalProperties": {"type": "array", "contains": {"type": "string"}, "minContains": 2}}}),
    Draft::Draft7, &json!({"type": "null"});
    "a count under a negated object against draft 7"
)]
#[test_case(
    Draft::Draft202012,
    &json!({
        "oneOf": [{"$ref": "#/$defs/short"}, {"type": "array", "contains": {"type": "string"}, "minContains": 2}],
        "$defs": {"short": {"type": "array", "maxItems": 3}}
    }),
    Draft::Draft7, &json!({"type": "null"});
    "a count in a oneOf branch against draft 7"
)]
#[test_case(
    Draft::Draft7, &json!({"not": {"type": "object", "propertyNames": {"maxLength": 3}}}),
    Draft::Draft4, &json!({"type": "null"});
    "a limit on key length under a negated object against draft 4"
)]
#[test_case(
    Draft::Draft202012, &json!({"not": {"type": "object", "patternProperties": {"^x": {"type": "array", "contains": {"type": "string"}, "minContains": 2}}}}),
    Draft::Draft7, &json!({"type": "null"});
    "a count under patternProperties of a negated object against draft 7"
)]
fn subtract_declines_a_difference_the_earlier_draft_cannot_write(
    left_draft: Draft,
    left: &Value,
    right_draft: Draft,
    right: &Value,
) {
    assert!(matches!(
        under(left_draft, left).subtract(&under(right_draft, right)),
        Err(CanonicalizationError::UnsupportedResult)
    ));
}

// What the earlier draft has keywords for is written under it, at any depth.
#[test_case(
    &json!({"type": "object", "propertyNames": {"enum": ["a", "b"]}}),
    &json!({
        "$schema": "http://json-schema.org/draft-04/schema#",
        "type": "object",
        "properties": {"a": {}, "b": {}},
        "additionalProperties": false
    });
    "a set of key names"
)]
fn subtract_writes_a_nested_difference_under_draft_4(left: &Value, expected: &Value) {
    let difference = under(Draft::Draft7, left)
        .subtract(&under(Draft::Draft4, &json!({"type": "null"})))
        .expect("subtracts");
    assert_eq!(&difference.to_json_schema(), expected);
}

#[test_case(
    &json!({"type": "array", "allOf": [{"not": {"type": "array", "uniqueItems": true}}]});
    "array repeat requirement"
)]
fn negate_accepts_exactly_what_the_source_rejects(schema: &Value) {
    let negation = canonicalize(schema)
        .expect("canonicalizes")
        .negate()
        .expect("negates")
        .to_json_schema();
    let source = jsonschema::validator_for(schema).expect("source builds");
    let negation = jsonschema::validator_for(&negation).expect("negation builds");
    for instance in [
        json!(null),
        json!(true),
        json!(1),
        json!(2),
        json!(4),
        json!(5),
        json!(1.0),
        json!(2.0),
        json!(1.5),
        json!("abcd"),
        json!("abcde"),
        json!([]),
        json!(["a"]),
        json!(["a", "b", "c"]),
        json!(["a", "a"]),
        json!(["a", 1]),
        json!([1]),
        json!([1, 1]),
        json!({}),
        json!({"a": 1}),
        json!({"inner": 3}),
        json!({"inner": {}}),
        json!({"inner": {"x": "s"}}),
        json!({"inner": {"x": 1}}),
        json!({"a": {"a": 1}}),
        json!({"a": {"a": {}}}),
        json!({"next": "a"}),
        json!({"next": {"next": 1}}),
        json!([[1]]),
        json!([["a"]]),
    ] {
        assert_ne!(
            source.is_valid(&instance),
            negation.is_valid(&instance),
            "{instance} lands on the same side of both"
        );
    }
}

// A `Raw` operand raises `UnsupportedOperand`, not `UnsupportedResult`.
#[test]
fn negate_rejects_an_unsupported_schema() {
    assert!(matches!(
        canonicalize(&unsupported())
            .expect("canonicalizes")
            .negate(),
        Err(CanonicalizationError::UnsupportedOperand)
    ));
}

// What `negate` declines is contract: a caller sizes its fallback on it, so widening it is a
// visible change.
#[test_case(
    &json!({
        "$defs": {"A": {"not": {"$ref": "#/$defs/A"}}},
        "$ref": "#/$defs/A"
    });
    "reference through its own negation"
)]
fn negate_declines(schema: &Value) {
    assert!(matches!(
        canonicalize(schema).expect("canonicalizes").negate(),
        Err(CanonicalizationError::UnsupportedResult)
    ));
}

// A definition whose `if` reads it back is for the validator to decide, not the algebra, so
// negation excludes the pointer whole - as it does for a choice reading its own target.
#[test]
fn a_condition_reading_its_own_definition_is_excluded_whole() {
    let ill_founded = canonicalize(&json!({
        "$defs": {"t": {
            "if": {"$ref": "#/$defs/t"},
            "then": {"type": "array"},
            "else": {"type": "null"}
        }},
        "$ref": "#/$defs/t"
    }))
    .expect("canonicalizes");
    let negated = ill_founded.negate().expect("negates");
    let (whole, negation) = (
        validator_for(&ill_founded.to_json_schema()).expect("builds"),
        validator_for(&negated.to_json_schema()).expect("builds"),
    );
    for instance in [json!(null), json!([1]), json!({}), json!("x"), json!(1)] {
        assert_eq!(
            !whole.is_valid(&instance),
            negation.is_valid(&instance),
            "the negation disagrees on {instance}\n  negation = {}",
            negated.to_json_schema()
        );
    }
}

// A pointer whose target is still being parsed stays symbolic, and the surrounding cycle leaves
// its negation inexpressible at every later attempt too.
#[test]
fn a_negated_pointer_reaching_a_cycle_stays_symbolic() {
    let schema = canonicalize(&json!({
        "$defs": {
            "K": {"type": "object", "properties": {"m": {"$ref": "#/$defs/M"}}},
            "M": {"not": {"$ref": "#/$defs/K"}}
        },
        "$ref": "#/$defs/M"
    }))
    .expect("canonicalizes");
    let named = schema.definition("#/$defs/M").expect("named");
    let CanonicalView::Not(inner) = named.view() else {
        panic!("the negated pointer stays symbolic, got {:?}", named.kind());
    };
    assert_eq!(inner.kind(), CanonicalKind::Reference);
    assert!(matches!(
        inner.negate(),
        Err(CanonicalizationError::UnsupportedResult)
    ));
}

#[test_case(&json!({"enum": ["a", "b"]}); "string value set")]
#[test_case(&json!({"type": "object", "additionalProperties": {"type": "string"}}); "an additionalProperties schema")]
fn negate_is_an_involution(schema: &Value) {
    let canonical = canonicalize(schema).expect("canonicalizes");
    let doubled = canonical
        .negate()
        .expect("negates")
        .negate()
        .expect("negates back");
    assert_eq!(doubled, canonical);
}

// A required key the requirement accepts cannot itself hold the violation, and `maxProperties`
// gives it no room for a second key to hold it instead: no object can validate.
#[test_case(
    &json!({"type": "object", "maxProperties": 2, "minProperties": 1, "required": ["a"],
            "properties": {"a": {"type": "string"}},
            "not": {"type": "object", "propertyNames": {"enum": ["a", "b"]}}}),
    Satisfiability::Yes;
    "a second slot accepts the violating key"
)]
#[test_case(
    &json!({"type": "object", "maxProperties": 1, "required": ["a"],
            "properties": {"a": {"type": "integer"}},
            "not": {"type": "object", "properties": {"a": {"type": "integer"}},
                    "additionalProperties": {"type": "string"}}}),
    Satisfiability::No;
    "no room for the undeclared-value-fails requirement beyond the required key"
)]
fn a_required_key_the_requirement_accepts_needs_room_for_another(
    schema: &Value,
    expected: Satisfiability,
) {
    let canonical = canonicalize(schema).expect("canonicalizes");
    assert_eq!(canonical.satisfiability(), expected);
}

// An object using the extra slot from the second case above validates.
#[test]
fn the_extra_slot_accepts_a_validating_instance() {
    let schema = json!({"type": "object", "maxProperties": 2, "minProperties": 1, "required": ["a"],
        "properties": {"a": {"type": "string"}},
        "not": {"type": "object", "propertyNames": {"enum": ["a", "b"]}}});
    let validator = validator_for(&schema).expect("builds");
    assert!(validator.is_valid(&json!({"a": "x", "c": 1})));
}

// The required key "c" already breaks the schema the requirement names on its own, so the merge
// above removes the requirement entirely and the leaf is satisfiable with just that one key.
#[test]
fn the_merged_required_key_accepts_a_validating_instance() {
    let schema = json!({"type": "object", "maxProperties": 1, "minProperties": 1, "required": ["c"],
        "properties": {"a": {"type": "string"}},
        "not": {"type": "object", "propertyNames": {"enum": ["a", "b"]}}});
    let validator = validator_for(&schema).expect("builds");
    assert!(validator.is_valid(&json!({"c": 1})));
}

// "a" definitely satisfies the requirement, but "z" only might: whether the custom format rejects
// it is unknown to the checker, so the requirement still needs a candidate and must survive. A
// caller registering a checker that fails "z" makes it the violator, so the leaf stays satisfiable.
#[test]
fn a_required_key_left_undecided_keeps_the_requirement_from_merging() {
    let schema = json!({"type": "object", "maxProperties": 2, "required": ["a", "z"],
    "properties": {"a": {}, "z": {}},
    "not": {"type": "object", "propertyNames": {"anyOf": [
        {"const": "a"}, {"format": "custom-uncheckable"}
    ]}}});
    let canonical = options()
        .should_validate_formats(true)
        .canonicalize(&schema)
        .expect("canonicalizes");
    assert_ne!(canonical.satisfiability(), Satisfiability::No);
    let validator = ::jsonschema::options()
        .with_format("custom-uncheckable", |text: &str| text != "z")
        .should_validate_formats(true)
        .build(&schema)
        .expect("builds");
    assert!(validator.is_valid(&json!({"a": 1, "z": 2})));
}

// "a" is name-covered by the requirement's scope, so it cannot hold the value-side violation, but
// "z" is outside that scope and matches no pattern - it can hold it, so the requirement must
// survive.
#[test]
fn a_required_key_outside_the_requirement_names_keeps_it_from_merging() {
    let schema = json!({"type": "object", "maxProperties": 2, "required": ["a", "z"],
        "properties": {"a": {}, "z": {"type": "integer"}},
        "not": {"type": "object", "properties": {"a": {}},
                "additionalProperties": {"type": "string"}}});
    let canonical = canonicalize(&schema).expect("canonicalizes");
    assert_ne!(canonical.satisfiability(), Satisfiability::No);
    let validator = validator_for(&schema).expect("builds");
    assert!(validator.is_valid(&json!({"a": 1, "z": 5})));
}

// A fanning-out $ref graph must complete quickly (bailing to Raw via the merge budget), not hang.
#[test]
fn unevaluated_properties_beside_a_fanout_reference_graph_does_not_blow_up() {
    let depth = 24;
    let mut defs = serde_json::Map::new();
    defs.insert("d24".to_string(), json!({"type": "integer"}));
    for level in (0..depth).rev() {
        defs.insert(
            format!("d{level}"),
            json!({"allOf": [
                {"$ref": format!("#/$defs/d{}", level + 1)},
                {"$ref": format!("#/$defs/d{}", level + 1)}
            ]}),
        );
    }
    let schema = json!({
        "$defs": defs,
        "$ref": "#/$defs/d0",
        "unevaluatedProperties": false
    });
    let canonical = canonicalize(&schema).expect("canonicalizes without erroring");
    assert_eq!(canonical.kind(), CanonicalKind::Raw);
}

// A $ref target the cover computation cannot fully evaluate - either it fetches raw JSON that isn't
// a schema (only reachable via an external registry resource, which bypasses the inline metaschema
// check `$defs` gets), or it declares a different draft - both leave the document Raw.
#[test_case(&json!(5), "unevaluatedProperties"; "non-schema property target")]
#[test_case(
    &json!({"$schema": "http://json-schema.org/draft-07/schema#", "type": "object"}),
    "unevaluatedProperties";
    "cross-draft property target"
)]
fn unevaluated_cover_over_an_unresolvable_registry_target_stays_raw(target: &Value, keyword: &str) {
    let registry = Registry::new()
        .add("https://example.com/target", target)
        .expect("resource URI is valid")
        .prepare()
        .expect("registry prepares");
    let mut document = Map::new();
    document.insert("$ref".to_string(), json!("https://example.com/target"));
    document.insert(keyword.to_string(), json!(false));
    let document = Value::Object(document);
    let canonical = options()
        .with_draft(Draft::Draft202012)
        .with_registry(&registry)
        .canonicalize(&document)
        .expect("canonicalizes");

    assert_eq!(canonical.kind(), CanonicalKind::Raw);
    assert_eq!(canonical.to_json_schema(), document);
}

// A member the receiver accepts as `1` but not as `1.0` is no refutation: under Draft 4 the
// intersection pins a whole number to its integer form, which the member outlives by matching
// the decimal one too - and the member itself is accepted all the same.
#[test_case(&json!({"not": {"type": "integer", "minimum": -2}}), &json!({"enum": [-3]}), Containment::Yes; "a member below a negated minimum")]
#[test_case(&json!({"not": {"type": "integer", "minimum": 3}}), &json!({"enum": [5]}), Containment::No; "a member the receiver turns away")]
fn draft_4_covers_a_member_of_a_negated_integer_window(
    left: &Value,
    right: &Value,
    expected: Containment,
) {
    let canonicalize = |schema: &Value| {
        options()
            .with_draft(Draft::Draft4)
            .canonicalize(schema)
            .expect("canonicalizes")
    };
    let left = canonicalize(left);
    let right = canonicalize(right);
    assert_eq!(left.covers(&right).expect("covers"), expected);
}

// A `true`/`false` result is returned directly: hiding it behind a `$ref`
// reads as undecided to every emptiness check above it.
#[test]
fn an_intersection_a_pointer_decides_keeps_its_result_readable() {
    let everything = canonicalize(&json!(true)).expect("canonicalizes");
    let pointer =
        canonicalize(&json!({"$defs": {"X": true}, "$ref": "#/$defs/X"})).expect("canonicalizes");

    // `true and A` is `A`, so the pointer is returned unchanged - and reads as decided all the
    // same, since every query reads through the schema it names.
    let intersection = everything.intersect(&pointer).expect("intersects");
    assert_eq!(intersection.kind(), CanonicalKind::Reference);
    assert_eq!(intersection.satisfiability(), Satisfiability::Yes);
    assert_eq!(
        intersection,
        pointer.intersect(&everything).expect("intersects")
    );
}

// `#` names the document root, which is no entry of the map: reading through the pointer is reading
// the root itself.
#[test]
fn satisfiability_reads_through_a_pointer_at_the_document_root() {
    let canonical = canonicalize(&json!({
        "type": "object",
        "properties": {"p": {"$ref": "#/$defs/x"}},
        "$defs": {"x": {"$ref": "#"}}
    }))
    .expect("canonicalizes");

    let alias = canonical
        .definition("#/$defs/x")
        .expect("the alias is a definition");
    assert_eq!(alias.kind(), CanonicalKind::Reference);
    assert_eq!(alias.satisfiability(), Satisfiability::Yes);
}

// Two nodes written the same way and reading the same bodies are one schema whichever documents
// they came out of - and two reading different bodies are not.
#[test]
fn nodes_are_ordered_by_the_part_of_their_document_they_read() {
    let pointer = |target: Value| {
        canonicalize(&json!({"$ref": "#/$defs/x", "$defs": {"x": target}})).expect("canonicalizes")
    };
    let strings = pointer(json!({"type": "string"}));
    let integers = pointer(json!({"type": "integer"}));

    assert_eq!(strings.cmp(&strings.clone()), Ordering::Equal);
    assert_ne!(strings.cmp(&integers), Ordering::Equal);
    assert_ne!(strings, integers);
}

// What a purely in-place reference cycle accepts is left to the validator, not the algebra, so the
// choice is excluded whole rather than taken apart - the way its `anyOf` and `allOf` siblings are.
#[test]
fn a_choice_reading_its_own_target_is_excluded_whole() {
    let ill_founded = canonicalize(&json!({
        "$defs": {"x": {"oneOf": [{"$ref": "#/$defs/x"}, {"type": "object", "required": ["a"]}]}},
        "$ref": "#/$defs/x"
    }))
    .expect("canonicalizes");
    let negated = ill_founded.negate().expect("negates");
    let (whole, negation) = (
        validator_for(&ill_founded.to_json_schema()).expect("builds"),
        validator_for(&negated.to_json_schema()).expect("builds"),
    );
    for instance in [
        json!({"a": 1}),
        json!({"b": 2}),
        json!("x"),
        json!(5),
        json!(null),
    ] {
        assert_eq!(
            !whole.is_valid(&instance),
            negation.is_valid(&instance),
            "the negation disagrees on {instance}\n  negation = {}",
            negated.to_json_schema()
        );
    }
    // A difference does not replace the root, so its negation may stay symbolic under `not` -
    // which is exact, and leaves what the cycle accepts to the validator that walks it.
    let anything = canonicalize(&json!(true)).expect("canonicalizes");
    let difference = anything.subtract(&ill_founded).expect("subtracts");
    let (source, negation) = (
        validator_for(&ill_founded.to_json_schema()).expect("builds"),
        validator_for(&difference.to_json_schema()).expect("builds"),
    );
    for instance in [
        json!({"a": 1}),
        json!({"b": 2}),
        json!("x"),
        json!(5),
        json!(null),
    ] {
        assert_eq!(
            !source.is_valid(&instance),
            negation.is_valid(&instance),
            "the difference disagrees on {instance}"
        );
    }

    // A choice naming a target off the negation path still has one.
    let guarded = canonicalize(&json!({
        "$defs": {"t": {"type": "string"}},
        "oneOf": [{"$ref": "#/$defs/t"}, {"type": "integer"}]
    }))
    .expect("canonicalizes");
    guarded.negate().expect("negates");
}

// `#` names a root, so two nodes written the same way in documents that bind it differently are not
// the same schema.
#[test]
fn nodes_binding_different_roots_are_told_apart() {
    let version = |extra: Value| {
        let root = with_keywords(
            json!({
                "$defs": {"e": {"$ref": "#"}},
                "type": "object",
                "properties": {"e": {"$ref": "#/$defs/e"}}
            }),
            &extra,
        );
        canonicalize(&root)
            .expect("canonicalizes")
            .definition("#/$defs/e")
            .expect("the entry is a definition")
    };
    let narrow = version(json!({"maxProperties": 1}));
    let wide = version(json!({"minProperties": 1}));

    assert_eq!(narrow.kind(), CanonicalKind::Reference);
    assert_ne!(narrow, wide);
    assert_ne!(narrow.cmp(&wide), Ordering::Equal);
    assert_eq!(narrow, narrow.clone());
}

// Renaming rewrites whatever holds the reference, so the result is the same wherever in a document
// the edited entry is reached from.
#[test_case(
    &json!({"$defs": {"held": {"type": "object", "additionalProperties": {"$ref": "#/$defs/x"}},
                      "x": {"type": "TYPE"}},
            "$ref": "#/$defs/held"});
    "reached through additionalProperties"
)]
#[test_case(
    &json!({"$defs": {"held": {"not": {"type": "object",
                                       "additionalProperties": {"$ref": "#/$defs/x"}}},
                      "x": {"type": "TYPE"}},
            "$ref": "#/$defs/held"});
    "reached through a requirement a negation left"
)]
// A node holding no renamed reference comes back exactly as it was, whatever shape holds it.
#[test_case(
    &json!({
        "$defs": {
            "x": {"type": "TYPE"},
            "held": {"type": "object", "properties": {"p": {"$ref": "#/$defs/x"}}},
            "other": {"type": "object", "required": ["z"]},
            // Neither reaches `x`, so neither is renamed - one symbolic, one a choice.
            "negated": {"not": {"$ref": "#/$defs/other"}},
            "chosen": {"oneOf": [{"$ref": "#/$defs/other"}, {"type": "integer"}]}
        },
        "anyOf": [{"$ref": "#/$defs/held"}, {"$ref": "#/$defs/negated"}, {"$ref": "#/$defs/chosen"}]
    });
    "beside entries that do not reach it"
)]
// A negation the form keeps symbolic still holds a reference of its own, which the rename rewrites.
#[test_case(
    &json!({
        "$defs": {
            "r": {"type": "object", "properties": {"a": {"$ref": "#/$defs/r"}}},
            "x": {"type": "object", "patternProperties": {"^a": {"type": "TYPE"}}},
            // One negation over an entry the rename leaves alone, one over the edited entry.
            "held": {"allOf": [{"not": {"$ref": "#/$defs/r"}}, {"not": {"$ref": "#/$defs/x"}}]}
        },
        "$ref": "#/$defs/held"
    });
    "reached through a symbolic negation"
)]
fn an_edited_entry_is_renamed_apart_wherever_it_is_reached_from(shape: &Value) {
    let version = |ty: &str| -> Value {
        serde_json::from_str(&shape.to_string().replace("TYPE", ty)).expect("a schema")
    };
    let (old_source, new_source) = (version("integer"), version("string"));
    let old = canonicalize(&old_source).expect("canonicalizes");
    let new = canonicalize(&new_source).expect("canonicalizes");

    // Both maps bind `#/$defs/x`: renaming one renames every entry that reaches it.
    let difference = old.subtract(&new).expect("subtracts");
    assert_combination_parity(
        &old_source,
        &new_source,
        &difference,
        |old, new| old && !new,
        &[
            json!(1),
            json!("a"),
            json!(null),
            json!({}),
            json!({"p": 1}),
            json!({"p": "a"}),
            json!({"a": 1}),
            json!({"a": "s"}),
            json!({"b": 1}),
            json!({"z": 1}),
            json!([1]),
            json!(["a"]),
        ],
    );
    // Which side gives way is read off the two bodies, so operand order changes nothing.
    assert_eq!(
        old.union(&new).expect("unions"),
        new.union(&old).expect("unions")
    );
}

fn document_read_back_by_a_resource(ty: &str) -> Value {
    json!({
        "$id": "https://example.com/root",
        "properties": {"x": {"$ref": "https://example.com/shared"}, "y": {"$ref": "#/$defs/a"}},
        "$defs": {"a": {"type": ty}}
    })
}

// A resource is named by its URI rather than by a key private to one document, so two documents
// resolving one to different schemas disagree about the resource itself and cannot be combined.
// Telling the two definitions of `a` apart would rename the pointer inside the shared resource.
#[test_case(
    document_read_back_by_a_resource,
    |ty| vec![
        (
            "https://example.com/shared",
            json!({"type": "object", "properties": {"z": {"$ref": "https://example.com/root#/$defs/a"}}}),
        ),
        ("https://example.com/root", document_read_back_by_a_resource(ty)),
    ];
    "one resource reading a definition of each document"
)]
fn operands_resolving_one_resource_two_ways_are_refused(
    document: fn(&str) -> Value,
    resources: fn(&str) -> Vec<(&'static str, Value)>,
) {
    let canonicalize = |ty: &str| {
        let registry = resources(ty)
            .into_iter()
            .fold(Registry::new(), |registry, (uri, resource)| {
                registry
                    .add(uri, resource)
                    .expect("the resource URI is valid")
            })
            .prepare()
            .expect("the registry prepares");
        options()
            .with_registry(&registry)
            .canonicalize(&document(ty))
            .expect("canonicalizes")
    };
    let left = canonicalize("string");
    let right = canonicalize("integer");

    for outcome in [
        left.intersect(&right).map(|_| ()),
        left.union(&right).map(|_| ()),
        left.subtract(&right).map(|_| ()),
        left.covers(&right).map(|_| ()),
    ] {
        assert!(matches!(
            outcome,
            Err(CanonicalizationError::IncompatibleOperands(
                OperandMismatch::Definitions
            ))
        ));
    }
}

// A private name marks a body the document wrote itself, which is what makes renaming it apart
// safe. Pruning drops the body; a marker left behind would let the next operation adopt a
// retrieved resource under that name, and two documents reading that resource differently would
// then rename apart instead of refusing.
#[test]
fn a_pruned_private_name_does_not_launder_a_retrieved_resource() {
    fn shared(ty: &str) -> Value {
        json!({"$id": "https://example.com/shared", "type": "object",
               "properties": {"self": {"$ref": "https://example.com/shared"}, "v": {"type": ty}}})
    }
    fn retrieved(source: &Value) -> CanonicalSchema {
        let registry = Registry::new()
            .add("https://example.com/shared", source)
            .expect("the resource URI is valid")
            .prepare()
            .expect("the registry prepares");
        options()
            .with_registry(&registry)
            .canonicalize(&json!({"$ref": "https://example.com/shared"}))
            .expect("canonicalizes")
    }

    let (first, second) = (shared("string"), shared("integer"));
    assert!(matches!(
        retrieved(&first).union(&retrieved(&second)),
        Err(CanonicalizationError::IncompatibleOperands(
            OperandMismatch::Definitions
        ))
    ));

    // A document writing that URI itself, intersected down to a form naming it no longer.
    let written = canonicalize(&json!({
        "$defs": {"x": {"$id": "https://example.com/shared", "type": "boolean"}},
        "anyOf": [{"$ref": "https://example.com/shared"}, {"type": "integer"}]
    }))
    .expect("canonicalizes");
    let pruned = written
        .intersect(&canonicalize(&json!({"type": "integer"})).expect("canonicalizes"))
        .expect("intersects");
    assert_eq!(pruned.definitions().count(), 0);

    let adopted = |source: &Value| pruned.union(&retrieved(source)).expect("unions");
    assert!(matches!(
        adopted(&first).union(&adopted(&second)),
        Err(CanonicalizationError::IncompatibleOperands(
            OperandMismatch::Definitions
        ))
    ));
}

#[test]
fn offline_refuses_remote_references() {
    let schema = json!({"$ref": "https://example.com/schema.json"});
    let error = options()
        .offline()
        .canonicalize(&schema)
        .expect_err("must refuse to fetch");
    assert_eq!(
        error.to_string(),
        "Resource 'https://example.com/schema.json' is not present in a registry \
         and retrieving it failed: Retrieval is disabled, cannot fetch \
         https://example.com/schema.json"
    );
}

// Each node keeps within its own case budget; the product across nesting levels is what the
// run-level budget caps, so the document stays raw instead of splitting for seconds.
#[test]
fn nested_conditional_splits_past_the_run_budget_stay_raw() {
    let dependent = json!({
        "a": {"properties": {"a1": {}}},
        "b": {"properties": {"b1": {}}},
        "c": {"properties": {"c1": {}}},
        "d": {"properties": {"d1": {}}}
    });
    let mut schema = json!({
        "type": "object",
        "dependentSchemas": dependent,
        "unevaluatedProperties": false
    });
    // Sixteen cases per level: 16 + 256 + 4096 variants, past what one run may spend.
    for _ in 0..2 {
        schema = json!({
            "type": "object",
            "properties": {"x": schema},
            "dependentSchemas": dependent,
            "unevaluatedProperties": false
        });
    }
    let canonical = canonicalize(&schema).expect("canonicalizes");
    assert_eq!(canonical.kind(), CanonicalKind::Raw);
}

#[test_case(
    &json!({"type": "string", "pattern": r"^\d+$", "enum": ["3", "٣", "x"]}),
    PatternSyntax::Engine,
    &json!({"enum": ["3", "٣"]});
    "engine digit class"
)]
#[test_case(
    &json!({"type": "string", "format": "regex", "enum": ["(?P<name>a)", "(?<=a)b"]}),
    PatternSyntax::Ecma262,
    &json!({"const": "(?<=a)b"});
    "ecma 262 regex format"
)]
#[test_case(
    &json!({"type": "string", "format": "regex", "enum": ["(?P<name>a)", "(?<=a)b"]}),
    PatternSyntax::Engine,
    &json!({"const": "(?P<name>a)"});
    "engine regex format"
)]
#[test_case(
    &json!({"type": "object", "patternProperties": {"^foo$": {"type": "string"}}}),
    PatternSyntax::Engine,
    &json!({"type": "object", "patternProperties": {"^foo$": {"type": "string"}}});
    "engine exact key"
)]
fn pattern_syntax(schema: &Value, syntax: PatternSyntax, expected: &Value) {
    let canonical = options()
        .should_validate_formats(true)
        .with_pattern_options(PatternOptions::regex().syntax(syntax))
        .canonicalize(schema)
        .expect("canonicalizes");
    let mut output = canonical.to_json_schema();
    output.as_object_mut().expect("an object").remove("$schema");
    assert_eq!(&output, expected);
}

#[test]
fn regex_word_boundary_in_a_constant() {
    let canonical = options()
        .with_pattern_options(PatternOptions::regex())
        .canonicalize(&json!({"const": "aβ", "pattern": r"^a\b"}))
        .expect("canonicalizes");
    assert_eq!(canonical.satisfiability(), Satisfiability::Yes);
}

// Only the default engine reads a letter outside ASCII as a word character.
#[test_case(|| options().with_pattern_options(PatternOptions::regex()), Containment::No; "regex engine")]
fn word_boundary_beside_a_letter_outside_ascii(
    options: fn() -> CanonicalizeOptions<'static>,
    expected: Containment,
) {
    let canonical = |pattern: &str| {
        options()
            .canonicalize(&json!({"type": "string", "pattern": pattern}))
            .expect("canonicalizes")
    };
    let covers = canonical("^a[^\u{E9}]").covers(&canonical(r"^a\b."));
    assert_eq!(covers.expect("decides"), expected);
}

// The fancy-regex engine reads its own syntax with its own parser, so no length is derived there.
#[test_case(options(), Satisfiability::No; "default engine")]
#[test_case(
    options().with_pattern_options(PatternOptions::regex().syntax(PatternSyntax::Engine)),
    Satisfiability::No;
    "regex engine syntax"
)]
#[test_case(
    options().with_pattern_options(PatternOptions::fancy_regex().syntax(PatternSyntax::Engine)),
    Satisfiability::Unknown(UnknownSatisfiabilityReason::ExampleNotFound);
    "fancy-regex engine syntax"
)]
fn pattern_longer_than_max_length(options: CanonicalizeOptions<'static>, expected: Satisfiability) {
    let canonical = options
        .canonicalize(&json!({"type": "string", "maxLength": 3, "pattern": "^VC-[0-9]{4}$"}))
        .expect("canonicalizes");
    assert_eq!(canonical.satisfiability(), expected);
}

// Each required key takes the first value of a union, so the keys after a wide one still get theirs:
// building every branch of every key would visit more nodes than one walk may.
#[test]
fn a_wide_union_under_every_key_leaves_room_for_the_next_key() {
    // Twelve keys, each a union of ten objects requiring forty keys of their own.
    let branch = |index: usize| {
        let keys: Vec<String> = (0..40).map(|key| format!("b{index}_{key}")).collect();
        let properties: Map<String, Value> = keys
            .iter()
            .enumerate()
            .map(|(value, key)| (key.clone(), json!({"const": value})))
            .collect();
        json!({"type": "object", "required": keys, "properties": properties})
    };
    let branches: Vec<Value> = (0..10).map(branch).collect();
    let keys: Vec<String> = (0..12).map(|key| format!("k{key}")).collect();
    let properties: Map<String, Value> = keys
        .iter()
        .map(|key| (key.clone(), json!({"anyOf": branches})))
        .collect();
    let schema = json!({"type": "object", "required": keys, "properties": properties});
    let canonical = options()
        .with_draft(Draft::Draft202012)
        .canonicalize(&schema)
        .expect("canonicalizes");
    assert_eq!(canonical.satisfiability(), Satisfiability::Yes);
}

// Definitions in each generated `$ref` chain.
#[cfg(not(target_arch = "wasm32"))]
const CHAIN_LENGTH: usize = 1000;
// Stack of the canonicalizing thread: far below what one frame per hop would need.
#[cfg(not(target_arch = "wasm32"))]
const SMALL_STACK_SIZE: usize = 256 * 1024;

#[cfg(not(target_arch = "wasm32"))]
#[derive(Clone, Copy)]
enum ChainLink {
    Bare,
    RequiredKeys,
}

// Definitions `L0` to `L{CHAIN_LENGTH - 1}` each refer to the next; the last is a string.
#[cfg(not(target_arch = "wasm32"))]
fn reference_chain(link: ChainLink) -> Value {
    let mut definitions = Map::new();
    for index in 0..CHAIN_LENGTH {
        let next = if index + 1 < CHAIN_LENGTH {
            json!({"$ref": format!("#/$defs/L{}", index + 1)})
        } else {
            json!({"type": "string"})
        };
        let definition = match link {
            ChainLink::Bare => next,
            ChainLink::RequiredKeys => json!({
                "type": "object",
                "required": ["a", "b"],
                "properties": {"a": next, "b": next}
            }),
        };
        definitions.insert(format!("L{index}"), definition);
    }
    json!({"$defs": definitions, "$ref": "#/$defs/L0"})
}

// Spawning a thread with a set stack size is unsupported on wasm targets.
#[cfg(not(target_arch = "wasm32"))]
#[test_case(ChainLink::Bare; "bare")]
#[test_case(ChainLink::RequiredKeys; "required keys")]
fn long_reference_chain_canonicalizes_on_small_stack(link: ChainLink) {
    let schema = reference_chain(link);
    let mut expected = schema.clone();
    expected["$schema"] = json!("https://json-schema.org/draft/2020-12/schema");
    let emitted = std::thread::Builder::new()
        .stack_size(SMALL_STACK_SIZE)
        .spawn(move || {
            options()
                .with_draft(Draft::Draft202012)
                .canonicalize(&schema)
                .expect("canonicalizes")
                .to_json_schema()
        })
        .expect("the thread starts")
        .join()
        .expect("the thread finishes");
    assert_eq!(emitted, expected);
}

#[cfg(not(target_arch = "wasm32"))]
const NESTING_DEPTH: usize = 1000;

#[cfg(not(target_arch = "wasm32"))]
const LARGE_STACK_SIZE: usize = 64 * 1024 * 1024;

#[cfg(not(target_arch = "wasm32"))]
#[derive(Clone, Copy)]
enum Nesting {
    Properties,
    Items,
    Not,
    AnyOf,
    // Around a `oneOf` and a `not` that keep their references, and a Draft 4 integer `enum`.
    PropertiesAroundReferences,
}

#[cfg(not(target_arch = "wasm32"))]
fn nested_schema(nesting: Nesting) -> Value {
    let mut schema = match nesting {
        Nesting::PropertiesAroundReferences => json!({"type": "object", "properties": {
            "choice": {"oneOf": [{"$ref": "#/definitions/text"}, {"$ref": "#/definitions/word"}]},
            "negated": {"not": {"$ref": "#/definitions/tree"}},
            "count": {"type": "integer", "enum": [1, 2]}
        }}),
        Nesting::Properties | Nesting::Items | Nesting::Not | Nesting::AnyOf => {
            json!({"type": "string"})
        }
    };
    for _ in 0..NESTING_DEPTH {
        schema = match nesting {
            Nesting::Properties | Nesting::PropertiesAroundReferences => {
                json!({"type": "object", "properties": {"child": schema}, "required": ["child"]})
            }
            Nesting::Items => json!({"type": "array", "items": schema, "minItems": 1}),
            Nesting::Not => {
                json!({"type": "object", "not": {"patternProperties": {"^a": schema}}})
            }
            Nesting::AnyOf => json!({"anyOf": [
                {"type": "array", "items": schema, "minItems": 1},
                {"type": "null"}
            ]}),
        };
    }
    if let Nesting::PropertiesAroundReferences = nesting {
        schema["definitions"] = json!({
            "text": {"type": "string"},
            "word": {"type": "string", "minLength": 1},
            "tree": {"type": "object", "properties": {"child": {"$ref": "#/definitions/tree"}}}
        });
    }
    schema
}

// The whole test runs on a large stack, so only the emit under test is held to the small one.
#[cfg(not(target_arch = "wasm32"))]
#[test_case(Nesting::Properties, Draft::Draft202012; "properties")]
#[test_case(Nesting::Items, Draft::Draft202012; "items")]
#[test_case(Nesting::Not, Draft::Draft202012; "not")]
#[test_case(Nesting::AnyOf, Draft::Draft202012; "any of")]
#[test_case(Nesting::PropertiesAroundReferences, Draft::Draft4; "properties around references")]
fn deeply_nested_schema_emits_on_small_stack(nesting: Nesting, draft: Draft) {
    std::thread::Builder::new()
        .stack_size(LARGE_STACK_SIZE)
        .spawn(move || {
            let schema = nested_schema(nesting);
            let canonical = options()
                .with_draft(draft)
                .canonicalize(&schema)
                .expect("canonicalizes");
            let reparsed = std::thread::scope(|scope| {
                std::thread::Builder::new()
                    .stack_size(SMALL_STACK_SIZE)
                    .spawn_scoped(scope, || canonical.to_json_schema())
                    .expect("the thread starts")
                    .join()
                    .expect("the thread finishes")
            });
            let again = options()
                .with_draft(draft)
                .canonicalize(&reparsed)
                .expect("canonicalizes");
            assert_eq!(again, canonical);
        })
        .expect("the thread starts")
        .join()
        .expect("the thread finishes");
}

#[cfg(not(target_arch = "wasm32"))]
fn always_valid_on_small_stack(document: &Value) -> AlwaysValid {
    let prepared = options()
        .with_draft(Draft::Draft202012)
        .prepare(document)
        .expect("prepares");
    std::thread::scope(|scope| {
        std::thread::Builder::new()
            .stack_size(SMALL_STACK_SIZE)
            .spawn_scoped(scope, || prepared.always_valid())
            .expect("the thread starts")
            .join()
            .expect("the thread finishes")
    })
}

#[cfg(not(target_arch = "wasm32"))]
#[test_case(Nesting::Properties; "properties")]
#[test_case(Nesting::Items; "items")]
#[test_case(Nesting::Not; "not")]
#[test_case(Nesting::AnyOf; "any of")]
fn always_valid_reads_deeply_nested_schema_on_small_stack(nesting: Nesting) {
    std::thread::Builder::new()
        .stack_size(LARGE_STACK_SIZE)
        .spawn(move || {
            let mut schema = nested_schema(nesting);
            schema["minLength"] = json!(0);
            let found = always_valid_on_small_stack(&schema);
            assert_eq!(Vec::from_iter(&found.subschemas), [""; 0]);
            assert_eq!(Vec::from_iter(&found.keywords), ["/minLength"]);
        })
        .expect("the thread starts")
        .join()
        .expect("the thread finishes");
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn always_valid_follows_long_reference_chain_on_small_stack() {
    let mut document = reference_chain(ChainLink::Bare);
    document["$defs"][format!("L{}", CHAIN_LENGTH - 1)] = json!({});
    let found = always_valid_on_small_stack(&document);
    assert_eq!(found.subschemas.len(), CHAIN_LENGTH + 1);
    assert_eq!(found.keywords.len(), CHAIN_LENGTH);
}

// The format stays in the output either way; ignored, it no longer keeps the value beside it.
#[test_case(true, &json!({"type": "string", "format": "only-ok"}); "an ignored format without a checker")]
fn union_reads_an_unknown_format_as_told(ignore_unknown_formats: bool, expected: &Value) {
    let canonical = options()
        .should_validate_formats(true)
        .should_ignore_unknown_formats(ignore_unknown_formats)
        .canonicalize(
            &json!({"anyOf": [{"const": "nope"}, {"type": "string", "format": "only-ok"}]}),
        )
        .expect("canonicalizes");
    let mut expected = expected.clone();
    expected["$schema"] = json!("https://json-schema.org/draft/2020-12/schema");
    assert_eq!(canonical.to_json_schema(), expected);
}

#[test_case(&json!({"type": "string", "not": {"format": "ipv4"}}), Satisfiability::Unknown(UnknownSatisfiabilityReason::ExampleNotFound); "an excluded format")]
#[test_case(&json!({"type": ["string", "null"], "format": "int32"}), Satisfiability::Yes; "a check of numbers on other types")]
#[test_case(&json!({"enum": ["a", "b"], "allOf": [{"not": {"format": "date"}}]}), Satisfiability::Unknown(UnknownSatisfiabilityReason::UnsupportedSchema); "an excluded check beside strings")]
#[test_case(&json!({"const": ["a"], "contains": {"format": "date"}}), Satisfiability::Unknown(UnknownSatisfiabilityReason::UnsupportedSchema); "a check that an item of an array has to pass")]
#[test_case(&json!({"type": "number", "format": "int32"}), Satisfiability::Unknown(UnknownSatisfiabilityReason::UnsupportedSchema); "a check of numbers on numbers")]
#[test_case(&json!({"const": "a", "format": "date", "minLength": 2}), Satisfiability::No; "a check beside a string that is too short")]
#[test_case(&json!({"type": "string", "maxLength": 0, "format": "date"}), Satisfiability::Unknown(UnknownSatisfiabilityReason::ExampleNotFound); "a check of the empty string")]
#[test_case(
    &json!({
        "$schema": "http://json-schema.org/draft-07/schema#",
        "allOf": [{
            "$schema": "https://json-schema.org/draft/2019-09/schema",
            "$id": "https://example.com/date",
            "type": "string",
            "format": "uuid"
        }]
    }),
    Satisfiability::Unknown(UnknownSatisfiabilityReason::ExampleNotFound);
    "a check in a resource of a later draft"
)]
fn satisfiability_reads_custom_formats(schema: &Value, expected: Satisfiability) {
    let canonical = options()
        .should_validate_formats(true)
        .should_ignore_unknown_formats(true)
        .with_custom_format("ipv4")
        .with_custom_format("date")
        .with_custom_format("uuid")
        .with_custom_number_format("int32")
        .canonicalize(schema)
        .expect("canonicalizes");
    assert_eq!(canonical.satisfiability(), expected);
}

#[test_case(Draft::Draft202012, &json!({"type": "integer", "format": "int32"}); "a check of numbers")]
fn custom_formats_stay_in_the_canonical_form(draft: Draft, schema: &Value) {
    let read = |schema: &Value| {
        options()
            .with_draft(draft)
            .should_validate_formats(true)
            .with_custom_format("uuid")
            .with_custom_number_format("int32")
            .canonicalize(schema)
            .expect("canonicalizes")
    };
    let written = read(schema).to_json_schema();
    let mut without_dialect = written.clone();
    without_dialect
        .as_object_mut()
        .expect("an object")
        .remove("$schema");
    assert_eq!(&without_dialect, schema);
    assert_eq!(read(&written), read(schema));
}

#[test_case(&json!({"type": "string", "format": "only-ok", "minLength": 2}), false, Satisfiability::Unknown(UnknownSatisfiabilityReason::ExampleNotFound); "a required format without a checker")]
#[test_case(&json!({"type": "string", "format": "only-ok", "minLength": 2}), true, Satisfiability::Yes; "a required ignored format")]
#[test_case(&json!({"type": "string", "not": {"format": "only-ok"}}), true, Satisfiability::No; "an excluded ignored format")]
fn satisfiability_reads_an_unknown_format_as_told(
    schema: &Value,
    ignore_unknown_formats: bool,
    expected: Satisfiability,
) {
    let canonical = options()
        .should_validate_formats(true)
        .should_ignore_unknown_formats(ignore_unknown_formats)
        .canonicalize(schema)
        .expect("canonicalizes");
    assert_eq!(canonical.satisfiability(), expected);
}

#[test_case(Draft::Draft4)]
#[test_case(Draft::Draft202012)]
fn wide_object_with_its_closed_form_negated_is_satisfiable(draft: Draft) {
    let nested = |outer: usize| {
        let properties: Map<String, Value> = (0..40)
            .map(|inner| (format!("{outer}-{inner}"), json!({"type": "string"})))
            .collect();
        json!({"type": "object", "properties": properties, "additionalProperties": false})
    };
    let definitions: Map<String, Value> =
        (0..30).map(|idx| (idx.to_string(), nested(idx))).collect();
    let properties: Map<String, Value> = (0..30)
        .map(|idx| {
            (
                idx.to_string(),
                json!({"$ref": format!("#/definitions/{idx}")}),
            )
        })
        .collect();
    let canonical = options()
        .with_draft(draft)
        .canonicalize(&json!({
            "definitions": definitions,
            "type": "object",
            "properties": properties,
            "not": {"properties": properties, "additionalProperties": false}
        }))
        .expect("canonicalizes");
    assert_eq!(canonical.satisfiability(), Satisfiability::Yes);
}
