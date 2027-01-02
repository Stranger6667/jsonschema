use std::{
    cmp::Ordering,
    collections::{hash_map::DefaultHasher, BTreeMap, BTreeSet, HashSet},
    hash::{Hash, Hasher},
    ops::Range,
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

#[test_case(&json!({"dependencies": {}, "unevaluatedProperties": false}); "unevaluated properties beside an applicator")]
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
        "$ref": "#/$defs/node",
        "$defs": {"node": {"anyOf": [
            {"properties": {"p": {"contains": {"not": {"anyOf": [{"not": {
                "dependentSchemas": {"p": {"$ref": "#/$defs/node"}},
                "unevaluatedProperties": false
            }}]}}}}},
            {}
        ]}}
    });
    "negated unevaluated properties reaching itself through a reference"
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

// `a` reads every shared definition first, which leaves `b` few reads for its `anyOf`.
#[test]
fn unevaluated_properties_beside_an_any_of_past_the_read_limit() {
    let all_of = |prefix: &str, count: usize| {
        let references: Vec<Value> = (0..count)
            .map(|index| json!({"$ref": format!("#/$defs/{prefix}{index}")}))
            .collect();
        json!({"allOf": references})
    };
    let mut definitions = Map::new();
    for group in 0..100 {
        let prefix = format!("shared{group}-");
        for index in 0..98 {
            definitions.insert(
                format!("{prefix}{index}"),
                json!({"properties": {"shared": {}}}),
            );
        }
        definitions.insert(format!("shared{group}"), all_of(&prefix, 98));
    }
    definitions.insert("shared".to_string(), all_of("shared", 100));
    for index in 0..100 {
        definitions.insert(format!("own{index}"), json!({"properties": {"own": {}}}));
    }
    definitions.insert("own".to_string(), all_of("own", 100));
    assert_validation_parity(
        &json!({
            "properties": {
                "a": {"allOf": [{"$ref": "#/$defs/shared"}], "unevaluatedProperties": false},
                "b": {
                    "allOf": [
                        {"$ref": "#/$defs/shared"},
                        {"anyOf": [{"$ref": "#/$defs/own"}, {"$ref": "#/$defs/own"}]}
                    ],
                    "if": {"required": ["x"]},
                    "then": {"required": ["y"]},
                    "unevaluatedProperties": false
                }
            },
            "$defs": definitions
        }),
        &[
            json!({"b": {"own": 1}}),
            json!({"b": {"shared": 1}}),
            json!({"b": {"other": 1}}),
        ],
    );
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
#[test_case(
    &json!({
        "https://json-schema.org/draft/2020-12/vocab/core": true,
        "https://json-schema.org/draft/2020-12/vocab/applicator": true,
        "https://json-schema.org/draft/2020-12/vocab/unevaluated": true,
        "https://json-schema.org/draft/2020-12/vocab/validation": true,
        "https://json-schema.org/draft/2020-12/vocab/meta-data": true,
        "https://json-schema.org/draft/2020-12/vocab/format-annotation": true,
        "https://json-schema.org/draft/2020-12/vocab/content": true,
        "https://example.com/vocab/units": true
    });
    "a vocabulary beside the standard ones"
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
#[test_case("https://json-schema.org/draft/2020-12/schema"; "draft 2020-12")]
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

#[test_case("http://json-schema.org/draft-04/schema#", None, |meta_schema| json!({"$schema": meta_schema, "type": "integer", "minimum": 1, "exclusiveMinimum": true}); "draft 4")]
#[test_case("http://json-schema.org/draft-06/schema#", None, |meta_schema| json!({"$schema": meta_schema, "type": "integer", "exclusiveMinimum": 1}); "draft 6")]
#[test_case("http://json-schema.org/draft-07/schema#", None, |meta_schema| json!({"$schema": meta_schema, "if": {"type": "string"}, "then": {"minLength": 1}}); "draft 7")]
#[test_case("https://json-schema.org/draft/2019-09/schema", None, |meta_schema| json!({"$schema": meta_schema, "type": "object", "properties": {"a": {"$recursiveRef": "#"}}, "dependentRequired": {"a": ["b"]}}); "draft 2019-09")]
#[test_case("https://json-schema.org/draft/2020-12/schema", None, |meta_schema| json!({"$schema": meta_schema, "type": "object", "properties": {"a": {"$ref": "#"}}, "unevaluatedProperties": false}); "draft 2020-12")]
#[test_case("https://json-schema.org/draft/2020-12/schema", Some(vocabularies_2020_12(&json!({}))), |meta_schema| json!({"$schema": meta_schema, "type": "array", "prefixItems": [{"minimum": 1}]}); "every vocabulary of the draft")]
#[test_case("https://json-schema.org/draft/2020-12/schema", Some(vocabularies_2020_12(&json!({"http://e.invalid/units": false}))), |meta_schema| json!({"$schema": meta_schema, "type": "integer", "minimum": 1}); "an optional vocabulary beside those of the draft")]
#[test_case("https://json-schema.org/draft/2020-12/schema", None, |meta_schema| json!({"properties": {"a": {"$schema": meta_schema, "type": "integer", "minimum": 1}}}); "a subschema")]
#[test_case("http://json-schema.org/draft-04/schema#", None, |meta_schema| json!({"properties": {"a": {"$schema": meta_schema, "type": "string", "minLength": 1, "const": "a"}}}); "a subschema in another draft")]
#[test_case("https://json-schema.org/draft/2020-12/schema", None, |meta_schema| json!({"$ref": "#/$defs/a", "$defs": {"a": {"$schema": meta_schema, "type": "integer", "minimum": 1}}}); "a referenced definition")]
#[test_case("https://json-schema.org/draft/2020-12/schema", None, |meta_schema| json!({"allOf": [{"$schema": meta_schema, "properties": {"a": {"minimum": 1}}}], "unevaluatedProperties": false}); "a branch beside unevaluatedProperties")]
#[test_case("http://json-schema.org/draft-07/schema#", None, |meta_schema| json!({"$ref": "#/x-target", "x-target": {"$schema": meta_schema, "type": "array", "prefixItems": [{"minimum": 1}], "items": {"type": "string"}}}); "a target in another draft under an unknown keyword")]
fn a_custom_meta_schema_reads_as_the_draft_it_builds_on(
    draft: &str,
    vocabulary: Option<Value>,
    schema: fn(&str) -> Value,
) {
    let registry = dialect_registry(draft, vocabulary);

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
    &json!({"$schema": "http://e.invalid/dialect", "minimum": 1});
    "standard vocabularies left out"
)]
#[test_case(
    &json!({
        "https://json-schema.org/draft/2020-12/vocab/core": true,
        "https://json-schema.org/draft/2020-12/vocab/applicator": true
    }),
    &json!({"properties": {"a": {"$schema": "http://e.invalid/dialect", "minimum": 1}}});
    "standard vocabularies left out in a subschema"
)]
#[test_case(
    &json!({
        "https://json-schema.org/draft/2020-12/vocab/core": true,
        "https://json-schema.org/draft/2020-12/vocab/applicator": true
    }),
    &json!({"$ref": "#/$defs/a", "$defs": {"a": {"$schema": "http://e.invalid/dialect", "minimum": 1}}});
    "standard vocabularies left out in a referenced definition"
)]
#[test_case(
    &vocabularies_2020_12(&json!({"http://e.invalid/units": true})),
    &json!({"$schema": "http://e.invalid/dialect", "minimum": 1});
    "a vocabulary beside the standard ones"
)]
#[test_case(
    &vocabularies_2020_12(&json!({"https://json-schema.org/draft/2020-12/vocab/format-assertion": true})),
    &json!({"$schema": "http://e.invalid/dialect", "format": "date"});
    "format as an assertion"
)]
#[test_case(
    &json!({
        "https://json-schema.org/draft/2020-12/vocab/core": true,
        "https://json-schema.org/draft/2020-12/vocab/validation": true
    }),
    &json!({
        "allOf": [{"$schema": "http://e.invalid/dialect", "properties": {"a": {"minimum": 1}}}],
        "unevaluatedProperties": false
    });
    "standard vocabularies left out in a branch beside unevaluatedProperties"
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
    &json!({"$schema": "https://example.com/not-a-dialect", "type": "string"}),
    RawReason::UnknownDialect,
    None;
    "a $schema no dialect matches"
)]
#[test_case(
    &json!({"dependencies": {}, "unevaluatedProperties": false}),
    RawReason::Unmodeled,
    Some("");
    "an unmodeled root names the root"
)]
#[test_case(
    &json!({"oneOf": [{"dependencies": {}, "unevaluatedProperties": false}, {"type": "string"}]}),
    RawReason::Unmodeled,
    Some("/oneOf/0");
    "an unmodeled branch names the branch"
)]
#[test_case(
    &json!({"allOf": [
        {"additionalProperties": {"type": "string"}, "patternProperties": {"^a": {"minLength": 2}}},
        {"additionalProperties": {"type": "string"}, "patternProperties": {"^b": {"maxLength": 5}}}
    ]}),
    RawReason::InexactIntersection,
    None;
    "an intersection the form cannot write exactly"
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
#[test_case(&json!({"enum": ["abc", 1], "pattern": "(?<=ab)c"}), &json!("abc"); "enum under a pattern")]
#[test_case(&json!({"const": "abc", "not": {"pattern": "(?<=ab)c"}}), &json!("abc"); "const under an excluded pattern")]
#[test_case(
    &json!({"required": ["abc"], "patternProperties": {"(?<=ab)c": {}}, "additionalProperties": false}),
    &json!({"abc": 1});
    "required key under a pattern property"
)]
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

// Preparing once and selecting many times must give the same results as the one-shot entry points.
#[test_case(
    &pet_document(),
    &["/$defs/Pet", "/$defs/Tree", "/$defs/Dead", "/$defs/Opaque", "/properties/pet"];
    "definitions of every kind"
)]
#[test_case(
    &json!({
        "$id": "https://example.com/root",
        "properties": {
            "by_pointer": {"$ref": "#/$defs/node"},
            "by_anchor": {"$ref": "#named"},
            "other": {"$ref": "#/$defs/leaf"}
        },
        "$defs": {
            "node": {"$anchor": "named", "type": "object", "properties": {"next": {"$ref": "#/$defs/node"}}},
            "leaf": {"type": "string"}
        }
    }),
    &["/properties/by_pointer", "/properties/by_anchor", "/properties/other", "/$defs/node", "/$defs/leaf"];
    "a recursive definition named by its pointer and by its anchor"
)]
fn prepared_document_returns_what_the_one_shot_entry_points_return(
    document: &Value,
    pointers: &[&str],
) {
    let prepared = options().prepare(document).expect("prepares");

    assert_eq!(
        prepared
            .canonicalize()
            .expect("canonicalizes")
            .to_json_schema(),
        canonicalize(document)
            .expect("canonicalizes")
            .to_json_schema()
    );
    for pointer in pointers {
        assert_eq!(
            prepared
                .canonicalize_at(pointer)
                .expect("canonicalizes")
                .to_json_schema(),
            canonicalize_at(document, pointer)
                .expect("canonicalizes")
                .to_json_schema(),
            "{pointer}"
        );
    }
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

#[test]
fn prepared_document_rejects_the_same_pointers() {
    let document = pet_document();
    let prepared = options().prepare(&document).expect("prepares");

    assert!(matches!(
        prepared.canonicalize_at("/$defs/Missing"),
        Err(CanonicalizationError::PointerNotFound(_))
    ));
    assert!(matches!(
        prepared.canonicalize_at("/$defs/Named/required/0"),
        Err(CanonicalizationError::InvalidSchemaType(_))
    ));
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
#[test_case("/properties/name"; "reference into the resource")]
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
#[test_case("/paths/~1users/post/requestBody/content/application~1json/schema", &json!({"type": "object", "properties": {"name": {"type": "string", "minLength": 1}}}); "reference by id")]
#[test_case("/paths/~1users/put/requestBody/content/application~1json/schema", &json!({"type": "string", "minLength": 1}); "reference by id and pointer")]
#[test_case("/components/schemas/Pet", &json!({"type": "object", "properties": {"name": {"type": "string", "minLength": 1}}}); "pointer to a schema object with id")]
#[test_case("/components/schemas/Pet/properties/name", &json!({"type": "string", "minLength": 1}); "pointer inside a schema object with id")]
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

#[test_case(&json!(true); "with root recursive anchor")]
#[test_case(&json!(false); "without root recursive anchor")]
fn prepared_openapi_document_ignores_root_recursive_anchor(anchor: &Value) {
    let document = json!({
        "openapi": "3.1.0",
        "$recursiveAnchor": anchor,
        "components": {"schemas": {
            "Node": {
                "$schema": "https://json-schema.org/draft/2019-09/schema",
                "$id": "https://example.com/node",
                "$recursiveAnchor": true,
                "type": "object",
                "properties": {"child": {"$recursiveRef": "#"}}
            }
        }}
    });
    let selected = options()
        .with_base_uri("https://example.com/openapi.json")
        .prepare_openapi(&document)
        .expect("prepares")
        .canonicalize_at("/components/schemas/Node")
        .expect("canonicalizes");
    let validator = jsonschema::validator_for(&selected.to_json_schema()).expect("builds");
    assert!(validator.is_valid(&json!({"child": {}})));
    assert!(!validator.is_valid(&json!({"child": 1})));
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

fn canonicalize_prepared_subschema(validate_formats: bool) -> Result<(), CanonicalizationError> {
    read_prepared_schema(validate_formats, |prepared| {
        prepared.canonicalize_at("").map(|_| ())
    })
}

fn find_unsatisfiable(validate_formats: bool) -> Result<(), CanonicalizationError> {
    read_prepared_schema(validate_formats, |prepared| {
        prepared.unsatisfiable().map(|_| ())
    })
}

fn find_unsatisfiable_branches(validate_formats: bool) -> Result<(), CanonicalizationError> {
    read_prepared_schema(validate_formats, |prepared| {
        prepared.unsatisfiable_branches().map(|_| ())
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
#[test_case(canonicalize_prepared_subschema; "subschema of a prepared document")]
#[test_case(find_unsatisfiable; "unsatisfiable subschemas")]
#[test_case(find_unsatisfiable_branches; "unsatisfiable branches")]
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

// An invalid pattern does not hide what else is wrong with the document.
#[test_case(
    &json!({"properties": {"a": {"pattern": "["}, "b": {"minLength": "1"}}}),
    r#"schema validation failed: "[" is not a "regex""#;
    "a keyword of the wrong type after the pattern"
)]
#[test_case(
    &json!({"properties": {"a": {"minLength": "1"}, "b": {"pattern": "["}}}),
    r#"schema validation failed: "1" is not of type "integer""#;
    "a keyword of the wrong type before the pattern"
)]
#[test_case(
    &json!({"properties": {"a": {"$ref": "%zz"}}}),
    r#"schema validation failed: "%zz" is not a "uri-reference""#;
    "a reference that is not a URI"
)]
fn prepare_reports_an_invalid_document(document: &Value, expected: &str) {
    let error = options()
        .with_draft(Draft::Draft7)
        .prepare(document)
        .map(|_| ())
        .expect_err("does not prepare");
    assert_eq!(error.to_string(), expected);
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

#[test_case("https://example.com/api/openapi#/components/schemas/Name"; "pointer by self")]
#[test_case("openapi#/components/schemas/Name"; "relative to self")]
#[test_case("schemas/name"; "relative id against self")]
#[test_case("#/components/schemas/Name"; "pointer in the document")]
fn prepared_openapi_document_resolves_against_self(reference: &str) {
    let document = json!({
        "openapi": "3.2.0",
        "$self": "/api/openapi",
        "components": {"schemas": {
            "Name": {"$id": "schemas/name", "type": "string", "minLength": 1},
            "User": {"properties": {"name": {"$ref": reference}}}
        }}
    });
    let selected = options()
        .with_base_uri("https://example.com/openapi.json")
        .prepare_openapi(&document)
        .expect("prepares")
        .canonicalize_at("/components/schemas/User")
        .expect("canonicalizes");
    let expected =
        canonicalize(&json!({"properties": {"name": {"type": "string", "minLength": 1}}}))
            .expect("canonicalizes");
    assert!(matches!(selected.covers(&expected), Ok(Containment::Yes)));
    assert!(matches!(expected.covers(&selected), Ok(Containment::Yes)));
}

#[test_case(""; "document")]
#[test_case("/openapi"; "version")]
#[test_case("/components/schemas"; "map of schema objects")]
#[test_case("/components/schemas/List/0"; "item of an array in place of a schema object")]
#[test_case("/paths/~1users/get"; "operation")]
#[test_case("/paths/~1users/get/responses/200/content/application~1json"; "media type")]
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

#[test_case(true; "validated")]
#[test_case(false; "not validated")]
fn prepared_openapi_document_validates_formats_when_asked(validate: bool) {
    let schema = json!({"enum": ["abc", "1.1.1.1"], "format": "ipv4"});
    let document = json!({"openapi": "3.1.0", "components": {"schemas": {"Address": schema}}});
    let selected = options()
        .should_validate_formats(validate)
        .prepare_openapi(&document)
        .expect("prepares")
        .canonicalize_at("/components/schemas/Address")
        .expect("canonicalizes");
    let expected = options()
        .should_validate_formats(validate)
        .canonicalize(&schema)
        .expect("canonicalizes");
    assert_eq!(selected.to_json_schema(), expected.to_json_schema());
}

#[test]
fn prepared_openapi_document_reads_patterns_with_the_given_engine() {
    let document = json!({"openapi": "3.1.0", "components": {"schemas": {
        "Suffix": {"type": "string", "pattern": "(?<=a)b"}
    }}});
    let error = options()
        .with_pattern_options(PatternOptions::regex())
        .prepare_openapi(&document)
        .expect("prepares")
        .canonicalize_at("/components/schemas/Suffix")
        .expect_err("No lookbehind in this engine");
    assert!(
        matches!(error, CanonicalizationError::InvalidPattern { .. }),
        "{error}"
    );
}

#[test]
fn prepared_openapi_document_resolves_into_the_registry() {
    let registry = Registry::new()
        .add("https://example.com/name.json", json!({"type": "string"}))
        .expect("accepts")
        .prepare()
        .expect("prepares");
    let document = json!({"openapi": "3.1.0", "components": {"schemas": {
        "Name": {"$ref": "name.json", "minLength": 1}
    }}});
    let selected = options()
        .with_registry(&registry)
        .with_base_uri("https://example.com/openapi.json")
        .prepare_openapi(&document)
        .expect("prepares")
        .canonicalize_at("/components/schemas/Name")
        .expect("canonicalizes");
    let expected = canonicalize(&json!({"type": "string", "minLength": 1})).expect("canonicalizes");
    assert!(matches!(selected.covers(&expected), Ok(Containment::Yes)));
    assert!(matches!(expected.covers(&selected), Ok(Containment::Yes)));
}

#[test]
fn prepared_openapi_document_retrieves_a_reference() {
    let document = json!({"openapi": "3.1.0", "components": {"schemas": {
        "Name": {"$ref": "https://example.com/remote", "minLength": 1}
    }}});
    let selected = options()
        .with_retriever(StaticRetriever)
        .prepare_openapi(&document)
        .expect("prepares")
        .canonicalize_at("/components/schemas/Name")
        .expect("canonicalizes");
    let expected = canonicalize(&json!({"type": "string", "minLength": 1})).expect("canonicalizes");
    assert!(matches!(selected.covers(&expected), Ok(Containment::Yes)));
    assert!(matches!(expected.covers(&selected), Ok(Containment::Yes)));
}

#[test_case("https://example.com/openapi.json"; "uri it was added under")]
#[test_case("https://example.com/sub/openapi.json"; "its self uri")]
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
#[test_case("#name", "Name"; "anchor")]
#[test_case("https://example.com/schemas/user", "User"; "identifier")]
#[test_case("https://example.com/sub/openapi.json#/components/schemas/User", "User"; "self uri")]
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
#[test_case(Draft::Draft202012, &json!({"type": "number", "minimum": 5}); "draft 2020-12")]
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

#[test]
fn prepared_openapi_documents_compare_schema_objects() {
    let old = openapi_document();
    let mut new = openapi_document();
    new["components"]["schemas"]["User"]["required"] = json!(["name", "email"]);
    let pointer = "/paths/~1users/get/responses/200/content/application~1json/schema";
    let old = options()
        .with_base_uri("https://example.com/old.json")
        .prepare_openapi(&old)
        .expect("prepares")
        .canonicalize_at(pointer)
        .expect("canonicalizes");
    let new = options()
        .with_base_uri("https://example.com/new.json")
        .prepare_openapi(&new)
        .expect("prepares")
        .canonicalize_at(pointer)
        .expect("canonicalizes");
    assert!(matches!(old.covers(&new), Ok(Containment::Yes)));
    assert!(matches!(new.covers(&old), Ok(Containment::No)));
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

fn never_conflict() -> UnsatisfiableReason {
    UnsatisfiableReason::Conflict(vec![
        cause("/$defs/Never", &["type"]),
        cause("/$defs/Never", &["minLength", "maxLength"]),
    ])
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
    &json!({"properties": {"a": false}}),
    &[("/properties/a", UnsatisfiableReason::Literal)];
    "written as false"
)]
#[test_case(
    &json!({"properties": {"total": {"type": "integer", "minimum": 10, "maximum": 5}}}),
    &[("/properties/total", UnsatisfiableReason::Conflict(vec![
        cause("/properties/total", &["type"]),
        cause("/properties/total", &["minimum", "maximum"]),
    ]))];
    "crossed integer bounds"
)]
#[test_case(
    &json!({"properties": {"total": {"type": "number", "minimum": 10, "maximum": 5}}}),
    &[("/properties/total", UnsatisfiableReason::Conflict(vec![
        cause("/properties/total", &["type"]),
        cause("/properties/total", &["minimum", "maximum"]),
    ]))];
    "crossed number bounds"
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
    &json!({"properties": {"a": {"enum": []}}}),
    &[("/properties/a", UnsatisfiableReason::Empty(cause("/properties/a", &["enum"])))];
    "an empty enum"
)]
#[test_case(
    &json!({"properties": {"a": {"type": "string", "enum": [1]}}}),
    &[("/properties/a", UnsatisfiableReason::Empty(cause("/properties/a", &["type", "enum"])))];
    "an enum disjoint from its type"
)]
#[test_case(
    &json!({"properties": {"a": {"not": {}}}}),
    &[("/properties/a", UnsatisfiableReason::Empty(cause("/properties/a", &["not"])))];
    "the negation of everything"
)]
#[test_case(
    &json!({"$defs": {"E": false}, "properties": {"a": {"$ref": "#/$defs/E"}}}),
    &[
        ("/$defs/E", UnsatisfiableReason::Literal),
        ("/properties/a", UnsatisfiableReason::Empty(cause("/properties/a", &["$ref"]))),
    ];
    "a reference to an empty definition"
)]
#[test_case(
    &json!({"properties": {"a": {"anyOf": [false, false]}}}),
    &[
        ("/properties/a", UnsatisfiableReason::Empty(cause("/properties/a", &["anyOf"]))),
        ("/properties/a/anyOf/0", UnsatisfiableReason::Literal),
        ("/properties/a/anyOf/1", UnsatisfiableReason::Literal),
    ];
    "a union of empty branches"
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
    &json!({"allOf": [{"type": "string"}, {"type": "integer"}]}),
    &[("", UnsatisfiableReason::Conflict(vec![
        cause("/allOf/0", &["type"]),
        cause("/allOf/1", &["type"]),
    ]))];
    "two branches whose types collide"
)]
#[test_case(
    &json!({"type": "string", "allOf": [{"type": "integer"}]}),
    &[("", UnsatisfiableReason::Conflict(vec![
        cause("", &["type"]),
        cause("/allOf/0", &["type"]),
    ]))];
    "a keyword against a branch"
)]
#[test_case(
    &json!({"allOf": [{"minLength": 1}, {"type": "integer"}], "type": "string"}),
    &[("", UnsatisfiableReason::Conflict(vec![
        cause("", &["type"]),
        cause("/allOf/1", &["type"]),
    ]))];
    "the nearest pair rather than the whole prefix"
)]
#[test_case(
    &json!({
        "$defs": {"S": {"type": "string"}, "I": {"type": "integer"}},
        "allOf": [{"$ref": "#/$defs/S"}, {"$ref": "#/$defs/I"}]
    }),
    &[("", UnsatisfiableReason::Conflict(vec![
        cause("/$defs/S", &["type"]),
        cause("/$defs/I", &["type"]),
    ]))];
    "two referenced definitions whose types collide"
)]
#[test_case(
    &json!({"$defs": {"I": {"type": "integer"}}, "$ref": "#/$defs/I", "type": "string"}),
    &[("", UnsatisfiableReason::Conflict(vec![
        cause("/$defs/I", &["type"]),
        cause("", &["type"]),
    ]))];
    "a reference against its sibling keyword"
)]
#[test_case(
    &json!({
        "$defs": {
            "S": {"type": "string"},
            "I": {"type": "integer"},
            "T": {"allOf": [{"$ref": "#/$defs/S"}, {"$ref": "#/$defs/I"}]}
        },
        "properties": {"a": {"$ref": "#/$defs/T"}}
    }),
    &[
        ("/$defs/T", UnsatisfiableReason::Conflict(vec![
            cause("/$defs/S", &["type"]),
            cause("/$defs/I", &["type"]),
        ])),
        ("/properties/a", UnsatisfiableReason::Empty(cause("/properties/a", &["$ref"]))),
    ];
    "a definition empty only once its references resolve"
)]
#[test_case(
    &json!({
        "$defs": {
            "S": {"type": "string"},
            "E": {"allOf": [{"$ref": "#/$defs/S"}, {"type": "integer"}]},
            "Node": {"type": "object", "properties": {"next": {"$ref": "#/$defs/Node"}}}
        },
        "anyOf": [{"$ref": "#/$defs/Node"}, {"$ref": "#/$defs/E"}]
    }),
    &[
        ("/$defs/E", UnsatisfiableReason::Conflict(vec![
            cause("/$defs/S", &["type"]),
            cause("/$defs/E/allOf/1", &["type"]),
        ])),
        ("/anyOf/1", UnsatisfiableReason::Empty(cause("/anyOf/1", &["$ref"]))),
    ];
    "a definition empty only once its references resolve beside a recursive one"
)]
#[test_case(
    &json!({
        "$defs": {
            "S": {"type": "string"},
            "E": {"allOf": [{"$ref": "#/$defs/S"}, {"type": "integer"}]}
        },
        "anyOf": [{"$ref": "#/$defs/E"}, {}]
    }),
    &[
        ("/$defs/E", UnsatisfiableReason::Conflict(vec![
            cause("/$defs/S", &["type"]),
            cause("/$defs/E/allOf/1", &["type"]),
        ])),
        ("/anyOf/0", UnsatisfiableReason::Empty(cause("/anyOf/0", &["$ref"]))),
    ];
    "a definition empty only once its references resolve beside a branch that accepts everything"
)]
#[test_case(
    &json!({"type": "string", "allOf": [{"type": "integer", "unevaluatedProperties": true}]}),
    &[("", UnsatisfiableReason::Conflict(vec![
        cause("", &["type"]),
        cause("/allOf/0", &["type"]),
    ]))];
    "a branch the parse rewrites"
)]
#[test_case(
    &json!({"properties": {"a": {"type": "object", "required": ["x"], "unevaluatedProperties": false}}}),
    &[
        ("/properties/a", UnsatisfiableReason::Conflict(vec![
            cause("/properties/a", &["type"]),
            cause("/properties/a", &["required", "unevaluatedProperties"]),
        ])),
        ("/properties/a/unevaluatedProperties", UnsatisfiableReason::Literal),
    ];
    "a required key nothing evaluates"
)]
#[test_case(
    &json!({"type": "string", "unevaluatedProperties": true, "allOf": [{"type": "integer"}]}),
    &[("", UnsatisfiableReason::Conflict(vec![
        cause("", &["type"]),
        cause("/allOf/0", &["type"]),
    ]))];
    "a branch inside a node the parse rewrites"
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
    &json!({"properties": {"a": {"if": {"type": "string"}, "then": false, "else": false}}}),
    &[
        ("/properties/a", UnsatisfiableReason::Empty(cause("/properties/a", &["if", "then", "else"]))),
        ("/properties/a/then", UnsatisfiableReason::Literal),
        ("/properties/a/else", UnsatisfiableReason::Literal),
    ];
    "a conditional with nothing on either side"
)]
#[test_case(
    &json!({"properties": {"a": {"oneOf": [{"type": "string"}, {"type": "string"}]}}}),
    &[("/properties/a", UnsatisfiableReason::Empty(cause("/properties/a", &["oneOf"])))];
    "a oneOf no value matches exactly once"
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
#[test_case(
    &json!({"type": "object", "required": ["a"], "dependentSchemas": {"a": false}}),
    &[
        ("", UnsatisfiableReason::Conflict(vec![
            cause("", &["type"]),
            cause("", &["dependentSchemas"]),
            cause("", &["required"]),
        ])),
        ("/dependentSchemas/a", UnsatisfiableReason::Literal),
    ];
    "a required key whose dependent schema accepts nothing"
)]
#[test_case(
    &json!({"properties": {"a": {"type": "array", "minItems": 1, "items": false}}}),
    &[
        ("/properties/a", UnsatisfiableReason::Conflict(vec![
            cause("/properties/a", &["type"]),
            cause("/properties/a", &["items", "minItems"]),
        ])),
        ("/properties/a/items", UnsatisfiableReason::Literal),
    ];
    "an array that must hold an element no schema accepts"
)]
#[test_case(
    &json!({"$defs": {"E": false}, "$ref": "#/$defs/E", "type": "string"}),
    &[
        ("", UnsatisfiableReason::Empty(cause("", &["$ref"]))),
        ("/$defs/E", UnsatisfiableReason::Literal),
    ];
    "a reference to an empty definition beside a sibling"
)]
#[test_case(
    &json!({"$defs": {"I": {"type": "integer"}}, "$ref": "#/$defs/I", "type": "string", "enum": [1]}),
    &[("", UnsatisfiableReason::Empty(cause("", &["type", "enum"])))];
    "siblings empty by themselves beside a reference"
)]
#[test_case(
    &json!({"$defs": {"A": {"type": "string"}}, "$ref": "#/$defs/A", "not": {"$ref": "#/$defs/A"}}),
    &[("", UnsatisfiableReason::Conflict(vec![
        cause("/$defs/A", &["type"]),
        cause("", &["not"]),
    ]))];
    "a reference beside its own negation"
)]
#[test_case(
    &json!({
        "$defs": {"A": {"type": "integer"}, "B": {"minimum": 0}},
        "$ref": "#/$defs/A",
        "$dynamicRef": "#/$defs/B",
        "type": "string"
    }),
    &[("", UnsatisfiableReason::Conflict(vec![
        cause("", &["$ref", "$dynamicRef"]),
        cause("", &["type"]),
    ]))];
    "two reference keywords named together"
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
    &json!({"type": "string", "allOf": [{"$ref": "#"}, {"type": "integer"}]}),
    &[
        ("", UnsatisfiableReason::Conflict(vec![
            cause("", &["type"]),
            cause("/allOf/1", &["type"]),
        ])),
        ("/allOf/0", UnsatisfiableReason::Empty(cause("/allOf/0", &["$ref"]))),
    ];
    "a reference to the empty document root"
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
        "$defs": {"n": false},
        "$ref": "#/$defs/n",
        "if": {"required": ["x"]},
        "then": {"properties": {"y": {"type": "integer"}}},
        "unevaluatedProperties": {"type": "string"}
    }),
    &[
        ("", UnsatisfiableReason::Empty(cause("", &["$ref"]))),
        ("/$defs/n", UnsatisfiableReason::Literal),
    ];
    "an empty reference beside a conditional and unevaluatedProperties"
)]
#[test_case(
    &json!({
        "$defs": {"n": false},
        "$ref": "#/$defs/n",
        "allOf": [{"if": {"required": ["x"]}, "then": {"properties": {"y": {}}}}],
        "unevaluatedProperties": false
    }),
    &[
        ("", UnsatisfiableReason::Empty(cause("", &["$ref"]))),
        ("/$defs/n", UnsatisfiableReason::Literal),
        ("/unevaluatedProperties", UnsatisfiableReason::Literal),
    ];
    "an empty reference beside a conditional branch and unevaluatedProperties"
)]
#[test_case(
    &json!({
        "$defs": {"n": false},
        "$ref": "#/$defs/n",
        "if": {"minItems": 2},
        "then": {"prefixItems": [{"type": "integer"}]},
        "unevaluatedItems": false
    }),
    &[
        ("", UnsatisfiableReason::Empty(cause("", &["$ref"]))),
        ("/$defs/n", UnsatisfiableReason::Literal),
        ("/unevaluatedItems", UnsatisfiableReason::Literal),
    ];
    "an empty reference beside a conditional and unevaluatedItems"
)]
#[test_case(
    &json!({
        "$defs": {"n": false},
        "$ref": "#/$defs/n",
        "anyOf": [{"properties": {"x": {}}}, {"properties": {"y": {}}}],
        "unevaluatedProperties": false
    }),
    &[
        ("", UnsatisfiableReason::Empty(cause("", &["$ref"]))),
        ("/$defs/n", UnsatisfiableReason::Literal),
        ("/unevaluatedProperties", UnsatisfiableReason::Literal),
    ];
    "an empty reference beside a union that accepts values"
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
        "$defs": {"I": {"type": "integer"}},
        "$ref": "#/$defs/I",
        "type": "string",
        "unevaluatedProperties": true
    }),
    &[("", UnsatisfiableReason::Conflict(vec![
        cause("/$defs/I", &["type"]),
        cause("", &["type"]),
    ]))];
    "a reference against its sibling keyword inside a node the parse rewrites"
)]
#[test_case(
    &json!({
        "type": "string",
        "allOf": [{"type": "integer"}],
        "if": {"required": ["x"]},
        "then": {"properties": {"y": {}}},
        "unevaluatedProperties": false
    }),
    &[
        ("", UnsatisfiableReason::Conflict(vec![
            cause("", &["type"]),
            cause("/allOf/0", &["type"]),
        ])),
        ("/unevaluatedProperties", UnsatisfiableReason::Literal),
    ];
    "a keyword against a branch beside a conditional and unevaluatedProperties"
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
        "if": {"required": ["x"]},
        "then": {"type": "string", "properties": {"y": {}}},
        "else": {"type": "integer"},
        "unevaluatedProperties": false
    }),
    &[
        ("", UnsatisfiableReason::Conflict(vec![
            cause("", &["type"]),
            cause("", &["if", "then", "else"]),
        ])),
        ("/unevaluatedProperties", UnsatisfiableReason::Literal),
    ];
    "a keyword against both sides of a conditional beside unevaluatedProperties"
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
#[test_case(
    &json!({
        "type": "string",
        "enum": [1],
        "allOf": [
            {"if": {"properties": {"t": {"const": "a"}}}, "then": {"minLength": 1}},
            {"if": {"properties": {"t": {"const": "b"}}}, "then": {"maxLength": 4}}
        ]
    }),
    &[("", UnsatisfiableReason::Empty(cause("", &["type", "enum"])))];
    "an enum disjoint from its type beside conditionals on one key"
)]
#[test_case(
    &json!({
        "type": "object",
        "required": ["t"],
        "properties": {"t": {"const": "a"}},
        "allOf": [
            {"minProperties": 1},
            {
                "if": {"properties": {"t": {"const": "a"}}, "required": ["t"]},
                "then": {"properties": {"t": {"const": "c"}}}
            },
            {
                "if": {"properties": {"t": {"const": "b"}}, "required": ["t"]},
                "then": {"required": ["k"]}
            }
        ]
    }),
    &[("", UnsatisfiableReason::Conflict(vec![
        cause("", &["type"]),
        cause("", &["properties", "required"]),
        cause("/allOf/0", &[]),
        cause("/allOf/1", &[]),
        cause("/allOf/2", &[]),
    ]))];
    "a conditional on one key against its sibling keywords"
)]
// Siblings the canonical form does not model leave the document raw, which reports nothing.
#[test_case(
    &json!({
        "$defs": {"I": {"type": "integer"}},
        "$ref": "#/$defs/I",
        "dependencies": {},
        "unevaluatedProperties": false
    }),
    &[];
    "an unmodeled document"
)]
#[test_case(
    &json!({
        "$defs": {"I": {"type": "integer"}},
        "properties": {"a": {
            "$ref": "#/$defs/I",
            "type": "string",
            "$schema": "http://json-schema.org/draft-07/schema#"
        }}
    }),
    &[];
    "siblings switching the dialect"
)]
#[test_case(
    &json!({
        "type": "object",
        "required": ["t"],
        "properties": {"t": {"enum": ["a", "b", "c"]}},
        "allOf": [
            {"if": {"properties": {"t": {"const": "a"}}, "required": ["t"]}, "then": {"properties": {"t": {"type": "integer"}}}},
            {"if": {"properties": {"t": {"const": "b"}}, "required": ["t"]}, "then": {"properties": {"t": {"type": "integer"}}}},
            {"if": {"properties": {"t": {"const": "c"}}, "required": ["t"]}, "then": {"properties": {"t": {"type": "integer"}}}}
        ]
    }),
    &[("", UnsatisfiableReason::Conflict(vec![
        cause("", &["type"]),
        cause("", &["properties", "required"]),
        cause("/allOf/0", &[]),
        cause("/allOf/1", &[]),
        cause("/allOf/2", &[]),
    ]))];
    "conditionals on one key that leave it no constant"
)]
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
        "dependentSchemas": {"a": {"required": ["c"]}, "b": {"required": ["d"]}}
    }),
    &[("", UnsatisfiableReason::Conflict(vec![
        cause("", &["type"]),
        cause("", &["dependentSchemas"]),
        cause("", &["required", "maxProperties"]),
    ]))];
    "two dependencies that only fail together"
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
        "type": "object",
        "allOf": [
            {
                "if": {"properties": {"t": {"const": "a"}}, "required": ["t"]},
                "then": false
            },
            {
                "if": {"properties": {"t": {"const": "b"}}, "required": ["t"]},
                "then": {"required": ["x"]}
            }
        ]
    }),
    &[("/allOf/0/then", UnsatisfiableReason::Literal)];
    "a consequent accepting nothing among conditionals on one key"
)]
#[test_case(
    &json!({
        "type": "object",
        "allOf": [
            {
                "if": {"properties": {"t": {"const": "a"}}, "required": ["t"]},
                "then": {"required": ["x"]}
            },
            {
                "if": {"properties": {"t": {"const": "b"}}, "required": ["t"]},
                "then": {"allOf": [{"type": "string"}, {"type": "integer"}]}
            },
            {"properties": {"x": false}}
        ]
    }),
    &[
        ("/allOf/1/then", UnsatisfiableReason::Conflict(vec![
            cause("/allOf/1/then/allOf/0", &["type"]),
            cause("/allOf/1/then/allOf/1", &["type"]),
        ])),
        ("/allOf/2/properties/x", UnsatisfiableReason::Literal),
    ];
    "colliding branches in a consequent among conditionals on one key"
)]
#[test_case(
    &json!({
        "allOf": [
            {"if": {"properties": {"t": {"const": "a"}}}, "then": false},
            {"if": {"properties": {"t": {"const": "b"}}}, "then": {"required": ["x"]}}
        ]
    }),
    &[("/allOf/0/then", UnsatisfiableReason::Literal)];
    "a consequent accepting nothing among conditionals not requiring their key"
)]
#[test_case(
    &json!({
        "if": {"required": ["x"]},
        "then": {"properties": {"y": {}}},
        "else": false,
        "unevaluatedProperties": {"type": "string"}
    }),
    &[("/else", UnsatisfiableReason::Literal)];
    "an alternative accepting nothing beside unevaluatedProperties"
)]
#[test_case(
    &json!({
        "$defs": {"S": {"minProperties": 1}},
        "$ref": "#/$defs/S",
        "properties": {"a": {"allOf": [{"type": "string"}, {"type": "integer"}]}}
    }),
    &[
        ("/properties/a", UnsatisfiableReason::Conflict(vec![
            cause("/properties/a/allOf/0", &["type"]),
            cause("/properties/a/allOf/1", &["type"]),
        ])),
    ];
    "a property beside a reference"
)]
#[test_case(
    &json!({
        "$defs": {"S": {"type": "string"}},
        "properties": {"a": {"allOf": [{"$ref": "#/$defs/S"}, {"type": "integer"}]}},
        "unevaluatedProperties": {"type": "string"}
    }),
    &[
        ("/properties/a", UnsatisfiableReason::Conflict(vec![
            cause("/$defs/S", &["type"]),
            cause("/properties/a/allOf/1", &["type"]),
        ])),
    ];
    "a property empty only once its references resolve beside unevaluatedProperties"
)]
#[test_case(
    &json!({
        "properties": {
            "a": {
                "properties": {"b": {"allOf": [{"type": "string"}, {"type": "integer"}]}},
                "unevaluatedProperties": {"type": "string"}
            }
        },
        "unevaluatedProperties": {"type": "integer"}
    }),
    &[
        ("/properties/a/properties/b", UnsatisfiableReason::Conflict(vec![
            cause("/properties/a/properties/b/allOf/0", &["type"]),
            cause("/properties/a/properties/b/allOf/1", &["type"]),
        ])),
    ];
    "a property of a property beside unevaluatedProperties at both levels"
)]
#[test_case(
    &json!({
        "$schema": "http://json-schema.org/draft-07/schema#",
        "type": "object",
        "required": ["x"],
        "maxProperties": 0,
        "unevaluatedProperties": false
    }),
    &[
        ("", UnsatisfiableReason::Conflict(vec![
            cause("", &["type"]),
            cause("", &["required", "maxProperties"]),
        ])),
    ];
    "unevaluatedProperties in a draft without it"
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
        "$schema": "http://json-schema.org/draft-04/schema#",
        "type": "string",
        "enum": [1],
        "const": "a"
    }),
    &[("", UnsatisfiableReason::Empty(cause("", &["type", "enum"])))];
    "const in a draft without it"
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
    &json!({
        "type": "string",
        "minLength": 2,
        "maxLength": 1,
        "format": "date",
        "contentEncoding": "base64"
    }),
    &[
        ("", UnsatisfiableReason::Conflict(vec![
            cause("", &["type"]),
            cause("", &["minLength", "maxLength"]),
        ])),
    ];
    "string keywords that are annotations"
)]
#[test_case(
    &json!({"$defs": {"E": false}, "$ref": "#/$defs/E", "$recursiveRef": "#"}),
    &[
        ("", UnsatisfiableReason::Empty(cause("", &["$ref"]))),
        ("/$defs/E", UnsatisfiableReason::Literal),
    ];
    "a recursive reference in a draft without it"
)]
#[test_case(
    &json!({
        "properties": {
            "a": {
                "$schema": "http://json-schema.org/draft-07/schema#",
                "type": "object",
                "required": ["x"],
                "maxProperties": 0,
                "unevaluatedProperties": false
            }
        }
    }),
    &[
        ("/properties/a", UnsatisfiableReason::Conflict(vec![
            cause("/properties/a", &["type"]),
            cause("/properties/a", &["required", "maxProperties"]),
        ])),
    ];
    "unevaluatedProperties in a subschema of a draft without it"
)]
#[test_case(
    &json!({
        "$schema": "http://json-schema.org/draft-07/schema#",
        "type": "object",
        "dependencies": {"x": false},
        "allOf": [
            {
                "if": {"properties": {"t": {"const": "a"}}, "required": ["t"]},
                "then": {"required": ["y"]}
            },
            {
                "if": {"properties": {"t": {"const": "b"}}, "required": ["t"]},
                "then": {"required": ["z"]}
            }
        ]
    }),
    &[("/dependencies/x", UnsatisfiableReason::Literal)];
    "a dependency written as false among conditionals on one key"
)]
#[test_case(
    &json!({
        "$defs": {"unread": false},
        "properties": {"a": false},
        "unevaluatedProperties": {"type": "string"}
    }),
    &[("/properties/a", UnsatisfiableReason::Literal)];
    "a definition nothing reads beside unevaluatedProperties"
)]
// `additionalProperties` leaves nothing for `unevaluatedProperties` in the rows below, so the form
// of the document does not depend on it. This one has an `allOf` without an exact form.
#[test_case(
    &json!({
        "$defs": {"S": {"type": "string"}},
        "properties": {"a": false},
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
            "properties": {
                "x": false,
                "y": {"allOf": [{"$ref": "#/$defs/S"}, {"type": "integer"}]}
            }
        }
    }),
    &[("/properties/a", UnsatisfiableReason::Literal)];
    "an unevaluatedProperties without an exact form that changes nothing"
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
    &json!({
        "$defs": {"D": {"properties": {"x": {"$ref": "#/$defs/missing"}}}},
        "properties": {"a": false},
        "additionalProperties": true,
        "unevaluatedProperties": {"$ref": "#/$defs/D"},
        "items": {"minimum": 1},
        "unevaluatedItems": {"$ref": "#/$defs/D", "type": "null"}
    }),
    &[("/properties/a", UnsatisfiableReason::Literal)];
    "references leading nowhere in keywords that change nothing"
)]
#[test_case(
    &reading_item(&json!({"$dynamicRef": "#T", "type": "integer"}), &["item", "strings"]),
    &[];
    "a dynamic reference accepting values in the first of two dynamic scopes"
)]
#[test_case(
    &reading_item(&json!({"$dynamicRef": "#T", "type": "integer"}), &["strings", "item"]),
    &[];
    "a dynamic reference accepting values in the second of two dynamic scopes"
)]
#[test_case(
    &reading_item(&json!({"$dynamicRef": "#T", "type": "integer"}), &["strings"]),
    &[
        ("/$defs/Item/properties/value", UnsatisfiableReason::Conflict(vec![
            cause("/$defs/Strings/$defs/T", &["type"]),
            cause("/$defs/Item/properties/value", &["type"]),
        ])),
    ];
    "a dynamic reference accepting nothing in its only dynamic scope"
)]
#[test_case(
    &reading_item(&json!({"$dynamicRef": "#T", "type": "integer"}), &["strings", "booleans"]),
    &[
        ("/$defs/Item/properties/value", UnsatisfiableReason::Conflict(vec![
            cause("/$defs/Booleans/$defs/T", &["type"]),
            cause("/$defs/Item/properties/value", &["type"]),
        ])),
    ];
    "a dynamic reference accepting nothing in two dynamic scopes"
)]
#[test_case(
    &reading_item(&json!({"$dynamicRef": "#T", "type": "integer"}), &["booleans", "strings"]),
    &[
        ("/$defs/Item/properties/value", UnsatisfiableReason::Conflict(vec![
            cause("/$defs/Booleans/$defs/T", &["type"]),
            cause("/$defs/Item/properties/value", &["type"]),
        ])),
    ];
    "a dynamic reference accepting nothing in two dynamic scopes read in the other order"
)]
#[test_case(
    &reading_item(&json!({"$dynamicRef": "#T"}), &["item", "nothing"]),
    &[("/$defs/Nothing/$defs/T", UnsatisfiableReason::Empty(cause("/$defs/Nothing/$defs/T", &["not"])))];
    "a dynamic reference to false in the second of two dynamic scopes"
)]
#[test_case(
    &reading_item(&json!({"$dynamicRef": "#T"}), &["nothing", "item"]),
    &[("/$defs/Nothing/$defs/T", UnsatisfiableReason::Empty(cause("/$defs/Nothing/$defs/T", &["not"])))];
    "a dynamic reference to false in the first of two dynamic scopes"
)]
#[test_case(
    &reading_item(&json!({"$dynamicRef": "#T"}), &["nothing", "conflict"]),
    &[
        ("/$defs/Conflict/$defs/T", UnsatisfiableReason::Conflict(vec![
            cause("/$defs/Conflict/$defs/S", &["type"]),
            cause("/$defs/Conflict/$defs/T/allOf/1", &["type"]),
        ])),
        (
            "/$defs/Item/properties/value",
            UnsatisfiableReason::Empty(cause("/$defs/Item/properties/value", &["$dynamicRef"])),
        ),
        ("/$defs/Nothing/$defs/T", UnsatisfiableReason::Empty(cause("/$defs/Nothing/$defs/T", &["not"]))),
    ];
    "a dynamic reference to false and to a schema empty only once its references resolve"
)]
#[test_case(
    &reading_item(&json!({"not": {"$dynamicRef": "#T"}}), &["item", "nothing"]),
    &[("/$defs/Nothing/$defs/T", UnsatisfiableReason::Empty(cause("/$defs/Nothing/$defs/T", &["not"])))];
    "a negated dynamic reference to false in the second of two dynamic scopes"
)]
#[test_case(
    &reading_item(&json!({"not": {"$dynamicRef": "#T"}}), &["nothing", "item"]),
    &[("/$defs/Nothing/$defs/T", UnsatisfiableReason::Empty(cause("/$defs/Nothing/$defs/T", &["not"])))];
    "a negated dynamic reference to false in the first of two dynamic scopes"
)]
#[test_case(
    &reading_item(
        &json!({"unevaluatedProperties": {"type": "string"}, "properties": {
            "inner": {"$dynamicRef": "#T", "type": "integer"}
        }}),
        &["item", "strings"]
    ),
    &[];
    "a property beside unevaluatedProperties accepting values in the first of two dynamic scopes"
)]
#[test_case(
    &reading_item(
        &json!({"unevaluatedProperties": {"type": "string"}, "properties": {
            "inner": {"$dynamicRef": "#T", "type": "integer"}
        }}),
        &["strings", "item"]
    ),
    &[];
    "a property beside unevaluatedProperties accepting values in the second of two dynamic scopes"
)]
#[test_case(
    &reading_item(
        &json!({"unevaluatedProperties": {"type": "string"}, "properties": {
            "inner": {"$dynamicRef": "#T", "type": "integer"}
        }}),
        &["strings"]
    ),
    &[
        ("/$defs/Item/properties/value/properties/inner", UnsatisfiableReason::Conflict(vec![
            cause("/$defs/Strings/$defs/T", &["type"]),
            cause("/$defs/Item/properties/value/properties/inner", &["type"]),
        ])),
    ];
    "a property beside unevaluatedProperties accepting nothing in its only dynamic scope"
)]
#[test_case(
    &reading_tree(&["tree", "never"]),
    &[
        ("/$defs/Never", never_conflict()),
        ("/properties/1", UnsatisfiableReason::Empty(cause("/properties/1", &["$ref"]))),
    ];
    "a recursive reference accepting values in the first of two dynamic scopes"
)]
#[test_case(
    &reading_tree(&["never", "tree"]),
    &[
        ("/$defs/Never", never_conflict()),
        ("/properties/0", UnsatisfiableReason::Empty(cause("/properties/0", &["$ref"]))),
    ];
    "a recursive reference accepting values in the second of two dynamic scopes"
)]
#[test_case(
    &reading_tree(&["never"]),
    &[
        ("/$defs/Never", never_conflict()),
        (
            "/$defs/Tree/properties/child",
            UnsatisfiableReason::Empty(cause("/$defs/Tree/properties/child", &["$recursiveRef"])),
        ),
        ("/properties/0", UnsatisfiableReason::Empty(cause("/properties/0", &["$ref"]))),
    ];
    "a recursive reference accepting nothing in its only dynamic scope"
)]
#[test_case(
    &reading_item(&json!({"$dynamicRef": "#T", "type": "integer"}), &["item", "nothing"]),
    &[
        ("/$defs/Nothing/$defs/T", UnsatisfiableReason::Empty(cause("/$defs/Nothing/$defs/T", &["not"]))),
    ];
    "a dynamic reference beside a type, to a schema accepting nothing in the second of two dynamic scopes"
)]
#[test_case(
    &reading_item(&json!({"$dynamicRef": "#T", "type": "integer"}), &["nothing", "item"]),
    &[
        ("/$defs/Nothing/$defs/T", UnsatisfiableReason::Empty(cause("/$defs/Nothing/$defs/T", &["not"]))),
    ];
    "a dynamic reference beside a type, to a schema accepting nothing in the first of two dynamic scopes"
)]
#[test_case(
    &reading_item(&json!({"$dynamicRef": "#T", "type": "integer"}), &["booleans", "nothing"]),
    &[
        ("/$defs/Item/properties/value", UnsatisfiableReason::Empty(cause("/$defs/Item/properties/value", &["$dynamicRef"]))),
        ("/$defs/Nothing/$defs/T", UnsatisfiableReason::Empty(cause("/$defs/Nothing/$defs/T", &["not"]))),
    ];
    "a dynamic reference conflicting with a type in one dynamic scope and accepting nothing in the one read last"
)]
#[test_case(
    &reading_item(&json!({"$dynamicRef": "#T", "type": "integer"}), &["nothing", "booleans"]),
    &[
        ("/$defs/Item/properties/value", UnsatisfiableReason::Empty(cause("/$defs/Item/properties/value", &["$dynamicRef"]))),
        ("/$defs/Nothing/$defs/T", UnsatisfiableReason::Empty(cause("/$defs/Nothing/$defs/T", &["not"]))),
    ];
    "a dynamic reference conflicting with a type in one dynamic scope and accepting nothing in the one read first"
)]
#[test_case(
    &reading_item(
        &json!({
            "$defs": {"Pair": {"$dynamicRef": "#T", "maximum": 3}},
            "allOf": [{"$ref": "#/properties/value/$defs/Pair"}, {"type": "integer", "minimum": 5}]
        }),
        &["strings", "item"]
    ),
    &[
        ("/$defs/Item/properties/value", UnsatisfiableReason::Conflict(vec![
            cause("/$defs/Item/properties/value/$defs/Pair", &["$dynamicRef"]),
            cause("/$defs/Item/properties/value/allOf/1", &["type"]),
        ])),
    ];
    "parts of a referenced schema that conflict in the dynamic scope read first"
)]
#[test_case(
    &reading_item(
        &json!({
            "$defs": {"Pair": {"$dynamicRef": "#T", "maximum": 3}},
            "allOf": [{"$ref": "#/properties/value/$defs/Pair"}, {"type": "integer", "minimum": 5}]
        }),
        &["item", "strings"]
    ),
    &[
        ("/$defs/Item/properties/value", UnsatisfiableReason::Conflict(vec![
            cause("/$defs/Item/properties/value/$defs/Pair", &["$dynamicRef"]),
            cause("/$defs/Item/properties/value/allOf/1", &["type"]),
        ])),
    ];
    "parts of a referenced schema that conflict in the dynamic scope read last"
)]
#[test_case(
    &reading_item(
        &json!({"properties": {
            "read": {"$dynamicRef": "#T"},
            "changes nothing": {
                "additionalProperties": true,
                "unevaluatedProperties": {
                    "allOf": [
                        {"$dynamicRef": "#T"},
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
                    "properties": {"x": {"$dynamicRef": "#T"}}
                }
            }
        }}),
        &["item", "nothing"]
    ),
    &[
        (
            "/$defs/Nothing/$defs/T",
            UnsatisfiableReason::Empty(cause("/$defs/Nothing/$defs/T", &["not"])),
        ),
    ];
    "an unevaluatedProperties that changes nothing without an exact form in one of two dynamic scopes"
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
    &reading_item(
        &json!({
            "$id": "https://example.com/inner",
            "$defs": {"T": {"$dynamicAnchor": "T", "type": "string"}},
            "properties": {"x": {"$dynamicRef": "#T", "type": "integer"}}
        }),
        &["inner", "item"]
    ),
    &[];
    "a resource inside another accepting nothing in the dynamic scope read first"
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
    &json!({
        "allOf": [{"$ref": "#/$defs/o"}, {"required": ["r"]}],
        "properties": {"p": {"$ref": "#/$defs/k"}},
        "$defs": {
            "o": {"type": "object"},
            "m": {"allOf": [{"$ref": "#/$defs/o"}, {"type": "integer"}]},
            "k": {"type": "object", "required": ["q"], "properties": {"q": {"$ref": "#/$defs/m"}, "next": {"$ref": "#/$defs/k"}}}
        }
    }),
    &[
        ("/$defs/k", UnsatisfiableReason::Conflict(vec![cause("/$defs/k", &["type"]), cause("/$defs/k", &["properties", "required"])])),
        ("/$defs/k/properties/next", UnsatisfiableReason::Empty(cause("/$defs/k/properties/next", &["$ref"]))),
        ("/$defs/k/properties/q", UnsatisfiableReason::Empty(cause("/$defs/k/properties/q", &["$ref"]))),
        ("/$defs/m", UnsatisfiableReason::Conflict(vec![cause("/$defs/o", &["type"]), cause("/$defs/m/allOf/1", &["type"])])),
        ("/properties/p", UnsatisfiableReason::Empty(cause("/properties/p", &["$ref"]))),
    ];
    "a recursive definition that requires a definition accepting nothing"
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
#[test_case(
    &json!({
        "properties": {"p": {"allOf": [{"$ref": "#/$defs/n"}, {"type": "string"}]}},
        "$defs": {"n": {"type": "object", "properties": {"next": {"$ref": "#/$defs/n"}}}}
    }),
    &[("/properties/p", UnsatisfiableReason::Conflict(vec![cause("/$defs/n", &["type"]), cause("/properties/p/allOf/1", &["type"])]))];
    "a reference to a recursive definition beside a type it does not accept"
)]
#[test_case(
    &json!({
        "properties": {"c": {"$ref": "#/$defs/b"}},
        "$defs": {
            "b": {"allOf": [{"$ref": "#/$defs/r"}, {"properties": {"n": {"$ref": "#/$defs/b"}}}]},
            "r": {"type": "object", "required": ["n"]}
        }
    }),
    &[
        ("/$defs/b", UnsatisfiableReason::Conflict(vec![cause("/$defs/b/allOf/0", &[]), cause("/$defs/b/allOf/1", &[])])),
        ("/$defs/b/allOf/1/properties/n", UnsatisfiableReason::Empty(cause("/$defs/b/allOf/1/properties/n", &["$ref"]))),
        ("/properties/c", UnsatisfiableReason::Empty(cause("/properties/c", &["$ref"]))),
    ];
    "a recursive definition that requires itself through a reference beside it"
)]
#[test_case(
    &json!({
        "type": "array",
        "contains": {"$ref": "#/$defs/choice"},
        "$defs": {
            "loop": {"$ref": "#/$defs/loop"},
            "map": {"type": "object", "properties": {"a": {"$ref": "#/$defs/loop"}}},
            "empty": {"allOf": [{"$ref": "#/$defs/map"}, {"type": "array"}]},
            "choice": {"anyOf": [{"$ref": "#/$defs/empty"}, {"type": "object", "required": ["b"], "properties": {"b": {"$ref": "#"}}}]}
        }
    }),
    &[
        ("", UnsatisfiableReason::Conflict(vec![cause("", &["type"]), cause("", &["contains"])])),
        ("/$defs/choice", UnsatisfiableReason::Empty(cause("/$defs/choice", &["anyOf"]))),
        ("/$defs/choice/anyOf/0", UnsatisfiableReason::Empty(cause("/$defs/choice/anyOf/0", &["$ref"]))),
        ("/$defs/choice/anyOf/1", UnsatisfiableReason::Conflict(vec![cause("/$defs/choice/anyOf/1", &["type"]), cause("/$defs/choice/anyOf/1", &["properties", "required"])])),
        ("/$defs/choice/anyOf/1/properties/b", UnsatisfiableReason::Empty(cause("/$defs/choice/anyOf/1/properties/b", &["$ref"]))),
        ("/$defs/empty", UnsatisfiableReason::Conflict(vec![cause("/$defs/map", &["type"]), cause("/$defs/empty/allOf/1", &["type"])])),
        ("/contains", UnsatisfiableReason::Empty(cause("/contains", &["$ref"]))),
    ];
    "a choice between a definition that accepts nothing and a root that requires itself"
)]
fn unsatisfiable_names_its_reason(document: &Value, expected: &[(&str, UnsatisfiableReason)]) {
    let prepared = options().prepare(document).expect("prepares");
    let expected: BTreeMap<String, UnsatisfiableReason> = expected
        .iter()
        .map(|(pointer, reason)| ((*pointer).to_string(), reason.clone()))
        .collect();

    assert_eq!(prepared.unsatisfiable().expect("reports"), expected);
}

// A target outside the document has no pointer, so the branch reading it stays whole.
#[test]
fn unsatisfiable_keeps_a_branch_whole_when_its_target_is_outside_the_document() {
    let external = json!({"type": "integer"});
    let registry = Registry::new()
        .add("https://example.com/int", &external)
        .expect("resource URI is valid")
        .prepare()
        .expect("registry prepares");
    let document = json!({"allOf": [{"$ref": "https://example.com/int"}, {"type": "string"}]});
    let prepared = options()
        .with_registry(&registry)
        .prepare(&document)
        .expect("prepares");

    assert_eq!(
        prepared.unsatisfiable().expect("reports"),
        BTreeMap::from([(
            String::new(),
            UnsatisfiableReason::Conflict(vec![
                cause("/allOf/0", &[]),
                cause("/allOf/1", &["type"])
            ])
        )])
    );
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
    &json!({"type": "string", "anyOf": [
        false,
        {"type": "integer", "minimum": 5, "maximum": 3},
        {"type": "integer"}
    ]}),
    "",
    &[
        ("/anyOf/0", UnsatisfiableReason::Empty(cause("/anyOf/0", &[]))),
        ("/anyOf/1", UnsatisfiableReason::Empty(cause("/anyOf/1", &[]))),
        ("/anyOf/2", conflict(&[cause("", &["type"]), cause("/anyOf/2", &["type"])])),
    ];
    "branches that accept nothing by themselves"
)]
#[test_case(
    &json!({"properties": {"a": {"anyOf": [false, false]}}}),
    "/properties/a",
    &[
        ("/properties/a/anyOf/0", UnsatisfiableReason::Empty(cause("/properties/a/anyOf/0", &[]))),
        ("/properties/a/anyOf/1", UnsatisfiableReason::Empty(cause("/properties/a/anyOf/1", &[]))),
    ];
    "only branches that accept nothing by themselves"
)]
#[test_case(
    &json!({"oneOf": [{"type": "string"}, {"type": "string"}]}),
    "",
    &[];
    "a oneOf whose branches accept the same values"
)]
#[test_case(
    &json!({"type": "string", "oneOf": [{"type": "string"}, {"type": "string"}, {"type": "integer"}]}),
    "",
    &[("/oneOf/2", conflict(&[cause("", &["type"]), cause("/oneOf/2", &["type"])]))];
    "a oneOf with two branches that accept the same values and one that conflicts"
)]
#[test_case(
    &json!({
        "$defs": {"A": {"type": "object"}, "B": {"type": "object", "required": ["b"]}},
        "type": "string",
        "oneOf": [{"$ref": "#/$defs/A"}, {"$ref": "#/$defs/B"}]
    }),
    "",
    &[
        ("/oneOf/0", conflict(&[cause("", &["type"]), cause("/$defs/A", &["type"])])),
        ("/oneOf/1", conflict(&[cause("", &["type"]), cause("/$defs/B", &["type"])])),
    ];
    "branches that are references"
)]
#[test_case(
    &json!({
        "$defs": {"S": {"type": "string"}},
        "$ref": "#/$defs/S",
        "anyOf": [{"type": "integer"}, {"type": "null"}]
    }),
    "",
    &[
        ("/anyOf/0", conflict(&[cause("/$defs/S", &["type"]), cause("/anyOf/0", &["type"])])),
        ("/anyOf/1", conflict(&[cause("/$defs/S", &["type"]), cause("/anyOf/1", &["type"])])),
    ];
    "beside a reference"
)]
#[test_case(
    &json!({
        "$defs": {"Either": {"anyOf": [{"type": "integer"}, {"type": "null"}]}},
        "$ref": "#/$defs/Either",
        "type": "string"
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
    ];
    "in the target of a reference"
)]
#[test_case(
    &json!({"type": "string", "allOf": [{"anyOf": [{"type": "integer"}, {"type": "null"}]}]}),
    "",
    &[
        ("/allOf/0/anyOf/0", conflict(&[cause("", &["type"]), cause("/allOf/0/anyOf/0", &["type"])])),
        ("/allOf/0/anyOf/1", conflict(&[cause("", &["type"]), cause("/allOf/0/anyOf/1", &["type"])])),
    ];
    "in an allOf branch"
)]
#[test_case(
    &json!({
        "type": "string",
        "anyOf": [{"type": "integer"}, {"type": "null"}],
        "unevaluatedProperties": {"type": "string"}
    }),
    "",
    &[
        ("/anyOf/0", conflict(&[cause("", &["type"]), cause("/anyOf/0", &["type"])])),
        ("/anyOf/1", conflict(&[cause("", &["type"]), cause("/anyOf/1", &["type"])])),
    ];
    "beside unevaluatedProperties"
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
#[test_case(
    &json!({"type": "string", "anyOf": [
        {"type": "integer"},
        {"oneOf": [{"type": "null"}, {"type": "boolean"}]}
    ]}),
    "",
    &[
        ("/anyOf/0", conflict(&[cause("", &["type"]), cause("/anyOf/0", &["type"])])),
        ("/anyOf/1", conflict(&[
            cause("", &["type"]),
            cause("/anyOf/1", &["oneOf"]),
        ])),
        ("/anyOf/1/oneOf/0", conflict(&[cause("", &["type"]), cause("/anyOf/1/oneOf/0", &["type"])])),
        ("/anyOf/1/oneOf/1", conflict(&[cause("", &["type"]), cause("/anyOf/1/oneOf/1", &["type"])])),
    ];
    "a oneOf inside an anyOf branch"
)]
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
// The first of the two ways to the branches gives their reasons.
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
    &json!({
        "either": {"anyOf": [{"type": "integer"}, {"type": "null"}]},
        "$ref": "#/either",
        "type": "string"
    }),
    "",
    &[
        ("/either/anyOf/0", conflict(&[cause("", &["type"]), cause("/either/anyOf/0", &["type"])])),
        ("/either/anyOf/1", conflict(&[cause("", &["type"]), cause("/either/anyOf/1", &["type"])])),
    ];
    "in a schema under an unknown keyword"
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
    &reading_item(&json!({"type": "integer", "anyOf": [{"$dynamicRef": "#T"}, {"type": "null"}]}), &["booleans", "strings"]),
    "/$defs/Item/properties/value",
    &[
        ("/$defs/Item/properties/value/anyOf/0", conflict(&[cause("/$defs/Item/properties/value", &["type"]), cause("/$defs/Booleans/$defs/T", &["type"])])),
        ("/$defs/Item/properties/value/anyOf/1", conflict(&[cause("/$defs/Item/properties/value", &["type"]), cause("/$defs/Item/properties/value/anyOf/1", &["type"])])),
    ];
    "an anyOf whose branch fails for another reason in the dynamic scope read first"
)]
#[test_case(
    &reading_item(&json!({"type": "integer", "oneOf": [
        {"$dynamicRef": "#T", "type": "integer"},
        {"type": "integer"},
        {"type": ["integer", "null"]}
    ]}), &["strings"]),
    "/$defs/Item/properties/value",
    &[("/$defs/Item/properties/value/oneOf/0", UnsatisfiableReason::Empty(cause("/$defs/Item/properties/value/oneOf/0", &[])))];
    "a oneOf branch accepting nothing in its only dynamic scope"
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
    ]}), &["strings", "item"]),
    "/$defs/Item/properties/value",
    &[];
    "a oneOf branch accepting values in the second of two dynamic scopes"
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

// Read through its references, the outermost definition holds 2^20 branches.
#[test]
fn unsatisfiable_branches_explains_a_limited_number_of_nested_branches() {
    let mut definitions = Map::new();
    definitions.insert("D0".to_string(), json!({"type": "integer"}));
    for level in 1..=20 {
        let below = json!({"$ref": format!("#/$defs/D{}", level - 1)});
        definitions.insert(
            format!("D{level}"),
            json!({"anyOf": [below, below, {"type": "integer", "minimum": level}]}),
        );
    }
    let document = json!({"$defs": definitions, "$ref": "#/$defs/D20", "type": "string"});
    let branches = options()
        .prepare(&document)
        .expect("prepares")
        .unsatisfiable_branches()
        .expect("reports");
    let explained = branches[""].len();
    assert!((3..=60).contains(&explained), "{explained}");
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
    &openapi_with_schemas(&json!({
        "User": {"properties": {"name": {"allOf": [
            {"$ref": "#/components/schemas/Name"},
            {"type": "integer"}
        ]}}}
    })),
    &[("/components/schemas/User/properties/name", conflict(&[
        cause("/components/schemas/Name", &["type"]),
        cause("/components/schemas/User/properties/name/allOf/1", &["type"]),
    ]))];
    "a reference between components"
)]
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
#[test_case(
    &json!({
        "openapi": "3.1.0",
        "paths": {"/users/{id}": {
            "parameters": [{"name": "id", "in": "path", "required": true, "schema": {"type": "string", "enum": [1]}}],
            "post": {
                "requestBody": {"content": {"application/json": {
                    "schema": {"type": "integer", "minimum": 5, "maximum": 3},
                    "example": {"type": "integer", "minimum": 5, "maximum": 3}
                }}},
                "responses": {"200": {
                    "description": "OK",
                    "headers": {"X-Rate": {"schema": {"const": 1, "type": "string"}}},
                    "content": {"application/json": {"schema": {"items": false, "properties": {"a": false}}}}
                }}
            }
        }}
    }),
    &[
        ("/paths/~1users~1{id}/parameters/0/schema", UnsatisfiableReason::Empty(
            cause("/paths/~1users~1{id}/parameters/0/schema", &["type", "enum"])
        )),
        ("/paths/~1users~1{id}/post/requestBody/content/application~1json/schema", conflict(&[
            cause("/paths/~1users~1{id}/post/requestBody/content/application~1json/schema", &["type"]),
            cause("/paths/~1users~1{id}/post/requestBody/content/application~1json/schema", &["minimum", "maximum"]),
        ])),
        ("/paths/~1users~1{id}/post/responses/200/content/application~1json/schema/items", UnsatisfiableReason::Literal),
        ("/paths/~1users~1{id}/post/responses/200/content/application~1json/schema/properties/a", UnsatisfiableReason::Literal),
        ("/paths/~1users~1{id}/post/responses/200/headers/X-Rate/schema", UnsatisfiableReason::Empty(
            cause("/paths/~1users~1{id}/post/responses/200/headers/X-Rate/schema", &["type", "const"])
        )),
    ];
    "schemas under paths"
)]
#[test_case(
    &openapi_with_schemas(&json!({
        "Id": {"$id": "https://example.com/id", "type": "integer", "$defs": {"text": {"$anchor": "text", "type": "string"}}},
        "Tag": {"$anchor": "tag", "type": "string"},
        "Uses": {"properties": {
            "id": {"$ref": "https://example.com/id", "type": "string"},
            "text": {"$ref": "https://example.com/id#text", "type": "null"},
            "tag": {"$ref": "#tag", "type": "integer"},
            "ok": {"$ref": "#tag", "minLength": 1}
        }}
    })),
    &[
        ("/components/schemas/Uses/properties/id", conflict(&[
            cause("/components/schemas/Id", &["type"]),
            cause("/components/schemas/Uses/properties/id", &["type"]),
        ])),
        ("/components/schemas/Uses/properties/tag", conflict(&[
            cause("/components/schemas/Tag", &["type"]),
            cause("/components/schemas/Uses/properties/tag", &["type"]),
        ])),
        ("/components/schemas/Uses/properties/text", conflict(&[
            cause("/components/schemas/Id/$defs/text", &["type"]),
            cause("/components/schemas/Uses/properties/text", &["type"]),
        ])),
    ];
    "references by id and anchor"
)]
#[test_case(
    &openapi_with_schemas(&json!({
        "Node": {"type": "object", "properties": {
            "next": {"$ref": "#/components/schemas/Node"},
            "name": {"$ref": "#/components/schemas/Name", "type": "integer"}
        }},
        "Holder": {"properties": {"node": {"$ref": "#/components/schemas/Node"}, "never": false}}
    })),
    &[
        ("/components/schemas/Holder/properties/never", UnsatisfiableReason::Literal),
        ("/components/schemas/Node/properties/name", conflict(&[
            cause("/components/schemas/Name", &["type"]),
            cause("/components/schemas/Node/properties/name", &["type"]),
        ])),
    ];
    "a recursive component"
)]
// Draft 7 ignores the keywords beside `$ref`.
#[test_case(
    &json!({
        "openapi": "3.1.0",
        "jsonSchemaDialect": "http://json-schema.org/draft-07/schema#",
        "components": {"schemas": {
            "Name": {"type": "string"},
            "Draft7": {"$ref": "#/components/schemas/Name", "type": "integer"},
            "Later": {
                "$schema": "https://json-schema.org/draft/2020-12/schema",
                "$ref": "#/components/schemas/Name",
                "type": "integer"
            },
            "Tuple": {"type": "array", "prefixItems": [false], "items": [false], "minItems": 1}
        }}
    }),
    &[
        ("/components/schemas/Later", conflict(&[
            cause("/components/schemas/Name", &["type"]),
            cause("/components/schemas/Later", &["type"]),
        ])),
        ("/components/schemas/Tuple", conflict(&[
            cause("/components/schemas/Tuple", &["type"]),
            cause("/components/schemas/Tuple", &["items", "minItems"]),
        ])),
        ("/components/schemas/Tuple/items/0", UnsatisfiableReason::Literal),
    ];
    "a default dialect and a schema object of another"
)]
// `dependencies` beside `unevaluatedProperties` has no canonical form.
#[test_case(
    &openapi_with_schemas(&json!({
        "Unmodeled": {
            "properties": {"a": false, "b": {"$ref": "#/components/schemas/Empty"}},
            "dependencies": {},
            "unevaluatedProperties": false
        },
        "Uses": {"properties": {"unmodeled": {"$ref": "#/components/schemas/Unmodeled"}, "a": false}},
        "Empty": {"type": "string", "enum": [1]},
        "Object": {"properties": {"a": false}}
    })),
    &[
        ("/components/schemas/Empty", UnsatisfiableReason::Empty(
            cause("/components/schemas/Empty", &["type", "enum"])
        )),
        ("/components/schemas/Object/properties/a", UnsatisfiableReason::Literal),
    ];
    "an unmodeled schema object"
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
    &json!({
        "openapi": "3.1.0",
        "x-schema": {"type": "string", "enum": [1]},
        "components": {
            "examples": {"Schema": {"value": {"type": "string", "enum": [1]}}},
            "schemas": {
                "Example": {"example": {"allOf": [false]}, "examples": [{"items": false}], "default": {"not": {}}},
                "Extension": {"$ref": "#/x-schema"}
            }
        }
    }),
    &[("/components/schemas/Extension", UnsatisfiableReason::Empty(
        cause("/components/schemas/Extension", &["$ref"])
    ))];
    "what looks like a schema outside schema objects"
)]
#[test_case(
    &openapi_with_schemas(&json!({
        "Pet": {"type": "string", "anyOf": [{"type": "integer"}, {"$ref": "#/components/schemas/Tag"}]},
        "Tag": {"type": "object"}
    })),
    &[("/components/schemas/Pet", conflict(&[
        cause("/components/schemas/Pet", &["type"]),
        cause("/components/schemas/Pet", &["anyOf"]),
    ]))];
    "branches that conflict with the schema around them"
)]
#[test_case(
    &openapi_with_schemas(&json!({
        "Beside": {"$ref": "#/components/schemas/Name", "properties": {"a": false, "b": {"type": "string", "enum": [1]}}},
        "Closed": {"properties": {"a": false}, "anyOf": [{"required": ["b"]}, false], "unevaluatedProperties": false}
    })),
    &[
        ("/components/schemas/Beside/properties/a", UnsatisfiableReason::Literal),
        ("/components/schemas/Beside/properties/b", UnsatisfiableReason::Empty(
            cause("/components/schemas/Beside/properties/b", &["type", "enum"])
        )),
        ("/components/schemas/Closed/anyOf/1", UnsatisfiableReason::Literal),
        ("/components/schemas/Closed/properties/a", UnsatisfiableReason::Literal),
        ("/components/schemas/Closed/unevaluatedProperties", UnsatisfiableReason::Literal),
    ];
    "inside a schema with a reference beside other keywords or with unevaluatedProperties"
)]
#[test_case(
    &openapi_with_schemas(&json!({
        "Before": {"items": false},
        "Tree": {
            "$id": "https://example.com/tree",
            "$dynamicAnchor": "node",
            "properties": {"children": {"items": {"$dynamicRef": "#node"}}, "never": false}
        }
    })),
    &[
        ("/components/schemas/Before/items", UnsatisfiableReason::Literal),
        ("/components/schemas/Tree/properties/never", UnsatisfiableReason::Literal),
    ];
    "a dynamic reference"
)]
#[test_case(
    &components_reading_item(&json!({"$dynamicRef": "#T", "type": "integer"}), &json!({"type": "string"}), "First", &json!({})),
    &[];
    "a dynamic reference accepting values where a component read first extends the one holding it"
)]
#[test_case(
    &components_reading_item(&json!({"$dynamicRef": "#T", "type": "integer"}), &json!({}), "First", &json!({"type": "string"})),
    &[];
    "a dynamic reference accepting nothing only where a component read first extends the one holding it"
)]
#[test_case(
    &components_reading_item(&json!({"$dynamicRef": "#T", "type": "integer"}), &json!({"type": "string"}), "First", &json!({"type": "boolean"})),
    &[("/components/schemas/Item/properties/value", conflict(&[cause("/components/schemas/First/$defs/T", &["type"]), cause("/components/schemas/Item/properties/value", &["type"])]))];
    "a dynamic reference accepting nothing in its component and in one read first"
)]
#[test_case(
    &components_reading_item(&json!({"$dynamicRef": "#T", "type": "integer"}), &json!({"type": "string"}), "First", &json!({"type": "integer", "dependencies": {}, "unevaluatedProperties": false})),
    &[];
    "a dynamic reference to a schema without a form where a component read first extends the one holding it"
)]
#[test_case(
    &components_reading_item(&json!({"$dynamicRef": "#T", "type": "integer"}), &json!({"type": "string"}), "Last", &json!({})),
    &[];
    "a dynamic reference accepting values where a component read last extends the one holding it"
)]
#[test_case(
    &components_reading_item(&json!({"$dynamicRef": "#T", "type": "integer"}), &json!({}), "Last", &json!({"type": "string"})),
    &[];
    "a dynamic reference accepting nothing only where a component read last extends the one holding it"
)]
#[test_case(
    &components_reading_item(&json!({"$dynamicRef": "#T", "type": "integer"}), &json!({"type": "string"}), "Last", &json!({"type": "boolean"})),
    &[("/components/schemas/Item/properties/value", conflict(&[cause("/components/schemas/Item/$defs/T", &["type"]), cause("/components/schemas/Item/properties/value", &["type"])]))];
    "a dynamic reference accepting nothing in its component and in one read last"
)]
#[test_case(
    &components_reading_item(&json!({"$dynamicRef": "#T", "type": "integer"}), &json!({"type": "string"}), "Last", &json!({"type": "integer", "dependencies": {}, "unevaluatedProperties": false})),
    &[];
    "a dynamic reference to a schema without a form where a component read last extends the one holding it"
)]
#[test_case(
    &components_reading_item(
        &json!({"properties": {"a": {"$dynamicRef": "#T"}, "b": {"$dynamicRef": "#T", "type": "integer"}}}),
        &json!({"type": "string"}),
        "First",
        &json!({"type": "integer", "dependencies": {}, "unevaluatedProperties": false}),
    ),
    &[];
    "a property accepting values where a component read first has no form because of the property before it"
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
    &components_reading_item(
        &json!({"properties": {"a": {"$dynamicRef": "#T"}, "b": {"$dynamicRef": "#T", "type": "integer"}}}),
        &json!({"type": "string"}),
        "Last",
        &json!({"type": "integer", "dependencies": {}, "unevaluatedProperties": false}),
    ),
    &[];
    "a property accepting values where a component read last has no form because of the property before it"
)]
#[test_case(
    &components_reading_item(
        &json!({"properties": {"a": false, "b": {"$dynamicRef": "#T"}}}),
        &json!({"type": "string"}),
        "Last",
        &json!({"type": "integer", "dependencies": {}, "unevaluatedProperties": false}),
    ),
    &[("/components/schemas/Item/properties/value/properties/a", UnsatisfiableReason::Literal)];
    "a property accepting nothing where a component read last has no form because of the property after it"
)]
#[test_case(
    &components_reading_item(
        &json!({"unevaluatedProperties": {"type": "string"}, "properties": {
            "inner": {"$dynamicRef": "#T", "type": "integer"}
        }}),
        &json!({"type": "string"}),
        "First",
        &json!({}),
    ),
    &[];
    "a property beside unevaluatedProperties accepting values where a component read first extends the one holding it"
)]
#[test_case(
    &components_reading_item(
        &json!({"unevaluatedProperties": {"type": "string"}, "properties": {
            "inner": {"$dynamicRef": "#T", "type": "integer"}
        }}),
        &json!({"type": "string"}),
        "Last",
        &json!({}),
    ),
    &[];
    "a property beside unevaluatedProperties accepting values where a component read last extends the one holding it"
)]
#[test_case(
    &openapi_with_schemas(&json!({
        "Pet": {"type": "string", "allOf": [{"$ref": "#/components/schemas/Pet"}, {"type": "integer"}]}
    })),
    &[
        ("/components/schemas/Pet", conflict(&[
            cause("/components/schemas/Pet", &["type"]),
            cause("/components/schemas/Pet/allOf/1", &["type"]),
        ])),
        ("/components/schemas/Pet/allOf/0", UnsatisfiableReason::Empty(
            cause("/components/schemas/Pet/allOf/0", &["$ref"])
        )),
    ];
    "a component that refers to itself"
)]
#[test_case(
    &openapi_with_schemas(&json!({
        "Cat": {"type": "string", "allOf": [{"$ref": "#/components/schemas/Dog"}, {"type": "integer"}]},
        "Dog": {"allOf": [{"$ref": "#/components/schemas/Cat"}]}
    })),
    &[
        ("/components/schemas/Cat", conflict(&[
            cause("/components/schemas/Cat", &["type"]),
            cause("/components/schemas/Cat/allOf/1", &["type"]),
        ])),
        ("/components/schemas/Cat/allOf/0", UnsatisfiableReason::Empty(
            cause("/components/schemas/Cat/allOf/0", &["$ref"])
        )),
        ("/components/schemas/Dog", UnsatisfiableReason::Empty(cause("/components/schemas/Dog/allOf/0", &[]))),
        ("/components/schemas/Dog/allOf/0", UnsatisfiableReason::Empty(
            cause("/components/schemas/Dog/allOf/0", &["$ref"])
        )),
    ];
    "components that refer to each other"
)]
#[test_case(&json!({"openapi": "3.1.0"}), &[]; "no schema objects")]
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
    &json!({"properties": {"item": {"$ref": "openapi.json#/components/schemas/Item"}}}),
    &[];
    "a schema with a form"
)]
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
        "b": {"items": {"type": "integer", "dependencies": {}, "unevaluatedProperties": false},
              "properties": {"item": {"$ref": "openapi.json#/components/schemas/Item"}}}
    }}),
    &[];
    "a nested property after two schemas without a form"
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

// The meta-schema turns the validation vocabulary off, so no draft reads the schemas naming it.
#[test]
fn prepared_openapi_document_leaves_out_a_schema_object_with_a_custom_vocabulary() {
    let registry = dialect_registry(
        "https://json-schema.org/draft/2020-12/schema",
        Some(json!({
            "https://json-schema.org/draft/2020-12/vocab/core": true,
            "https://json-schema.org/draft/2020-12/vocab/applicator": true
        })),
    );
    let document = openapi_with_schemas(&json!({
        "Custom": {"$schema": "http://e.invalid/dialect", "items": false},
        "Object": {"items": false},
        "Uses": {"items": false, "properties": {"a": {"$ref": "#/components/schemas/Custom"}}}
    }));
    let prepared = options()
        .with_registry(&registry)
        .prepare_openapi(&document)
        .expect("prepares");

    assert_eq!(
        prepared.unsatisfiable(),
        expected_reasons(&[(
            "/components/schemas/Object/items",
            UnsatisfiableReason::Literal
        )])
    );
}

// Open API 3.0 writes an excluded bound as a flag beside the bound, as Draft 4 does.
#[test]
fn prepared_openapi_3_0_document_reports_schema_objects_read_as_draft_4() {
    let document = json!({
        "openapi": "3.0.3",
        "components": {"schemas": {
            "Count": {"type": "integer", "minimum": 3, "maximum": 4, "exclusiveMinimum": true, "exclusiveMaximum": true},
            "Name": {"type": "string", "nullable": true}
        }}
    });
    let prepared = options()
        .with_draft(Draft::Draft4)
        .prepare_openapi(&document)
        .expect("prepares");
    assert_eq!(
        prepared.unsatisfiable(),
        BTreeMap::from([(
            "/components/schemas/Count".to_string(),
            conflict(&[
                cause("/components/schemas/Count", &["type"]),
                cause(
                    "/components/schemas/Count",
                    &["minimum", "maximum", "exclusiveMinimum", "exclusiveMaximum"]
                ),
            ])
        )])
    );
}

#[test]
fn prepared_openapi_document_names_why_each_branch_fails() {
    let document = openapi_with_schemas(&json!({
        "Pet": {"type": "string", "anyOf": [{"type": "integer"}, {"$ref": "#/components/schemas/Tag"}]},
        "Tag": {"type": "object"}
    }));
    let prepared = options().prepare_openapi(&document).expect("prepares");
    let around = || cause("/components/schemas/Pet", &["type"]);
    assert_eq!(
        prepared.unsatisfiable_branches(),
        BTreeMap::from([(
            "/components/schemas/Pet".to_string(),
            expected_reasons(&[
                (
                    "/components/schemas/Pet/anyOf/0",
                    conflict(&[
                        around(),
                        cause("/components/schemas/Pet/anyOf/0", &["type"])
                    ])
                ),
                (
                    "/components/schemas/Pet/anyOf/1",
                    conflict(&[around(), cause("/components/schemas/Tag", &["type"])])
                ),
            ])
        )])
    );
}

#[test_case(&json!({"type": 5, "items": false}); "a schema the meta-schema rejects")]
#[test_case(&json!(5); "a number")]
#[test_case(&json!({"items": false, "pattern": "("}); "an invalid pattern")]
#[test_case(&json!({"items": false, "allOf": [{"$ref": "#/components/schemas/Missing"}]}); "a reference that leads nowhere")]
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

// `NoForm` has no canonical form, so the cycle through `Alias` and `Union` reads a schema left out
// of it, and `not` of that cycle accepts `{"a": 1}`.
#[test]
fn prepared_openapi_document_keeps_a_recursive_union_with_a_branch_left_out() {
    let document = openapi_with_schemas(&json!({
        "NoForm": {"dependencies": {}, "unevaluatedProperties": false},
        "Alias": {"$ref": "#/components/schemas/Union"},
        "Union": {"anyOf": [
            {"$ref": "#/components/schemas/Alias"},
            {"$ref": "#/components/schemas/NoForm"}
        ]},
        "Negated": {"not": {"$ref": "#/components/schemas/Alias"}}
    }));
    let prepared = options().prepare_openapi(&document).expect("prepares");
    assert_eq!(prepared.unsatisfiable(), BTreeMap::new());
}

#[test_case(&reading_item(&json!({"$dynamicRef": "#T", "type": "integer"}), &["item", "strings"]); "a dynamic reference accepting values in the first of two dynamic scopes")]
#[test_case(&reading_item(&json!({"$dynamicRef": "#T", "type": "integer"}), &["strings", "item"]); "a dynamic reference accepting values in the second of two dynamic scopes")]
#[test_case(&reading_tree(&["tree", "never"]); "a recursive reference accepting values in the first of two dynamic scopes")]
#[test_case(&reading_tree(&["never", "tree"]); "a recursive reference accepting values in the second of two dynamic scopes")]
#[test_case(&json!({
    "$defs": {"dead": {"allOf": [{"type": "integer", "minimum": 5}, {"maximum": 3}]}},
    "type": "object",
    "properties": {"a": {"$ref": "#/$defs/dead"}}
}) ; "definitions and references")]
#[test_case(&json!({
    "type": "object",
    "properties": {
        "bounded": {"type": "integer", "minimum": 5, "maximum": 3},
        "sized": {"type": "string", "minLength": 5, "maxLength": 2},
        "disjoint": {"allOf": [{"type": "string"}, {"type": "integer"}]},
        "live": {"type": "string"}
    }
}) ; "empty property schemas")]
#[test_case(&json!({
    "$defs": {"bounded": {"type": "integer", "minimum": 5, "maximum": 3}},
    "type": "object",
    "required": ["a"],
    "properties": {"a": {"$ref": "#/$defs/bounded"}}
}) ; "emptiness reached through a reference")]
#[test_case(&json!({
    "$defs": {"node": {"type": "object", "properties": {"next": {"$ref": "#/$defs/node"}}}},
    "$ref": "#/$defs/node"
}) ; "recursive definition")]
#[test_case(&json!({
    "$defs": {"loop": {"allOf": [
        {"$ref": "#/$defs/loop"},
        {"type": "integer", "minimum": 5, "maximum": 3}
    ]}},
    "$ref": "#/$defs/loop"
}) ; "emptiness through a reference cycle")]
#[test_case(&json!({
    "type": "object",
    "properties": {"a": {"type": "string"}},
    "additionalProperties": false,
    "required": ["b"]
}) ; "a required key the map closes out")]
#[test_case(&json!({
    "$defs": {"dead": false},
    "type": "object",
    "required": ["a"],
    "properties": {"a": {"$ref": "#/$defs/dead"}}
}) ; "a reference to a definition written as false")]
#[test_case(&json!({
    "allOf": [{"type": "string"}, {"type": "integer"}],
    "properties": {"a": {"$ref": "#"}}
}) ; "a reference to an unsatisfiable document root")]
#[test_case(&json!({
    "$defs": {
        "S": {"type": "string"},
        "I": {"type": "integer"},
        "T": {"allOf": [{"$ref": "#/$defs/S"}, {"$ref": "#/$defs/I"}]}
    },
    "properties": {"a": {"$ref": "#/$defs/T"}, "b": {"$ref": "#/$defs/I", "type": "string"}}
}) ; "emptiness reached only once references resolve")]
#[test_case(&json!({
    "$defs": {
        "S": {"type": "string"},
        "E": {"allOf": [{"$ref": "#/$defs/S"}, {"type": "integer"}]},
        "Node": {"type": "object", "properties": {"next": {"$ref": "#/$defs/Node"}}}
    },
    "anyOf": [{"$ref": "#/$defs/Node"}, {"$ref": "#/$defs/E"}]
}) ; "beside a recursive definition")]
#[test_case(&json!({
    "$defs": {"S": {"type": "string"}},
    "properties": {
        "a": {"allOf": [{"$ref": "#/$defs/S"}, {"type": "integer"}]},
        "child": {"$ref": "#"}
    }
}) ; "beside a reference to the document root")]
#[test_case(&json!({
    "$defs": {
        "S": {"type": "string"},
        "Node": {"type": "object", "properties": {
            "next": {"$ref": "#/$defs/Node"},
            "never": {"allOf": [{"$ref": "#/$defs/S"}, {"type": "integer"}]},
            "name": {"allOf": [{"$ref": "#/$defs/S"}, {"minLength": 1}]}
        }}
    },
    "$ref": "#/$defs/Node"
}) ; "inside a recursive definition that accepts values")]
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
    "$defs": {
        "S": {"type": "string"},
        "E": {"allOf": [{"$ref": "#/$defs/S"}, {"type": "integer"}]}
    },
    "anyOf": [{"$ref": "#/$defs/E"}, {}]
}) ; "beside a branch that accepts everything")]
#[test_case(&json!({
    "$defs": {
        "S": {"type": "string"},
        "E": {"allOf": [{"$ref": "#/$defs/S"}, {"type": "integer"}]}
    },
    "allOf": [{"$ref": "#/$defs/E"}, {"not": {}}]
}) ; "beside a branch that accepts nothing")]
#[test_case(&json!({
    "$defs": {
        "S": {"type": "string"},
        "E": {"allOf": [{"$ref": "#/$defs/S"}, {"type": "integer"}]}
    },
    "if": {"$ref": "#/$defs/E"},
    "then": {}
}) ; "in a condition that changes nothing")]
#[test_case(&json!({
    "$defs": {
        "S": {"type": "string"},
        "E": {"allOf": [{"$ref": "#/$defs/S"}, {"type": "integer"}]},
        "Node": {"type": "object", "properties": {"next": {"$ref": "#/$defs/Node"}}}
    },
    "anyOf": [{"$ref": "#/$defs/Node"}, {}],
    "properties": {"a": {"$ref": "#/$defs/E"}}
}) ; "beside a recursive definition in a branch that changes nothing")]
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
    "$defs": {
        "S": {"type": "string"},
        "E": {"allOf": [{"$ref": "#/$defs/S"}, {"type": "integer"}]},
        "P": {"type": "object", "patternProperties": {"^a": {"type": "string"}}, "additionalProperties": {"type": "integer"}},
        "Q": {"type": "object", "patternProperties": {"^b": {"type": "string"}}, "additionalProperties": {"type": "integer"}},
        "Both": {"allOf": [{"$ref": "#/$defs/P"}, {"$ref": "#/$defs/Q"}]}
    },
    "properties": {"both": {"$ref": "#/$defs/Both"}, "a": {"$ref": "#/$defs/E"}}
}) ; "beside definitions whose combination has no exact form")]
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
    "type": "object",
    "allOf": [
        {"if": {"properties": {"t": {"const": "a"}}, "required": ["t"]}, "then": false},
        {
            "if": {"properties": {"t": {"const": "b"}}, "required": ["t"]},
            "then": {"required": ["x"]}
        }
    ]
}) ; "a consequent accepting nothing among conditionals on one key")]
#[test_case(&json!({
    "type": "object",
    "allOf": [
        {
            "if": {"properties": {"t": {"const": "a"}}, "required": ["t"]},
            "then": {"required": ["x"]}
        },
        {
            "if": {"properties": {"t": {"const": "b"}}, "required": ["t"]},
            "then": {"allOf": [{"type": "string"}, {"type": "integer"}]}
        },
        {"properties": {"x": false}}
    ]
}) ; "colliding branches in a consequent among conditionals on one key")]
#[test_case(&json!({
    "allOf": [
        {"if": {"properties": {"t": {"const": "a"}}}, "then": false},
        {"if": {"properties": {"t": {"const": "b"}}}, "then": {"required": ["x"]}}
    ]
}) ; "a consequent accepting nothing among conditionals not requiring their key")]
#[test_case(&json!({
    "if": {"required": ["x"]},
    "then": {"properties": {"y": {}}},
    "else": false,
    "unevaluatedProperties": {"type": "string"}
}) ; "an alternative accepting nothing beside unevaluatedProperties")]
#[test_case(&json!({
    "$defs": {"S": {"minProperties": 1}},
    "$ref": "#/$defs/S",
    "properties": {"a": {"allOf": [{"type": "string"}, {"type": "integer"}]}}
}) ; "a property beside a reference")]
#[test_case(&json!({
    "$defs": {"S": {"type": "string"}},
    "properties": {"a": {"allOf": [{"$ref": "#/$defs/S"}, {"type": "integer"}]}},
    "unevaluatedProperties": {"type": "string"}
}) ; "a property empty only once its references resolve beside unevaluatedProperties")]
#[test_case(&json!({
    "properties": {
        "a": {
            "properties": {"b": {"allOf": [{"type": "string"}, {"type": "integer"}]}},
            "unevaluatedProperties": {"type": "string"}
        }
    },
    "unevaluatedProperties": {"type": "integer"}
}) ; "a property of a property beside unevaluatedProperties at both levels")]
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

// Everything reported is empty, whatever the document leaves unread.
#[test]
fn unsatisfiable_reports_only_empty_subschemas() {
    let document = pet_document();
    let prepared = options().prepare(&document).expect("prepares");

    for pointer in prepared.unsatisfiable().expect("reports").keys() {
        assert_eq!(
            prepared
                .canonicalize_at(pointer)
                .expect("canonicalizes")
                .satisfiability(),
            Satisfiability::No,
            "{pointer}"
        );
    }
}

// A definition nothing reads is never parsed, so it is not reported - `Dead` is unsatisfiable and unread.
#[test]
fn unsatisfiable_passes_over_a_definition_the_document_never_reads() {
    let document = pet_document();
    let prepared = options().prepare(&document).expect("prepares");

    assert_eq!(
        prepared
            .canonicalize_at("/$defs/Dead")
            .expect("canonicalizes")
            .satisfiability(),
        Satisfiability::No
    );
    assert!(!prepared
        .unsatisfiable()
        .expect("reports")
        .contains_key("/$defs/Dead"));
}

#[test_case(
    &json!(true),
    &[""],
    &[];
    "a boolean document"
)]
#[test_case(
    &json!(false),
    &[],
    &[];
    "a document accepting nothing"
)]
#[test_case(
    &json!({"title": "T", "description": "D", "$comment": "C", "default": 1, "examples": [], "deprecated": true, "$anchor": "a", "$defs": {}, "unknown": 1}),
    &[""],
    &[];
    "annotations alone"
)]
#[test_case(
    &json!({"minLength": 0, "minItems": 0, "minProperties": 0.0, "required": [], "uniqueItems": false}),
    &[""],
    &["/minItems", "/minLength", "/minProperties", "/required", "/uniqueItems"];
    "zero counts"
)]
#[test_case(
    &json!({"type": "string", "minLength": 0, "maxLength": 5}),
    &[],
    &["/minLength"];
    "one keyword of several"
)]
#[test_case(
    &json!({"type": ["null", "boolean", "number", "string", "array", "object"]}),
    &[""],
    &["/type"];
    "every type"
)]
#[test_case(
    &json!({"type": ["null", "boolean", "integer", "string", "array", "object"]}),
    &[],
    &[];
    "every type but fractional numbers"
)]
#[test_case(
    &json!({"anyOf": [{"minimum": 5}, {"maximum": 10}]}),
    &[""],
    &["/anyOf"];
    "numeric branches that overlap"
)]
#[test_case(
    &json!({"anyOf": [{"minimum": 10}, {"maximum": 5}]}),
    &[],
    &[];
    "numeric branches apart"
)]
#[test_case(
    &json!({"anyOf": [{"type": ["string", "number"]}, {"type": ["null", "boolean", "array", "object"]}]}),
    &[""],
    &["/anyOf"];
    "branches of every type between them"
)]
#[test_case(
    &json!({"anyOf": [{"type": "object", "required": ["a"]}, {"not": {"type": "object", "required": ["a"]}}]}),
    &[""],
    &["/anyOf"];
    "anyOf of a schema and its negation"
)]
#[test_case(
    &json!({"oneOf": [{"pattern": "^a"}, {"not": {"pattern": "^a"}}]}),
    &[""],
    &["/oneOf"];
    "oneOf of a schema and its negation"
)]
#[test_case(
    &json!({"oneOf": [{}, false]}),
    &["", "/oneOf/0"],
    &["/oneOf"];
    "oneOf with one branch accepting everything"
)]
#[test_case(
    &json!({"oneOf": [{}, true]}),
    &["/oneOf/0", "/oneOf/1"],
    &[];
    "oneOf with two branches accepting everything"
)]
#[test_case(
    &json!({"oneOf": [{"minimum": 5}, {"maximum": 10}]}),
    &[],
    &[];
    "oneOf over numbers accepted twice"
)]
#[test_case(
    &json!({"not": false}),
    &[""],
    &["/not"];
    "a negated literal false"
)]
#[test_case(
    &json!({"not": {}}),
    &["/not"],
    &[];
    "a negated schema accepting everything"
)]
#[test_case(
    &json!({"not": {"type": "integer", "minimum": 5, "maximum": 3}}),
    &[""],
    &["/not"];
    "a negated conflict of keywords"
)]
#[test_case(
    &json!({"propertyNames": {"type": "string"}}),
    &[""],
    &["/propertyNames"];
    "property names of a string type"
)]
#[test_case(
    &json!({"propertyNames": {"minLength": 1}}),
    &[],
    &[];
    "property names of a length"
)]
#[test_case(
    &json!({"properties": {"a": {}, "b": {"minLength": 0}}}),
    &["", "/properties/a", "/properties/b"],
    &["/properties", "/properties/b/minLength"];
    "properties accepting everything"
)]
#[test_case(
    &json!({"properties": {"a": {}, "b": {"type": "string"}}}),
    &["/properties/a"],
    &[];
    "a property accepting less"
)]
#[test_case(
    &json!({"pattern": ".*"}),
    &[""],
    &["/pattern"];
    "a pattern matching every string"
)]
#[test_case(
    &json!({"pattern": "^[\\s\\S]*$"}),
    &[""],
    &["/pattern"];
    "an anchored pattern matching every string"
)]
#[test_case(
    &json!({"pattern": "^.*$"}),
    &[],
    &[];
    "an anchored pattern stopping at a line break"
)]
#[test_case(
    &json!({"patternProperties": {"": {"type": "string"}}, "additionalProperties": false}),
    &[],
    &["/additionalProperties"];
    "additional properties beside a pattern of every name"
)]
#[test_case(
    &json!({"patternProperties": {"^a": {}}, "additionalProperties": false}),
    &["/patternProperties/^a"],
    &["/patternProperties"];
    "additional properties beside a pattern of some names"
)]
#[test_case(
    &json!({"contains": {}}),
    &["/contains"],
    &[];
    "contains matching everything"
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
    &json!({"contains": {"type": "string"}, "maxContains": 1}),
    &[],
    &[];
    "a maximum of items that match"
)]
#[test_case(
    &json!({"then": false, "else": {"type": "string"}, "minContains": 1, "maxContains": 1}),
    &[""],
    &["/else", "/maxContains", "/minContains", "/then"];
    "keywords without the one they depend on"
)]
#[test_case(
    &json!({"if": {"minimum": 5}, "then": {"minimum": 3}, "else": {"maximum": 4}}),
    &[],
    &["/then"];
    "a consequent wider than its condition"
)]
#[test_case(
    &json!({"if": false, "then": false, "else": {"type": "string"}}),
    &[],
    &["/then"];
    "branches of a condition that never holds"
)]
#[test_case(
    &json!({"if": {"type": "string"}}),
    &[""],
    &[];
    "a condition alone"
)]
#[test_case(
    &json!({"dependentRequired": {"a": ["a"], "b": []}, "dependentSchemas": {"a": {"type": "object"}}}),
    &[""],
    &["/dependentRequired", "/dependentSchemas"];
    "dependencies on nothing new"
)]
#[test_case(
    &json!({"dependentRequired": {"a": ["b"]}, "dependentSchemas": {"a": {"required": ["b"]}}}),
    &[],
    &[];
    "dependencies on another property"
)]
#[test_case(
    &json!({"prefixItems": [{}, true], "items": {}, "unevaluatedItems": true, "unevaluatedProperties": {}}),
    &["", "/items", "/prefixItems/0", "/prefixItems/1", "/unevaluatedItems", "/unevaluatedProperties"],
    &["/items", "/prefixItems", "/unevaluatedItems", "/unevaluatedProperties"];
    "tuples accepting everything"
)]
#[test_case(
    &json!({"allOf": [{}, {"minItems": 0}]}),
    &["", "/allOf/0", "/allOf/1"],
    &["/allOf", "/allOf/1/minItems"];
    "allOf of branches accepting everything"
)]
#[test_case(
    &json!({"$defs": {"Any": {"title": "Any"}, "Text": {"type": "string"}}, "properties": {"a": {"$ref": "#/$defs/Any"}, "b": {"$ref": "#/$defs/Text"}}}),
    &["/$defs/Any", "/properties/a"],
    &["/properties/a/$ref"];
    "a reference to a schema accepting everything"
)]
#[test_case(
    &json!({"$defs": {"Any": {}}, "$ref": "#/$defs/Any", "type": "string"}),
    &["/$defs/Any"],
    &["/$ref"];
    "a reference beside a constraint"
)]
#[test_case(
    &json!({"$ref": "#/components/Any", "components": {"Any": {"minLength": 0}, "Unread": {"minLength": 0}}}),
    &["", "/components/Any"],
    &["/$ref", "/components/Any/minLength"];
    "a reference to a schema under an unknown keyword"
)]
#[test_case(
    &json!({"properties": {"next": {"$ref": "#"}}, "items": {"$ref": "#"}}),
    &["", "/items", "/properties/next"],
    &["/items", "/items/$ref", "/properties", "/properties/next/$ref"];
    "a recursive schema accepting everything"
)]
#[test_case(
    &json!({"$defs": {"Node": {"type": "object", "properties": {"next": {"$ref": "#/$defs/Node"}, "name": {}}}}, "$ref": "#/$defs/Node"}),
    &["/$defs/Node/properties/name"],
    &[];
    "a recursive schema of one type"
)]
#[test_case(
    &json!({"$defs": {"A": {"properties": {"b": {"$ref": "#/$defs/B"}}}, "B": {"properties": {"a": {"$ref": "#/$defs/A"}, "c": {"$ref": "#/$defs/C"}}}, "C": {"type": "null"}}}),
    &[""],
    &[];
    "definitions leading to each other through properties"
)]
#[test_case(
    &json!({"properties": {"a": {"not": {"$ref": "#"}}}}),
    &[],
    &[];
    "a schema containing its own negation in a property"
)]
#[test_case(
    &json!({"$defs": {"A": {"not": {"$ref": "#/$defs/A"}, "minLength": 0}}}),
    &[""],
    &["/$defs/A/minLength"];
    "a schema that is its own negation"
)]
#[test_case(
    &json!({"$defs": {"A": {"anyOf": [{"$ref": "#/$defs/A"}, {"type": "integer"}]}}}),
    &[""],
    &[];
    "a branch leading back to its own schema"
)]
#[test_case(
    &json!({"properties": {"a": {"$ref": "#/$defs/Missing"}, "b": {}}}),
    &["/properties/b"],
    &[];
    "a reference that leads nowhere"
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
    &json!({"$id": "https://example.com/root", "$defs": {"Any": {"type": "string"}, "Inner": {"$id": "inner", "$defs": {"Any": {}}, "properties": {"a": {"$ref": "#/$defs/Any"}}}}}),
    &["", "/$defs/Inner", "/$defs/Inner/$defs/Any", "/$defs/Inner/properties/a"],
    &["/$defs/Inner/properties", "/$defs/Inner/properties/a/$ref"];
    "references inside an embedded resource"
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
    &json!({"$schema": "http://json-schema.org/draft-07/schema#", "$ref": "#/definitions/Text", "definitions": {"Text": {"type": "string", "minLength": 0}}}),
    &[],
    &["/definitions/Text/minLength"];
    "definitions beside a reference in draft 7"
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
    &json!({"$schema": "http://json-schema.org/draft-07/schema#", "items": [{}], "additionalItems": {}}),
    &["", "/additionalItems", "/items/0"],
    &["/additionalItems", "/items"];
    "a tuple in draft 7"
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
    &json!({"$defs": {"Integer": {"type": "integer"}}, "anyOf": [{"$ref": "#/$defs/Integer"}, {"not": {"type": "integer"}}]}),
    &[""],
    &["/anyOf"];
    "an integer and its negation in one draft"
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
    &json!({"const": {"minLength": 0}, "enum": [{}], "default": {"minLength": 0}, "examples": [{}]}),
    &[],
    &[];
    "values that look like schemas"
)]
#[test_case(
    &json!({"properties": {"minLength": {"type": "string"}, "a/b~c": {}}}),
    &["/properties/a~1b~0c"],
    &[];
    "properties named after keywords"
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
    &json!({"anyOf": [{"pattern": "("}, {"type": "string"}], "items": {}}),
    &["/items"],
    &["/items"];
    "an invalid pattern"
)]
#[test_case(
    &json!({"propertyNames": {"type": "string"}, "patternProperties": {"(": {}}}),
    &["/patternProperties/("],
    &["/propertyNames"];
    "an invalid pattern of property names"
)]
#[test_case(
    &json!({"properties": {"a": {"pattern": "a**"}, "b": {}}}),
    &["/properties/b"],
    &[];
    "a pattern that is invalid in the engine and would match every string"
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
    &json!({"anyOf": [{"minLength": 1}, {"maxLength": 0}, {"enum": [1, 2, 3]}]}),
    &[""],
    &["/anyOf"];
    "branches that accept every value together"
)]
#[test_case(
    &json!({"anyOf": [{"minLength": 1}, {"maxLength": 0}, {"enum": Vec::from_iter(0..300)}]}),
    &[],
    &[];
    "branches too large to compare"
)]
#[test_case(
    &json!({"items": {"type": "string"}, "unevaluatedItems": false}),
    &[],
    &["/unevaluatedItems"];
    "unevaluated items beside items"
)]
#[test_case(
    &json!({"prefixItems": [{}], "unevaluatedItems": false}),
    &["/prefixItems/0"],
    &["/prefixItems"];
    "unevaluated items beside a tuple"
)]
#[test_case(
    &json!({"contains": {}, "unevaluatedItems": false}),
    &["/contains"],
    &["/unevaluatedItems"];
    "unevaluated items beside contains of anything"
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
    &json!({"allOf": [{"contains": {}}], "unevaluatedItems": false}),
    &["/allOf/0/contains"],
    &["/unevaluatedItems"];
    "unevaluated items beside a branch that rejects only the empty array"
)]
#[test_case(
    &json!({"anyOf": [{"contains": {}}, {"type": "string"}], "unevaluatedItems": false}),
    &["/anyOf/0/contains"],
    &["/unevaluatedItems"];
    "unevaluated items beside a choice that rejects only the empty array"
)]
#[test_case(
    &json!({"$ref": "#/$defs/A", "$defs": {"A": {"contains": {}}}, "unevaluatedItems": false}),
    &["/$defs/A/contains"],
    &["/unevaluatedItems"];
    "unevaluated items beside a reference that rejects only the empty array"
)]
#[test_case(
    &json!({"allOf": [{"items": {"type": "string"}, "minItems": 1}], "unevaluatedItems": false}),
    &[],
    &[];
    "unevaluated items beside a branch that rejects some items"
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
    &json!({"additionalProperties": {"type": "string"}, "unevaluatedProperties": false}),
    &[],
    &["/unevaluatedProperties"];
    "unevaluated properties beside additional properties"
)]
#[test_case(
    &json!({"properties": {"a": {}}, "unevaluatedProperties": false}),
    &["/properties/a"],
    &["/properties"];
    "unevaluated properties beside properties"
)]
#[test_case(
    &json!({"patternProperties": {"": {}}, "unevaluatedProperties": false}),
    &["", "/patternProperties/"],
    &["/patternProperties", "/unevaluatedProperties"];
    "unevaluated properties beside a pattern of every name"
)]
#[test_case(
    &json!({"allOf": [{"required": ["a"]}, {"additionalProperties": {}}], "unevaluatedProperties": false}),
    &["/allOf/1", "/allOf/1/additionalProperties"],
    &["/allOf/1/additionalProperties", "/unevaluatedProperties"];
    "unevaluated properties beside one branch of allOf"
)]
#[test_case(
    &json!({"allOf": [{"additionalProperties": {"type": "string"}}], "unevaluatedProperties": false}),
    &[],
    &[];
    "unevaluated properties beside a branch that rejects some objects"
)]
#[test_case(
    &json!({"allOf": [{"type": "object", "unevaluatedProperties": {}}], "unevaluatedProperties": false}),
    &["/allOf/0/unevaluatedProperties"],
    &["/allOf/0/unevaluatedProperties", "/unevaluatedProperties"];
    "unevaluated properties beside a branch of objects"
)]
#[test_case(
    &json!({"$defs": {"Open": {"additionalProperties": {}}}, "$ref": "#/$defs/Open", "unevaluatedProperties": false}),
    &["", "/$defs/Open", "/$defs/Open/additionalProperties"],
    &["/$defs/Open/additionalProperties", "/$ref", "/unevaluatedProperties"];
    "unevaluated properties beside a reference"
)]
#[test_case(
    &json!({"$defs": {"Open": {"$schema": "http://json-schema.org/draft-07/schema#", "$id": "https://example.com/open", "items": {}}}, "$ref": "https://example.com/open", "unevaluatedItems": false}),
    &["/$defs/Open", "/$defs/Open/items"],
    &["/$defs/Open/items", "/$ref"];
    "unevaluated items beside a reference to draft 7"
)]
#[test_case(
    &json!({"$defs": {"Texts": {"items": {"type": "string"}}}, "$ref": "#/$defs/Texts", "unevaluatedItems": false}),
    &[],
    &[];
    "unevaluated items beside a reference to a schema that rejects some arrays"
)]
#[test_case(
    &json!({"anyOf": [{"type": "string"}, {"items": {}}], "unevaluatedItems": false}),
    &["", "/anyOf/1", "/anyOf/1/items"],
    &["/anyOf", "/anyOf/1/items", "/unevaluatedItems"];
    "unevaluated items beside one branch of anyOf"
)]
#[test_case(
    &json!({"anyOf": [{"minItems": 1, "items": {}}, {"maxItems": 0, "items": {}}], "unevaluatedItems": false}),
    &["", "/anyOf/0/items", "/anyOf/1/items"],
    &["/anyOf", "/anyOf/0/items", "/anyOf/1/items", "/unevaluatedItems"];
    "unevaluated items beside branches that together evaluate them"
)]
#[test_case(
    &json!({"anyOf": [{"minItems": 2, "items": {}}, {"maxItems": 0}, {"maxItems": 5}], "unevaluatedItems": false}),
    &["/anyOf/0/items"],
    &["/anyOf", "/anyOf/0/items"];
    "unevaluated items beside branches of which one evaluates none"
)]
#[test_case(
    &json!({"oneOf": [false, {"items": {}}], "unevaluatedItems": false}),
    &["", "/oneOf/1", "/oneOf/1/items"],
    &["/oneOf", "/oneOf/1/items", "/unevaluatedItems"];
    "unevaluated items beside the only branch of oneOf that passes"
)]
#[test_case(
    &json!({"oneOf": [{"minItems": 1}, {"items": {}}], "unevaluatedItems": false}),
    &["/oneOf/1", "/oneOf/1/items"],
    &["/oneOf/1/items"];
    "unevaluated items beside branches of oneOf that pass together"
)]
#[test_case(
    &json!({"if": {"minItems": 1, "items": {}}, "else": {"items": {}}, "unevaluatedItems": false}),
    &["", "/else", "/else/items", "/if/items"],
    &["/else", "/else/items", "/if/items", "/unevaluatedItems"];
    "unevaluated items beside if and else"
)]
#[test_case(
    &json!({"if": {"minItems": 1}, "then": {"items": {}}, "else": {"items": {}}, "unevaluatedItems": false}),
    &["", "/else", "/else/items", "/then", "/then/items"],
    &["/else", "/else/items", "/then", "/then/items", "/unevaluatedItems"];
    "unevaluated items beside then and else"
)]
#[test_case(
    &json!({"if": {"minItems": 2, "items": {}}, "unevaluatedItems": false}),
    &["/if/items"],
    &["/if/items"];
    "unevaluated items beside if alone"
)]
#[test_case(
    &json!({"if": {"minItems": 1, "items": {}}, "unevaluatedItems": false}),
    &["", "/if/items"],
    &["/if/items", "/unevaluatedItems"];
    "unevaluated items beside if alone that rejects only the empty array"
)]
#[test_case(
    &json!({"not": {"items": {}, "type": "string"}, "unevaluatedItems": false}),
    &["/not/items"],
    &["/not/items"];
    "unevaluated items beside not"
)]
#[test_case(
    &json!({"dependentSchemas": {"a": {"additionalProperties": {}}}, "unevaluatedProperties": false}),
    &["/dependentSchemas/a", "/dependentSchemas/a/additionalProperties"],
    &["/dependentSchemas", "/dependentSchemas/a/additionalProperties"];
    "unevaluated properties beside a dependent schema"
)]
#[test_case(
    &json!({"$defs": {"Node": {"items": {"$ref": "#/$defs/Node"}, "unevaluatedItems": false}}}),
    &["", "/$defs/Node", "/$defs/Node/items"],
    &["/$defs/Node/items", "/$defs/Node/items/$ref", "/$defs/Node/unevaluatedItems"];
    "unevaluated items in a recursive schema"
)]
#[test_case(
    &json!({"$defs": {"A": {"allOf": [{"$ref": "#/$defs/A"}], "items": {}}}, "allOf": [{"$ref": "#/$defs/A"}], "unevaluatedItems": false}),
    &["/$defs/A/items"],
    &["/$defs/A/items"];
    "unevaluated items beside a schema that leads back to itself"
)]
#[test_case(
    &json!({"type": "object", "properties": {"z": {"allOf": [{"anyOf": [{"items": {"$ref": "#"}}, {}]}], "unevaluatedItems": false}}}),
    &["/properties/z/allOf/0", "/properties/z/allOf/0/anyOf/1"],
    &["/properties/z/allOf", "/properties/z/allOf/0/anyOf"];
    "unevaluated items beside a branch that leads to a schema read later"
)]
#[test_case(
    &json!({"items": {"allOf": [{"$ref": "#"}], "unevaluatedItems": false}}),
    &["", "/items", "/items/allOf/0"],
    &["/items", "/items/allOf", "/items/allOf/0/$ref", "/items/unevaluatedItems"];
    "unevaluated items beside a reference to the schema around it"
)]
#[test_case(
    &json!({"$defs": {"A": {"allOf": [{"$ref": "#/$defs/A"}]}}, "if": {"$ref": "#/$defs/A"}, "else": {"items": {}}, "unevaluatedItems": false}),
    &["/else", "/else/items"],
    &["/else", "/else/items"];
    "unevaluated items beside a condition that leads back to itself"
)]
#[test_case(
    &json!({"$id": "https://example.com/outer", "$ref": "inner", "$defs": {"plain": {"$dynamicAnchor": "node"}, "inner": {"$id": "inner", "$dynamicRef": "#node", "unevaluatedProperties": false, "$defs": {"open": {"$dynamicAnchor": "node", "additionalProperties": {}}}}}}),
    &["/$defs/inner/$defs/open", "/$defs/inner/$defs/open/additionalProperties", "/$defs/plain"],
    &["/$defs/inner/$defs/open/additionalProperties"];
    "unevaluated properties beside a dynamic reference that leads elsewhere"
)]
#[test_case(
    &json!({"dependentSchemas": {"a": {"required": ["a"], "minProperties": 1}}}),
    &[""],
    &["/dependentSchemas"];
    "a dependent schema that every object with the property passes"
)]
#[test_case(
    &json!({"dependentSchemas": {"a": {"dependentSchemas": {"b": {"required": ["a", "b"]}}}}}),
    &[""],
    &["/dependentSchemas"];
    "dependent schemas in each other"
)]
#[test_case(
    &json!({"dependentSchemas": {"a": {"required": ["a"]}, "b": {"required": ["a"]}}}),
    &[],
    &[];
    "dependent schemas of which one requires another property"
)]
#[test_case(
    &json!({"$schema": "http://json-schema.org/draft-07/schema#", "dependencies": {"a": {"required": ["a"]}, "b": ["b"]}}),
    &[""],
    &["/dependencies"];
    "dependencies that every object with the property passes"
)]
#[test_case(
    &json!({"$schema": "http://json-schema.org/draft-04/schema#", "properties": {"a": {"pattern": "("}, "b": {}}}),
    &["/properties/b"],
    &[];
    "an invalid pattern in draft 4"
)]
#[test_case(
    &json!({"$schema": "http://json-schema.org/draft-07/schema#", "anyOf": [{"pattern": "("}, {"type": "string"}], "items": {}}),
    &["/items"],
    &["/items"];
    "an invalid pattern in draft 7"
)]
#[test_case(
    &json!({"$schema": "http://json-schema.org/draft-07/schema#", "propertyNames": {"type": "string"}, "patternProperties": {"(": {}}}),
    &["/patternProperties/("],
    &["/propertyNames"];
    "an invalid pattern of property names in draft 7"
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

#[test_case(Draft::Draft7, None, "date", false, &[]; "a known format in draft 7")]
#[test_case(Draft::Draft202012, None, "date", false, &["/format"]; "a known format in draft 2020-12")]
#[test_case(Draft::Draft202012, Some(true), "date", false, &[]; "an asserted known format")]
#[test_case(Draft::Draft7, Some(false), "date", false, &["/format"]; "a known format left as an annotation")]
#[test_case(Draft::Draft7, None, "only-ok", false, &[]; "a format without a checker")]
#[test_case(Draft::Draft7, None, "only-ok", true, &["/format"]; "an ignored format without a checker")]
#[test_case(Draft::Draft7, None, "date", true, &[]; "a known format where the others are ignored")]
fn always_valid_reads_formats_as_told(
    draft: Draft,
    validate_formats: Option<bool>,
    format: &str,
    ignore_unknown_formats: bool,
    expected: &[&str],
) {
    let document = json!({"format": format});
    let mut options = options()
        .with_draft(draft)
        .should_ignore_unknown_formats(ignore_unknown_formats);
    if let Some(validate_formats) = validate_formats {
        options = options.should_validate_formats(validate_formats);
    }
    let found = options.prepare(&document).expect("prepares").always_valid();
    assert_eq!(Vec::from_iter(&found.keywords), expected);
}

// `only-ok` and `uuid` have no check in Draft 7, and `date` has one there.
#[test_case(&json!({"format": "uuid"}), &[], &[]; "a format that a custom check reads strings of")]
#[test_case(&json!({"format": "date"}), &[], &[]; "a known format with a custom check")]
#[test_case(&json!({"format": "int32"}), &[], &[]; "a format that a custom check reads numbers of")]
#[test_case(&json!({"format": "only-ok"}), &[""], &["/format"]; "another format")]
#[test_case(&json!({"anyOf": [{"format": "int32"}, {"type": "string"}]}), &[], &[]; "numbers no branch accepts all of")]
#[test_case(&json!({"anyOf": [{"format": "int32"}, {"type": "number"}]}), &[""], &["/anyOf"]; "numbers another branch accepts")]
#[test_case(&json!({"anyOf": [{"format": "uuid"}, {"type": "number"}]}), &[], &[]; "strings no branch accepts all of")]
#[test_case(&json!({"anyOf": [{"format": "uuid"}, {"type": "string"}]}), &[""], &["/anyOf"]; "strings another branch accepts")]
#[test_case(&json!({"not": {"type": "number", "not": {"format": "int32"}}}), &[], &[]; "numbers under not")]
#[test_case(&json!({"$schema": "https://json-schema.org/draft/2020-12/schema", "format": "int32"}), &[], &[]; "a schema that names its draft")]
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

#[test]
fn always_valid_reads_custom_formats_left_as_annotations() {
    let found = options()
        .should_validate_formats(false)
        .with_custom_format("date")
        .with_custom_number_format("int32")
        .prepare(&json!({"properties": {"a": {"format": "date"}, "b": {"format": "int32"}}}))
        .expect("prepares")
        .always_valid();
    assert_eq!(
        Vec::from_iter(&found.keywords),
        [
            "/properties",
            "/properties/a/format",
            "/properties/b/format"
        ]
    );
}

// Draft 7 asserts formats and Draft 2020-12 does not, whichever of them the document is in.
#[test]
fn always_valid_reads_formats_by_the_draft_of_each_resource() {
    let document = json!({
        "properties": {
            "a": {"$schema": "http://json-schema.org/draft-07/schema#", "format": "date"},
            "b": {"format": "date"}
        }
    });
    let found = options()
        .prepare(&document)
        .expect("prepares")
        .always_valid();
    assert_eq!(Vec::from_iter(&found.keywords), ["/properties/b/format"]);
}

#[test]
fn always_valid_reads_the_registry() {
    let any = json!({"minLength": 0});
    let registry = Registry::new()
        .add("https://example.com/any", &any)
        .expect("resource URI is valid")
        .prepare()
        .expect("registry prepares");
    let document = json!({"items": {"$ref": "https://example.com/any"}});
    let found = options()
        .with_registry(&registry)
        .prepare(&document)
        .expect("prepares")
        .always_valid();
    assert_eq!(Vec::from_iter(&found.subschemas), ["", "/items"]);
    assert_eq!(Vec::from_iter(&found.keywords), ["/items", "/items/$ref"]);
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
fn always_valid_lists_nothing_in_an_unknown_draft() {
    let registry = Registry::new().prepare().expect("registry prepares");
    let document = json!({"$schema": "https://example.com/not-a-dialect", "minLength": 0});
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
#[test_case(&json!({"properties": [{}], "minLength": 0}), &[], &["/minLength"]; "properties in an array")]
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

#[test]
fn subschema_resolves_references_into_its_document() {
    let canonical =
        canonicalize_at(&pet_document(), "/$defs/Pet").expect("canonicalizes in document context");
    assert_eq!(
        canonical.to_json_schema(),
        json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "type": "object",
            "properties": {"age": {"type": "integer", "minimum": 0}, "name": {"type": "string"}},
            "required": ["name"]
        })
    );
}

// A selected subschema is the root of what comes back, so its own recursion names `#`.
#[test]
fn recursive_subschema_keeps_the_definitions_it_needs() {
    let canonical = canonicalize_at(&pet_document(), "/$defs/Tree").expect("canonicalizes");
    let emitted = canonical.to_json_schema();
    assert_eq!(emitted["properties"]["kids"]["items"], json!({"$ref": "#"}));
    assert_eq!(
        emitted["$defs"]["Named"],
        json!({
            "type": "object",
            "properties": {"name": {"type": "string"}},
            "required": ["name"]
        })
    );
}

#[test]
fn unsatisfiable_subschema_collapses() {
    let canonical = canonicalize_at(&pet_document(), "/$defs/Dead").expect("canonicalizes");
    assert_eq!(canonical.satisfiability(), Satisfiability::No);
}

// An unsupported subschema round-trips verbatim when selected, as a whole document does.
#[test]
fn unsupported_subschema_round_trips_verbatim() {
    let document = pet_document();
    let canonical = canonicalize_at(&document, "/$defs/Opaque").expect("canonicalizes");
    assert_eq!(canonical.kind(), CanonicalKind::Raw);
    assert_eq!(&canonical.to_json_schema(), &document["$defs"]["Opaque"]);
}

// The draft comes from the document, so a draft-7 `definitions` is a reference target.
#[test_case("http://json-schema.org/draft-07/schema#"; "draft 7")]
#[test_case("http://json-schema.org/draft-06/schema#"; "draft 6")]
#[test_case("http://json-schema.org/draft-04/schema#"; "draft 4")]
fn subschema_of_an_older_draft_resolves_references(meta_schema: &str) {
    let document = json!({
        "$schema": meta_schema,
        "definitions": {
            "Short": {"type": "string", "maxLength": 5},
            "Word": {"allOf": [{"$ref": "#/definitions/Short"}, {"minLength": 2}]}
        }
    });

    let emitted = canonicalize_at(&document, "/definitions/Word")
        .expect("canonicalizes")
        .to_json_schema();
    assert_eq!(emitted["type"], json!("string"));
    assert_eq!(emitted["minLength"], json!(2));
    assert_eq!(emitted["maxLength"], json!(5));
}

// A root `$id` is what the document's own references resolve against.
#[test]
fn subschema_of_an_identified_document_resolves_references() {
    let document = json!({
        "$id": "https://example.com/pets.json",
        "$defs": {
            "Short": {"type": "string", "maxLength": 5},
            "Word": {"allOf": [{"$ref": "#/$defs/Short"}, {"minLength": 2}]}
        }
    });

    assert_eq!(
        canonicalize_at(&document, "/$defs/Word")
            .expect("canonicalizes")
            .to_json_schema(),
        json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "type": "string",
            "minLength": 2,
            "maxLength": 5
        })
    );
}

#[test]
fn empty_pointer_selects_the_whole_document() {
    let document = pet_document();
    assert_eq!(
        canonicalize_at(&document, "")
            .expect("canonicalizes")
            .to_json_schema(),
        canonicalize(&document)
            .expect("canonicalizes")
            .to_json_schema()
    );
}

#[test_case("/$defs/Missing"; "no such definition")]
#[test_case("/nope/deeper"; "no such branch")]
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

#[test]
fn reference_view_exposes_its_canonical_definition() {
    let canonical = canonicalize(&json!({
        "$ref": "#/$defs/user",
        "$defs": {
            "user": {
                "allOf": [
                    {"type": "integer"},
                    {"minimum": 0}
                ]
            }
        }
    }))
    .expect("canonicalizes");

    assert_eq!(
        canonical.view(),
        CanonicalView::Reference("#/$defs/user".to_string())
    );
    let definitions: Vec<_> = canonical.definitions().collect();
    assert_eq!(definitions.len(), 1);
    assert_eq!(definitions[0].0, "#/$defs/user");
    assert!(matches!(definitions[0].1.view(), CanonicalView::Integer(_)));
}

#[test]
fn external_registry_reference_emits_a_self_contained_definition() {
    let external = json!({
        "$id": "https://example.com/external",
        "$anchor": "value",
        "type": "string"
    });
    let registry = Registry::new()
        .add("https://example.com/external", &external)
        .expect("resource URI is valid")
        .prepare()
        .expect("registry prepares");
    let canonical = options()
        .with_registry(&registry)
        .canonicalize(&json!({"$ref": "https://example.com/external#value"}))
        .expect("canonicalizes");

    let reference =
        "urn:jsonschema:canonical:https%3A%2F%2Fexample.com%2Fexternal%23value".to_string();
    assert_eq!(
        canonical.view(),
        CanonicalView::Reference(reference.clone())
    );
    assert_eq!(
        canonical
            .definitions()
            .map(|(uri, _)| uri)
            .collect::<Vec<_>>(),
        vec![reference]
    );

    let emitted = canonical.to_json_schema();
    let validator =
        jsonschema::validator_for(&emitted).expect("canonical output is self-contained");
    assert!(validator.is_valid(&json!("value")));
    assert!(!validator.is_valid(&json!(1)));
}

#[test_case("http://e.invalid/x", "$ref", "", "https://json-schema.org/draft/2020-12/schema"; "empty")]
#[test_case("http://e.invalid/x", "$ref", "#", "https://json-schema.org/draft/2020-12/schema"; "empty fragment")]
#[test_case("http://e.invalid/x", "$ref", "x", "https://json-schema.org/draft/2020-12/schema"; "relative")]
#[test_case("http://e.invalid/x", "$ref", "x#", "https://json-schema.org/draft/2020-12/schema"; "relative with an empty fragment")]
#[test_case("http://e.invalid/x", "$ref", "http://e.invalid/x", "https://json-schema.org/draft/2020-12/schema"; "absolute")]
#[test_case("http://e.invalid/x", "$ref", "http://e.invalid/x#", "https://json-schema.org/draft/2020-12/schema"; "absolute with an empty fragment")]
#[test_case("http://e.invalid/x#", "$ref", "", "https://json-schema.org/draft/2020-12/schema"; "root with an empty fragment")]
#[test_case("http://e.invalid/x", "$dynamicRef", "#", "https://json-schema.org/draft/2020-12/schema"; "dynamic")]
#[test_case("http://e.invalid/x", "$recursiveRef", "#", "https://json-schema.org/draft/2019-09/schema"; "recursive")]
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

// The root has no dynamic reference, so only the registered resource forces the dynamic scope.
#[test]
fn dynamic_reference_only_in_an_external_resource_is_modeled() {
    let external = json!({
        "$id": "https://example.com/list",
        "$dynamicRef": "#num",
        "$defs": {
            "n": {"$dynamicAnchor": "num", "type": "number"}
        }
    });
    let registry = Registry::new()
        .add("https://example.com/list", &external)
        .expect("resource URI is valid")
        .prepare()
        .expect("registry prepares");
    let canonical = options()
        .with_registry(&registry)
        .canonicalize(&json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "$ref": "https://example.com/list"
        }))
        .expect("canonicalizes");
    assert_eq!(canonical.kind(), CanonicalKind::Reference);

    let emitted = canonical.to_json_schema();
    let validator =
        jsonschema::validator_for(&emitted).expect("canonical output is self-contained");
    assert!(validator.is_valid(&json!(1)));
    assert!(!validator.is_valid(&json!("x")));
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

#[test]
fn base_uri_resolves_a_relative_reference_into_the_registry() {
    let external = json!({"type": "string"});
    let registry = Registry::new()
        .add("https://example.com/external", &external)
        .expect("resource URI is valid")
        .prepare()
        .expect("registry prepares");
    let canonical = options()
        .with_registry(&registry)
        .with_base_uri("https://example.com/root")
        .canonicalize(&json!({"$ref": "external"}))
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
#[test_case(
    &json!({"$schema": "http://json-schema.org/draft-04/schema#", "id": "own/root.json#", "allOf": [{"$ref": "item.json"}]}),
    "https://example.com/own/item.json"; "draft 4 relative id with an empty fragment"
)]
#[test_case(
    &json!({"$schema": "http://json-schema.org/draft-06/schema#", "$id": "own/", "allOf": [{"$ref": "item.json"}]}),
    "https://example.com/own/item.json"; "draft 6 relative id"
)]
#[test_case(
    &json!({"$schema": "http://json-schema.org/draft-07/schema#", "$id": "https://example.com/own/", "allOf": [{"$ref": "item.json"}]}),
    "https://example.com/own/item.json"; "draft 7 absolute id"
)]
#[test_case(
    &json!({"$schema": "http://json-schema.org/draft-07/schema#", "$id": "#own", "allOf": [{"$ref": "item.json"}]}),
    "https://example.com/item.json"; "draft 7 fragment id"
)]
#[test_case(
    &json!({"$schema": "http://json-schema.org/draft-07/schema#", "$id": "https://example.com/own/", "$ref": "item.json"}),
    "https://example.com/item.json"; "draft 7 id a reference overrides"
)]
#[test_case(
    &json!({"$schema": "https://json-schema.org/draft/2019-09/schema", "$id": "own/", "$ref": "item.json"}),
    "https://example.com/own/item.json"; "draft 2019-09 relative id beside a reference"
)]
#[test_case(
    &json!({"$id": "https://example.com/own/", "$ref": "item.json"}),
    "https://example.com/own/item.json"; "draft 2020-12 absolute id beside a reference"
)]
#[test_case(
    &json!({"$id": "own/root.json", "$ref": "item.json"}),
    "https://example.com/own/item.json"; "draft 2020-12 relative id"
)]
#[test_case(
    &json!({"$id": "own/", "allOf": [{"$id": "nested/", "$ref": "item.json"}]}),
    "https://example.com/own/nested/item.json"; "relative id of a nested resource"
)]
#[test_case(
    &json!({"$id": "own/", "$ref": "#/$defs/item", "$defs": {"item": {"allOf": [{"$ref": "item.json"}]}}}),
    "https://example.com/own/item.json"; "reference in a definition"
)]
#[test_case(
    &json!({"$id": "own/", "$ref": "#item", "$defs": {"item": {"$anchor": "item", "allOf": [{"$ref": "item.json"}]}}}),
    "https://example.com/own/item.json"; "reference in an anchored definition"
)]
#[test_case(&json!({"$ref": "item.json"}), "https://example.com/item.json"; "no id")]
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

#[test_case(&json!({"properties": {"value": {"$ref": "item.json"}}}); "reference to another document")]
#[test_case(&json!({"properties": {"value": {"$ref": "#"}}, "minProperties": 1}); "reference to the root")]
#[test_case(&json!({"$ref": "#/$defs/a", "$defs": {"a": {"items": {"$ref": "#/$defs/a"}, "maxItems": 2}}}); "recursive definition")]
#[test_case(&json!({"items": {"$ref": "#a"}, "$defs": {"a": {"$anchor": "a", "items": {"$ref": "#a"}, "maxItems": 2}}}); "recursive anchored definition")]
#[test_case(&json!({"$dynamicAnchor": "node", "items": {"$dynamicRef": "#node"}, "maxItems": 2}); "dynamic reference to the root")]
#[test_case(
    &json!({
        "$dynamicAnchor": "node",
        "maxItems": 2,
        "$ref": "tree.json",
        "$defs": {"tree": {"$id": "tree.json", "$dynamicAnchor": "node", "items": {"$dynamicRef": "#node"}}}
    });
    "dynamic reference from a nested resource"
)]
#[test_case(
    &json!({
        "$schema": "https://json-schema.org/draft/2019-09/schema",
        "$recursiveAnchor": true,
        "maxItems": 2,
        "$ref": "tree.json",
        "$defs": {"tree": {"$id": "tree.json", "$recursiveAnchor": true, "items": {"$recursiveRef": "#"}}}
    });
    "recursive reference from a nested resource"
)]
fn absolute_root_id_reads_alike_under_any_base_uri(schema: &Value) {
    let registry = registry_of_items();
    let mut schema = schema.clone();
    schema["$id"] = json!("https://example.com/own/");
    let expected = options()
        .with_registry(&registry)
        .canonicalize(&schema)
        .expect("canonicalizes");
    assert!(!matches!(expected.kind(), CanonicalKind::Raw));
    let prepared = options()
        .with_registry(&registry)
        .with_base_uri("https://example.com/root.json");
    let prepared = prepared.prepare(&schema).expect("prepares");
    let canonical = prepared.canonicalize().expect("canonicalizes");
    assert_eq!(canonical.to_json_schema(), expected.to_json_schema());
    let selected = prepared.canonicalize_at("").expect("canonicalizes");
    assert_eq!(selected.to_json_schema(), expected.to_json_schema());
}

#[test]
fn relative_root_id_is_the_base_without_a_base_uri() {
    let registry = Registry::new()
        .extend([
            ("json-schema:///own/item.json", json!({"type": "string"})),
            (
                "json-schema:///own/own/item.json",
                json!({"type": "integer"}),
            ),
        ])
        .expect("resource URIs are valid")
        .prepare()
        .expect("registry prepares");
    let canonical = options()
        .with_registry(&registry)
        .canonicalize(&json!({"$id": "own/", "$ref": "item.json"}))
        .expect("canonicalizes");
    let validator = validator_for(&canonical.to_json_schema()).expect("builds");
    assert!(validator.is_valid(&json!("a")));
    assert!(!validator.is_valid(&json!(1)));
}

#[test_case("/properties/value", "https://example.com/own/item.json"; "in the root resource")]
#[test_case("/properties/nested/items", "https://example.com/own/nested/item.json"; "in a nested resource")]
fn selection_resolves_the_root_id_against_the_base_uri(pointer: &str, target: &str) {
    let registry = registry_of_items();
    let schema = json!({
        "$id": "own/",
        "properties": {
            "value": {"$ref": "item.json"},
            "nested": {"$id": "nested/", "items": {"$ref": "item.json"}}
        }
    });
    let selected = options()
        .with_registry(&registry)
        .with_base_uri("https://example.com/root.json")
        .prepare(&schema)
        .expect("prepares")
        .canonicalize_at(pointer)
        .expect("canonicalizes");
    let expected = options()
        .with_registry(&registry)
        .canonicalize(&json!({"$ref": target}))
        .expect("canonicalizes");
    assert_eq!(selected.to_json_schema(), expected.to_json_schema());
}

#[test]
fn unsatisfiable_resolves_the_root_id_against_the_base_uri() {
    let registry = registry_of_items();
    let schema = json!({
        "$id": "own/",
        "properties": {
            "integer": {"$ref": "item.json", "type": "integer"},
            "string": {"$ref": "item.json", "type": "string"}
        }
    });
    let reported = options()
        .with_registry(&registry)
        .with_base_uri("https://example.com/root.json")
        .prepare(&schema)
        .expect("prepares")
        .unsatisfiable()
        .expect("reports");
    assert_eq!(reported.keys().collect::<Vec<_>>(), ["/properties/string"]);
}

#[test]
fn set_operations_read_a_relative_root_id_under_two_base_uris() {
    let registry = Registry::new()
        .extend([
            ("https://a.example/own/item.json", json!({"type": "string"})),
            (
                "https://b.example/own/item.json",
                json!({"type": "integer"}),
            ),
            ("https://a.example/item.json", json!({"type": "null"})),
            ("https://b.example/item.json", json!({"type": "null"})),
        ])
        .expect("resource URIs are valid")
        .prepare()
        .expect("registry prepares");
    let schema = json!({"$id": "own/", "$ref": "item.json"});
    let [first, second] = ["https://a.example/", "https://b.example/"].map(|base_uri| {
        options()
            .with_registry(&registry)
            .with_base_uri(base_uri)
            .canonicalize(&schema)
            .expect("canonicalizes")
    });
    assert_eq!(first.covers(&second).expect("compares"), Containment::No);
    assert_eq!(
        first
            .intersect(&second)
            .expect("intersects")
            .satisfiability(),
        Satisfiability::No
    );
    let union = first.union(&second).expect("unites").to_json_schema();
    let validator = validator_for(&union).expect("builds");
    assert!(validator.is_valid(&json!("a")));
    assert!(validator.is_valid(&json!(1)));
    assert!(!validator.is_valid(&json!(null)));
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

// The registry never indexes an anchor written inside a `const` value, so it must not bind, and
// re-canonicalizing must not grow the definition keys it would have minted.
#[test]
fn dynamic_anchor_in_a_const_value_does_not_bind() {
    let schema = json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "$id": "https://example.com/phantom/root",
        "properties": {
            "marker": {"const": {"$dynamicAnchor": "T"}},
            "a": {"$ref": "num"},
            "b": {"$ref": "str"}
        },
        "$defs": {
            "num": {
                "$id": "num",
                "$defs": {"bind": {"$dynamicAnchor": "T", "type": "number"}},
                "$ref": "shared"
            },
            "str": {
                "$id": "str",
                "$defs": {"bind": {"$dynamicAnchor": "T", "type": "string"}},
                "$ref": "shared"
            },
            "shared": {
                "$id": "shared",
                "$defs": {"fallback": {"$dynamicAnchor": "T", "type": "boolean"}},
                "items": {"$dynamicRef": "#T"}
            }
        }
    });
    assert_validation_parity(
        &schema,
        &[
            json!({"a": [1]}),
            json!({"a": ["s"]}),
            json!({"b": ["s"]}),
            json!({"b": [1]}),
        ],
    );
    let once = canonicalize(&schema)
        .expect("canonicalizes")
        .to_json_schema();
    let twice = canonicalize(&once)
        .expect("canonicalizes again")
        .to_json_schema();
    assert_eq!(once, twice);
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

// An anchor-less resource in the middle of the dynamic scope stops the `$recursiveRef` walk, so
// the two paths land differently and cannot share one definition.
#[test]
fn recursive_ref_chain_breaks_at_an_anchorless_resource() {
    let schema = json!({
        "$schema": "https://json-schema.org/draft/2019-09/schema",
        "$id": "https://example.com/chain/root",
        "$recursiveAnchor": true,
        "properties": {
            "direct": {"$ref": "shared"},
            "via": {"$ref": "m"}
        },
        "$defs": {
            "m": {"$id": "m", "$ref": "a2"},
            "a2": {"$id": "a2", "$recursiveAnchor": true, "maxProperties": 1, "$ref": "shared"},
            "shared": {
                "$id": "shared",
                "$recursiveAnchor": true,
                "properties": {"deep": {"$recursiveRef": "#"}}
            }
        }
    });
    assert_validation_parity(
        &schema,
        &[
            json!({"direct": {"deep": {"q": 1, "r": 2}}}),
            json!({"via": {"deep": {"q": 1, "r": 2}}}),
            json!({"direct": {"deep": {}}}),
            json!({"via": {"deep": {}}}),
        ],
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

// The root stays in the dynamic scope below a resource it holds inline, so its `$dynamicAnchor`
// binds over the one that resource re-declares.
#[test]
fn dynamic_anchor_redeclared_in_an_embedded_resource_yields_to_the_root() {
    let schema = json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "$id": "https://example.com/redeclare/root",
        "$defs": {
            "rootbind": {"$dynamicAnchor": "X", "type": "object"},
            "shared": {
                "$id": "shared",
                "$defs": {"fallback": {"$dynamicAnchor": "X", "type": "boolean"}},
                "items": {"$dynamicRef": "#X"}
            }
        },
        "properties": {
            "a": {"$ref": "shared"},
            "b": {
                "$id": "emb",
                "$defs": {"embbind": {"$dynamicAnchor": "X", "required": ["c"], "type": "object"}},
                "properties": {"inner": {"$ref": "shared"}}
            }
        }
    });
    assert_validation_parity(
        &schema,
        &[
            json!({"a": [{}]}),
            json!({"b": {"inner": [{}]}}),
            json!({"b": {"inner": [{"c": 1}]}}),
        ],
    );
}

// Anchors the registry attributes to a resource bind for paths through it, whether the entry is a
// pointer fragment into its middle or the binder sits behind a bare `id` key (not a 2020-12
// identifier).
#[test_case(&json!({
    "$schema": "https://json-schema.org/draft/2020-12/schema",
    "$id": "https://example.com/pointer/root",
    "$defs": {
        "sub": {
            "$id": "sub",
            "$defs": {
                "bind": {"$dynamicAnchor": "T", "type": "number"},
                "middle": {"$ref": "https://example.com/pointer/shared"}
            }
        },
        "shared": {
            "$id": "shared",
            "$defs": {"fallback": {"$dynamicAnchor": "T", "type": "string"}},
            "items": {"$dynamicRef": "#T"}
        }
    },
    "properties": {
        "a": {"$ref": "sub#/$defs/middle"},
        "b": {"$ref": "shared"}
    }
}) ; "pointer entry")]
#[test_case(&json!({
    "$schema": "https://json-schema.org/draft/2020-12/schema",
    "$id": "https://example.com/stray/root",
    "$defs": {
        "holder": {
            "$id": "holder",
            "$defs": {
                "bind": {"id": "stray", "$dynamicAnchor": "T", "type": "number"},
                "use": {"$ref": "https://example.com/stray/shared"}
            }
        },
        "shared": {
            "$id": "shared",
            "$defs": {"fallback": {"$dynamicAnchor": "T", "type": "string"}},
            "items": {"$dynamicRef": "#T"}
        }
    },
    "properties": {
        "a": {"$ref": "holder#/$defs/use"},
        "b": {"$ref": "shared"}
    }
}) ; "stray id key")]
fn resource_anchors_bind_below_any_entry_point(schema: &Value) {
    assert_validation_parity(
        schema,
        &[
            json!({"a": [1]}),
            json!({"a": ["s"]}),
            json!({"b": ["s"]}),
            json!({"b": [1]}),
        ],
    );
}

// `$recursiveAnchor` counts only at a resource root; a nested one binds nothing.
#[test]
fn nested_recursive_anchor_does_not_bind_the_resource() {
    let schema = json!({
        "$schema": "https://json-schema.org/draft/2019-09/schema",
        "$id": "https://example.com/nested/root",
        "$defs": {
            "phantom": {"properties": {"x": {"$recursiveAnchor": true}}},
            "a": {"$id": "a", "$recursiveAnchor": true, "maxProperties": 1, "properties": {"m": {"$ref": "shared"}}},
            "b": {"$id": "b", "$recursiveAnchor": true, "properties": {"m": {"$ref": "shared"}}},
            "shared": {
                "$id": "shared",
                "$recursiveAnchor": true,
                "properties": {"deep": {"$recursiveRef": "#"}}
            }
        },
        "properties": {
            "pa": {"$ref": "a"},
            "pb": {"$ref": "b"}
        }
    });
    assert_validation_parity(
        &schema,
        &[
            json!({"pa": {"m": {"deep": {"q": 1, "r": 2}}}}),
            json!({"pb": {"m": {"deep": {"q": 1, "r": 2}}}}),
            json!({"pa": {"m": {"deep": {}}}}),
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
fn absolute_self_reference_collapses_to_the_root_pointer() {
    // A ref written as the root's own `$id` resolves to the whole document. Detection relies on the
    // registry borrowing the root `Value` (pointer identity), so a non-`#` form must still emit
    // the `#` self-pointer rather than a canonical URN definition.
    let canonical = canonicalize(&json!({
        "$id": "https://example.com/root",
        "type": "object",
        "properties": {
            "self": {"$ref": "https://example.com/root"}
        }
    }))
    .expect("canonicalizes");

    let emitted = canonical.to_json_schema();
    assert_eq!(emitted["properties"]["self"], json!({"$ref": "#"}));
    assert!(
        canonical.definitions().next().is_none(),
        "the root self-reference is not materialized as a definition"
    );
}

#[test]
fn registry_already_holding_the_root_uri_still_canonicalizes() {
    // A caller may pre-register the very schema they canonicalize. `build` re-adds the root under its
    // own base URI, so this exercises the add-under-an-existing-URI path.
    let schema = json!({
        "$id": "https://example.com/root",
        "$ref": "#/$defs/value",
        "$defs": {"value": {"type": "string"}}
    });
    let registry = Registry::new()
        .add("https://example.com/root", &schema)
        .expect("resource URI is valid")
        .prepare()
        .expect("registry prepares");

    let canonical = options()
        .with_registry(&registry)
        .canonicalize(&schema)
        .expect("canonicalizes despite the pre-registered root");

    assert_eq!(
        canonical.view(),
        CanonicalView::Reference("#/$defs/value".to_string())
    );
    let definitions: Vec<_> = canonical.definitions().collect();
    assert_eq!(definitions.len(), 1);
    assert_eq!(definitions[0].0, "#/$defs/value");
    assert_eq!(
        canonical.to_json_schema()["$defs"]["value"],
        json!({"type": "string"})
    );
}

#[test]
fn a_definition_name_written_as_a_canonical_uri_does_not_alias_a_registry_resource() {
    // Both references mint the same key; aliasing them would make the document empty while the
    // validator accepts `"x"`. Only a registry reaches this route; the suite covers the `$id` one.
    let remote = json!({"$id": "http://remote/a", "type": "string"});
    let registry = Registry::new()
        .add("http://remote/a", &remote)
        .expect("resource URI is valid")
        .prepare()
        .expect("registry prepares");
    let schema = json!({
        "anyOf": [
            {"$ref": "#/$defs/urn:jsonschema:canonical:http%253A%252F%252Fremote%252Fa"},
            {"$ref": "http://remote/a"}
        ],
        "$defs": {
            "urn:jsonschema:canonical:http%3A%2F%2Fremote%2Fa": {
                "type": "object",
                "required": ["p"],
                "properties": {
                    "p": {"$ref": "#/$defs/urn:jsonschema:canonical:http%253A%252F%252Fremote%252Fa"}
                }
            }
        }
    });

    let canonical = options()
        .with_registry(&registry)
        .canonicalize(&schema)
        .expect("canonicalizes");
    assert_eq!(canonical.kind(), CanonicalKind::Raw);
    assert_ne!(
        canonical.satisfiability(),
        Satisfiability::No,
        "the string branch accepts a value, so the document is not empty"
    );

    let validator = jsonschema::options()
        .with_registry(&registry)
        .build(&schema)
        .expect("builds");
    assert!(validator.is_valid(&json!("x")));
}

#[test]
fn unsupported_reference_target_keeps_the_whole_document_raw() {
    let schema = json!({
        "$ref": "#/$defs/value",
        "$defs": {"value": {"dependencies": {}, "unevaluatedProperties": false}}
    });
    let canonical = canonicalize(&schema).expect("canonicalizes");

    assert!(matches!(canonical.view(), CanonicalView::Raw(_)));
    assert_eq!(canonical.to_json_schema(), schema);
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
#[test_case(&json!({"type": "object", "propertyNames": {"format": "only-ok"}}), &json!({"nope": 1}); "key constraint")]
#[test_case(&json!({"type": "object", "properties": {"a": {"type": "string", "format": "only-ok"}}}), &json!({"a": "nope"}); "property schema")]
#[test_case(&json!({"type": "object", "properties": {"a": {"format": "only-ok"}}}), &json!({"a": "nope"}); "untyped property schema")]
#[test_case(&json!({"type": "object", "properties": {"a": {"type": "object", "propertyNames": {"format": "only-ok"}}}}), &json!({"a": {"nope": 1}}); "nested object")]
#[test_case(&json!({"type": "array", "items": {"type": "string", "format": "only-ok"}}), &json!(["nope"]); "item schema")]
#[test_case(&json!({"type": "array", "contains": {"type": "string", "format": "only-ok"}}), &json!(["nope"]); "contains schema")]
#[test_case(&json!({"type": "object", "properties": {"a": {"type": "array", "contains": {"type": "string", "format": "only-ok"}}}}), &json!({"a": ["nope"]}); "contains under a property")]
#[test_case(&json!({"type": "object", "properties": {"a": {"type": "object", "additionalProperties": {"format": "only-ok"}}}}), &json!({"a": {"b": "nope"}}); "additional properties schema")]
#[test_case(&json!({"type": "object", "properties": {"a": {"type": "array", "contains": {"not": {"format": "only-ok"}}, "minContains": 0, "maxContains": 1}}}), &json!({"a": ["nope", "other"]}); "excluded format under maxContains")]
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

#[test_case(&json!({"type": "string", "format": "only-ok"}), &json!("nope"); "string")]
#[test_case(&json!({"type": "array", "contains": {"type": "string", "format": "only-ok"}}), &json!(["nope"]); "array element")]
#[test_case(&json!({"type": "array", "contains": {"anyOf": [{"type": "string", "format": "only-ok"}, {"type": "object", "required": ["k"]}]}, "minContains": 3}), &json!(["nope", "nope", "nope"]); "equal array elements")]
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
#[test_case("iri", "iri-reference"; "an IRI is an IRI reference")]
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
#[test_case(Draft::Draft6; "draft 6")]
#[test_case(Draft::Draft7; "draft 7")]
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

// A Draft 4 integer property schema is a typed group, which the format scan walks past to reach the
// key whose format it cannot check.
#[test]
fn uncheckable_format_scan_walks_a_typed_group() {
    let instance = json!({"b": "nope"});
    let schema = json!({"anyOf": [
        {"enum": [instance]},
        {"type": "object", "properties": {
            "a": {"type": "integer", "enum": [1, 2]},
            "b": {"type": "string", "format": "only-ok"}
        }}
    ]});
    let canonical = options()
        .with_draft(Draft::Draft4)
        .should_validate_formats(true)
        .canonicalize(&schema)
        .expect("canonicalizes");
    let build = |value: &Value| {
        ::jsonschema::options()
            .with_draft(Draft::Draft4)
            .with_format("only-ok", |text: &str| text == "ok")
            .should_validate_formats(true)
            .build(value)
            .expect("builds")
    };
    assert!(build(&schema).is_valid(&instance));
    assert!(build(&canonical.to_json_schema()).is_valid(&instance));
}

// An unsupported document keeps document identity, where `1` and `1.0` are distinct - unlike JSON
// value equality, which reads them as the same number.
#[test]
fn unsupported_documents_hash_by_document_identity() {
    let canonical = |text: &str| {
        canonicalize(&serde_json::from_str::<Value>(text).expect("valid schema JSON"))
            .expect("canonicalizes")
    };
    let integer = canonical(
        r#"{"dependencies": {}, "unevaluatedProperties": {"enum": [1, null, true, "x", [2], {"b": 3}]}}"#,
    );
    let float = canonical(
        r#"{"dependencies": {}, "unevaluatedProperties": {"enum": [1.0, null, true, "x", [2], {"b": 3}]}}"#,
    );
    assert_eq!(integer.kind(), CanonicalKind::Raw);
    let distinct: HashSet<CanonicalSchema> =
        [integer.clone(), float, integer].into_iter().collect();
    assert_eq!(distinct.len(), 2);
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

// Arbitrary precision models a bound past `u64`/`i64` - both signs, and the `(i64::MAX, u64::MAX]`
// range specifically - as a big integer and emits it back exactly; the default build keeps such a
// document raw.
#[cfg(feature = "arbitrary-precision")]
#[test_case(r#"{"type": "string", "minLength": 99999999999999999999999}"#, CanonicalKind::String, "minLength", "99999999999999999999999"; "length bound")]
#[test_case(r#"{"type": "integer", "minimum": 99999999999999999999999}"#, CanonicalKind::Integer, "minimum", "99999999999999999999999"; "integer bound")]
#[test_case(r#"{"type": "array", "minItems": 99999999999999999999999}"#, CanonicalKind::Array, "minItems", "99999999999999999999999"; "array length bound")]
#[test_case(r#"{"type": "object", "minProperties": 99999999999999999999999}"#, CanonicalKind::Object, "minProperties", "99999999999999999999999"; "object size bound")]
#[test_case(r#"{"type": "integer", "maximum": 18446744073709551615}"#, CanonicalKind::Integer, "maximum", "18446744073709551615"; "integer maximum at u64 max")]
#[test_case(r#"{"type": "number", "maximum": 18446744073709551615}"#, CanonicalKind::Number, "maximum", "18446744073709551615"; "number maximum at u64 max")]
#[test_case(r#"{"type": "integer", "minimum": -99999999999999999999999}"#, CanonicalKind::Integer, "minimum", "-99999999999999999999999"; "integer minimum below negative i64")]
fn past_range_bound_round_trips(text: &str, kind: CanonicalKind, keyword: &str, bound: &str) {
    let schema: Value = serde_json::from_str(text).expect("valid schema JSON");
    let canonical = canonicalize(&schema).expect("canonicalizes");
    assert_eq!(canonical.kind(), kind);
    assert_eq!(canonical.to_json_schema()[keyword].to_string(), bound);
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
    r#"{"not": {"type": "array", "maxItems": 99999999999999999999999}}"#,
    r#"{"anyOf": [{"type": ["null", "boolean", "number", "string", "object"]}, {"type": "array", "minItems": 100000000000000000000000}]}"#;
    "array length above a maximum"
)]
#[test_case(
    r#"{"not": {"type": "object", "maxProperties": 99999999999999999999999}}"#,
    r#"{"anyOf": [{"type": ["null", "boolean", "number", "string", "array"]}, {"type": "object", "minProperties": 100000000000000000000000}]}"#;
    "object size above a maximum"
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

// Without a `type`, arbitrary precision keeps the bound on the number branch of the type split rather
// than dropping to raw.
#[cfg(feature = "arbitrary-precision")]
#[test_case(r#"{"maximum": 18446744073709551615}"#, "maximum", "18446744073709551615"; "untyped maximum at u64 max")]
#[test_case(r#"{"minimum": -18446744073709551615}"#, "minimum", "-18446744073709551615"; "untyped minimum below negative i64")]
#[test_case(r#"{"maximum": -99999999999999999999999}"#, "maximum", "-99999999999999999999999"; "untyped maximum below negative i64")]
fn untyped_past_range_numeric_bound_round_trips(text: &str, keyword: &str, bound: &str) {
    let schema: Value = serde_json::from_str(text).expect("valid schema JSON");
    let canonical = canonicalize(&schema).expect("canonicalizes");
    assert_eq!(canonical.kind(), CanonicalKind::AnyOf);
    let emitted = canonical.to_json_schema();
    let branches = emitted["anyOf"].as_array().expect("anyOf branches");
    let number_branch = branches
        .iter()
        .find(|branch| branch["type"] == json!("number"))
        .expect("number branch");
    assert_eq!(number_branch[keyword].to_string(), bound);
}

// A bound past the `f64` range must not swallow its exclusive partner on the same side: the
// canonical form would accept values the document rejects.
#[cfg(feature = "arbitrary-precision")]
#[test_case(r#"{"type": "number", "maximum": 1e400, "exclusiveMaximum": 0.1}"#, "exclusiveMaximum", "0.1"; "maximum past f64 range")]
#[test_case(r#"{"type": "number", "minimum": -1e400, "exclusiveMinimum": 0.1}"#, "exclusiveMinimum", "0.1"; "minimum past f64 range")]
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

// The `regex` engine rejects a negative lookahead the fancy engine accepts.
#[test]
fn pattern_engine_selects_dialect() {
    let schema = json!({"pattern": "^(?!x)"});
    assert!(canonicalize(&schema).is_ok());
    let error = options()
        .with_pattern_options(PatternOptions::regex())
        .canonicalize(&schema)
        .unwrap_err();
    assert!(matches!(
        error,
        CanonicalizationError::InvalidPattern { .. }
    ));
}

// The engine would unroll the count past the default size limit; counting characters needs none,
// and the values the pattern rejects leave the `enum`.
#[test_case(r"^[^\p{C}]{1,204800}$"; "repeated class")]
#[test_case(r"^([^\p{C}]{1,204800})$"; "repeated class in a capture group")]
fn pattern_with_a_huge_count_canonicalizes(pattern: &str) {
    let schema = json!({"type": "string", "pattern": pattern, "enum": ["", "ab", "\u{1}"]});
    let canonical = canonicalize(&schema).expect("canonicalizes");
    assert_eq!(
        canonical.to_json_schema(),
        json!({"$schema": "https://json-schema.org/draft/2020-12/schema", "const": "ab"})
    );
}

// The values the pattern rejects leave the `enum`; `\d` matches ASCII digits only.
#[test_case(r"^(?<n>\d)\k<n>$"; "named backreference")]
#[test_case(r"^(\d)\1$"; "numbered backreference")]
fn pattern_with_a_backreference_canonicalizes(pattern: &str) {
    let schema = json!({"type": "string", "pattern": pattern, "enum": ["11", "12", "٣٣"]});
    let canonical = canonicalize(&schema).expect("canonicalizes");
    assert_eq!(
        canonical.to_json_schema(),
        json!({"$schema": "https://json-schema.org/draft/2020-12/schema", "const": "11"})
    );
}

// The `regex` engine has no backreferences.
#[test]
fn named_backreference_under_the_regex_engine() {
    let error = options()
        .with_pattern_options(PatternOptions::regex())
        .canonicalize(&json!({"pattern": r"(?<n>x)\k<n>"}))
        .unwrap_err();
    assert_eq!(
        error.to_string(),
        r#"invalid regular expression: "(?<n>x)\\k<n>""#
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

#[test_case(&json!({"type": "string"}), CanonicalKind::MultiType, "multi_type"; "multi_type")]
#[test_case(&json!({"const": 1}), CanonicalKind::Const, "const"; "const_value")]
#[test_case(&json!({"enum": [1, 2, 3]}), CanonicalKind::Enum, "enum"; "enum_values")]
#[test_case(&json!({}), CanonicalKind::True, "true"; "empty object")]
#[test_case(&json!(false), CanonicalKind::False, "false"; "boolean false")]
#[test_case(&json!({"type": "integer", "minimum": 0}), CanonicalKind::Integer, "integer"; "integer_leaf")]
#[test_case(&json!({"type": "number", "minimum": 0}), CanonicalKind::Number, "number"; "number_leaf")]
#[test_case(&json!({"dependencies": {}, "unevaluatedProperties": false}), CanonicalKind::Raw, "raw"; "raw")]
fn kind_reports_its_label(schema: &Value, kind: CanonicalKind, label: &str) {
    let canonical = canonicalize(schema).expect("canonicalizes");
    assert_eq!(canonical.kind(), kind);
    assert_eq!(canonical.kind().as_str(), label);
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

// Draft 4 `integer` is a typed group an interval bound narrows; a bound excluding every member leaves
// nothing satisfiable, a mixed type set guards only its integer members, and the bound may sit on
// either side of the intersection.
#[test_case(&json!({"type": "integer", "enum": [1, 2, 3], "minimum": 2}), &json!({"type": "integer", "enum": [2, 3]}); "narrows to survivors")]
#[test_case(&json!({"type": "integer", "enum": [1, 2, 3], "minimum": 5}), &json!({"not": {}}); "bound excludes all")]
#[test_case(&json!({"allOf": [{"type": ["string", "integer"]}, {"enum": ["a", 1]}]}), &json!({"anyOf": [{"type": "integer", "enum": [1]}, {"enum": ["a"]}]}); "mixed type set guards only integers")]
#[test_case(&json!({"allOf": [{"type": "integer", "minimum": 2}, {"type": "integer", "enum": [1, 2, 3]}]}), &json!({"type": "integer", "enum": [2, 3]}); "bound before typed group")]
fn draft4_integer_typed_group_intersects_bound(schema: &Value, expected: &Value) {
    let canonical = options()
        .with_draft(Draft::Draft4)
        .canonicalize(schema)
        .expect("canonicalizes");
    let mut expected = expected.as_object().expect("object").clone();
    expected.insert(
        "$schema".into(),
        json!("http://json-schema.org/draft-04/schema#"),
    );
    assert_eq!(canonical.to_json_schema(), Value::Object(expected));
}

// Draft 4 keeps a type guard on `integer` values because value equality cannot tell `1` from `1.0`,
// whether the values come from the same object or satisfy a bound from another `allOf` branch.
#[test_case(&json!({"type": "integer", "enum": [1, 2, 3]}); "same object")]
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

// `unevaluatedProperties` beside an instance-dependent applicator is unsupported, so the document
// goes raw at the root without descending into the nesting.
#[test]
fn deeply_nested_document_round_trips() {
    let mut schema = json!({"type": "string"});
    for _ in 0..300 {
        let mut map = Map::new();
        map.insert("dependencies".to_string(), json!({}));
        map.insert("unevaluatedProperties".to_string(), schema);
        schema = Value::Object(map);
    }
    let canonical = canonicalize(&schema).expect("canonicalizes");
    assert_eq!(canonical.to_json_schema(), schema);
}

// The negation of a type set missing only `null` (or only `boolean`) is the same canonical node
// the directly written form produces, not a sibling `MultiType` shape.
#[test]
fn negated_type_set_converges_with_the_direct_form() {
    let negated =
        canonicalize(&json!({"not": {"type": ["boolean", "number", "string", "array", "object"]}}))
            .unwrap();
    assert_eq!(negated, canonicalize(&json!({"type": "null"})).unwrap());
    let negated =
        canonicalize(&json!({"not": {"type": ["null", "number", "string", "array", "object"]}}))
            .unwrap();
    assert_eq!(negated, canonicalize(&json!({"type": "boolean"})).unwrap());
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

// An integer-valued float becomes its integer form on both sides of zero.
#[test_case(&json!(5.0), &json!(5); "positive")]
#[test_case(&json!(-5.0), &json!(-5); "negative")]
fn integer_valued_float_const_becomes_integer(float: &Value, integer: &Value) {
    let from_float = canonicalize(&json!({ "const": float })).unwrap();
    let from_integer = canonicalize(&json!({ "const": integer })).unwrap();
    assert_eq!(from_float, from_integer);
    assert_eq!(
        from_float.to_json_schema(),
        json!({"$schema": "https://json-schema.org/draft/2020-12/schema", "const": integer})
    );
}

// A finite value set that fills a JSON type's whole domain collapses to a `type`; a partial set stays an `enum`.
#[test_case(&json!({"enum": [null, false, true]}), &json!({"type": ["null", "boolean"]}); "saturates null and boolean")]
#[test_case(&json!({"enum": [false, true]}), &json!({"type": "boolean"}); "saturates boolean")]
#[test_case(&json!({"enum": [null, false]}), &json!({"enum": [null, false]}); "partial set stays enum")]
fn finite_value_set_saturation(schema: &Value, expected: &Value) {
    let canonical = canonicalize(schema).expect("canonicalizes");
    let mut expected = expected.as_object().expect("object").clone();
    expected.insert(
        "$schema".into(),
        json!("https://json-schema.org/draft/2020-12/schema"),
    );
    assert_eq!(canonical.to_json_schema(), Value::Object(expected));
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

// Each draft stamps its own `$schema` URI onto the emitted document.
#[test_case(Draft::Draft6, "http://json-schema.org/draft-06/schema#"; "draft6")]
#[test_case(Draft::Draft201909, "https://json-schema.org/draft/2019-09/schema"; "draft2019-09")]
fn draft_stamps_its_schema_uri(draft: Draft, uri: &str) {
    let canonical = options()
        .with_draft(draft)
        .canonicalize(&json!({"type": "string"}))
        .expect("canonicalizes");
    assert_eq!(
        canonical.to_json_schema(),
        json!({"$schema": uri, "type": "string"})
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
#[test_case(752_577_685_822_761.1, true; "twenty steps of the larger divisor")]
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
#[test_case(0.07, 526_804_380_075_932.75; "beside seven hundredths")]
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

// Arbitrary precision decides every divisor exactly, so divisors the default build reads with
// different arithmetic still merge there.
#[cfg(feature = "arbitrary-precision")]
#[test_case(
    r#"{"allOf":[{"type":"number","multipleOf":3},{"type":"number","multipleOf":1.5}]}"#,
    &json!({"type": "integer", "multipleOf": 3});
    "a whole divisor stands for a fractional one it covers"
)]
#[test_case(
    r#"{"allOf":[{"type":"number","multipleOf":2},{"type":"number","multipleOf":2.5}]}"#,
    &json!({"type": "integer", "multipleOf": 10});
    "unlike divisors merge into their common multiple"
)]
fn unlike_divisors_merge_under_arbitrary_precision(text: &str, expected: &Value) {
    let schema: Value = serde_json::from_str(text).expect("valid schema JSON");
    let mut form = canonicalize(&schema)
        .expect("canonicalizes")
        .to_json_schema();
    form.as_object_mut().expect("object").remove("$schema");
    assert_eq!(&form, expected);
}

// Embedded rather than read off disk: `wasm32` has no filesystem.
macro_rules! bundled_metaschemas {
    ($($path:literal),* $(,)?) => {
        &[$(($path, include_str!(concat!("../../jsonschema-referencing/metaschemas/", $path)))),*]
    };
}

const BUNDLED_METASCHEMAS: &[(&str, &str)] = bundled_metaschemas![
    "draft4.json",
    "draft6.json",
    "draft7.json",
    "draft2019-09/schema.json",
    "draft2019-09/meta/applicator.json",
    "draft2019-09/meta/content.json",
    "draft2019-09/meta/core.json",
    "draft2019-09/meta/format.json",
    "draft2019-09/meta/meta-data.json",
    "draft2019-09/meta/validation.json",
    "draft2020-12/schema.json",
    "draft2020-12/meta/applicator.json",
    "draft2020-12/meta/content.json",
    "draft2020-12/meta/core.json",
    "draft2020-12/meta/format-annotation.json",
    "draft2020-12/meta/format-assertion.json",
    "draft2020-12/meta/meta-data.json",
    "draft2020-12/meta/unevaluated.json",
    "draft2020-12/meta/validation.json",
];

// Every bundled metaschema must reach the structural IR.
#[test]
fn bundled_metaschemas_are_modeled() {
    let mut raw = Vec::new();
    for (name, text) in BUNDLED_METASCHEMAS {
        let schema: Value = serde_json::from_str(text).expect("a bundled metaschema is valid JSON");
        match options().canonicalize(&schema) {
            Ok(canonical) if canonical.kind() == CanonicalKind::Raw => raw.push(*name),
            Ok(_) => {}
            Err(error) => panic!("{name}: {error}"),
        }
    }
    assert!(raw.is_empty(), "these metaschemas stayed raw: {raw:#?}");
}

// Registry resources skip metaschema validation; only the referring document goes through it. A
// reference into a malformed one must degrade to `Raw` rather than error or panic.
#[test_case(&json!({"type": 5}); "type is not a name")]
#[test_case(&json!({"if": 5}); "subschema is not a schema")]
#[test_case(&json!({"dependencies": {"a": 5}}); "dependency is neither schema nor name list")]
#[test_case(&json!({"dependentRequired": {"a": ["x", 1]}}); "dependent requirement is not a name")]
#[test_case(&json!({"dependentSchemas": {"a": 5}}); "dependent schema is not a schema")]
#[test_case(&json!({"items": [true]}); "2020-12 items is not a tuple")]
#[test_case(
    &json!({"contains": 5, "unevaluatedItems": false});
    "contains beside unevaluated items is not a schema"
)]
#[test_case(
    &json!({"allOf": [5], "unevaluatedProperties": false});
    "property cover branch is not a schema"
)]
#[test_case(
    &json!({"allOf": [5], "unevaluatedItems": false});
    "item cover branch is not a schema"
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
    Draft::Draft202012,
    &json!({
        "$schema": "https://json-schema.org/draft/2019-09/schema",
        "items": [{"type": "string"}],
        "additionalItems": false
    }),
    &[json!([]), json!(["a"]), json!(5)],
    &[json!([1]), json!(["a", "b"])];
    "a 2019-09 tuple under 2020-12"
)]
#[test_case(
    Draft::Draft201909,
    &json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "prefixItems": [{"type": "string"}],
        "items": false
    }),
    &[json!([]), json!(["a"]), json!(5)],
    &[json!([1]), json!(["a", "b"])];
    "a 2020-12 tuple under 2019-09"
)]
#[test_case(
    Draft::Draft7,
    &json!({
        "$schema": "http://json-schema.org/draft-06/schema#",
        "type": "object",
        "if": {"required": ["a"]},
        "then": false
    }),
    &[json!({}), json!({"a": 1})],
    &[json!(5)];
    "a draft 6 resource holding the name of a draft 7 keyword"
)]
#[test_case(
    Draft::Draft202012,
    &json!({
        "$schema": "http://json-schema.org/draft-07/schema#",
        "$ref": "#/definitions/whole",
        "type": "string",
        "definitions": {"whole": {"type": "integer"}}
    }),
    &[json!(1)],
    &[json!("a"), json!(1.5)];
    "a draft 7 reference beside other keywords under 2020-12"
)]
#[test_case(
    Draft::Draft7,
    &json!({
        "$schema": "https://json-schema.org/draft/2019-09/schema",
        "$ref": "#/$defs/whole",
        "minimum": 3,
        "$defs": {"whole": {"type": "integer"}}
    }),
    &[json!(3)],
    &[json!("a"), json!(2)];
    "a 2019-09 reference beside other keywords under draft 7"
)]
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
        "$schema": "http://json-schema.org/draft-07/schema#",
        "type": "integer",
        "minimum": 0
    }),
    &[json!(0), json!(1), json!(1.0)],
    &[json!(1.5), json!(-1), json!(-1.0), json!("a")];
    "a later integer under draft 4"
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
#[test_case(
    Draft::Draft202012,
    &json!({"$schema": "http://json-schema.org/draft-07/schema#", "contentEncoding": "base64"}),
    &[json!("Zm9v"), json!(5)],
    &[json!("not base64!!!")];
    "draft 7 encoded content under 2020-12"
)]
#[test_case(
    Draft::Draft201909,
    &json!({"$schema": "http://json-schema.org/draft-07/schema#", "contentEncoding": "base64"}),
    &[json!("Zm9v"), json!(5)],
    &[json!("not base64!!!")];
    "draft 7 encoded content under 2019-09"
)]
#[test_case(
    Draft::Draft6,
    &json!({"$schema": "http://json-schema.org/draft-07/schema#", "contentEncoding": "base64"}),
    &[json!("Zm9v"), json!(5)],
    &[json!("not base64!!!")];
    "draft 7 encoded content under draft 6"
)]
#[test_case(
    Draft::Draft4,
    &json!({"$schema": "http://json-schema.org/draft-07/schema#", "contentEncoding": "base64"}),
    &[json!("Zm9v"), json!(5)],
    &[json!("not base64!!!")];
    "draft 7 encoded content under draft 4"
)]
#[test_case(
    Draft::Draft202012,
    &json!({
        "$schema": "http://json-schema.org/draft-07/schema#",
        "contentMediaType": "application/json"
    }),
    &[json!("{}"), json!(5)],
    &[json!("{")];
    "draft 7 content of a media type under 2020-12"
)]
#[test_case(
    Draft::Draft202012,
    &json!({
        "$schema": "http://json-schema.org/draft-07/schema#",
        "contentMediaType": "application/json",
        "contentEncoding": "base64"
    }),
    &[json!("e30="), json!(5)],
    &[json!("{}"), json!("Zm9v"), json!("not base64!!!")];
    "draft 7 encoded content of a media type under 2020-12"
)]
#[test_case(
    Draft::Draft7,
    &json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "type": "string",
        "contentMediaType": "application/json",
        "contentEncoding": "base64"
    }),
    &[json!("Zm9v"), json!("not base64!!!")],
    &[json!(5)];
    "2020-12 content keywords under draft 7"
)]
#[test_case(
    Draft::Draft7,
    &json!({
        "$schema": "https://json-schema.org/draft/2019-09/schema",
        "type": "string",
        "contentMediaType": "application/json",
        "contentEncoding": "base64"
    }),
    &[json!("Zm9v"), json!("not base64!!!")],
    &[json!(5)];
    "2019-09 content keywords under draft 7"
)]
#[test_case(
    Draft::Draft7,
    &json!({
        "$schema": "http://json-schema.org/draft-06/schema#",
        "type": "string",
        "contentMediaType": "application/json",
        "contentEncoding": "base64"
    }),
    &[json!("Zm9v"), json!("not base64!!!")],
    &[json!(5)];
    "draft 6 content keywords under draft 7"
)]
#[test_case(
    Draft::Draft7,
    &json!({
        "$schema": "http://json-schema.org/draft-04/schema#",
        "type": "string",
        "contentMediaType": "application/json",
        "contentEncoding": "base64"
    }),
    &[json!("Zm9v"), json!("not base64!!!")],
    &[json!(5)];
    "draft 4 content keywords under draft 7"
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
#[test_case(
    Draft::Draft202012,
    "https://example.com/target",
    &json!({
        "$schema": "http://json-schema.org/draft-07/schema#",
        "allOf": [
            {"type": "string", "format": "hostname"},
            {
                "$schema": "http://json-schema.org/draft-06/schema#",
                "$id": "https://example.com/earlier",
                "format": "hostname"
            }
        ]
    });
    "one string under a format two drafts check differently"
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
        "$schema": "http://json-schema.org/draft-07/schema#",
        "$ref": "#/$defs/any",
        "$defs": {"any": true},
        "dependentRequired": {"a": ["b"]}
    }),
    false;
    "at the root of a document read under a draft it does not declare"
)]
#[test_case(
    &json!({
        "$ref": "#/examples/0",
        "examples": [{
            "$schema": "http://json-schema.org/draft-07/schema#",
            "$ref": "#/$defs/any",
            "dependentRequired": {"a": ["b"]}
        }],
        "$defs": {"any": true}
    }),
    true;
    "at a reference target outside any subschema position"
)]
fn keywords_beside_a_reference_are_read_under_the_draft_of_their_node(
    document: &Value,
    ignored: bool,
) {
    let canonical = options()
        .with_draft(Draft::Draft201909)
        .canonicalize(document)
        .expect("canonicalizes");
    let build = |schema: &Value| {
        jsonschema::options()
            .with_draft(Draft::Draft201909)
            .build(schema)
            .expect("the schema builds")
    };
    let written = build(document);
    let reduced = build(&canonical.to_json_schema());

    for instance in [json!({"a": 1}), json!({"a": 1, "b": 2}), json!({})] {
        assert_eq!(
            written.is_valid(&instance),
            reduced.is_valid(&instance),
            "{instance}"
        );
    }
    assert_eq!(written.is_valid(&json!({"a": 1})), ignored);
}

#[test_case(
    &json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "$id": "https://example.com/root",
        "$dynamicAnchor": "node",
        "type": "object",
        "properties": {
            "old": {
                "$schema": "http://json-schema.org/draft-07/schema#",
                "$id": "https://example.com/old",
                "type": "string"
            },
            "next": {"$dynamicRef": "#node"}
        }
    }),
    &[json!({"old": "a", "next": {"next": {"old": "b"}}})],
    &[json!({"next": {"old": 1}}), json!({"next": 1})];
    "beside a resource of a draft without dynamic references"
)]
#[test_case(
    &json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "$id": "https://example.com/root",
        "properties": {
            "text": {"$ref": "https://example.com/text"},
            "whole": {"$ref": "https://example.com/whole"}
        },
        "$defs": {
            "text": {
                "$schema": "https://json-schema.org/draft/2019-09/schema",
                "$id": "https://example.com/text",
                "$recursiveAnchor": true,
                "anyOf": [{"type": "string"}, {"$ref": "https://example.com/between"}]
            },
            "whole": {
                "$schema": "https://json-schema.org/draft/2019-09/schema",
                "$id": "https://example.com/whole",
                "$recursiveAnchor": true,
                "anyOf": [{"type": "integer"}, {"$ref": "https://example.com/between"}]
            },
            "between": {
                "$id": "https://example.com/between",
                "$ref": "https://example.com/tree"
            },
            "tree": {
                "$schema": "https://json-schema.org/draft/2019-09/schema",
                "$id": "https://example.com/tree",
                "$recursiveAnchor": true,
                "type": "object",
                "properties": {"child": {"$recursiveRef": "#"}}
            }
        }
    }),
    &[json!({"text": {"child": "a"}}), json!({"whole": {"child": {"child": 1}}})],
    &[json!({"text": {"child": 1}}), json!({"whole": {"child": "a"}})];
    "a recursive reference reached through a resource of a later draft along two paths"
)]
#[test_case(
    &json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "$id": "https://example.com/root",
        "properties": {
            "text": {"$ref": "https://example.com/text"},
            "whole": {"$ref": "https://example.com/whole"}
        },
        "$defs": {
            "text": {
                "$id": "https://example.com/text",
                "$dynamicAnchor": "node",
                "anyOf": [{"type": "string"}, {"$ref": "https://example.com/between"}]
            },
            "whole": {
                "$id": "https://example.com/whole",
                "$dynamicAnchor": "node",
                "anyOf": [{"type": "integer"}, {"$ref": "https://example.com/between"}]
            },
            "between": {
                "$schema": "https://json-schema.org/draft/2019-09/schema",
                "$id": "https://example.com/between",
                "$ref": "https://example.com/tree"
            },
            "tree": {
                "$id": "https://example.com/tree",
                "$dynamicAnchor": "node",
                "type": "object",
                "properties": {"child": {"$dynamicRef": "#node"}}
            }
        }
    }),
    &[json!({"text": {"child": "a"}}), json!({"whole": {"child": {"child": 1}}})],
    &[json!({"text": {"child": 1}}), json!({"whole": {"child": "a"}})];
    "a dynamic reference reached through a resource of an earlier draft along two paths"
)]
#[test_case(
    &json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "$id": "https://example.com/root",
        "$ref": "https://example.com/outer",
        "$defs": {
            "outer": {
                "$schema": "https://json-schema.org/draft/2019-09/schema",
                "$id": "https://example.com/outer",
                "$dynamicAnchor": "node",
                "properties": {
                    "text": {"$ref": "https://example.com/text"},
                    "whole": {"$ref": "https://example.com/whole"}
                }
            },
            "text": {
                "$id": "https://example.com/text",
                "$dynamicAnchor": "node",
                "anyOf": [{"type": "string"}, {"$ref": "https://example.com/tree"}]
            },
            "whole": {
                "$id": "https://example.com/whole",
                "$dynamicAnchor": "node",
                "anyOf": [{"type": "integer"}, {"$ref": "https://example.com/tree"}]
            },
            "tree": {
                "$id": "https://example.com/tree",
                "$dynamicAnchor": "node",
                "type": "object",
                "properties": {"child": {"$dynamicRef": "#node"}}
            }
        }
    }),
    &[json!({"text": {"child": "a"}}), json!({"whole": {"child": {"child": 1}}})],
    &[json!({"text": {"child": 1}}), json!({"whole": {"child": "a"}})];
    "a dynamic anchor written in a resource of a draft that does not read it"
)]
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
#[test_case(
    Draft::Draft7,
    None,
    "http://json-schema.org/draft-07/schema#",
    "https://json-schema.org/draft/2020-12/schema",
    true;
    "in a resource whose draft does not assert, under a document whose draft does"
)]
#[test_case(
    Draft::Draft202012,
    None,
    "https://json-schema.org/draft/2020-12/schema",
    "http://json-schema.org/draft-07/schema#",
    false;
    "in a resource whose draft asserts, under a document whose draft does not"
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

#[test]
fn a_document_reaching_an_asserted_format_compares_with_one_of_its_own_draft() {
    let target = json!({
        "$schema": "http://json-schema.org/draft-07/schema#",
        "type": "string",
        "format": "ipv4"
    });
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
    let any_string = canonicalize(&json!({"type": "string"}));
    let address = canonicalize(&json!({"$ref": "https://example.com/target"}));

    assert_eq!(
        any_string.covers(&address).expect("comparable"),
        Containment::Yes
    );
    assert_eq!(
        address.covers(&any_string).expect("comparable"),
        Containment::No
    );
}

#[test_case(
    Draft::Draft202012,
    "https://example.com/target",
    &json!({"$schema": "http://json-schema.org/draft-04/schema#", "type": "integer"}),
    &[json!(1)],
    &[json!(1.0), json!(1.5), json!("a")];
    "an integer"
)]
#[test_case(
    Draft::Draft7,
    "https://example.com/target#/definitions/whole",
    &json!({
        "$schema": "http://json-schema.org/draft-04/schema#",
        "definitions": {"whole": {"type": "integer"}}
    }),
    &[json!(1)],
    &[json!(1.0), json!("a")];
    "a schema inside the resource"
)]
#[test_case(
    Draft::Draft201909,
    "https://example.com/target",
    &json!({"$schema": "http://json-schema.org/draft-04/schema#", "type": ["integer", "string"]}),
    &[json!(1), json!("a")],
    &[json!(1.0), json!(null)];
    "an integer beside another type"
)]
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
#[test_case(
    Draft::Draft202012,
    "https://example.com/target",
    &json!({
        "$schema": "http://json-schema.org/draft-04/schema#",
        "type": "number",
        "not": {"type": "integer"}
    }),
    &[json!(1.0), json!(1.5)],
    &[json!(1), json!("a")];
    "a number that is not an integer"
)]
#[test_case(
    Draft::Draft202012,
    "https://example.com/target",
    &json!({
        "$schema": "http://json-schema.org/draft-04/schema#",
        "type": "integer",
        "minimum": 0,
        "exclusiveMinimum": true
    }),
    &[json!(1)],
    &[json!(0), json!(1.0)];
    "an integer above an excluded bound"
)]
#[test_case(
    Draft::Draft202012,
    "https://example.com/target",
    &json!({"$schema": "http://json-schema.org/draft-04/schema#", "format": "ipv4"}),
    &[json!("127.0.0.1"), json!(1)],
    &[json!("nope")];
    "a format"
)]
#[test_case(
    Draft::Draft202012,
    "https://example.com/target",
    &json!({
        "$schema": "http://json-schema.org/draft-04/schema#",
        "type": "string",
        "format": "uri-reference"
    }),
    &[json!("\\\\WINDOWS\\fileshare")],
    &[json!(1)];
    "a format draft 4 does not check and later drafts do"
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
#[test_case(true; "the draft 4 integer first")]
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

// `contentEncoding` of the document itself is an annotation.
#[test_case(&json!({"type": "string", "contentEncoding": "base64"}), Containment::Yes, Containment::Unknown(UnknownContainmentReason::DifferenceNotExpressible); "every string")]
#[test_case(&json!({"const": "Zm9v"}), Containment::No, Containment::Yes; "an encoded string")]
#[test_case(&json!({"const": "not base64!!!"}), Containment::No, Containment::No; "a string that is not encoded")]
fn a_document_reaching_draft7_encoded_content_compares_with_one_of_its_own_draft(
    schema: &Value,
    covers_encoded: Containment,
    covered_by_encoded: Containment,
) {
    let encoded = encoded_content_of_a_draft7_resource();
    let own = read_under_2020_12_with_formats(schema);

    assert_eq!(own.covers(&encoded).expect("comparable"), covers_encoded);
    assert_eq!(
        encoded.covers(&own).expect("comparable"),
        covered_by_encoded
    );
}

#[test_case(false; "the encoded content first")]
#[test_case(true; "the string of the document first")]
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

#[test]
fn encoded_content_and_a_format_draft7_does_not_have_do_not_intersect() {
    let duration =
        read_under_2020_12_with_formats(&json!({"type": "string", "format": "duration"}));

    assert!(matches!(
        encoded_content_of_a_draft7_resource().intersect(&duration),
        Err(CanonicalizationError::UnsupportedResult)
    ));
}

#[test]
fn strings_under_a_format_two_drafts_check_differently_do_not_intersect() {
    let earlier =
        json!({"$schema": "http://json-schema.org/draft-06/schema#", "format": "hostname"});
    let later = json!({"$schema": "http://json-schema.org/draft-07/schema#", "format": "hostname"});
    let registry = Registry::new()
        .add("https://example.com/earlier", &earlier)
        .expect("resource URI is valid")
        .add("https://example.com/later", &later)
        .expect("resource URI is valid")
        .prepare()
        .expect("registry prepares");
    let canonicalize = |reference: &str| {
        options()
            .with_draft(Draft::Draft202012)
            .with_registry(&registry)
            .canonicalize(&json!({"type": "string", "allOf": [{"$ref": reference}]}))
            .expect("canonicalizes")
    };
    let earlier = canonicalize("https://example.com/earlier");
    let later = canonicalize("https://example.com/later");

    assert_ne!(earlier.kind(), CanonicalKind::Raw);
    assert_ne!(later.kind(), CanonicalKind::Raw);
    assert!(matches!(
        earlier.intersect(&later),
        Err(CanonicalizationError::UnsupportedResult)
    ));
}

#[test_case("http://json-schema.org/draft-06/schema#", "http://json-schema.org/draft-07/schema#"; "the earlier draft first")]
#[test_case("http://json-schema.org/draft-07/schema#", "http://json-schema.org/draft-06/schema#"; "the later draft first")]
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

#[test_case(false; "the later format first")]
#[test_case(true; "the format of the document first")]
fn a_format_two_drafts_check_differently_combines_with_the_one_of_the_document(swapped: bool) {
    let later = under(
        Draft::Draft6,
        &json!({"allOf": [{
            "$schema": "http://json-schema.org/draft-07/schema#",
            "$id": "https://example.com/later",
            "type": "string",
            "format": "hostname"
        }]}),
    );
    let own = under(
        Draft::Draft6,
        &json!({"type": "string", "format": "hostname"}),
    );
    let (left, right) = if swapped {
        (&own, &later)
    } else {
        (&later, &own)
    };

    assert_eq!(
        left.union(right).expect("unites").to_json_schema(),
        json!({
            "$schema": "http://json-schema.org/draft-06/schema#",
            "anyOf": [
                {
                    "$id": "urn:jsonschema:asserted-format:0",
                    "$schema": "http://json-schema.org/draft-07/schema#",
                    "type": "string",
                    "format": "hostname"
                },
                {"type": "string", "format": "hostname"}
            ]
        })
    );
    assert!(matches!(
        left.intersect(right),
        Err(CanonicalizationError::UnsupportedResult)
    ));
}

#[test_case(
    "/properties/value",
    &[json!(1.0)],
    &[json!(1), json!(2.0)];
    "the resource itself"
)]
#[test_case(
    "/properties/value/definitions/whole",
    &[json!(1)],
    &[json!(1.0), json!("a")];
    "a schema inside the resource"
)]
#[test_case(
    "/properties/value/definitions/named",
    &[json!(1)],
    &[json!(1.0), json!("a")];
    "a reference inside the resource, relative to it"
)]
#[test_case(
    "/properties/address",
    &[json!("127.0.0.1"), json!(1)],
    &[json!("nope")];
    "a resource of a draft that asserts formats"
)]
#[test_case(
    "/properties/a~1b%25c",
    &[json!(1)],
    &[json!(1.0)];
    "a resource under a key a pointer and a fragment both escape"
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
fn a_draft4_subschema_accepting_only_an_integer_valued_float_is_not_reported_empty() {
    let document = json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "properties": {
            "value": {
                "allOf": [{
                    "$schema": "http://json-schema.org/draft-04/schema#",
                    "id": "https://example.com/old",
                    "not": {"type": "integer"},
                    "enum": [1]
                }]
            }
        }
    });
    let prepared = options().prepare(&document).expect("prepares");

    assert_eq!(prepared.unsatisfiable().expect("reports"), BTreeMap::new());
    assert_eq!(
        prepared
            .canonicalize_at("/properties/value")
            .expect("canonicalizes")
            .satisfiability(),
        Satisfiability::Yes
    );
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
#[test_case("http://json-schema.org/schema#"; "http with fragment")]
#[test_case("https://json-schema.org/schema"; "https")]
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

#[test]
fn definition_looks_up_one_target() {
    let schema = canonicalize(&json!({
        "$defs": {"A": {"type": "string"}},
        "$ref": "#/$defs/A"
    }))
    .expect("canonicalizes");
    let (uri, expected) = schema.definitions().next().expect("one definition");
    assert_eq!(schema.definition(&uri), Some(expected));
    assert_eq!(schema.definition("#/$defs/absent"), None);
}

// Read as accepting everything, the pointer leaves two objects whose shared values the form cannot
// write, so the document keeps it.
#[test]
fn a_definition_naming_only_itself_has_no_known_satisfiability() {
    let schema = canonicalize(&json!({
        "allOf": [
            {"oneOf": [
                {"$ref": "#/$defs/loop"},
                {"not": {
                    "type": "object",
                    "additionalProperties": {"type": "string"},
                    "patternProperties": {"^a": {"minLength": 2}}
                }}
            ]},
            {
                "type": "object",
                "additionalProperties": {"type": "string"},
                "patternProperties": {"^b": {"maxLength": 5}}
            }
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
#[test_case(
    &json!({
        "$ref": "#/$defs/A",
        "$defs": {
            "A": {"type": "object", "properties": {"a": {"$ref": "#/$defs/B"}}},
            "B": {"type": "object", "properties": {"child": {"$ref": "#"}}}
        }
    }),
    "#/$defs/A";
    "through another target"
)]
fn definition_binds_a_target_naming_the_document_root(schema: &Value, uri: &str) {
    let canonical = canonicalize(schema).expect("canonicalizes");
    let target = canonical.definition(uri).expect("target");
    assert!(canonical.definitions().any(|(name, _)| name == uri));
    let document = target.definition("#").expect("document");
    assert_eq!(document.to_json_schema(), canonical.to_json_schema());
}

// A target emitted on its own keeps the document it named, so `#` still points at that document
// and not at the target standing in for it.
#[test]
fn emitting_a_target_keeps_the_document_it_named() {
    let canonical = canonicalize(&json!({
        "type": "object",
        "properties": {"allOf": {"$ref": "#/$defs/schemaArray"}},
        "$defs": {"schemaArray": {"type": "array", "minItems": 1, "items": {"$ref": "#"}}}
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
                "schemaArray": {"type": "array", "minItems": 1, "items": {"$ref": "#/$defs/root"}},
                "root": {"type": "object", "properties": {"allOf": {"$ref": "#/$defs/schemaArray"}}}
            },
            "type": "array",
            "minItems": 1,
            "items": {"$ref": "#/$defs/root"}
        })
    );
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

// The emitted document accepts what the target accepts, which the pointer it holds decides.
#[test]
fn an_emitted_target_accepts_what_the_target_accepts() {
    let canonical = canonicalize(&json!({
        "type": "object",
        "properties": {"allOf": {"$ref": "#/$defs/schemaArray"}},
        "$defs": {"schemaArray": {"type": "array", "minItems": 1, "items": {"$ref": "#"}}}
    }))
    .expect("canonicalizes");
    let emitted = canonical
        .definition("#/$defs/schemaArray")
        .expect("target")
        .to_json_schema();
    let emitted = jsonschema::validator_for(&emitted).expect("emitted builds");
    for (instance, valid) in [
        (json!([{}]), true),
        (json!([{"allOf": [{}]}]), true),
        (json!([[]]), false),
        (json!([]), false),
    ] {
        assert_eq!(emitted.is_valid(&instance), valid, "{instance}");
    }
}

// A target naming no document root stands alone already, so it takes no copy of one.
#[test]
fn emitting_a_target_naming_no_document_root_adds_nothing() {
    let canonical = canonicalize(&json!({
        "type": "object",
        "properties": {"a": {"$ref": "#/$defs/A"}},
        "$defs": {"A": {"type": "string", "minLength": 2}}
    }))
    .expect("canonicalizes");
    assert_eq!(
        canonical
            .definition("#/$defs/A")
            .expect("target")
            .to_json_schema(),
        json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "type": "string",
            "minLength": 2
        })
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

#[test_case(&json!({"type": "string"}), &json!({"minLength": 4}), &json!({"type": "string", "minLength": 4}); "bound merges into the string leaf")]
#[test_case(&json!({"const": "A"}), &json!({"pattern": "^A$"}), &json!({"const": "A"}); "matching pattern keeps the constant")]
#[test_case(&json!({"const": "A"}), &json!({"const": "B"}), &json!({"not": {}}); "disjoint constants simplify to false")]
#[test_case(&json!({"type": "string", "maxLength": 3}), &json!({"type": "string", "pattern": "^VC-[0-9]{4}$"}), &json!({"not": {}}); "pattern longer than maxLength simplifies to false")]
#[test_case(&json!({"type": "string", "minLength": 1, "maxLength": 8}), &json!({"type": "string", "pattern": "^BK-"}), &json!({"type": "string", "minLength": 1, "maxLength": 8, "pattern": "^BK-"}); "pattern fitting the lengths stays")]
#[test_case(
    &json!({"$defs": {"text": {"type": "string", "minLength": 1}}, "type": "object", "properties": {"a": {"$ref": "#/$defs/text"}}}),
    &json!({"not": {"type": "object", "required": ["b", "c"], "properties": {"a": {"maxLength": 4}}}}),
    &json!({
        "$defs": {"text": {"type": "string", "minLength": 1}},
        "anyOf": [
            {"type": "object", "properties": {"a": {"anyOf": [{"type": "string", "minLength": 5}, {"$ref": "#/$defs/text"}]}, "b": false}},
            {"type": "object", "properties": {"a": {"anyOf": [{"type": "string", "minLength": 5}, {"$ref": "#/$defs/text"}]}, "c": false}},
            {"type": "object", "required": ["a"], "properties": {"a": {"type": "string", "minLength": 5}}}
        ]
    });
    "an entry beside a reference it does not read"
)]
#[test_case(
    &json!({"type": "object", "required": ["z"]}),
    &json!({"$defs": {"text": {"type": "string", "minLength": 1}}, "anyOf": [
        {"type": "object", "properties": {"a": {"$ref": "#/$defs/text"}}},
        {"type": "object", "properties": {"a": {"anyOf": [{"type": "string", "minLength": 1}, {"$ref": "#/$defs/text"}]}, "b": {"type": "null"}}}
    ]}),
    &json!({"$defs": {"text": {"type": "string", "minLength": 1}}, "type": "object", "required": ["z"], "properties": {"a": {"$ref": "#/$defs/text"}}});
    "an alternative covered by one with a reference to the same values"
)]
#[test_case(
    &json!({"type": "object", "required": ["z"]}),
    &json!({"$defs": {"text": {"type": "string", "minLength": 1}}, "anyOf": [
        {"type": "object", "properties": {"a": {"$ref": "#/$defs/text"}}},
        {"type": "object", "properties": {"a": {"anyOf": [{"type": "string", "minLength": 1}, {"$ref": "#/$defs/text"}]}, "b": {"type": "null"}}},
        {"type": "object", "properties": {"a": {"anyOf": [{"type": "string", "minLength": 1}, {"$ref": "#/$defs/text"}]}, "c": {"type": "null"}}}
    ]}),
    &json!({"$defs": {"text": {"type": "string", "minLength": 1}}, "type": "object", "required": ["z"], "properties": {"a": {"$ref": "#/$defs/text"}}});
    "two alternatives covered by one with a reference to the same values"
)]
fn intersect_simplifies(left: &Value, right: &Value, expected: &Value) {
    let left = canonicalize(left).expect("canonicalizes");
    let right = canonicalize(right).expect("canonicalizes");
    let mut expected = expected.as_object().expect("object").clone();
    expected.insert(
        "$schema".into(),
        json!("https://json-schema.org/draft/2020-12/schema"),
    );
    assert_eq!(
        left.intersect(&right).expect("intersects").to_json_schema(),
        Value::Object(expected)
    );
}

#[test]
fn negated_object_with_many_required_references_has_one_branch_per_key() {
    let keys: Vec<String> = (0..60).map(|index| format!("k{index:02}")).collect();
    let properties: Map<String, Value> = keys
        .iter()
        .map(|key| (key.clone(), json!({"$ref": "#/$defs/text"})))
        .collect();
    let canonical = canonicalize(&json!({
        "$defs": {"text": {"type": "string", "minLength": 2}},
        "not": {"type": "object", "required": keys, "properties": properties}
    }))
    .expect("canonicalizes");
    let mut branches = vec![json!({"type": ["null", "boolean", "number", "string", "array"]})];
    branches.extend(keys.iter().map(|key| {
        json!({"type": "object", "properties": {key: {"anyOf": [
            {"type": ["null", "boolean", "number", "array", "object"]},
            {"type": "string", "maxLength": 1}
        ]}}})
    }));
    assert_eq!(
        canonical.to_json_schema(),
        json!({"$schema": "https://json-schema.org/draft/2020-12/schema", "anyOf": branches})
    );
}

#[test]
fn intersect_is_commutative_and_idempotent() {
    let schemas = [
        json!({"type": "string", "minLength": 2}),
        json!({"anyOf": [{"type": "string"}, {"type": "integer"}]}),
        json!({"const": "a"}),
        json!({"type": "object", "properties": {"id": {"type": "integer"}}}),
    ]
    .map(|schema| canonicalize(&schema).expect("canonicalizes"));
    for left in &schemas {
        assert_eq!(left.intersect(left).expect("intersects"), *left);
        for right in &schemas {
            assert_eq!(
                left.intersect(right).expect("intersects"),
                right.intersect(left).expect("intersects")
            );
        }
    }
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

// An unsupported `$ref` target takes the whole document raw rather than leaving a raw entry beside a
// modeled root, so the handle a consumer resolves from has no definitions at all.
#[test]
fn intersect_rejects_a_raw_reference_target() {
    let document = json!({
        "properties": {"a": {"$ref": "#/$defs/A"}},
        "$defs": {"A": unsupported()}
    });
    let raw = canonicalize(&document).expect("canonicalizes");
    assert_eq!(raw.kind(), CanonicalKind::Raw);
    assert_eq!(raw.definitions().next(), None);
    let modeled = canonicalize(&json!({"type": "string"})).expect("canonicalizes");
    assert!(matches!(
        raw.intersect(&modeled),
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
#[test_case(|tag| json!({"properties": {"t": {"const": tag}}}), |envelope| envelope; "conditions on the tag alone")]
#[test_case(|tag| json!({"required": ["t"], "properties": {"t": {"const": tag}}}), under_a_property; "conditions requiring the tag under a property")]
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
#[test_case(options(); "no custom formats")]
#[test_case(options().with_custom_number_format("iri"); "a check of other values")]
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

// A side with no definitions of its own combines against the other's targets, whichever side it is.
// The intersection reads through the pointer, so the target lands in the result and its entry, now
// named by nothing, is dropped.
#[test_case(false; "empty map on the right")]
#[test_case(true; "empty map on the left")]
fn intersect_reads_through_the_only_definition_map(swap: bool) {
    let referencing = canonicalize(&json!({
        "$defs": {"A": {"type": "string"}},
        "$ref": "#/$defs/A"
    }))
    .expect("canonicalizes");
    let plain = canonicalize(&json!({"minLength": 4})).expect("canonicalizes");
    let merged = if swap {
        plain.intersect(&referencing)
    } else {
        referencing.intersect(&plain)
    }
    .expect("intersects");
    assert_eq!(
        merged.to_json_schema(),
        latest(
            json!({"type": "string", "minLength": 4})
                .as_object()
                .expect("object")
                .clone()
        )
    );
    assert_eq!(merged.definitions().count(), 0);
}

// A pointer and the schema it names accept the same values, so one written each way cancels.
#[test]
fn a_pointer_and_its_target_are_the_same_schema_to_the_algebra() {
    let referencing = canonicalize(&json!({
        "$defs": {"A": {"type": "string"}},
        "$ref": "#/$defs/A"
    }))
    .expect("canonicalizes");
    let inline = canonicalize(&json!({"type": "string"})).expect("canonicalizes");
    assert_eq!(
        referencing.covers(&inline).expect("compares"),
        Containment::Yes
    );
    assert_eq!(
        referencing
            .subtract(&inline)
            .expect("subtracts")
            .satisfiability(),
        Satisfiability::No
    );
    assert_eq!(
        inline
            .subtract(&referencing)
            .expect("subtracts")
            .satisfiability(),
        Satisfiability::No
    );
}

// A pointer nested under a property is read through as well, which is where a document that names
// a shared component is intersected with the same component written out.
#[test]
fn a_nested_pointer_is_read_through() {
    let referencing = canonicalize(&json!({
        "$defs": {"User": {"type": "object", "properties": {"id": {"type": "integer"}}}},
        "type": "object",
        "properties": {"user": {"$ref": "#/$defs/User"}}
    }))
    .expect("canonicalizes");
    let inline = canonicalize(&json!({
        "type": "object",
        "properties": {"user": {"type": "object", "properties": {"id": {"type": "integer"}}}}
    }))
    .expect("canonicalizes");
    assert_eq!(
        referencing.covers(&inline).expect("compares"),
        Containment::Yes
    );
    assert_eq!(
        inline.covers(&referencing).expect("compares"),
        Containment::Yes
    );
    assert_eq!(
        referencing
            .subtract(&inline)
            .expect("subtracts")
            .satisfiability(),
        Satisfiability::No
    );
    assert_eq!(
        inline
            .subtract(&referencing)
            .expect("subtracts")
            .satisfiability(),
        Satisfiability::No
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

// `additionalProperties` leaves the keys a pattern map matches to it, so closing a map around such
// a key keeps the pattern's schema rather than `additionalProperties`.
#[test]
fn a_closed_map_keeps_the_pattern_schema_of_an_accepted_key() {
    let closed = json!({"type": "object", "additionalProperties": false, "properties": {"a": {}}});
    let patterned = json!({
        "type": "object",
        "additionalProperties": {"type": "integer"},
        "patternProperties": {"^a": {"type": "string"}}
    });
    let merged = canonicalize(&closed)
        .expect("canonicalizes")
        .intersect(&canonicalize(&patterned).expect("canonicalizes"))
        .expect("intersects");
    assert_combination_parity(
        &closed,
        &patterned,
        &merged,
        |left, right| left && right,
        &[
            json!({}),
            json!({"a": "x"}),
            json!({"a": 1}),
            json!({"b": 1}),
        ],
    );
}

// Intersecting two pointers gives a body no name denotes, so `intersect` writes it out; a union leaves
// every branch exactly a named body, so `union` keeps the names. Reading them through here would
// write the union one way and the document holding that same union another.
#[test]
fn a_union_keeps_the_names_its_branches_arrived_under() {
    let referencing = canonicalize(&json!({
        "$defs": {"A": {"type": "string"}},
        "$ref": "#/$defs/A"
    }))
    .expect("canonicalizes");
    let inline = canonicalize(&json!({"type": "string"})).expect("canonicalizes");

    let united = referencing.union(&inline).expect("unions");
    assert_eq!(united.kind(), CanonicalKind::AnyOf);
    assert_eq!(united, inline.union(&referencing).expect("unions"));
    // The document holding that union reaches the same form.
    assert_eq!(
        united,
        canonicalize(&json!({
            "$defs": {"A": {"type": "string"}},
            "anyOf": [{"$ref": "#/$defs/A"}, {"type": "string"}]
        }))
        .expect("canonicalizes")
    );
    let validator = validator_for(&united.to_json_schema()).expect("builds");
    assert!(validator.is_valid(&json!("x")));
    assert!(!validator.is_valid(&json!(1)));
}

// The names travel with the branches, and the identities are checked on the operands the caller
// holds, so `a | a` is still `a`.
#[test]
fn a_union_of_pointers_is_one_form_whichever_way_round() {
    let pointer = |name: &str| {
        canonicalize(&json!({
            "$defs": {name: {"type": "string"}},
            "$ref": format!("#/$defs/{name}")
        }))
        .expect("canonicalizes")
    };
    let first = pointer("A");
    let second = pointer("B");

    assert_eq!(first.union(&first).expect("unions"), first);
    let united = first.union(&second).expect("unions");
    assert_eq!(united, second.union(&first).expect("unions"));
    // Both names survive, so neither operand's map is the one that gave way.
    assert_eq!(united.definitions().count(), 2);
    let validator = validator_for(&united.to_json_schema()).expect("builds");
    assert!(validator.is_valid(&json!("x")));
    assert!(!validator.is_valid(&json!(1)));
}

// A boolean target decides the pair, so the pointer standing for it must be read through before
// either side is dispatched.
#[test_case(&json!(true), &json!({"$schema": "https://json-schema.org/draft/2020-12/schema", "type": "string"}); "a permissive target leaves the other side")]
#[test_case(&json!(false), &json!({"$schema": "https://json-schema.org/draft/2020-12/schema", "not": {}}); "a rejecting target empties the pair")]
fn intersect_reads_through_a_pointer_to_a_boolean(target: &Value, expected: &Value) {
    let referencing =
        canonicalize(&json!({"$defs": {"A": target}, "$ref": "#/$defs/A"})).expect("canonicalizes");
    let string = canonicalize(&json!({"type": "string"})).expect("canonicalizes");
    assert_eq!(
        referencing
            .intersect(&string)
            .expect("intersects")
            .to_json_schema(),
        *expected
    );
}

// Two definitions naming one target, which the walk over the map reaches through each of them.
#[test]
fn a_target_two_definitions_share_is_read_through() {
    let sharing = canonicalize(&json!({
        "$defs": {
            "A": {"type": "object", "properties": {"x": {"$ref": "#/$defs/C"}}},
            "B": {"type": "object", "properties": {"y": {"$ref": "#/$defs/C"}}},
            "C": {"type": "string"}
        },
        "anyOf": [{"$ref": "#/$defs/A"}, {"$ref": "#/$defs/B"}]
    }))
    .expect("canonicalizes");
    let object = canonicalize(&json!({"type": "object"})).expect("canonicalizes");
    let merged = sharing.intersect(&object).expect("intersects");
    assert_combination_parity(
        &sharing.to_json_schema(),
        &object.to_json_schema(),
        &merged,
        |left, right| left && right,
        &[
            json!({"x": "a"}),
            json!({"y": "a"}),
            json!({"x": 1}),
            json!({}),
            json!("x"),
        ],
    );
}

// A `#` inside a definition body names the document root, which is no entry of the map, so the walk
// finds no body to read through there.
#[test]
fn a_definition_naming_the_document_root_is_read_through() {
    let rooted = canonicalize(&json!({
        "$defs": {"A": {"type": "object", "properties": {"self": {"$ref": "#"}}}},
        "type": "object",
        "properties": {"a": {"$ref": "#/$defs/A"}}
    }))
    .expect("canonicalizes");
    let object = canonicalize(&json!({"type": "object"})).expect("canonicalizes");
    let merged = rooted.intersect(&object).expect("intersects");
    assert_eq!(merged.covers(&rooted).expect("compares"), Containment::Yes);
    let validator = validator_for(&merged.to_json_schema()).expect("builds");
    assert!(validator.is_valid(&json!({"a": {"self": {"a": {}}}})));
    assert!(!validator.is_valid(&json!("x")));
}

// A cycle stops the pointers on it, and no others: a recursive definition beside a plain one leaves
// the plain one read through.
#[test]
fn a_recursive_definition_leaves_the_other_pointers_readable() {
    let root = canonicalize(&json!({
        "$defs": {
            "Node": {"type": "object", "properties": {"next": {"$ref": "#/$defs/Node"}}},
            "Id": {"type": "string"}
        },
        "type": "object",
        "properties": {"id": {"$ref": "#/$defs/Id"}, "node": {"$ref": "#/$defs/Node"}}
    }))
    .expect("canonicalizes");
    let CanonicalView::Object(view) = root.view() else {
        panic!("expected an Object view");
    };
    let named = view.properties.get("id").expect("property id").clone();
    let inline = canonicalize(&json!({"type": "string"})).expect("canonicalizes");
    assert_eq!(named.covers(&inline).expect("compares"), Containment::Yes);
    assert_eq!(
        named.subtract(&inline).expect("subtracts").satisfiability(),
        Satisfiability::No
    );
}

// A pointer that leads back to a body already on the path never resolves, so a cyclic map is left
// unread and the operands are combined as pointers.
#[test]
fn a_cyclic_map_is_not_read_through() {
    let recursive = canonicalize(&json!({
        "$defs": {"Node": {"type": "object", "properties": {"next": {"$ref": "#/$defs/Node"}}}},
        "$ref": "#/$defs/Node"
    }))
    .expect("canonicalizes");
    let object = canonicalize(&json!({"type": "object"})).expect("canonicalizes");
    let merged = recursive.intersect(&object).expect("intersects");
    assert!(merged.definition("#/$defs/Node").is_some());
    let emitted = merged.to_json_schema();
    let validator = validator_for(&emitted).expect("builds");
    assert!(validator.is_valid(&json!({"next": {}})));
    assert!(!validator.is_valid(&json!("x")));
}

#[test]
fn intersect_reads_through_two_definitions_of_one_name() {
    let left = canonicalize(&json!({
        "$defs": {"A": {"type": "string"}},
        "$ref": "#/$defs/A"
    }))
    .expect("canonicalizes");
    let right = canonicalize(&json!({
        "$defs": {"A": {"type": "string", "minLength": 4}},
        "$ref": "#/$defs/A"
    }))
    .expect("canonicalizes");
    // The two `A`s are renamed apart, so the intersection is the narrower of the two - kept as the pointer
    // naming it, under the fresh name the merge gave it.
    assert_eq!(
        left.intersect(&right).expect("intersects").to_json_schema(),
        json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "$defs": {"A-2": {"type": "string", "minLength": 4}},
            "$ref": "#/$defs/A-2"
        })
    );
}

#[test]
fn intersect_keeps_the_negation_of_both_definitions_of_one_name() {
    let without_node = |leaf: &str| {
        canonicalize(&json!({
            "not": {"$ref": "#/$defs/node"},
            "$defs": {"node": {
                "type": "object",
                "properties": {"next": {"$ref": "#/$defs/node"}, "leaf": {"type": leaf}}
            }}
        }))
        .expect("canonicalizes")
    };
    let node = |name: &str, leaf: &str| {
        json!({
            "type": "object",
            "properties": {"next": {"$ref": format!("#/$defs/{name}")}, "leaf": {"type": leaf}}
        })
    };

    assert_eq!(
        without_node("string")
            .intersect(&without_node("integer"))
            .expect("intersects")
            .to_json_schema(),
        json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "allOf": [{"not": {"$ref": "#/$defs/node"}}, {"not": {"$ref": "#/$defs/node-2"}}],
            "$defs": {"node": node("node", "integer"), "node-2": node("node-2", "string")}
        })
    );
}

// The side that gives way renames its `$defs` keys, and the root it reads through `#` names those
// too - one left behind reads the other document's bodies under the old names.
#[test]
fn a_renamed_side_keeps_its_own_document_root() {
    let recursive = canonicalize(&json!({
        "type": "object",
        "properties": {"k": {"$ref": "#/$defs/K"}, "self": {"$ref": "#"}},
        "$defs": {"K": {"type": "string"}}
    }))
    .expect("canonicalizes");
    let plain = canonicalize(&json!({
        "type": "object",
        "properties": {"k": {"$ref": "#/$defs/K"}},
        "$defs": {"K": {"type": "integer"}}
    }))
    .expect("canonicalizes");
    let intersection = recursive.intersect(&plain).expect("intersects");
    assert_eq!(
        intersection.to_json_schema(),
        plain
            .intersect(&recursive)
            .expect("intersects")
            .to_json_schema()
    );
    let validator = validator_for(&intersection.to_json_schema()).expect("builds");
    // `self` is read against the recursive document, whose `K` is the string one.
    assert!(validator.is_valid(&json!({"self": {"k": "x"}})));
    assert!(!validator.is_valid(&json!({"self": {"k": 1}})));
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

// Two documents whose `#` reads a different body cannot merge: the entry they disagree on renames
// apart, but that renaming is exactly what leaves their roots naming different bodies. Left with
// the receiver's root un-renamed the two compare equal, the guard passes, and the operation returns
// with one document's pointers over the other's bodies - accepting a value both operands reject.
#[test]
fn two_recursive_documents_disagreeing_on_an_entry_decline() {
    let document = |body: Value| {
        json!({
            "$defs": {"K": body},
            "type": "object",
            "properties": {"k": {"$ref": "#/$defs/K"}, "up": {"$ref": "#"}}
        })
    };
    let left = document(json!({"type": "object", "additionalProperties": {"type": "integer"}}));
    let right = document(json!({"type": "integer", "minimum": 0}));
    let instance = json!({"k": {"k": 1}, "up": {"k": 1}});
    assert!(!validator_for(&left).expect("builds").is_valid(&instance));
    assert!(!validator_for(&right).expect("builds").is_valid(&instance));
    let left = canonicalize(&left).expect("canonicalizes");
    let right = canonicalize(&right).expect("canonicalizes");
    for result in [
        left.union(&right),
        left.subtract(&right),
        left.intersect(&right),
    ] {
        assert!(matches!(
            result,
            Err(CanonicalizationError::IncompatibleOperands(
                OperandMismatch::DocumentRoots
            ))
        ));
    }
}

// `#` names the document a node was read against, so the argument's root has to travel with it.
// Read against the receiver's document instead, a node naming `#` reads a body it never named.
#[test]
fn covers_reads_the_argument_against_its_own_document() {
    let target = canonicalize(&json!({
        "type": "object",
        "properties": {"a": {"$ref": "#/$defs/x"}},
        "$defs": {"x": {"$ref": "#"}}
    }))
    .expect("canonicalizes")
    .definition("#/$defs/x")
    .expect("names a definition");
    assert_eq!(target.satisfiability(), Satisfiability::Yes);
    // `false` accepts no value at all, so it covers nothing that accepts one.
    assert_ne!(
        canonicalize(&json!(false))
            .expect("canonicalizes")
            .covers(&target)
            .expect("compares"),
        Containment::Yes
    );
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

fn node_reading_its_own_root(restriction: &Value) -> Value {
    with_keywords(
        json!({"type": "object", "properties": {"child": {"$ref": "#"}}}),
        restriction,
    )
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

// Two operands reading `#` against different documents decline with `DocumentRoots`.
#[test]
fn two_documents_binding_the_root_differently_decline() {
    let plain = canonicalize(&json!({
        "type": "object", "properties": {"next": {"$ref": "#"}}
    }))
    .expect("canonicalizes");
    let bounded = canonicalize(&json!({
        "type": "object", "properties": {"next": {"$ref": "#"}}, "minProperties": 1
    }))
    .expect("canonicalizes");
    assert!(matches!(
        plain.union(&bounded),
        Err(CanonicalizationError::IncompatibleOperands(
            OperandMismatch::DocumentRoots
        ))
    ));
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
#[test_case(&json!({"not": {"$ref": "#"}}), CanonicalSchema::union, |root, other| root || other; "union")]
#[test_case(&json!({"not": {"$ref": "#"}}), CanonicalSchema::intersect, |root, other| root && other; "intersection")]
#[test_case(&json!({"not": {"$ref": "#"}}), CanonicalSchema::subtract, |root, other| root && !other; "difference")]
#[test_case(&json!({"not": {"$ref": "#"}}), |root, other| other.subtract(root), |root, other| other && !root; "difference from the root")]
#[test_case(
    &json!({"not": {"$ref": "#/definitions/x"}, "definitions": {"x": {"anyOf": [{"$ref": "#"}, {"type": "null"}]}}}),
    CanonicalSchema::union,
    |root, other| root || other;
    "union through a definition"
)]
#[test_case(
    &json!({"not": {"$ref": "#/definitions/x"}, "definitions": {"x": {"anyOf": [{"$ref": "#"}, {"type": "null"}]}}}),
    CanonicalSchema::intersect,
    |root, other| root && other;
    "intersection through a definition"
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

// The root takes part as a pointer at its own body, which still reads itself as the root did.
#[test]
fn a_root_reading_itself_through_a_negation_unites_as_a_pointer() {
    let union = canonical_draft4(&json!({"not": {"$ref": "#"}}))
        .union(&canonical_draft4(&json!({"type": "integer"})))
        .expect("unites");
    assert_eq!(
        union.to_json_schema(),
        json!({
            "$schema": "http://json-schema.org/draft-04/schema#",
            "anyOf": [{"type": "integer"}, {"$ref": "#/definitions/root"}],
            "definitions": {"root": {"not": {"$ref": "#/definitions/root"}}}
        })
    );
}

// Without a cycle on one value through `not` or `oneOf`, a copy of the root's body accepts what
// the root does, so a combination holds that copy.
#[test_case(
    &json!({"type": "object", "properties": {"a": {"not": {"$ref": "#"}}}}),
    &json!({"type": "integer"}),
    &json!({
        "$schema": "http://json-schema.org/draft-04/schema#",
        "anyOf": [
            {"type": "integer"},
            {"type": "object", "properties": {"a": {"not": {"$ref": "#/definitions/root"}}}}
        ],
        "definitions": {"root": {
            "type": "object",
            "properties": {"a": {"not": {"$ref": "#/definitions/root"}}}
        }}
    });
    "negated under a property"
)]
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
    &json!({"allOf": [{"not": {"$ref": "#"}}, {"type": "integer"}]}),
    &json!({"type": "integer"});
    "under allOf"
)]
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
#[test_case(&json!(true), CanonicalSchema::intersect; "intersection with everything")]
#[test_case(&json!(false), CanonicalSchema::union; "union with nothing")]
#[test_case(&json!(false), CanonicalSchema::subtract; "difference with nothing")]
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

// A pointer stands for the schema it references, so a member that schema accepts is accepted -
// comparing the pointer itself against the member instead reads as a rejection that never happened.
#[test]
fn a_member_accepted_through_a_pointer_survives_the_intersection() {
    let left = canonicalize(&json!({
        "$defs": {"E": {"const": "x"}},
        "type": "array",
        "contains": {"$ref": "#/$defs/E"}
    }))
    .expect("canonicalizes");
    let right = canonicalize(&json!({"enum": [["x"], ["y"]]})).expect("canonicalizes");
    let intersection = left.intersect(&right).expect("intersects").to_json_schema();
    // Both operands take `["x"]`, so their intersection takes it too.
    assert!(validator_for(&intersection)
        .expect("builds")
        .is_valid(&json!(["x"])));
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

#[test_case(8, &json!({"type": "object", "required": ["a"], "additionalProperties": multiple_of_three()}), Satisfiability::Yes; "a key only additionalProperties describes")]
#[test_case(8, &json!({"type": "object", "required": ["a"], "properties": {"a": between_adjacent_floats()}}), Satisfiability::Unknown(UnknownSatisfiabilityReason::ExampleNotFound); "a required key whose schema shows no value")]
#[test_case(8, &json!({"type": "object", "required": ["a"], "additionalProperties": between_adjacent_floats()}), Satisfiability::Unknown(UnknownSatisfiabilityReason::ExampleNotFound); "a required key whose additionalProperties schema shows no value")]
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

// The schemas below name each definition twice, so the paths to the innermost one double per level
// while the definitions stay at most two per level.
const SHARED_LEVELS: usize = 32;

fn definitions_for_maps_and_lists(innermost: &Value) -> Value {
    let mut definitions = Map::new();
    for level in 0..SHARED_LEVELS {
        let next = json!({"$ref": format!("#/$defs/Map{}", level + 1)});
        let list = json!({"$ref": format!("#/$defs/List{level}")});
        definitions.insert(
            format!("Map{level}"),
            json!({
                "additionalProperties": next,
                "properties": {"name": {"type": "integer"}},
                "items": [list],
                "if": false,
                "else": list
            }),
        );
        definitions.insert(
            format!("List{level}"),
            json!({"additionalProperties": false, "items": next, "maximum": 0}),
        );
    }
    definitions.insert(format!("Map{SHARED_LEVELS}"), innermost.clone());
    json!({
        "$schema": "https://json-schema.org/draft/2019-09/schema",
        "$defs": definitions,
        "$ref": "#/$defs/Map0"
    })
}

fn definitions_for_a_value_and_its_first_item(innermost: &Value) -> Value {
    let mut definitions = Map::new();
    for level in 0..SHARED_LEVELS {
        let list = json!({"$ref": format!("#/$defs/List{level}")});
        definitions.insert(
            format!("Both{level}"),
            json!({"allOf": [list], "prefixItems": [list]}),
        );
        definitions.insert(
            format!("List{level}"),
            json!({"items": {"$ref": format!("#/$defs/Both{}", level + 1)}}),
        );
    }
    definitions.insert(format!("Both{SHARED_LEVELS}"), innermost.clone());
    json!({"$defs": definitions, "$ref": "#/$defs/Both0"})
}

#[test_case(definitions_for_maps_and_lists; "maps and lists")]
#[test_case(definitions_for_a_value_and_its_first_item; "a value and its first item")]
fn comparing_schemas_whose_levels_share_definitions(document: fn(&Value) -> Value) {
    let wide = document(&json!({"required": ["name"]}));
    let narrow = document(&json!({"required": ["id", "name"]}));
    let wide_canonical = canonicalize(&wide).expect("canonicalizes");
    let narrow_canonical = canonicalize(&narrow).expect("canonicalizes");
    assert_eq!(
        wide_canonical,
        canonicalize(&wide).expect("canonicalizes again")
    );
    assert_eq!(
        wide_canonical.covers(&narrow_canonical).expect("compares"),
        Containment::Yes
    );
    assert_ne!(
        narrow_canonical.covers(&wide_canonical).expect("compares"),
        Containment::Yes
    );
    let intersection = wide_canonical
        .intersect(&narrow_canonical)
        .expect("intersects");
    assert_eq!(intersection.satisfiability(), Satisfiability::Yes);
}

// Each level extends the two after it, so the paths to the last one grow exponentially.
fn closed_over_shared_levels(unevaluated: &str, evaluated: fn(usize) -> Value) -> Value {
    let mut definitions = Map::new();
    for level in 0..SHARED_LEVELS {
        let mut definition = evaluated(level);
        definition["allOf"] = (level + 1..SHARED_LEVELS)
            .take(2)
            .map(|next| json!({"$ref": format!("#/$defs/Level{next}")}))
            .collect();
        definitions.insert(format!("Level{level}"), definition);
    }
    definitions[&format!("Level{}", SHARED_LEVELS - 1)]
        .as_object_mut()
        .expect("a definition is an object")
        .remove("allOf");
    json!({"$defs": definitions, "$ref": "#/$defs/Level0", unevaluated: false})
}

fn closed_over_shared_properties() -> Value {
    closed_over_shared_levels(
        "unevaluatedProperties",
        |level| json!({"properties": {format!("p{level}"): {"type": "integer"}}}),
    )
}

fn closed_over_shared_items() -> Value {
    closed_over_shared_levels(
        "unevaluatedItems",
        |level| json!({"prefixItems": vec![json!({"type": "integer"}); level % 3 + 1]}),
    )
}

fn closed_over_closed_levels() -> Value {
    closed_over_shared_levels(
        "unevaluatedProperties",
        |_| json!({"properties": {"p0": {"type": "integer"}}, "unevaluatedProperties": false}),
    )
}

fn closed_over_shared_alternatives() -> Value {
    let mut definitions = Map::new();
    for level in 0..SHARED_LEVELS {
        let next = format!("#/$defs/Level{}", level + 1);
        definitions.insert(
            format!("Level{level}"),
            json!({"anyOf": [
                {"$ref": next, "required": ["p0"]},
                {"$ref": next, "required": ["p31"]}
            ]}),
        );
    }
    definitions.insert(
        format!("Level{SHARED_LEVELS}"),
        json!({"properties": {"p0": {"type": "integer"}, "p31": {"type": "integer"}}}),
    );
    json!({"$defs": definitions, "$ref": "#/$defs/Level0", "unevaluatedProperties": false})
}

fn closed_over_shared_condition() -> Value {
    let mut definitions = Map::new();
    definitions.insert(
        "Base".into(),
        json!({"if": {"required": ["p0"]}, "then": {"properties": {"p31": {"type": "integer"}}}}),
    );
    let mut parts = Vec::new();
    for part in 0..SHARED_LEVELS - 1 {
        definitions.insert(
            format!("Part{part}"),
            json!({
                "allOf": [{"$ref": "#/$defs/Base"}],
                "properties": {format!("p{part}"): {"type": "integer"}}
            }),
        );
        parts.push(json!({"$ref": format!("#/$defs/Part{part}")}));
    }
    json!({"$defs": definitions, "allOf": parts, "unevaluatedProperties": false})
}

#[test_case(&closed_over_shared_properties(); "properties")]
#[test_case(&closed_over_shared_items(); "items")]
#[test_case(&closed_over_closed_levels(); "closed levels")]
#[test_case(&closed_over_shared_alternatives(); "alternatives")]
#[test_case(&closed_over_shared_condition(); "condition")]
fn unevaluated_beside_shared_definitions_is_modeled(document: &Value) {
    let canonical = canonicalize(document).expect("canonicalizes");
    assert_ne!(canonical.kind(), CanonicalKind::Raw);
    assert_validation_parity(
        document,
        &[
            json!({}),
            json!({"p0": 1}),
            json!({"p0": "a"}),
            json!({"p31": 1}),
            json!({"p0": 1, "p31": 1}),
            json!({"p0": 1, "p31": "a"}),
            json!({"p0": 1, "other": 1}),
            json!([]),
            json!([1, 1]),
            json!([1, "a"]),
            json!([1, 1, 1]),
            json!([1, 1, 1, 1]),
            json!(1),
        ],
    );
}

#[test]
fn unevaluated_beside_too_many_definitions_stays_raw() {
    const DEFINITIONS: usize = 10_001;
    let mut definitions = Map::new();
    for index in 1..DEFINITIONS {
        definitions.insert(
            format!("L{index}"),
            json!({"$ref": format!("#/$defs/L{}", index + 1)}),
        );
    }
    definitions.insert(format!("L{DEFINITIONS}"), json!({"type": "object"}));
    let schema =
        json!({"$defs": definitions, "$ref": "#/$defs/L1", "unevaluatedProperties": false});
    let canonical = canonicalize(&schema).expect("canonicalizes");
    assert_eq!(canonical.kind(), CanonicalKind::Raw);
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

fn expression_tree_with_entries(choice: &str, required: &[&str]) -> Value {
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
                    "properties": {
                        "type": {"const": "list"},
                        "entries": {"type": "array", "items": {"$ref": "#/$defs/Entry"}}
                    },
                    "required": ["type", "entries"]
                }
            ]},
            "Entry": {
                "type": "object",
                "properties": {"value": {"$ref": "#/$defs/Root"}},
                "required": ["value"]
            }
        }
    })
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

fn nested_negations(third_names: &Value, fourth_names: &Value, last: &Value) -> Value {
    let second = json!({"$ref": "#/$defs/Whole/not"});
    let third = json!({"$ref": "#/$defs/Third"});
    let fourth = json!({"$ref": "#/$defs/Fourth"});
    let fifth = json!({"$ref": "#/$defs/Fifth"});
    let sixth = json!({"$ref": "#/$defs/Sixth"});
    json!({
        "$ref": "#/$defs/First",
        "$defs": {
            "First": {"contains": second, "not": second},
            "Whole": {"not": {"contains": third, "not": third}},
            "Third": {"contains": fourth, "not": fourth, "propertyNames": third_names},
            "Fourth": {"contains": fifth, "not": fifth, "propertyNames": fourth_names},
            "Fifth": {"not": sixth, "propertyNames": sixth},
            "Sixth": last
        }
    })
}

fn beside_nested_negations(schema: &Value, limited: &Value) -> Value {
    json!({
        "allOf": [{"$ref": "#/$defs/First"}, schema],
        "$defs": {
            "First": {"not": {"$ref": "#/$defs/Second"}, "properties": {"a": {"$ref": "#/$defs/Second"}}},
            "Second": {"not": {"$ref": "#/$defs/Third"}, "properties": {"a": {"$ref": "#/$defs/Third"}}},
            "Third": {"anyOf": [{"$ref": "#/$defs/Fourth"}], "properties": {"a": {"$ref": "#/$defs/Fourth"}}},
            "Fourth": {"not": {"$ref": "#/$defs/Fifth"}, "propertyNames": {"$ref": "#/$defs/Fourth"}},
            "Fifth": {"propertyNames": {"$ref": "#"}},
            "Limited": limited,
            "Any": {}
        }
    })
}

fn all_of_contains(constants: Range<usize>) -> Value {
    let branches: Vec<Value> = constants
        .map(|constant| json!({"contains": {"const": constant}}))
        .collect();
    json!({"allOf": branches})
}

// Comparing `large` takes every intersection a comparison may, before `named` is compared.
fn beside_many_contains(constants: Range<usize>, named: &Value) -> Value {
    json!({
        "properties": {"large": all_of_contains(constants), "named": named},
        "$defs": {
            "Any": {},
            "Empty": {"maxProperties": 0},
            "EmptyValues": {"patternProperties": {"^": {"$ref": "#/$defs/Empty"}}},
            "AnyAndEmptyValues": {
                "additionalProperties": {"$ref": "#/$defs/EmptyValues"},
                "allOf": [{"$ref": "#/$defs/Any"}, {"$ref": "#/$defs/EmptyValues"}],
                "properties": {"a": {}}
            },
            "Nothing": {"not": {}},
            "NoKeys": {"patternProperties": {"^": {"$ref": "#/$defs/Nothing"}}},
            "SomeKeys": {
                "additionalProperties": {"$ref": "#/$defs/NoKeys"},
                "not": {"$ref": "#/$defs/NoKeys"},
                "properties": {"a": {}}
            },
            "NoKeysAndSomeKeys": {"allOf": [{"$ref": "#/$defs/NoKeys"}, {"$ref": "#/$defs/SomeKeys"}]}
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

fn closed_recursive_tree(optional: &Value) -> Value {
    let properties = with_keywords(json!({"expr": {"$ref": "#/$defs/Node"}}), optional);
    json!({
        "$ref": "#/$defs/Root",
        "$defs": {
            "Root": {
                "type": "object",
                "additionalProperties": false,
                "properties": properties,
                "required": ["expr"]
            },
            "Node": {
                "type": "object",
                "properties": {"operands": {"type": "array", "items": {"$ref": "#/$defs/Root"}}}
            }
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

// A lookahead keeps the inclusion between the two patterns undecided.
#[test_case(
    &json!({"type": "string", "pattern": "^(?=\\d)(\\d+(?:\\.\\d+)?)(ms|s|m)?$"}),
    &json!({"type": "string", "pattern": "^(?=\\d)(\\d+)(s|m)$"}),
    UnknownContainmentReason::CounterexampleNotFound;
    "two patterns"
)]
#[test_case(
    &json!({"type": "array", "uniqueItems": true, "contains": {"type": "integer"}, "minContains": 3, "items": {"enum": [1, 2, "a"]}}),
    &json!({"type": "array", "uniqueItems": true, "contains": {"type": "integer"}, "minContains": 3, "items": {"enum": [1, 2, "b"]}}),
    UnknownContainmentReason::DifferenceNotExpressible;
    "a contains requirement to negate"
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
#[test_case(
    &json!({"not": {}}),
    &beside_nested_negations(
        &json!({"not": {"$ref": "#/$defs/Limited"}}),
        &json!({
            "additionalProperties": {"$ref": "#/$defs/Any"},
            "anyOf": [{"$ref": "#/$defs/Limited/anyOf/0"}],
            "patternProperties": {"^a": {}},
            "required": ["a"]
        })
    ),
    UnknownContainmentReason::CounterexampleNotFound;
    "a negated reference to additional properties accepting every value"
)]
#[test_case(
    &all_of_contains(0..28),
    &all_of_contains(14..42),
    UnknownContainmentReason::DifferenceTooLarge;
    "more contains constants than a comparison may intersect"
)]
// The receiver accepts every value the argument accepts in each of these, so no restriction taken from
// it may give `No`.
#[test_case(
    &json!({"type": "object", "properties": {"inner": {"type": "object", "required": ["k"], "properties": {"k": {"type": "string", "pattern": "^(?=\\d)(\\d+(?:\\.\\d+)?)(ms|s|m)?$"}}}}}),
    &json!({"type": "object", "properties": {"inner": {"type": "object", "required": ["k"], "properties": {"k": {"type": "string", "pattern": "^(?=\\d)(\\d+)(s|m)$"}}}}}),
    UnknownContainmentReason::CounterexampleNotFound;
    "a pattern under a required key of a property"
)]
#[test_case(
    &json!({"properties": {"a": {"$ref": "#/$defs/keyed"}, "b": {"type": "string", "pattern": "^(?=\\d)(\\d+(?:\\.\\d+)?)(ms|s|m)?$"}}, "$defs": {"keyed": {"type": "object", "required": ["z"]}}}),
    &json!({"properties": {"a": {"type": "object", "required": ["z"]}, "b": {"type": "string", "pattern": "^(?=\\d)(\\d+)(s|m)$"}}}),
    UnknownContainmentReason::CounterexampleNotFound;
    "a pattern beside a property one side refers to"
)]
#[test_case(
    &json!({"allOf": [{"$ref": "#/$defs/node"}, {"type": "object", "properties": {"p": {"type": "string", "pattern": "^(?=\\d)(\\d+(?:\\.\\d+)?)(ms|s|m)?$"}}}], "$defs": {"node": {"type": "object", "properties": {"next": {"$ref": "#/$defs/node"}}}}}),
    &json!({"allOf": [{"$ref": "#/$defs/node"}, {"type": "object", "properties": {"p": {"type": "string", "pattern": "^(?=\\d)(\\d+)(s|m)$"}}}], "$defs": {"node": {"type": "object", "properties": {"next": {"$ref": "#/$defs/node"}}}}}),
    UnknownContainmentReason::CounterexampleNotFound;
    "a pattern beside a recursive reference"
)]
#[test_case(
    &json!({"allOf": [{"$ref": "#/$defs/node"}, {"type": "object", "required": ["p"]}], "$defs": {"node": {"type": "object", "properties": {"next": {"$ref": "#/$defs/node"}, "leaf": {"type": "string", "pattern": "^(?=\\d)(\\d+(?:\\.\\d+)?)(ms|s|m)?$"}}}}}),
    &json!({"allOf": [{"$ref": "#/$defs/node"}, {"type": "object", "required": ["p"]}], "$defs": {"node": {"type": "object", "properties": {"next": {"$ref": "#/$defs/node"}, "leaf": {"type": "string", "pattern": "^(?=\\d)(\\d+)(s|m)$"}}}}}),
    UnknownContainmentReason::CounterexampleNotFound;
    "a pattern inside a recursive reference"
)]
#[test_case(
    &json!({"type": "object", "required": ["k"], "not": {"$ref": "#/$defs/narrow"}, "$defs": {"narrow": {"type": "object", "properties": {"next": {"$ref": "#/$defs/narrow"}, "leaf": {"type": "string", "maxLength": 3}}}}}),
    &json!({"type": "object", "required": ["k"], "not": {"$ref": "#/$defs/wide"}, "$defs": {"wide": {"type": "object", "properties": {"next": {"$ref": "#/$defs/wide"}, "leaf": {"type": "string"}}}}}),
    UnknownContainmentReason::CounterexampleNotFound;
    "a negated recursive reference beside a required key"
)]
#[test_case(
    &json!({"anyOf": [{"allOf": [{"$ref": "#/$defs/node"}, {"required": ["k"]}]}, {"type": "array", "items": {"type": "string", "pattern": "^(?=\\d)(\\d+(?:\\.\\d+)?)(ms|s|m)?$"}}], "$defs": {"node": {"type": "object", "properties": {"next": {"$ref": "#/$defs/node"}}}}}),
    &json!({"anyOf": [{"allOf": [{"$ref": "#/$defs/node"}, {"required": ["k"]}]}, {"type": "array", "items": {"type": "string", "pattern": "^(?=\\d)(\\d+)(s|m)$"}}], "$defs": {"node": {"type": "object", "properties": {"next": {"$ref": "#/$defs/node"}}}}}),
    UnknownContainmentReason::CounterexampleNotFound;
    "a pattern in a union beside a recursive reference with a required key"
)]
#[test_case(
    &json!({"anyOf": [{"allOf": [{"$ref": "#/$defs/node"}, {"$ref": "#/$defs/other"}]}, {"type": "array", "items": {"type": "string", "pattern": "^(?=\\d)(\\d+(?:\\.\\d+)?)(ms|s|m)?$"}}], "$defs": {"node": {"type": "object", "properties": {"next": {"$ref": "#/$defs/node"}}}, "other": {"type": "object", "properties": {"back": {"$ref": "#/$defs/other"}}}}}),
    &json!({"anyOf": [{"allOf": [{"$ref": "#/$defs/node"}, {"$ref": "#/$defs/other"}]}, {"type": "array", "items": {"type": "string", "pattern": "^(?=\\d)(\\d+)(s|m)$"}}], "$defs": {"node": {"type": "object", "properties": {"next": {"$ref": "#/$defs/node"}}}, "other": {"type": "object", "properties": {"back": {"$ref": "#/$defs/other"}}}}}),
    UnknownContainmentReason::CounterexampleNotFound;
    "a pattern in a union beside two recursive references"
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
#[test_case(
    &beside_many_contains(0..28, &json!({"propertyNames": {"$ref": "#/$defs/NoKeysAndSomeKeys"}, "required": ["a"]})),
    &beside_many_contains(14..42, &json!({})),
    UnknownContainmentReason::DifferenceTooLarge;
    "property names under an allOf with a negation beside a comparison that is too large"
)]
#[test_case(
    &beside_many_contains(0..28, &json!({})),
    &beside_many_contains(14..42, &json!({"propertyNames": {"$ref": "#/$defs/AnyAndEmptyValues"}})),
    UnknownContainmentReason::DifferenceTooLarge;
    "property names under an allOf with an unrestricted branch beside a comparison that is too large"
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

// Every level asks for a value its `not` takes, and the differences built to find one ask for the
// same values and check them against the same definitions again.
#[test]
fn satisfiability_builds_a_value_outside_a_definition_once() {
    const LEVELS: usize = 32;
    let reference = |name: &str, level: usize| json!({"$ref": format!("#/$defs/{name}{level}")});
    let mut definitions = Map::new();
    for level in 0..LEVELS {
        let next = reference("Object", level + 1);
        definitions.insert(
            format!("Object{level}"),
            json!({"additionalProperties": next, "not": {"type": "object", "allOf": [next]}}),
        );
        definitions.insert(
            format!("Rest{level}"),
            json!({
                "allOf": [reference("Rest", level + 1), reference("Object", level)],
                "required": ["id"]
            }),
        );
    }
    for name in ["Object", "Rest"] {
        definitions.insert(
            format!("{name}{LEVELS}"),
            json!({"type": "integer", "minimum": 1}),
        );
    }
    let canonical = canonicalize(&json!({"$defs": definitions, "$ref": "#/$defs/Rest0"}))
        .expect("canonicalizes");
    assert_eq!(canonical.satisfiability(), Satisfiability::Yes);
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

fn choice_between_tagged_objects(choice: &Value, typed: bool) -> Value {
    let tagged = |tag: &str| {
        let mut object = json!({"properties": {"type": {"const": tag}}, "required": ["type"]});
        if typed {
            object["type"] = json!("object");
        }
        object
    };
    let mut document = choice.clone();
    document["$defs"] = json!({"a": tagged("a"), "b": tagged("b")});
    document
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

// Draft 4 cannot tell `1` from `1.0` by value equality, so an integer value set keeps a type guard
// around it. A rename walks every body and hands the guard back as it found it: it names nothing.
#[test]
fn intersect_renames_past_a_draft4_type_guard() {
    let document = |bound: Value| {
        json!({
            "$defs": {
                "K": bound,
                "G": {"allOf": [{"type": "integer"}, {"enum": [1, 2]}]}
            },
            "type": "object",
            "properties": {"k": {"$ref": "#/$defs/K"}, "g": {"$ref": "#/$defs/G"}}
        })
    };
    let canonical = |schema: &Value| {
        options()
            .with_draft(Draft::Draft4)
            .canonicalize(schema)
            .expect("canonicalizes")
    };
    let left = canonical(&document(json!({"type": "integer", "minimum": 0})));
    let right = canonical(&document(json!({"type": "integer", "minimum": 2})));
    let intersection = left.intersect(&right).expect("intersects");
    let emitted = intersection.to_json_schema();
    assert!(intersection.definition("#/$defs/K-2").is_some());
    assert_eq!(
        emitted["$defs"]["G"],
        json!({"type": "integer", "enum": [1, 2]})
    );
    let validator = validator_for(&emitted).expect("builds");
    assert!(validator.is_valid(&json!({"k": 2, "g": 1})));
    for rejected in [
        json!({"k": 1, "g": 1}),
        json!({"k": 2, "g": 3}),
        json!({"k": 2, "g": 1.0}),
    ] {
        assert!(!validator.is_valid(&rejected), "accepted {rejected}");
    }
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

// Only a checker for the format tells whether the value is accepted.
#[test_case(
    &json!({"oneOf": [
        {},
        {"type": "string", "not": {"format": "x-custom"}},
        {"type": "object", "properties": {"a": {"type": "string"}, "b": {"type": "string"}, "c": {"type": "string"}, "d": {"type": "string"}, "e": {"type": "string"}}},
        {"type": "object", "properties": {"f": {"type": "string"}, "g": {"type": "string"}, "h": {"type": "string"}, "i": {"type": "string"}, "j": {"type": "string"}}}
    ]}),
    &json!({"const": "a"});
    "in a branch of a oneOf"
)]
#[test_case(
    &json!({"propertyNames": {"not": {"format": "x-custom"}}}),
    &json!({"const": {"a": 1}});
    "excluded from property names"
)]
#[test_case(&json!({"not": {"format": "x-custom"}}), &json!({"const": "a"}); "excluded from a constant")]
#[test_case(
    &json!({"properties": {"a": {"not": {"format": "x-custom"}}}}),
    &json!({"const": {"a": "x"}});
    "excluded from a property"
)]
#[test_case(
    &json!({"not": {"const": "a"}}),
    &json!({"not": {"format": "x-custom"}});
    "excluded beside an excluded string"
)]
#[test_case(
    &json!({"format": "x-custom"}),
    &json!({"anyOf": [{"type": "string", "format": "x-custom"}, {"const": "a"}]});
    "required beside a constant"
)]
#[test_case(
    &json!({"anyOf": [{"not": {"enum": ["a"]}}, {"format": "x-custom"}]}),
    &json!({"type": "string", "not": {"format": "x-custom"}});
    "required beside an excluded string"
)]
fn covers_leaves_a_format_without_a_checker_undecided(outer: &Value, inner: &Value) {
    let canonical = |schema: &Value| {
        options()
            .should_validate_formats(true)
            .canonicalize(schema)
            .expect("canonicalizes")
    };
    assert!(matches!(
        canonical(outer)
            .covers(&canonical(inner))
            .expect("compares"),
        Containment::Unknown(_)
    ));
}

#[test_case(&json!({"const": "a"}), &json!({"format": "x-custom"}); "required")]
#[test_case(&json!({"const": "a"}), &json!({"not": {"format": "x-custom"}}); "excluded")]
#[test_case(
    &json!({"anyOf": [{"type": "string", "format": "x-custom"}, {"const": "a"}]}),
    &json!({"format": "x-custom"});
    "required on both sides"
)]
#[test_case(
    &json!({"type": "string", "not": {"format": "x-custom"}}),
    &json!({"anyOf": [{"not": {"enum": ["a"]}}, {"format": "x-custom"}]});
    "required beside an excluded string"
)]
fn subtract_declines_over_a_format_without_a_checker(taken: &Value, removed: &Value) {
    let canonical = |schema: &Value| {
        options()
            .should_validate_formats(true)
            .canonicalize(schema)
            .expect("canonicalizes")
    };
    assert!(matches!(
        canonical(taken).subtract(&canonical(removed)),
        Err(CanonicalizationError::UnsupportedResult)
    ));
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

// An empty pattern matches every key, which parse records by dropping it: one kept in a key
// constraint would not read back, and the additional behind it governs nothing.
#[test]
fn an_empty_pattern_leaves_neither_a_key_constraint_nor_an_additional_schema() {
    let emitted = canonicalize(&json!({"allOf": [
        {"type": "object", "patternProperties": {"": {"type": "integer"}}, "additionalProperties": {"type": "array"}},
        {"type": "object", "additionalProperties": {"type": "string"}}
    ]}))
    .expect("canonicalizes")
    .to_json_schema();
    assert_eq!(
        canonicalize(&emitted)
            .expect("re-canonicalizes")
            .to_json_schema(),
        emitted
    );
    let additional = canonicalize(&json!({
        "type": "object", "patternProperties": {"": {"type": "integer"}}, "additionalProperties": {"type": "string"}
    }))
    .expect("canonicalizes");
    let bare = canonicalize(&json!({
        "type": "object", "patternProperties": {"": {"type": "integer"}}
    }))
    .expect("canonicalizes");
    assert_eq!(additional.to_json_schema(), bare.to_json_schema());
    assert_eq!(
        additional.covers(&bare).expect("compares"),
        Containment::Yes
    );
    assert_eq!(
        bare.covers(&additional).expect("compares"),
        Containment::Yes
    );
}

#[test_case(
    &json!({"allOf": [{"$ref": "#/$defs/o"}, {"required": ["r"]}], "properties": {"p": {"$ref": "#/$defs/k"}}}),
    &json!({"$ref": "#/$defs/o"}),
    &json!({"required": ["r"], "properties": {"p": {"$ref": "#/$defs/k"}}}),
    &json!({"type": "object", "required": ["r"], "properties": {"p": false}});
    "a recursive definition that accepts nothing once merged"
)]
#[test_case(
    &json!({"allOf": [{"$ref": "#/$defs/m2"}, {"required": ["r"]}], "properties": {"p": {"$ref": "#/$defs/k"}}}),
    &json!({"$ref": "#/$defs/m2"}),
    &json!({"required": ["r"], "properties": {"p": {"$ref": "#/$defs/k"}}}),
    &json!({"type": "object", "required": ["r", "z"], "properties": {"p": false}});
    "a definition that the recursive one and the other part both read"
)]
#[test_case(
    &json!({"allOf": [{"required": ["q"], "properties": {"q": {"$ref": "#/$defs/m"}}}, {"properties": {"p": {"$ref": "#/$defs/k"}}}]}),
    &json!({"required": ["q"], "properties": {"q": {"$ref": "#/$defs/m"}}}),
    &json!({"properties": {"p": {"$ref": "#/$defs/k"}}}),
    &json!({"type": ["null", "boolean", "number", "string", "array"]});
    "a part that the definition it reads empties"
)]
fn a_document_and_an_intersection_of_its_parts_reach_the_same_form(
    document: &Value,
    left: &Value,
    right: &Value,
    expected: &Value,
) {
    let definitions = json!({
        "o": {"type": "object"},
        "m": {"allOf": [{"$ref": "#/$defs/o"}, {"type": "integer"}]},
        "m2": {"allOf": [{"$ref": "#/$defs/o"}, {"required": ["z"]}]},
        "k": {"type": "object", "required": ["q"], "properties": {"q": {"$ref": "#/$defs/m"}, "w": {"$ref": "#/$defs/m2"}, "next": {"$ref": "#/$defs/k"}}}
    });
    let with_definitions = |schema: &Value| {
        let mut schema = schema.as_object().expect("object").clone();
        schema.insert("$defs".into(), definitions.clone());
        canonicalize(&Value::Object(schema)).expect("canonicalizes")
    };
    let expected = latest(expected.as_object().expect("object").clone());
    let (left, right) = (with_definitions(left), with_definitions(right));
    assert_eq!(with_definitions(document).to_json_schema(), expected);
    assert_eq!(
        left.intersect(&right).expect("intersects").to_json_schema(),
        expected
    );
    assert_eq!(
        right.intersect(&left).expect("intersects").to_json_schema(),
        expected
    );
}

// Schemas accepting the same values have one canonical form, whichever entry point builds it:
// without the merge an `allOf` over a pointer stays symbolic here while an operation merges it.
#[test]
fn a_document_and_an_operation_over_its_parts_reach_the_same_form() {
    // A result of an operation reads back as itself.
    let patterned = canonicalize(&json!({
        "$defs": {"k": {"enum": ["a", "b"]}},
        "type": "object",
        "patternProperties": {"^": {"$ref": "#/$defs/k"}}
    }))
    .expect("canonicalizes");
    let named = canonicalize(&json!({"type": "object", "properties": {"a": {"const": "a"}}}))
        .expect("canonicalizes");
    let intersection = patterned.intersect(&named).expect("intersects");
    assert_eq!(
        canonicalize(&intersection.to_json_schema()).expect("re-canonicalizes"),
        intersection
    );

    // And a document merges the way an operation over the same values does.
    let together = canonicalize(&json!({
        "$defs": {"x": {"type": "string"}},
        "allOf": [{"$ref": "#/$defs/x"}, {"type": "string", "minLength": 4}]
    }))
    .expect("canonicalizes");
    let apart = canonicalize(&json!({"$defs": {"x": {"type": "string"}}, "$ref": "#/$defs/x"}))
        .expect("canonicalizes")
        .intersect(
            &canonicalize(&json!({"type": "string", "minLength": 4})).expect("canonicalizes"),
        )
        .expect("intersects");
    assert_eq!(together, apart);
    assert_eq!(
        together.to_json_schema(),
        latest(
            json!({"type": "string", "minLength": 4})
                .as_object()
                .expect("object")
                .clone()
        )
    );

    // The union keeps its branches named where the intersection writes its result out, and a document
    // holding the same union reaches that named form too.
    let union = canonicalize(&json!({
        "$defs": {"x": {"type": "integer", "minimum": 5}},
        "anyOf": [{"$ref": "#/$defs/x"}, {"type": "string"}]
    }))
    .expect("canonicalizes");
    assert_eq!(
        union,
        canonicalize(
            &json!({"$defs": {"x": {"type": "integer", "minimum": 5}}, "$ref": "#/$defs/x"})
        )
        .expect("canonicalizes")
        .union(&canonicalize(&json!({"type": "string"})).expect("canonicalizes"))
        .expect("unions")
    );
    assert_eq!(union.definitions().count(), 1);

    // A union the intersection distributes into is written as its re-read writes it, even where
    // one entry names a body covering the other.
    let definitions = json!({
        "d0": {"type": "integer"},
        "d1": {"anyOf": [
            {"$ref": "#/$defs/d4"},
            {"type": "object", "properties": {"x": {"$ref": "#/$defs/d0"}}, "required": ["x"]}
        ]},
        "d2": {"type": "number"},
        "d3": {"type": "number"},
        "d4": {
            "type": "object",
            "properties": {"x": {"$ref": "#/$defs/d3"}, "y": {"$ref": "#/$defs/d0"}},
            "required": ["x", "y"]
        }
    });
    let distributed = canonicalize(&json!({"$defs": definitions, "$ref": "#/$defs/d1"}))
        .expect("canonicalizes")
        .intersect(
            &canonicalize(&json!({
                "$defs": definitions,
                "type": "object",
                "properties": {"x": {"$ref": "#/$defs/d2"}},
                "required": ["x"]
            }))
            .expect("canonicalizes"),
        )
        .expect("intersects");
    assert_eq!(
        canonicalize(&distributed.to_json_schema()).expect("re-canonicalizes"),
        distributed
    );

    // An `allOf` whose bodies contradict is empty, rather than an opaque `allOf`.
    let contradiction = canonicalize(&json!({
        "$defs": {"left": {"type": "integer"}, "right": {"type": "string"}},
        "allOf": [{"$ref": "#/$defs/left"}, {"$ref": "#/$defs/right"}]
    }))
    .expect("canonicalizes");
    assert_eq!(contradiction.satisfiability(), Satisfiability::No);
}

#[test_case(&json!({"type": "string"}), &json!({"not": {}}); "a type the target does not accept")]
#[test_case(
    &json!({"required": ["x"]}),
    &json!({
        "allOf": [{"type": "object", "required": ["x"]}, {"$ref": "#/$defs/n"}],
        "$defs": {"n": {"type": "object", "properties": {"next": {"$ref": "#/$defs/n"}}}}
    });
    "a keyword that also accepts the types the target does not"
)]
fn a_document_and_an_intersection_over_a_recursive_target_reach_the_same_form(
    other: &Value,
    expected: &Value,
) {
    let definitions =
        json!({"n": {"type": "object", "properties": {"next": {"$ref": "#/$defs/n"}}}});
    let document =
        canonicalize(&json!({"allOf": [{"$ref": "#/$defs/n"}, other], "$defs": definitions}))
            .expect("canonicalizes");
    let reference =
        canonicalize(&json!({"$ref": "#/$defs/n", "$defs": definitions})).expect("canonicalizes");
    let other = canonicalize(other).expect("canonicalizes");
    let expected = latest(expected.as_object().expect("object").clone());
    assert_eq!(document.to_json_schema(), expected);
    assert_eq!(
        reference
            .intersect(&other)
            .expect("intersects")
            .to_json_schema(),
        expected
    );
    assert_eq!(
        other
            .intersect(&reference)
            .expect("intersects")
            .to_json_schema(),
        expected
    );
}

// The subtracted root reads itself where its own type is not accepted, so it accepts only `[]`.
// Its body leaves the reference cycle only once that is known, and the negation reading it must
// then read through it, as reading the difference back does.
#[test]
fn a_difference_from_a_root_that_leaves_its_reference_cycle_reads_back_as_itself() {
    let everything = canonicalize(&json!({})).expect("canonicalizes");
    let subtracted = canonicalize(&json!({
        "allOf": [{"type": "array", "items": {"type": "null"}}, {"items": {"$ref": "#"}}]
    }))
    .expect("canonicalizes");
    let difference = everything.subtract(&subtracted).expect("subtracts");
    let read_back = canonicalize(&difference.to_json_schema())
        .expect("re-canonicalizes")
        .to_json_schema();
    assert_eq!(
        read_back,
        latest(
            json!({"anyOf": [{"type": ["null", "boolean", "number", "string", "object"]}, {"type": "array", "minItems": 1}]})
                .as_object()
                .expect("object")
                .clone()
        )
    );
}

fn latest(mut schema: Map<String, Value>) -> Value {
    schema.insert(
        "$schema".into(),
        json!("https://json-schema.org/draft/2020-12/schema"),
    );
    Value::Object(schema)
}

#[test_case(&json!({"type": "string"}), &json!({"type": "integer"}), &json!({"type": ["integer", "string"]}); "disjoint types merge into one type set")]
#[test_case(&json!({"const": "a"}), &json!({"enum": ["a", "b"]}), &json!({"enum": ["a", "b"]}); "a value the other branch already holds adds nothing")]
#[test_case(&json!({"type": "string", "minLength": 4}), &json!({"type": "string"}), &json!({"type": "string"}); "a narrower branch is covered by the wider one")]
fn union_simplifies(left: &Value, right: &Value, expected: &Value) {
    let left = canonicalize(left).expect("canonicalizes");
    let right = canonicalize(right).expect("canonicalizes");
    assert_eq!(
        left.union(&right).expect("unions").to_json_schema(),
        latest(expected.as_object().expect("object").clone())
    );
}

#[test_case(&json!({"type": "integer", "minimum": 10}), &json!({"type": "integer", "minimum": 15}), &json!({"type": "integer", "minimum": 10, "maximum": 14}); "a tightened bound leaves the values it turned away")]
#[test_case(&json!({"enum": ["a", "b"]}), &json!({"enum": ["a"]}), &json!({"const": "b"}); "a shrunken value set leaves the value it dropped")]
#[test_case(&json!({"type": "object", "properties": {"a": {"type": "string"}}}), &json!({"type": "object", "required": ["a"], "properties": {"a": {"type": "string"}}}), &json!({"type": "object", "properties": {"a": false}}); "a new requirement leaves the objects that omit the key")]
#[test_case(&json!({"type": "integer"}), &json!({"type": ["integer", "string"]}), &json!({"not": {}}); "a widened type leaves nothing behind")]
fn subtract_simplifies(left: &Value, right: &Value, expected: &Value) {
    let left = canonicalize(left).expect("canonicalizes");
    let right = canonicalize(right).expect("canonicalizes");
    assert_eq!(
        left.subtract(&right).expect("subtracts").to_json_schema(),
        latest(expected.as_object().expect("object").clone())
    );
}

// The emitted result must accept exactly the values set arithmetic says it does. Each case lists
// the instances that tell its own three regions apart - left-only, right-only, and shared - since a
// list none of them reach passes whatever the operations return.
#[test_case(&json!({"type": "integer", "minimum": 10}), &json!({"type": "integer", "minimum": 15}), &[json!(12), json!(20), json!(5)]; "overlapping numeric windows")]
#[test_case(&json!({"type": "string"}), &json!({"type": "string", "maxLength": 2}), &[json!("abc"), json!("ab"), json!(7)]; "a maxLength over an open string")]
#[test_case(&json!({"enum": ["a", "b", 1]}), &json!({"enum": ["a", 2]}), &[json!("b"), json!(1), json!(2), json!("a"), json!("z")]; "partly overlapping value sets")]
#[test_case(&json!({"type": "object", "properties": {"a": {"type": "string"}}}), &json!({"type": "object", "required": ["a"]}), &[json!({}), json!({"a": "x"}), json!({"b": 1}), json!("x")]; "an object gaining a requirement")]
#[test_case(&json!({"type": ["integer", "string"]}), &json!({"type": "boolean"}), &[json!(1), json!("a"), json!(true), json!(null)]; "disjoint type sets")]
fn union_and_difference_keep_validation_parity(
    left: &Value,
    right: &Value,
    discriminating: &[Value],
) {
    let mut instances = vec![
        json!(9),
        json!(10),
        json!(14),
        json!(15),
        json!("a"),
        json!("abc"),
        json!(true),
        json!(null),
        json!({}),
        json!({"a": "x"}),
        json!({"a": 1}),
        json!([]),
    ];
    instances.extend(discriminating.iter().cloned());
    let canonical_left = canonicalize(left).expect("canonicalizes");
    let canonical_right = canonicalize(right).expect("canonicalizes");
    let united = canonical_left.union(&canonical_right).expect("unions");
    let difference = canonical_left
        .subtract(&canonical_right)
        .expect("subtracts");
    let left_validator = validator_for(left).expect("builds");
    let right_validator = validator_for(right).expect("builds");
    let regions = |predicate: fn(bool, bool) -> bool| {
        instances.iter().any(|instance| {
            predicate(
                left_validator.is_valid(instance),
                right_validator.is_valid(instance),
            )
        })
    };
    assert!(
        // One value in the difference, so it is not trivially empty; one `right` accepts, so the
        // union and the difference part ways; one neither accepts, so the union is not trivially
        // true. A nested pair has no right-only region, which is why `right` alone is the second
        // requirement.
        regions(|left, right| left && !right)
            && regions(|_, right| right)
            && regions(|left, right| !left && !right),
        "case has no instance separating the difference, the union and the outside\n  left = {left}\n  right = {right}"
    );
    assert_combination_parity(
        left,
        right,
        &united,
        |left, right| left || right,
        &instances,
    );
    assert_combination_parity(
        left,
        right,
        &difference,
        |left, right| left && !right,
        &instances,
    );
}

#[test]
fn union_is_commutative_and_idempotent() {
    let schemas = [
        json!({"type": "string", "minLength": 2}),
        json!({"anyOf": [{"type": "string"}, {"type": "integer"}]}),
        json!({"const": "a"}),
        json!({"type": "object", "properties": {"id": {"type": "integer"}}}),
        json!({"$ref": "#/$defs/x", "$defs": {"x": {"type": "string"}}}),
        // A second pointer at the same value set: arrival order must not decide which stands in.
        json!({"$ref": "#/$defs/y", "$defs": {"y": {"type": "string"}}}),
    ]
    .map(|schema| canonicalize(&schema).expect("canonicalizes"));
    for left in &schemas {
        assert_eq!(left.union(left).expect("unions"), *left);
        for right in &schemas {
            assert_eq!(
                left.union(right).expect("unions"),
                right.union(left).expect("unions")
            );
        }
    }
}

// Nothing is left over once a schema is taken away from itself, and taking away nothing changes it.
#[test_case(&json!({"type": "string", "minLength": 2}); "a string window")]
#[test_case(&json!({"anyOf": [{"type": "string"}, {"type": "integer"}]}); "a union of types")]
#[test_case(&json!({"type": "object", "properties": {"id": {"type": "integer"}}}); "an object")]
fn subtract_is_empty_against_itself(schema: &Value) {
    let canonical = canonicalize(schema).expect("canonicalizes");
    let empty = canonicalize(&json!(false)).expect("canonicalizes");
    assert_eq!(
        canonical
            .subtract(&canonical)
            .expect("subtracts")
            .satisfiability(),
        Satisfiability::No
    );
    assert_eq!(canonical.subtract(&empty).expect("subtracts"), canonical);
}

// Both operations check their operands the way `intersect` does; a union rejects what it rejects.
#[test]
fn union_and_difference_reject_uncombinable_operands() {
    let raw = canonicalize(&unsupported()).expect("canonicalizes");
    let modeled = canonicalize(&json!({"type": "string"})).expect("canonicalizes");
    assert!(matches!(
        modeled.union(&raw),
        Err(CanonicalizationError::UnsupportedOperand)
    ));
    assert!(matches!(
        modeled.subtract(&raw),
        Err(CanonicalizationError::UnsupportedOperand)
    ));

    let draft7 = options()
        .with_draft(Draft::Draft7)
        .canonicalize(&json!({"type": "string"}))
        .expect("canonicalizes");
    assert!(matches!(
        modeled.union(&draft7),
        Err(CanonicalizationError::IncompatibleOperands(
            OperandMismatch::Drafts { .. }
        ))
    ));
}

// Pruning leaves the result naming fewer targets than its source, and the two still resolve every
// shared pointer the same way, so they stay combinable.
#[test]
fn a_pruned_result_still_combines_with_its_source() {
    let source = canonicalize(&json!({
        "$defs": {"A": {"type": "string"}, "B": {"type": "integer"}},
        "type": "object",
        "properties": {"a": {"$ref": "#/$defs/A"}, "b": {"$ref": "#/$defs/B"}}
    }))
    .expect("canonicalizes");
    let narrowing = canonicalize(&json!({"type": "object", "properties": {"b": false}}))
        .expect("canonicalizes");
    let narrowed = source.intersect(&narrowing).expect("intersects");
    assert_eq!(narrowed.definitions().count(), 1);
    assert_eq!(
        narrowed.intersect(&source).expect("intersects"),
        narrowed.intersect(&narrowed).expect("intersects")
    );
}

// The result reads both maps, so a target only one operand named still resolves in it.
#[test_case(false; "the root reader on the left")]
#[test_case(true; "the root reader on the right")]
fn a_combination_keeps_the_targets_both_operands_named(swap: bool) {
    let rooted = canonicalize(&json!({"type": "object", "properties": {"a": {"$ref": "#"}}}))
        .expect("canonicalizes");
    let referencing = canonicalize(&json!({
        "type": "object",
        "properties": {"b": {"$ref": "#/$defs/Y"}},
        "$defs": {"Y": {"type": "string"}}
    }))
    .expect("canonicalizes");
    let merged = if swap {
        referencing.intersect(&rooted)
    } else {
        rooted.intersect(&referencing)
    }
    .expect("intersects");
    assert!(merged.definition("#/$defs/Y").is_some());
    let validator = validator_for(&merged.to_json_schema()).expect("builds");
    assert!(validator.is_valid(&json!({"b": "x"})));
    assert!(!validator.is_valid(&json!({"b": 1})));
}

// The root a result keeps reads targets of its own, which stay with it even where the result no
// longer names them itself.
#[test]
fn a_combination_keeps_the_targets_its_root_names() {
    let rooted = canonicalize(&json!({
        "$defs": {"Z": {"type": "integer"}},
        "type": "object",
        "properties": {"a": {"$ref": "#"}, "z": {"$ref": "#/$defs/Z"}}
    }))
    .expect("canonicalizes");
    let narrowing = canonicalize(&json!({"type": "object", "properties": {"z": false}}))
        .expect("canonicalizes");
    let merged = rooted.intersect(&narrowing).expect("intersects");
    let validator = validator_for(&merged.to_json_schema()).expect("builds");
    assert!(validator.is_valid(&json!({"a": {"z": 1}})));
    assert!(!validator.is_valid(&json!({"z": 1})));
}

// A `#` inside a definition the result keeps names the document that definition was written in,
// which the combination is not.
#[test]
fn a_combination_keeps_the_root_a_kept_definition_names() {
    let referencing = canonicalize(&json!({
        "type": "object",
        "properties": {"child": {"$ref": "#/$defs/node"}},
        "$defs": {"node": {"type": "object", "properties": {"parent": {"$ref": "#"}}}}
    }))
    .expect("canonicalizes");
    let required =
        canonicalize(&json!({"type": "object", "required": ["z"]})).expect("canonicalizes");
    let merged = referencing.intersect(&required).expect("intersects");
    let validator = validator_for(&merged.to_json_schema()).expect("builds");
    let referencing_validator = validator_for(&referencing.to_json_schema()).expect("builds");
    let instance = json!({"z": 1, "child": {"parent": {}}});
    assert!(referencing_validator.is_valid(&instance));
    assert!(
        validator.is_valid(&instance),
        "the kept definition's `#` was rebound\n  merged = {}",
        merged.to_json_schema()
    );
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

// A result naming no root is the same schema whichever document it was combined in.
#[test]
fn a_result_naming_no_root_ignores_the_document_it_came_from() {
    let root = canonicalize(&json!({
        "type": "object",
        "properties": {"a": {"type": "string"}, "b": {"type": "string", "maxLength": 4}}
    }))
    .expect("canonicalizes");
    let CanonicalView::Object(view) = root.view() else {
        panic!("expected an Object view");
    };
    let narrow = view.properties.get("b").expect("property b").clone();
    let wide = view.properties.get("a").expect("property a").clone();
    let difference = narrow.subtract(&wide).expect("subtracts");
    assert_eq!(
        difference,
        canonicalize(&json!(false)).expect("canonicalizes")
    );
}

// A negation leaves `#` naming the document it was written in, never the negation itself.
#[test]
fn a_negation_keeps_the_root_its_pointer_names() {
    let recursive = canonicalize(&json!({
        "type": "object",
        "properties": {"a": {"$ref": "#"}}
    }))
    .expect("canonicalizes");
    // A negation reaching `#` would name the wrong document once it took the root's place, so it
    // is declined rather than written out - which is the behaviour this pins.
    assert!(matches!(
        recursive.negate(),
        Err(CanonicalizationError::UnsupportedResult)
    ));

    // The pointer still resolves through every operation that succeeds, and the result keeps the
    // root it names rather than repointing `#` at itself.
    let objects = canonicalize(&json!({"type": "object"})).expect("canonicalizes");
    let intersection = recursive.intersect(&objects).expect("intersects");
    assert_combination_parity(
        &recursive.to_json_schema(),
        &objects.to_json_schema(),
        &intersection,
        |left, right| left && right,
        &[json!({"a": {}}), json!({"a": 1}), json!("x"), json!({})],
    );
}

// Two children of one root keep that root's map, so the references in the result still resolve -
// checked through the emitted document, where a pointer the map lost would fail to compile.
#[test]
fn union_and_difference_keep_references_resolvable_within_one_document() {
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
    let instances = [json!("a"), json!("abc"), json!(1), json!(null)];
    let united = left.union(&right).expect("unions");
    let difference = left.subtract(&right).expect("subtracts");
    let (left, right) = (left.to_json_schema(), right.to_json_schema());
    assert_combination_parity(
        &left,
        &right,
        &united,
        |left, right| left || right,
        &instances,
    );
    assert_combination_parity(
        &left,
        &right,
        &difference,
        |left, right| left && !right,
        &instances,
    );
}

// `#` names the document a node was read against. A combination of nodes from two documents becomes
// a root of its own, which is neither, so a result still naming a root would rebind the pointer to
// itself and accept values neither operand does. Either it declines, or the pointer is gone.
#[test_case(&json!({"type": "object", "properties": {"a": {"$ref": "#"}}}), &json!({"type": "string"}); "a root self-reference")]
#[test_case(&json!({"type": "object", "properties": {"a": {"$ref": "#"}}}), &json!({"type": "object", "minProperties": 1}); "a root self-reference beside an object")]
#[test_case(&json!({"type": "object", "properties": {"a": {"$ref": "#"}}}), &json!({"type": "object", "required": ["a"]}); "a root self-reference beside a requirement")]
fn combining_across_documents_never_rebinds_a_root_reference(left: &Value, right: &Value) {
    let instances = [
        json!({"a": "x"}),
        json!({"a": {"a": "x"}}),
        json!({"a": {}}),
        json!({"next": {"a": "x"}}),
        json!({}),
        json!("x"),
    ];
    let canonical_left = canonicalize(left).expect("canonicalizes");
    let canonical_right = canonicalize(right).expect("canonicalizes");
    let check = |result: Result<CanonicalSchema, CanonicalizationError>,
                 accepts: fn(bool, bool) -> bool| match result {
        Ok(combined) => assert_combination_parity(left, right, &combined, accepts, &instances),
        // Declining is the other sound result.
        Err(error) => assert!(matches!(error, CanonicalizationError::UnsupportedResult)),
    };
    check(canonical_left.union(&canonical_right), |left, right| {
        left || right
    });
    check(canonical_left.intersect(&canonical_right), |left, right| {
        left && right
    });
    check(canonical_left.subtract(&canonical_right), |left, right| {
        left && !right
    });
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
#[test_case(&json!({"type": "array", "contains": {"type": "string"}, "minContains": 2}); "a counted contains")]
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

// What `subtract` declines is not what `negate` declines: it skips those cases, so a
// caller cannot predict one from the other.
#[test_case(&json!({"type": "array"}), &json!({"type": "array", "prefixItems": [{"type": "string"}], "items": {"type": "integer"}}); "an open tail tuple negation")]
fn subtract_declines_an_unsupported_negation(left: &Value, right: &Value) {
    let left = canonicalize(left).expect("canonicalizes");
    let right = canonicalize(right).expect("canonicalizes");
    assert!(matches!(
        left.subtract(&right),
        Err(CanonicalizationError::UnsupportedResult)
    ));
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

// A combination can narrow a target out of the result. Keeping the dead entry would emit an
// unreferenced definition and leave the result uncombinable with a third document.
#[test]
fn combining_prunes_definitions_the_result_no_longer_names() {
    let plain = canonicalize(&json!({"type": "object"})).expect("canonicalizes");
    let referencing = canonicalize(&json!({
        "$defs": {"s": {"type": "string"}},
        "type": "object",
        "properties": {"a": {"$ref": "#/$defs/s"}}
    }))
    .expect("canonicalizes");
    let third =
        canonicalize(&json!({"type": "object", "maxProperties": 9})).expect("canonicalizes");
    for combined in [
        plain.subtract(&referencing).expect("subtracts"),
        plain.union(&referencing).expect("unions"),
    ] {
        let emitted = combined.to_json_schema();
        assert!(
            emitted.get("$defs").is_none(),
            "the negation inlined the target, so its entry is dead: {emitted}"
        );
        assert!(
            combined.intersect(&third).is_ok(),
            "chaining must stay open"
        );
    }
}

// A union keeps both branches unless one is proven redundant, and a check that had to approximate
// proves nothing - so the union stays exact even where the intersection of the same operands is not
// modeled.
#[test]
fn a_union_survives_an_unsupported_intersection() {
    let left = canonicalize(&json!({
        "type": "object",
        "properties": {"ab": {"minLength": 1}},
        "additionalProperties": {"type": "string"}
    }))
    .expect("canonicalizes");
    let right = canonicalize(&json!({
        "type": "object",
        "patternProperties": {"^a": {"maxLength": 9}}
    }))
    .expect("canonicalizes");
    assert!(matches!(
        left.intersect(&right),
        Err(CanonicalizationError::UnsupportedResult)
    ));
    let united = left.union(&right).expect("`anyOf` expresses the union");
    assert_combination_parity(
        &left.to_json_schema(),
        &right.to_json_schema(),
        &united,
        |left, right| left || right,
        &[
            json!({"ab": "x"}),
            json!({"a": "y"}),
            json!({"b": 1}),
            json!("x"),
        ],
    );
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

#[test_case(&json!(true), Satisfiability::Yes; "everything names its own members")]
#[test_case(&json!({"const": 5}), Satisfiability::Yes; "a constant holds the value that proves it")]
#[test_case(&json!({"enum": [1, 2]}), Satisfiability::Yes; "a value set names its members")]
#[test_case(&json!(false), Satisfiability::No; "nothing accepts no value")]
#[test_case(&json!({"type": "string"}), Satisfiability::Yes; "a type has values of its own")]
#[test_case(&json!({"type": ["integer", "object"]}), Satisfiability::Yes; "a type list has values of its own")]
#[test_case(
    &json!({"$schema": "http://json-schema.org/draft-04/schema#", "type": "integer", "enum": [1, 2]}),
    Satisfiability::Yes;
    "a typed group holds a value of its type"
)]
#[test_case(&json!({"type": "integer", "minimum": 0}), Satisfiability::Yes; "an integer window holds integers")]
#[test_case(&json!({"type": "number", "exclusiveMaximum": 5}), Satisfiability::Yes; "a number interval holds numbers")]
#[test_case(&json!({"type": "string", "minLength": 2}), Satisfiability::Yes; "a length window holds strings")]
#[test_case(&json!({"type": "array", "items": {"type": "string"}}), Satisfiability::Yes; "an array window holds the empty array")]
#[test_case(&json!({"type": "object", "properties": {"a": false}}), Satisfiability::Yes; "an object window holds the empty object")]
#[test_case(&json!({"type": "string", "pattern": "^a"}), Satisfiability::Yes; "a value is built from a pattern anchored at the start")]
#[test_case(&json!({"type": "string", "pattern": "a.b"}), Satisfiability::Yes; "a value is built from a pattern with a wildcard")]
#[test_case(&json!({"type": "string", "pattern": "a{100}"}), Satisfiability::Unknown(UnknownSatisfiabilityReason::ExampleNotFound); "a pattern with more repetitions than are written out is left undecided")]
#[test_case(&json!({"dependencies": {}, "unevaluatedProperties": false}), Satisfiability::Unknown(UnknownSatisfiabilityReason::UnsupportedSchema); "a schema kept as written is left undecided")]
#[test_case(&json!({"type": "string", "not": {"pattern": "^(|en|zh.*)$"}}), Satisfiability::Yes; "a string is found outside a pattern matching the empty string")]
#[test_case(&json!({"type": "string", "pattern": "^a[^-]*$", "not": {"pattern": "^[^\\s]+$"}}), Satisfiability::Yes; "a string is found matching one pattern and holding what another excludes")]
#[test_case(&json!({"type": "string", "pattern": "^(?:stable|beta)(?:-\\D[^-]*)?$", "not": {"pattern": "^[^\\s:']+$"}}), Satisfiability::Yes; "a string is found through an optional part of its pattern")]
#[test_case(&json!({"type": "object", "required": ["language"], "properties": {"language": {"type": "string", "not": {"pattern": "^(|en|zh.*)$"}}}}), Satisfiability::Yes; "a required key holds a string outside a pattern")]
#[test_case(&json!({"type": "integer", "multipleOf": 3}), Satisfiability::Yes; "zero is a multiple of every divisor")]
#[test_case(&json!({"type": "object", "required": ["a"]}), Satisfiability::Yes; "an object with the key it requires")]
#[test_case(&json!({"type": "array", "minItems": 2, "items": {"type": "integer"}}), Satisfiability::Yes; "an array as long as it must be")]
#[test_case(&json!({"type": "array", "minItems": 65}), Satisfiability::Yes; "a long array of any elements")]
#[test_case(&json!({"type": "array", "minItems": 101, "items": {"type": "string", "pattern": "^a"}}), Satisfiability::Yes; "a long array of one repeated element")]
#[test_case(&json!({"type": "array", "minItems": 101, "prefixItems": [{"type": "integer"}], "items": {"type": "string"}}), Satisfiability::Yes; "a long array past its prefix")]
#[test_case(&json!({"type": "object", "minProperties": 65}), Satisfiability::Yes; "an object of many keys nothing names")]
#[test_case(&json!({"type": "object", "minProperties": 1, "propertyNames": {"const": "text"}}), Satisfiability::Yes; "an object whose key is the one name allowed")]
#[test_case(&json!({"type": "object", "minProperties": 2, "propertyNames": {"enum": ["a", "b"]}}), Satisfiability::Yes; "an object whose keys are the names listed")]
#[test_case(&json!({"type": "object", "minProperties": 1, "propertyNames": {"pattern": "^x"}}), Satisfiability::Yes; "an object whose key matches the pattern for names")]
#[test_case(&json!({"type": "object", "minProperties": 1, "additionalProperties": false, "properties": {"text": {}}}), Satisfiability::Yes; "an object whose key is the one property declared")]
#[test_case(
    &json!({"type": "object", "required": ["a"], "properties": {"a": {"type": ["boolean", "array"]}}}),
    Satisfiability::Yes;
    "a required key over a type list"
)]
#[test_case(
    &json!({"type": "integer", "multipleOf": 2, "minimum": 3, "maximum": 3}),
    Satisfiability::No;
    "a window narrower than its own step"
)]
#[test_case(
    &json!({"type": "array", "uniqueItems": true, "contains": {"$ref": "#/$defs/flag"}, "minContains": 2, "$defs": {"flag": {"type": "boolean"}}}),
    Satisfiability::Yes;
    "both booleans fill an array of distinct flags"
)]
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
#[test_case(&json!({"not": {"const": [1]}}), Satisfiability::Yes; "anything but one array")]
#[test_case(
    &json!({"not": {"enum": [null, false, 0, "", [], [1], {}]}}),
    Satisfiability::Yes;
    "anything but the shortest value of every type"
)]
#[test_case(
    &json!({"not": {"anyOf": [
        {"type": ["null", "boolean", "number", "string", "array"]},
        {"type": "object", "properties": {"s": false}},
        {"type": "object", "required": ["a", "b", "c", "d", "e", "f", "g", "h", "i", "j", "k", "l", "m", "n", "o", "p", "q", "r"]}
    ]}}),
    Satisfiability::Yes;
    "an object with one key but not all of many others"
)]
#[test_case(
    &json!({
        "allOf": [{"$ref": "#/$defs/tree"}, {"not": {"$ref": "#/$defs/named"}}],
        "$defs": {
            "tree": {"type": "object", "properties": {
                "children": {"type": "array", "items": {"$ref": "#/$defs/tree"}}
            }},
            "named": {"type": "object", "properties": {
                "children": {"type": "array", "items": {"$ref": "#/$defs/named"}},
                "name": {"type": "string"}
            }}
        }
    }),
    Satisfiability::Yes;
    "a recursive object that another recursive definition rejects"
)]
#[test_case(
    &json!({"not": {"oneOf": [{"enum": [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14]}, {}]}}),
    Satisfiability::Yes;
    "a listed number written as a negation"
)]
#[test_case(
    &json!({"type": "integer", "not": {"enum": [0, [1]]}}),
    Satisfiability::Yes;
    "an integer other than a listed one"
)]
#[test_case(
    &json!({"type": "string", "not": {"enum": ["", "a", [1]]}}),
    Satisfiability::Yes;
    "a string other than the listed ones"
)]
#[test_case(
    &json!({"type": "array", "items": {"const": 1}, "not": {"enum": [[], [1]]}}),
    Satisfiability::Yes;
    "an array longer than the listed ones"
)]
#[test_case(
    &json!({"type": "object", "additionalProperties": {"const": 1}, "not": {"enum": [{}, {"a": 1}]}}),
    Satisfiability::Yes;
    "an object larger than the listed ones"
)]
#[test_case(
    &json!({"type": "array", "minItems": 1, "items": {"type": "object"}, "not": {"contains": {"enum": [{}, {"a": 1}]}}}),
    Satisfiability::Yes;
    "an array without the listed objects"
)]
#[test_case(
    &json!({"type": "array", "minItems": 1, "maxItems": 1, "not": {"const": [null]}}),
    Satisfiability::Yes;
    "an array of one item other than null"
)]
#[test_case(
    &json!({"type": "object", "required": ["a"], "maxProperties": 1, "not": {"const": {"a": null}}}),
    Satisfiability::Yes;
    "an object with one property other than null"
)]
#[test_case(
    &json!({
        "type": "object",
        "additionalProperties": {"type": "object", "required": ["a"], "maxProperties": 1},
        "not": {"additionalProperties": {"const": {"a": null}}}
    }),
    Satisfiability::Yes;
    "an object holding an object with one property other than null"
)]
#[test_case(
    &json!({
        "type": "array",
        "items": {"type": "array", "minItems": 1, "maxItems": 1},
        "not": {"items": {"const": [null]}}
    }),
    Satisfiability::Yes;
    "an array holding an array of one item other than null"
)]
#[test_case(
    &json!({
        "type": "object",
        "patternProperties": {"^x": {"$ref": "#/$defs/tree"}},
        "not": {"patternProperties": {"^x": {"$ref": "#/$defs/named"}}},
        "$defs": {
            "tree": {"type": "object", "properties": {
                "children": {"type": "array", "items": {"$ref": "#/$defs/tree"}}
            }},
            "named": {"type": "object", "properties": {
                "children": {"type": "array", "items": {"$ref": "#/$defs/named"}},
                "name": {"type": "string"}
            }}
        }
    }),
    Satisfiability::Yes;
    "an object holding a recursive object that another recursive definition rejects"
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
#[test_case(
    &json!({"patternProperties": {"^a": {"type": "integer"}}}),
    &json!({"additionalProperties": {"type": "string"}});
    "open pattern map intersected with additionalProperties"
)]
#[test_case(
    &json!({"additionalProperties": {"type": "string"}}),
    &json!({"patternProperties": {"^a": {"type": "integer"}}});
    "additionalProperties intersected with an open pattern map"
)]
#[test_case(
    &json!({"patternProperties": {"^a": {"type": "integer"}}, "additionalProperties": false}),
    &json!({"properties": {"a1": {"type": "string"}}, "additionalProperties": {"type": "string"}});
    "closed pattern map intersected with additionalProperties naming a matched key"
)]
#[test_case(
    &json!({"patternProperties": {"^a": {"type": "integer"}}, "additionalProperties": false}),
    &json!({"patternProperties": {"^a": {"minimum": 3}}, "additionalProperties": false});
    "two closed pattern maps"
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

#[test]
fn intersect_merges_additional_into_the_pattern_entries_it_applies_to() {
    let patterns = canonicalize(&json!({"patternProperties": {"^a": {"type": "integer"}}}))
        .expect("canonicalizes");
    let additional =
        canonicalize(&json!({"additionalProperties": {"type": "string"}})).expect("canonicalizes");

    assert_eq!(
        patterns
            .intersect(&additional)
            .expect("intersects")
            .to_json_schema(),
        json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "anyOf": [
                {"type": ["null", "boolean", "number", "string", "array"]},
                {
                    "type": "object",
                    "patternProperties": {"^a": false},
                    "additionalProperties": {"type": "string"}
                }
            ]
        })
    );
}

// A key only one pattern map matches must match the other map's `additionalProperties`, and a key
// both match must match neither, so placing them needs to know which keys the two patterns share.
#[test]
fn intersect_declines_pattern_maps_on_both_sides_of_an_additional_schema() {
    let additional =
        canonicalize(&json!({"additionalProperties": {"type": "string"}})).expect("canonicalizes");
    let left =
        canonicalize(&json!({"patternProperties": {"^a": {"type": "string", "minLength": 2}}}))
            .expect("canonicalizes")
            .intersect(&additional)
            .expect("intersects");
    let right =
        canonicalize(&json!({"patternProperties": {"^b": {"type": "string", "maxLength": 5}}}))
            .expect("canonicalizes")
            .intersect(&additional)
            .expect("intersects");

    assert!(matches!(
        left.intersect(&right),
        Err(CanonicalizationError::UnsupportedResult)
    ));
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

// Containment is proved by intersecting the two sides, so an intersection `intersect` itself
// declines cannot give a verdict either: it may be wider than the real one.
#[test]
fn covers_declines_what_only_an_unsupported_intersection_would_prove() {
    let additional =
        canonicalize(&json!({"additionalProperties": {"type": "string"}})).expect("canonicalizes");
    let wide = canonicalize(
        &json!({"patternProperties": {"^a": {"type": "string"}, "^b": {"type": "string"}}}),
    )
    .expect("canonicalizes")
    .intersect(&additional)
    .expect("intersects");
    let narrow = canonicalize(&json!({"patternProperties": {"^a": {"type": "string"}}}))
        .expect("canonicalizes")
        .intersect(&additional)
        .expect("intersects");

    assert!(matches!(
        wide.intersect(&narrow),
        Err(CanonicalizationError::UnsupportedResult)
    ));
    assert_eq!(
        wide.covers(&narrow).expect("compares"),
        Containment::Unknown(UnknownContainmentReason::CounterexampleNotFound)
    );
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

#[test]
fn intersect_draft4_closed_pattern_maps_emits_a_closed_map_per_pattern() {
    let merged = canonicalize(&draft4_closed_pattern_map("^a"))
        .expect("canonicalizes")
        .intersect(&canonicalize(&draft4_closed_pattern_map("^b")).expect("canonicalizes"))
        .expect("intersects");
    assert_eq!(
        merged.to_json_schema(),
        json!({
            "$schema": "http://json-schema.org/draft-04/schema#",
            "anyOf": [
                {"type": ["null", "boolean", "number", "string", "array"]},
                {
                    "type": "object",
                    "patternProperties": {"^a": {"type": "integer"}, "^b": {"type": "integer"}},
                    "allOf": [
                        {"patternProperties": {"^a": {}}, "additionalProperties": false},
                        {"patternProperties": {"^b": {}}, "additionalProperties": false}
                    ]
                }
            ]
        })
    );
}

fn draft4_closed_key_pattern(pattern: &str) -> Value {
    draft4(&json!({
        "patternProperties": {pattern: {}},
        "additionalProperties": false
    }))
}

// The intersection's key constraint takes a closed map per pattern to write, so the requirement for
// a key breaking it holds them all - the alternative is a `propertyNames` a Draft 4 validator
// ignores, leaving a requirement no object can break.
#[test]
fn negate_intersected_draft4_closed_pattern_maps_excludes_every_closed_map() {
    let negation = canonicalize(&draft4_closed_key_pattern("^a"))
        .expect("canonicalizes")
        .intersect(&canonicalize(&draft4_closed_key_pattern("b$")).expect("canonicalizes"))
        .expect("intersects")
        .negate()
        .expect("negates");
    assert_eq!(
        negation.to_json_schema(),
        json!({
            "$schema": "http://json-schema.org/draft-04/schema#",
            "type": "object",
            "not": {"allOf": [
                {"patternProperties": {"^a": {}}, "additionalProperties": false},
                {"patternProperties": {"b$": {}}, "additionalProperties": false}
            ]}
        })
    );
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

// Intersecting two documents reshapes a key constraint past the closed map either was parsed from.
#[test_case(
    &json!({"patternProperties": {"^a": {"type": "integer"}}, "additionalProperties": false}),
    &json!({"patternProperties": {"^c": {"type": "string"}}});
    "pattern entry outside the closed map"
)]
#[test_case(
    &json!({"patternProperties": {"^a": {"type": "integer"}}, "additionalProperties": false}),
    &json!({"properties": {"a1": {"type": "string"}}});
    "named entry a pattern accepts"
)]
#[test_case(
    &json!({"properties": {"x": {"type": "integer"}}, "patternProperties": {"^a": {"type": "integer"}}, "additionalProperties": false}),
    &json!({"properties": {"x": {"type": "integer"}}, "patternProperties": {"^b": {"type": "integer"}}, "additionalProperties": false});
    "shared key beside disjoint patterns"
)]
#[test_case(
    &json!({"patternProperties": {"^a": {"type": "integer"}}, "additionalProperties": false}),
    &json!({"additionalProperties": {"type": "string"}});
    "closed pattern map intersected with additionalProperties"
)]
fn intersect_draft4_object_leaves_keeps_validation_parity(left: &Value, right: &Value) {
    let left = draft4(left);
    let right = draft4(right);
    let merged = canonicalize(&left)
        .expect("canonicalizes")
        .intersect(&canonicalize(&right).expect("canonicalizes"))
        .expect("intersects");

    assert_combination_parity(
        &left,
        &right,
        &merged,
        |left, right| left && right,
        &[
            json!({}),
            json!({"a1": 5}),
            json!({"a1": "s"}),
            json!({"b1": 5}),
            json!({"c": 1}),
            json!({"x": 1}),
        ],
    );
}

#[test_case(&json!({"type": "integer"}), &json!({"type": "integer"}), Containment::Yes; "identical forms")]
#[test_case(&json!({"type": "integer"}), &json!({"const": 1}), Containment::Yes; "a type over a constant")]
#[test_case(&json!({"type": "integer"}), &json!({"enum": [1, 2]}), Containment::Yes; "a type over an enum")]
#[test_case(&json!({"type": "integer"}), &json!({"type": "integer", "minimum": 5}), Containment::Yes; "unbounded over bounded")]
#[test_case(&json!({"type": "integer"}), &json!({"const": "x"}), Containment::No; "a constant outside the type refutes")]
#[test_case(&json!({"type": "integer"}), &json!({"enum": [1, "x"]}), Containment::No; "an enum member outside the type refutes")]
#[test_case(&json!({"type": "integer"}), &json!({"type": "string"}), Containment::No; "a disjoint type leaves values behind")]
#[test_case(&json!({"type": "integer", "minimum": 5}), &json!({"type": "integer"}), Containment::No; "the values below the bound refute it")]
#[test_case(&json!({"type": "integer", "minimum": 0}), &json!({"type": "integer", "maximum": 100}), Containment::No; "the values outside the window refute it")]
// A string the pattern rejects is a value the argument accepts and the receiver rejects.
#[test_case(&json!({"type": "string", "pattern": "^a"}), &json!({"type": "string"}), Containment::No; "a pattern the argument does not have refutes")]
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
    &json!({
        "$defs": {
            "button": {"properties": {"custom_id": {"type": "string"}, "label": {"type": "string"}, "style": {"type": "string"}, "url": {"type": "string"}}},
            "menu": {"required": ["id", "label", "name", "style", "url"]}
        },
        "properties": {"accessory": {"oneOf": [{"$ref": "#/$defs/button"}, {}, {"$ref": "#/$defs/menu"}]}}
    }),
    &json!({
        "$defs": {
            "button": {"properties": {"custom_id": {"type": "string"}, "label": {"type": "string"}, "style": {"type": "string"}, "url": {"type": "string"}}, "required": ["custom_id"]},
            "menu": {"required": ["id", "label", "name", "style", "url"]}
        },
        "properties": {"accessory": {"oneOf": [{"$ref": "#/$defs/button"}, {}, {"$ref": "#/$defs/menu"}]}}
    }),
    Containment::No;
    "a branch narrowed inside a oneOf whose branches overlap"
)]
#[test_case(
    &json!({
        "$defs": {
            "button": {"properties": {"custom_id": {"type": "string"}, "label": {"type": "string"}, "style": {"type": "string"}, "url": {"type": "string"}}},
            "menu": {"required": ["id", "label", "name", "style", "url"]}
        },
        "items": {"oneOf": [{"$ref": "#/$defs/button"}, {}, {"$ref": "#/$defs/menu"}]}
    }),
    &json!({
        "$defs": {
            "button": {"properties": {"custom_id": {"type": "string"}, "label": {"type": "string"}, "style": {"type": "string"}, "url": {"type": "string"}}, "required": ["custom_id"]},
            "menu": {"required": ["id", "label", "name", "style", "url"]}
        },
        "items": {"oneOf": [{"$ref": "#/$defs/button"}, {}, {"$ref": "#/$defs/menu"}]}
    }),
    Containment::No;
    "a branch narrowed inside a oneOf of the elements"
)]
#[test_case(
    &json!({"type": "array", "uniqueItems": true, "contains": {"type": "integer"}, "minContains": 3, "items": {"enum": [1, 2, "a"]}}),
    &json!({"type": "array"}),
    Containment::No;
    "an array short of a contains requirement"
)]
#[test_case(
    &json!({"type": "array", "contains": {"type": "string"}, "maxContains": 1}),
    &json!({"type": "array", "contains": {"type": "string"}}),
    Containment::No;
    "maxContains added"
)]
#[test_case(
    &json!({"type": "array", "contains": {"type": "string"}}),
    &json!({"type": "array", "contains": {"type": "string"}, "maxContains": 1}),
    Containment::Yes;
    "maxContains removed"
)]
#[test_case(
    &json!({"type": "array", "contains": {"type": "string"}, "maxContains": 1}),
    &json!({"type": "array", "contains": {"type": "string"}, "maxContains": 3}),
    Containment::No;
    "maxContains lowered"
)]
#[test_case(
    &json!({"type": "array", "contains": {"type": "string"}, "maxContains": 3}),
    &json!({"type": "array", "contains": {"type": "string"}, "maxContains": 1}),
    Containment::Yes;
    "maxContains raised"
)]
#[test_case(
    &json!({"type": "array", "contains": {"type": "string"}, "minContains": 2}),
    &json!({"type": "array", "contains": {"type": "string"}}),
    Containment::No;
    "minContains added"
)]
#[test_case(
    &json!({"type": "array", "contains": {"type": "string"}, "minContains": 3}),
    &json!({"type": "array", "contains": {"type": "string"}, "minContains": 2}),
    Containment::No;
    "minContains raised"
)]
#[test_case(
    &json!({"type": "array", "contains": {"type": "string"}, "minContains": 2}),
    &json!({"type": "array", "contains": {"type": "string"}, "minContains": 3}),
    Containment::Yes;
    "minContains lowered"
)]
#[test_case(
    &json!({"type": "array", "contains": {"type": "string"}}),
    &json!({"type": "array", "contains": {"type": "string"}, "minContains": 0}),
    Containment::No;
    "minContains of zero removed"
)]
#[test_case(
    &json!({"type": "array", "minItems": 1, "contains": {"type": "string"}, "maxContains": 2}),
    &json!({"type": "array", "minItems": 1, "contains": {"type": "string"}, "minContains": 0, "maxContains": 2}),
    Containment::No;
    "minContains of zero removed beside minItems and maxContains"
)]
#[test_case(
    &json!({"type": "array", "contains": {"type": "string"}, "minContains": 0}),
    &json!({"type": "array", "contains": {"type": "string"}}),
    Containment::Yes;
    "minContains of zero added"
)]
#[test_case(
    &json!({"type": "object", "properties": {"tags": {"type": "array", "contains": {"type": "string"}, "maxContains": 1}}}),
    &json!({"type": "object", "properties": {"tags": {"type": "array", "contains": {"type": "string"}}}}),
    Containment::No;
    "maxContains added under a property"
)]
#[test_case(
    &json!({"type": "array", "items": {"type": "array", "contains": {"type": "string"}, "maxContains": 1}}),
    &json!({"type": "array", "items": {"type": "array", "contains": {"type": "string"}}}),
    Containment::No;
    "maxContains added inside items"
)]
#[test_case(
    &json!({"type": "array", "maxItems": 3, "contains": {"type": "string"}, "maxContains": 1}),
    &json!({"type": "array", "maxItems": 3, "contains": {"type": "string"}}),
    Containment::No;
    "maxContains added beside maxItems"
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
    &json!({"type": "array", "uniqueItems": true, "contains": {"const": "a"}, "maxContains": 1}),
    &json!({"type": "array", "uniqueItems": true, "contains": {"const": "a"}}),
    Containment::Unknown(UnknownContainmentReason::DifferenceNotExpressible);
    "maxContains no distinct values can exceed"
)]
#[test_case(
    &json!({"type": "array", "maxItems": 1, "contains": {"type": "string"}, "maxContains": 1}),
    &json!({"type": "array", "maxItems": 1, "contains": {"type": "string"}}),
    Containment::Unknown(UnknownContainmentReason::DifferenceNotExpressible);
    "maxContains no longer than maxItems allows"
)]
#[test_case(
    &json!({"type": "array", "contains": {"type": "object", "additionalProperties": false}, "minContains": 0, "maxContains": 1}),
    &json!({"type": "array", "contains": {"type": "object", "properties": {"value": {"type": "string"}}, "additionalProperties": false}, "minContains": 0, "maxContains": 1}),
    Containment::Yes;
    "maxContains beside a contains widened by an optional property"
)]
#[test_case(
    &json!({"type": "array", "contains": {"type": "object", "properties": {"value": {"type": "string"}}, "additionalProperties": false}, "minContains": 0, "maxContains": 1}),
    &json!({"type": "array", "contains": {"type": "object", "additionalProperties": false}, "minContains": 0, "maxContains": 1}),
    Containment::No;
    "maxContains reached sooner once contains is widened by an optional property"
)]
#[test_case(
    &json!({"type": "array", "contains": {"const": 1}, "minContains": 0, "maxContains": 2}),
    &json!({"type": "array", "contains": {"type": "integer"}, "minContains": 0, "maxContains": 1}),
    Containment::Yes;
    "maxContains over a narrower contains"
)]
#[test_case(
    &json!({"type": "array", "contains": {"type": "integer"}, "minContains": 0, "maxContains": 1}),
    &json!({"type": "array", "contains": {"const": 1}, "minContains": 0, "maxContains": 1}),
    Containment::No;
    "maxContains over a wider contains"
)]
#[test_case(
    &json!({"type": "array", "contains": {"type": "integer"}, "minContains": 2}),
    &json!({"type": "array", "contains": {"const": 1}, "minContains": 2}),
    Containment::Yes;
    "minContains over a wider contains"
)]
#[test_case(
    &json!({"type": "array", "contains": {"const": 1}, "minContains": 2}),
    &json!({"type": "array", "contains": {"type": "integer"}, "minContains": 2}),
    Containment::No;
    "minContains over a narrower contains"
)]
#[test_case(
    &json!({
        "items": {"$ref": "#/$defs/sable"},
        "$defs": {
            "kestrel": {"properties": {"amber": {"$ref": "#/$defs/lagoon"}}},
            "lagoon": {"properties": {}},
            "maple": {"required": ["flint", "ember", "jade", "amber"]},
            "cliff": {"required": ["anchor", "amber"]},
            "cabin": {"properties": {"valley": {"type": "string"}}},
            "beacon": {"required": ["chalk", "valley"]},
            "basin": {"required": ["inlet", "glade"]},
            "arrow": {"properties": {"dune": {"type": "string"}}},
            "olive": {"required": ["hazel", "tundra"]},
            "pebble": {"required": ["nectar", "fern", "yarrow"]},
            "raven": {"properties": {"amber": {"properties": {"amber": {"$ref": "#/$defs/kestrel"}}}}},
            "sable": {"anyOf": [{"$ref": "#/$defs/cliff"}, {"$ref": "#/$defs/basin"}, {"$ref": "#/$defs/olive"}, {"$ref": "#/$defs/raven"}, {"$ref": "#/$defs/pebble"}, {"$ref": "#/$defs/arrow"}, {"$ref": "#/$defs/maple"}, {"$ref": "#/$defs/cabin"}, {"$ref": "#/$defs/beacon"}]}
        }
    }),
    &json!({
        "items": {"$ref": "#/$defs/sable"},
        "$defs": {
            "kestrel": {"properties": {"amber": {"$ref": "#/$defs/lagoon"}}},
            "lagoon": {"properties": {"note": {"type": "string"}}},
            "maple": {"required": ["flint", "ember", "jade", "amber"]},
            "cliff": {"required": ["anchor", "amber"]},
            "cabin": {"properties": {"valley": {"type": "string"}}},
            "beacon": {"required": ["chalk", "valley"]},
            "basin": {"required": ["inlet", "glade"]},
            "arrow": {"properties": {"dune": {"type": "string"}}},
            "olive": {"required": ["hazel", "tundra"]},
            "pebble": {"required": ["nectar", "fern", "yarrow"]},
            "raven": {"properties": {"amber": {"properties": {"amber": {"$ref": "#/$defs/kestrel"}}}}},
            "sable": {"anyOf": [{"$ref": "#/$defs/cliff"}, {"$ref": "#/$defs/basin"}, {"$ref": "#/$defs/olive"}, {"$ref": "#/$defs/raven"}, {"$ref": "#/$defs/pebble"}, {"$ref": "#/$defs/arrow"}, {"$ref": "#/$defs/maple"}, {"$ref": "#/$defs/cabin"}, {"$ref": "#/$defs/beacon"}]}
        }
    }),
    Containment::Yes;
    "an optional property added behind two pointers in one branch of a union of pointers"
)]
#[test_case(
    &json!({
        "items": {"$ref": "#/$defs/nectar"},
        "$defs": {
            "ridge": {"required": ["willow"], "properties": {"willow": {"enum": ["anchor"]}, "apple": {"required": ["eagle"]}}},
            "raven": {"type": "object", "required": ["willow"], "properties": {"willow": {"enum": ["amber"]}, "apple": {"required": ["garnet"]}}},
            "jade": {"type": "object", "required": ["willow"], "properties": {"willow": {"enum": ["cabin"]}, "apple": {"required": ["amber", "dune"]}}},
            "meadow": {"type": "object", "required": ["willow"], "properties": {"willow": {"enum": ["basin"]}, "apple": {"properties": {"glade": {"type": "object"}}}}},
            "nectar": {"oneOf": [{"allOf": [{"$ref": "#/$defs/tundra"}, {"$ref": "#/$defs/juniper"}]}, {"allOf": [{"$ref": "#/$defs/inlet"}, {"$ref": "#/$defs/juniper"}]}, {"$ref": "#/$defs/umber"}, {"$ref": "#/$defs/jade"}, {"$ref": "#/$defs/hazel"}, {"allOf": [{"$ref": "#/$defs/raven"}, {"$ref": "#/$defs/juniper"}]}, {"allOf": [{"$ref": "#/$defs/ridge"}, {"$ref": "#/$defs/juniper"}]}, {"$ref": "#/$defs/meadow"}, {"$ref": "#/$defs/pebble"}, {"allOf": [{"$ref": "#/$defs/lantern"}, {"$ref": "#/$defs/juniper"}]}, {"$ref": "#/$defs/olive"}, {"$ref": "#/$defs/lagoon"}]},
            "olive": {"type": "object", "required": ["willow"], "properties": {"willow": {"enum": [0]}, "apple": {"required": ["fern"]}}},
            "pebble": {"type": "object", "required": ["willow"], "properties": {"willow": {"enum": ["apple"]}, "apple": {"required": ["fable"]}}},
            "lantern": {"type": "object", "required": ["willow"], "properties": {"willow": {"enum": ["badge"]}, "apple": {"properties": {"amber": {"minimum": 0}}, "required": ["badge"]}}},
            "lagoon": {"type": "object", "properties": {"willow": {"enum": []}}},
            "inlet": {"type": "object", "required": ["willow"], "properties": {"willow": {"enum": ["birch"]}, "apple": {"properties": {"anchor": {"maximum": 0}, "cabin": {"maximum": 0}, "chalk": {"maximum": 0}, "amber": {"maximum": 0}, "apple": {"maximum": 0}}, "required": ["anchor", "cabin", "chalk", "apple", "amber"]}}},
            "umber": {"type": "object", "required": ["willow"], "properties": {"willow": {"enum": ["garnet"]}, "apple": {"required": ["cliff", "amber"]}}},
            "juniper": {"properties": {"amber": {"type": "object"}}},
            "tundra": {"type": "object", "required": ["willow"], "properties": {"willow": {"enum": ["chalk"]}, "apple": {"properties": {"yarrow": {"type": "object"}}}}},
            "hazel": {"type": "object", "required": ["willow"], "properties": {"willow": {"enum": ["eagle"]}, "amber": {"required": ["amber"]}}}
        }
    }),
    &json!({
        "items": {"$ref": "#/$defs/nectar"},
        "$defs": {
            "ridge": {"required": ["willow"], "properties": {"willow": {"enum": ["anchor"]}, "apple": {"required": ["eagle"]}, "note": {"type": "string"}}},
            "raven": {"type": "object", "required": ["willow"], "properties": {"willow": {"enum": ["amber"]}, "apple": {"required": ["garnet"]}}},
            "jade": {"type": "object", "required": ["willow"], "properties": {"willow": {"enum": ["cabin"]}, "apple": {"required": ["amber", "dune"]}}},
            "meadow": {"type": "object", "required": ["willow"], "properties": {"willow": {"enum": ["basin"]}, "apple": {"properties": {"glade": {"type": "object"}}}}},
            "nectar": {"oneOf": [{"allOf": [{"$ref": "#/$defs/tundra"}, {"$ref": "#/$defs/juniper"}]}, {"allOf": [{"$ref": "#/$defs/inlet"}, {"$ref": "#/$defs/juniper"}]}, {"$ref": "#/$defs/umber"}, {"$ref": "#/$defs/jade"}, {"$ref": "#/$defs/hazel"}, {"allOf": [{"$ref": "#/$defs/raven"}, {"$ref": "#/$defs/juniper"}]}, {"allOf": [{"$ref": "#/$defs/ridge"}, {"$ref": "#/$defs/juniper"}]}, {"$ref": "#/$defs/meadow"}, {"$ref": "#/$defs/pebble"}, {"allOf": [{"$ref": "#/$defs/lantern"}, {"$ref": "#/$defs/juniper"}]}, {"$ref": "#/$defs/olive"}, {"$ref": "#/$defs/lagoon"}]},
            "olive": {"type": "object", "required": ["willow"], "properties": {"willow": {"enum": [0]}, "apple": {"required": ["fern"]}}},
            "pebble": {"type": "object", "required": ["willow"], "properties": {"willow": {"enum": ["apple"]}, "apple": {"required": ["fable"]}}},
            "lantern": {"type": "object", "required": ["willow"], "properties": {"willow": {"enum": ["badge"]}, "apple": {"properties": {"amber": {"minimum": 0}}, "required": ["badge"]}}},
            "lagoon": {"type": "object", "properties": {"willow": {"enum": []}}},
            "inlet": {"type": "object", "required": ["willow"], "properties": {"willow": {"enum": ["birch"]}, "apple": {"properties": {"anchor": {"maximum": 0}, "cabin": {"maximum": 0}, "chalk": {"maximum": 0}, "amber": {"maximum": 0}, "apple": {"maximum": 0}}, "required": ["anchor", "cabin", "chalk", "apple", "amber"]}}},
            "umber": {"type": "object", "required": ["willow"], "properties": {"willow": {"enum": ["garnet"]}, "apple": {"required": ["cliff", "amber"]}}},
            "juniper": {"properties": {"amber": {"type": "object"}}},
            "tundra": {"type": "object", "required": ["willow"], "properties": {"willow": {"enum": ["chalk"]}, "apple": {"properties": {"yarrow": {"type": "object"}}}}},
            "hazel": {"type": "object", "required": ["willow"], "properties": {"willow": {"enum": ["eagle"]}, "amber": {"required": ["amber"]}}}
        }
    }),
    Containment::Yes;
    "an optional property added to one branch of a oneOf whose branches require distinct values"
)]
#[test_case(
    &union_of_two_records(&json!({"properties": {"size": {"type": "number"}}, "required": ["size"]})),
    &union_of_two_records(&json!({"properties": {"size": {"type": "integer"}}})),
    Containment::No;
    "a property narrowed in a branch of a union of pointers that leaves it optional"
)]
#[test_case(
    &union_of_two_records(&json!({"properties": {"size": {"type": "number"}}, "additionalProperties": false})),
    &union_of_two_records(&json!({"properties": {"size": {"type": "integer"}}})),
    Containment::No;
    "a property narrowed in a branch of a union of pointers that opens to other keys"
)]
#[test_case(
    &union_of_two_records(&json!({"properties": {"sizes": {"type": "array", "items": {"type": "number"}, "maxItems": 1}}})),
    &union_of_two_records(&json!({"properties": {"sizes": {"type": "array", "items": {"type": "integer"}}}})),
    Containment::No;
    "elements narrowed in a branch of a union of pointers that takes more of them"
)]
#[test_case(
    &union_of_two_records(&json!({"properties": {"size": {"type": "number"}}, "minProperties": 3})),
    &union_of_two_records(&json!({"properties": {"size": {"type": "integer"}}})),
    Containment::No;
    "a property narrowed in a branch of a union of pointers that takes fewer keys"
)]
#[test_case(
    &union_of_two_records(&json!({"properties": {"size": {"type": "number"}}, "patternProperties": {"^x-": {"type": "string"}}})),
    &union_of_two_records(&json!({"properties": {"size": {"type": "integer"}}})),
    Containment::No;
    "a property narrowed in a branch of a union of pointers that leaves keys of a pattern open"
)]
#[test_case(
    &union_of_two_records(&json!({"properties": {"size": {"type": "number"}}, "unevaluatedProperties": false})),
    &union_of_two_records(&json!({"properties": {"size": {"type": "integer"}}})),
    Containment::No;
    "a property narrowed in a branch of a union of pointers that accepts unevaluated keys"
)]
#[test_case(
    &union_of_two_records(&json!({"properties": {"sizes": {"type": "array", "items": {"type": "number"}, "unevaluatedItems": false, "prefixItems": [{"const": 1}]}}})),
    &union_of_two_records(&json!({"properties": {"sizes": {"type": "array", "items": {"type": "integer"}, "prefixItems": [true]}}})),
    Containment::No;
    "elements narrowed in a branch of a union of pointers that opens the first element"
)]
#[test_case(
    &json!({"type": "array", "prefixItems": [{}], "items": {"type": "string"}}),
    &json!({"type": "array", "maxItems": 1, "items": {"type": "integer"}}),
    Containment::Unknown(UnknownContainmentReason::DifferenceNotExpressible);
    "elements past an open first element narrowed for arrays of at most one element"
)]
#[test_case(
    &union_of_two_records(&json!({"properties": {"size": {"type": "integer"}, "unit": {"type": "string"}}})),
    &union_of_two_records(&json!({"properties": {"size": {"type": "number"}, "unit": {"const": "kg"}}})),
    Containment::No;
    "one property narrowed and one widened from integer to number in a branch of a union of pointers"
)]
#[test_case(
    &union_of_two_records(&json!({"properties": {"size": {"type": "number"}}, "required": ["size"]})),
    &union_of_two_records(&json!({"properties": {"size": {"type": "integer"}}, "required": ["size", "unit"]})),
    Containment::Yes;
    "a property narrowed in a branch of a union of pointers that requires one more key"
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
    &records_with_one_of_details(&json!({"type": "object", "properties": {"origin": {"type": "object", "properties": {}}}})),
    &records_with_one_of_details(&json!({"type": "object", "properties": {"origin": {"type": "object", "properties": {"note": {"type": "string"}}}}})),
    Containment::No;
    "a property narrowed in a branch of a oneOf beside a branch that still accepts what it stops accepting"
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
    Containment::Unknown(UnknownContainmentReason::CounterexampleNotFound);
    "a branch narrowed inside a oneOf beside branches that reject what it stops accepting whatever keys are added"
)]
#[test_case(
    &details_with_two_choices(&json!({"properties": {"rank": {"properties": {"meta": {"type": "array"}}}}}), &json!({})),
    &details_with_two_choices(&json!({"properties": {"rank": {"properties": {"meta": {"type": "array"}, "note": {"type": "string"}}}}}), &json!({})),
    Containment::No;
    "a property narrowed inside a branch of a oneOf beside branches that accept what it stops accepting once their required keys are added"
)]
#[test_case(
    &json!({"items": {"$ref": "#/$defs/record"}, "$defs": {
        "record": {"properties": {"detail": {"oneOf": [{"$ref": "#/$defs/removal"}, {"type": "string"}, {"type": "integer"}]}}},
        "removal": {"type": "object", "properties": {}}
    }}),
    &json!({"items": {"$ref": "#/$defs/record"}, "$defs": {
        "record": {"properties": {"detail": {"oneOf": [{"$ref": "#/$defs/removal"}, {"type": "string"}, {"type": "integer"}]}}},
        "removal": {"type": "object", "properties": {"note": {"type": "string"}}}
    }}),
    Containment::Yes;
    "a branch narrowed inside a oneOf whose other branches accept nothing it stops accepting"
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
    &json!({"type": "object"}),
    &json!({"type": "object", "propertyNames": {"pattern": "^[a-z]+$"}}),
    Containment::Yes;
    "every key name against names restricted by a pattern"
)]
#[test_case(
    &json!({"type": "object", "propertyNames": {"maxLength": 3}}),
    &json!({"type": "object"}),
    Containment::No;
    "key names restricted by maxLength"
)]
#[test_case(
    &json!({"type": "object", "propertyNames": {"minLength": 2}}),
    &json!({"type": "object"}),
    Containment::No;
    "key names restricted by minLength"
)]
#[test_case(
    &json!({"type": "object", "propertyNames": {"enum": ["a", "b"]}}),
    &json!({"type": "object"}),
    Containment::No;
    "key names restricted by enum"
)]
#[test_case(
    &json!({"type": "object", "propertyNames": {"const": "a"}}),
    &json!({"type": "object"}),
    Containment::No;
    "key names restricted by const"
)]
#[test_case(
    &json!({"$schema": "http://json-schema.org/draft-07/schema#", "type": "object", "propertyNames": {"format": "hostname"}}),
    &json!({"$schema": "http://json-schema.org/draft-07/schema#", "type": "object"}),
    Containment::No;
    "key names restricted by a format"
)]
#[test_case(
    &json!({"type": "object", "propertyNames": {"pattern": "^[a-z]+$", "maxLength": 3}}),
    &json!({"type": "object", "propertyNames": {"pattern": "^[a-z]+$"}}),
    Containment::No;
    "key names restricted by a pattern further restricted by maxLength"
)]
#[test_case(
    &json!({"type": "object", "properties": {"tags": {"type": "object", "propertyNames": {"pattern": "^[a-z]+$"}}}}),
    &json!({"type": "object", "properties": {"tags": {"type": "object"}}}),
    Containment::No;
    "key names restricted by a pattern under a property"
)]
#[test_case(
    &json!({"type": "object", "properties": {"a": {"type": "integer"}}, "required": ["a"], "propertyNames": {"pattern": "^[a-z]+$"}}),
    &json!({"type": "object", "properties": {"a": {"type": "integer"}}, "required": ["a"]}),
    Containment::No;
    "key names restricted by a pattern beside a required key"
)]
#[test_case(
    &json!({"type": "object", "propertyNames": {"pattern": "^[a-z]"}}),
    &json!({"type": "object", "propertyNames": {"pattern": "^[a-z].*"}}),
    Containment::Yes;
    "key names restricted by two patterns accepting the same names"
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
        "after": {"type": "object", "properties": {"next": {"$ref": "#/$defs/back"}, "size": {"type": "number"}}},
        "loose": {"type": "object", "properties": {"next": {"$ref": "#/$defs/loose"}, "size": {"type": "number"}}},
        "strict": {"type": "object", "properties": {"next": {"$ref": "#/$defs/back"}, "size": {"type": "integer"}}},
        "back": {"type": "object", "properties": {"next": {"$ref": "#/$defs/strict"}, "size": {"type": "number"}}}
    }}),
    &json!({"$ref": "#/$defs/loose", "$defs": {
        "loose": {"type": "object", "properties": {"next": {"$ref": "#/$defs/loose"}, "size": {"type": "number"}}}
    }}),
    Containment::No;
    "a recursive target that covers its counterpart only while a narrower target it reaches is assumed to"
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
    Containment::No;
    "a recursive target that covers its counterpart only while a narrower target two pointers up is assumed to"
)]
#[test_case(
    &json!({"type": "array", "prefixItems": [{"type": "string", "maxLength": 3}], "items": {"type": "string"}}),
    &json!({"type": "array", "items": {"type": "string"}}),
    Containment::No;
    "a first position narrowed by prefixItems beside items"
)]
#[test_case(
    &json!({"type": "array", "items": {"type": "string"}}),
    &json!({"type": "array", "prefixItems": [{"type": "string", "maxLength": 3}], "items": {"type": "string"}}),
    Containment::Yes;
    "items alone against a prefixItems entry narrower than items"
)]
#[test_case(
    &json!({"type": "array", "prefixItems": [{"type": "string", "maxLength": 1}], "items": {"type": "integer"}}),
    &json!({"type": "array", "prefixItems": [{"type": "string"}], "items": {"type": "integer"}}),
    Containment::No;
    "a prefixItems entry narrowed beside items"
)]
#[test_case(
    &json!({"type": "array", "prefixItems": [{"type": "string"}, {"type": "string", "maxLength": 1}], "items": {"type": "integer"}}),
    &json!({"type": "array", "prefixItems": [{"type": "string"}, {"type": "string"}], "items": {"type": "integer"}}),
    Containment::No;
    "a second prefixItems entry narrowed beside items"
)]
#[test_case(
    &json!({"type": "array", "prefixItems": [{"type": "string"}, {"type": "string", "maxLength": 1}], "items": {"type": "string"}}),
    &json!({"type": "array", "items": {"type": "string"}}),
    Containment::No;
    "a second position narrowed by prefixItems beside items"
)]
#[test_case(
    &json!({"type": "object", "properties": {"tags": {"type": "array", "prefixItems": [{"type": "string", "maxLength": 3}], "items": {"type": "string"}}}}),
    &json!({"type": "object", "properties": {"tags": {"type": "array", "items": {"type": "string"}}}}),
    Containment::No;
    "a first position narrowed by prefixItems beside items under a property"
)]
#[test_case(
    &json!({"type": "array", "prefixItems": [{"type": "string", "maxLength": 3}], "items": {"type": "string"}}),
    &json!({"type": "array", "items": {"type": "string", "maxLength": 2}}),
    Containment::Yes;
    "a prefixItems entry wider than the items it is compared with"
)]
#[test_case(
    &json!({"type": "array", "prefixItems": [{"type": "string", "pattern": "^a"}], "items": {"type": "string"}}),
    &json!({"type": "array", "items": {"type": "string", "pattern": "^ab"}}),
    Containment::Yes;
    "a prefixItems entry with a pattern wider than the items it is compared with"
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
    &json!({"type": "string", "pattern": "^[a-z]+$"}),
    &json!({"type": "string", "pattern": "^[a-c]+$"}),
    Containment::Yes;
    "a pattern with a wider class"
)]
#[test_case(
    &json!({"type": "string", "pattern": "^[a-c]+$"}),
    &json!({"type": "string", "pattern": "^[a-z]+$"}),
    Containment::No;
    "a pattern with a narrower class"
)]
#[test_case(
    &json!({"type": "string", "pattern": "^(?:foo|bar)$"}),
    &json!({"type": "string", "pattern": "^[a-z]{3}$"}),
    Containment::No;
    "a pattern of alternatives narrower than a class"
)]
#[test_case(
    &json!({"type": "string", "pattern": "^[0-9]+$"}),
    &json!({"type": "string", "pattern": "^[0-9]{2,4}$"}),
    Containment::Yes;
    "a pattern with an unbounded repetition"
)]
#[test_case(
    &json!({"type": "object", "properties": {"inner": {"type": "object", "required": ["k"], "properties": {"k": {"type": "string", "pattern": "^(\\d+(?:\\.\\d+)?)(ms|s|m)?$"}}}}}),
    &json!({"type": "object", "properties": {"inner": {"type": "object", "required": ["k"], "properties": {"k": {"type": "string", "pattern": "^(\\d+)(s|m)$"}}}}}),
    Containment::Yes;
    "a pattern under a required key of a property"
)]
#[test_case(
    &json!({"properties": {"a": {"$ref": "#/$defs/keyed"}, "b": {"type": "string", "pattern": "^(\\d+(?:\\.\\d+)?)(ms|s|m)?$"}}, "$defs": {"keyed": {"type": "object", "required": ["z"]}}}),
    &json!({"properties": {"a": {"type": "object", "required": ["z"]}, "b": {"type": "string", "pattern": "^(\\d+)(s|m)$"}}}),
    Containment::Yes;
    "a pattern beside a property one side refers to"
)]
#[test_case(
    &json!({"allOf": [{"$ref": "#/$defs/node"}, {"type": "object", "properties": {"p": {"type": "string", "pattern": "^(\\d+(?:\\.\\d+)?)(ms|s|m)?$"}}}], "$defs": {"node": {"type": "object", "properties": {"next": {"$ref": "#/$defs/node"}}}}}),
    &json!({"allOf": [{"$ref": "#/$defs/node"}, {"type": "object", "properties": {"p": {"type": "string", "pattern": "^(\\d+)(s|m)$"}}}], "$defs": {"node": {"type": "object", "properties": {"next": {"$ref": "#/$defs/node"}}}}}),
    Containment::Yes;
    "a pattern beside a recursive reference"
)]
#[test_case(
    &json!({"anyOf": [{"allOf": [{"$ref": "#/$defs/node"}, {"required": ["k"]}]}, {"type": "array", "items": {"type": "string", "pattern": "^(\\d+(?:\\.\\d+)?)(ms|s|m)?$"}}], "$defs": {"node": {"type": "object", "properties": {"next": {"$ref": "#/$defs/node"}}}}}),
    &json!({"anyOf": [{"allOf": [{"$ref": "#/$defs/node"}, {"required": ["k"]}]}, {"type": "array", "items": {"type": "string", "pattern": "^(\\d+)(s|m)$"}}], "$defs": {"node": {"type": "object", "properties": {"next": {"$ref": "#/$defs/node"}}}}}),
    Containment::Yes;
    "a pattern in a union beside a recursive reference with a required key"
)]
#[test_case(
    &json!({"anyOf": [{"allOf": [{"$ref": "#/$defs/node"}, {"$ref": "#/$defs/other"}]}, {"type": "array", "items": {"type": "string", "pattern": "^(\\d+(?:\\.\\d+)?)(ms|s|m)?$"}}], "$defs": {"node": {"type": "object", "properties": {"next": {"$ref": "#/$defs/node"}}}, "other": {"type": "object", "properties": {"back": {"$ref": "#/$defs/other"}}}}}),
    &json!({"anyOf": [{"allOf": [{"$ref": "#/$defs/node"}, {"$ref": "#/$defs/other"}]}, {"type": "array", "items": {"type": "string", "pattern": "^(\\d+)(s|m)$"}}], "$defs": {"node": {"type": "object", "properties": {"next": {"$ref": "#/$defs/node"}}}, "other": {"type": "object", "properties": {"back": {"$ref": "#/$defs/other"}}}}}),
    Containment::Yes;
    "a pattern in a union beside two recursive references"
)]
#[test_case(
    &json!({"allOf": [{"$ref": "#/$defs/node"}, {"type": "object", "required": ["p"]}], "$defs": {"node": {"type": "object", "properties": {"next": {"$ref": "#/$defs/node"}, "leaf": {"type": "string", "pattern": "^(\\d+(?:\\.\\d+)?)(ms|s|m)?$"}}}}}),
    &json!({"allOf": [{"$ref": "#/$defs/node"}, {"type": "object", "required": ["p"]}], "$defs": {"node": {"type": "object", "properties": {"next": {"$ref": "#/$defs/node"}, "leaf": {"type": "string", "pattern": "^(\\d+)(s|m)$"}}}}}),
    Containment::Yes;
    "a pattern inside a recursive reference"
)]
// Definitions merge in the order of their names, and only this order runs out of intersections before
// the two `enum`s are compared.
#[test_case(
    &json!({
        "$schema": "http://json-schema.org/draft-04/schema#",
        "$ref": "#/definitions/G",
        "definitions": {
            "A": {"type": "string"},
            "Any": {},
            "B": {"properties": {"a": {"$ref": "#/definitions/A"}}},
            "C": {"anyOf": [{"$ref": "#/definitions/F"}, {"maxProperties": 1}], "not": {"$ref": "#/definitions/F"}},
            "D": {"anyOf": [{"$ref": "#/definitions/F"}, {"$ref": "#/definitions/E"}], "properties": {"b": {"$ref": "#/definitions/B"}}},
            "E": {"allOf": [{"$ref": "#/definitions/B"}, {"required": ["a"]}], "not": {"$ref": "#/definitions/C"}},
            "F": {"properties": {"a": {"maxProperties": 0}, "b": {"type": "integer", "enum": [1, 2, 4]}}, "additionalProperties": {"$ref": "#/definitions/Any"}, "not": {"$ref": "#/definitions/A"}},
            "G": {"anyOf": [{"$ref": "#/definitions/D"}, {"$ref": "#/definitions/E"}], "not": {"$ref": "#/definitions/D"}}
        }
    }),
    &json!({"$schema": "http://json-schema.org/draft-04/schema#", "maxProperties": 0}),
    Containment::No;
    "integer enums of draft 4 under nested negations"
)]
// Only the second side accepts `{"a": 1}`.
#[test_case(
    &json!({"not": {}}),
    &json!({
        "$ref": "#/$defs/First",
        "$defs": {
            "First": {"not": {"$ref": "#/$defs/Second"}, "properties": {"a": {"$ref": "#/$defs/Second"}}, "propertyNames": {"$ref": "#/$defs/Any"}},
            "Second": {"not": {"$ref": "#/$defs/Third"}, "properties": {"a": {"$ref": "#/$defs/Third"}}},
            "Third": {"anyOf": [{"$ref": "#/$defs/Fourth"}], "properties": {"a": {"$ref": "#/$defs/Fourth"}}},
            "Fourth": {"not": {"$ref": "#/$defs/Fifth"}, "propertyNames": {"$ref": "#/$defs/Fourth"}},
            "Fifth": {"propertyNames": {"$ref": "#"}},
            "Any": {}
        }
    }),
    Containment::No;
    "property names constrained by the document root under nested negations"
)]
#[test_case(
    &json!({"not": {}}),
    &beside_nested_negations(&json!({"allOf": [{"$ref": "#/$defs/Limited"}, {"enum": [0]}]}), &json!({"const": ""})),
    Containment::Yes;
    "a reference to a constant beside another constant"
)]
#[test_case(
    &one_of_overlapping_objects(),
    &json!({"const": null}),
    Containment::Yes;
    "a constant one branch of a oneOf accepts"
)]
#[test_case(
    &one_of_overlapping_objects(),
    &json!({"enum": [null, "a", {"a": 1, "f": 1}]}),
    Containment::Yes;
    "values one branch of a oneOf accepts each"
)]
#[test_case(
    &one_of_overlapping_objects(),
    &json!({"enum": [null, {}]}),
    Containment::No;
    "a value several branches of a oneOf accept beside one a single branch accepts"
)]
#[test_case(
    &json!({"properties": {"k": one_of_overlapping_objects()}}),
    &json!({"const": {"k": null}}),
    Containment::Yes;
    "a property one branch of a oneOf accepts"
)]
#[test_case(
    &json!({"items": one_of_overlapping_objects()}),
    &json!({"const": [null]}),
    Containment::Yes;
    "an element one branch of a oneOf accepts"
)]
#[test_case(
    &json!({"contains": one_of_overlapping_objects()}),
    &json!({"const": [{}, null]}),
    Containment::Yes;
    "an element under contains one branch of a oneOf accepts"
)]
#[test_case(
    &json!({"contains": one_of_overlapping_objects(), "minContains": 0, "maxContains": 1}),
    &json!({"const": [null, null]}),
    Containment::No;
    "more elements than maxContains one branch of a oneOf accepts"
)]
#[test_case(
    &json!({"type": "object", "not": {"additionalProperties": one_of_overlapping_objects()}}),
    &json!({"const": {"k": {}}}),
    Containment::Yes;
    "an undeclared property several branches of a oneOf accept under a negation"
)]
#[test_case(
    &json!({"type": "object", "not": {"additionalProperties": one_of_overlapping_objects()}}),
    &json!({"const": {"k": null}}),
    Containment::No;
    "an undeclared property one branch of a oneOf accepts under a negation"
)]
#[test_case(
    &json!({"type": "object", "not": {"patternProperties": {"^k": one_of_overlapping_objects()}}}),
    &json!({"const": {"k": {}}}),
    Containment::Yes;
    "a matched property several branches of a oneOf accept under a negation"
)]
#[test_case(
    &draft4(&one_of_overlapping_objects()),
    &draft4(&json!({"enum": [null]})),
    Containment::Yes;
    "a Draft 4 constant one branch of a oneOf accepts"
)]
#[test_case(
    &json!({"oneOf": [
        {"required": ["phone"]},
        {"anyOf": [
            {"not": {"properties": {
                "age": false,
                "city": {"type": "string"},
                "code": {"type": "string"},
                "email": false,
                "street": false
            }}},
            {"properties": {"fax": false}},
            {"properties": {"name": false}},
            {"properties": {"zip": false}}
        ]}
    ]}),
    &json!({"anyOf": [
        {"type": "object", "properties": {"age": false}},
        {"type": "object", "properties": {"city": false}},
        {"type": "object", "properties": {"code": false}},
        {"type": "object", "properties": {"mail": false}}
    ]}),
    Containment::No;
    "a phone beside objects without one of several keys"
)]
#[test_case(
    &draft4(&json!({"items": one_of_overlapping_objects()})),
    &draft4(&json!({"enum": [[1]]})),
    Containment::Yes;
    "a Draft 4 whole number one branch of a oneOf accepts"
)]
#[test_case(
    &json!({"$defs": {"Node": {"type": "object", "properties": {"next": {"$ref": "#/$defs/Node"}}}}, "$ref": "#/$defs/Node"}),
    &json!({"const": {"next": {}}}),
    Containment::Yes;
    "a constant a recursive target accepts"
)]
#[test_case(
    &json!({"$defs": {"Node": {"type": "object", "properties": {"next": {"$ref": "#/$defs/Node"}}}}, "$ref": "#/$defs/Node"}),
    &json!({"const": {"next": null}}),
    Containment::No;
    "a constant a recursive target rejects"
)]
#[test_case(
    &short_note_or_contact(),
    &contact_with_note_or_code(),
    Containment::No;
    "a contact without a city beside many strings"
)]
#[test_case(
    &address_or_contact_keys(),
    &json!({"type": "object"}),
    Containment::No;
    "an object without keys beside values of other types"
)]
#[test_case(
    &address_or_contact_keys(),
    &json!({}),
    Containment::No;
    "an object without keys beside every value"
)]
#[test_case(
    &json!({"required": ["bio", "phone", "score", "unit"]}),
    &json!({"oneOf": [
        {"minProperties": 1},
        {"properties": {"age": {"type": "integer"}}, "additionalProperties": false},
        {"required": ["age", "city", "code", "name", "street", "title", "url"]},
        {"properties": {
            "age": false,
            "bio": false,
            "city": {"type": "string"},
            "code": {"type": "string"},
            "email": {"type": "string"},
            "fax": {"type": "string"},
            "label": false,
            "mail": false,
            "name": {"type": "string"},
            "note": {"type": "string"},
            "phone": false,
            "score": {"type": "string"},
            "street": {"type": "string"},
            "title": false,
            "unit": {"type": "string"},
            "url": {"type": "string"}
        }}
    ]}),
    Containment::No;
    "objects with four keys beside a negation that takes many intersections"
)]
#[test_case(
    &negations_of_many_objects(),
    &json!({"not": {"required": ["phone"]}}),
    Containment::No;
    "a missing phone beside negations that take many nodes"
)]
#[test_case(
    &json!({"items": address_or_contact_keys()}),
    &json!({"items": {"type": "object"}}),
    Containment::No;
    "an element without keys beside elements of other types"
)]
#[test_case(
    &nested_negations(&json!({"$ref": "#/$defs/Whole"}), &json!({"$ref": "#/$defs/Fifth"}), &json!({"required": ["a"]})),
    &nested_negations(&json!({"$ref": "#/$defs/Fourth"}), &json!({"$ref": "#/$defs/Whole"}), &json!({"maxProperties": 1})),
    Containment::No;
    "property names constrained by references to objects"
)]
fn covers_decides(outer: &Value, inner: &Value, expected: Containment) {
    let outer = canonicalize(outer).expect("canonicalizes");
    let inner = canonicalize(inner).expect("canonicalizes");
    assert_eq!(outer.covers(&inner).expect("compares"), expected);
}

/// Alternatives that negate unions of objects, each forbidding one key.
fn negations_of_many_objects() -> Value {
    let without = |keys: &[&str]| -> Vec<Value> {
        keys.iter()
            .map(|key| json!({"type": "object", "properties": {*key: false}}))
            .collect()
    };
    let mut objects = without(&[
        "age", "bio", "city", "code", "email", "fax", "label", "mail", "name", "note", "phone",
        "score", "street", "title", "zip",
    ]);
    objects.push(json!({
        "type": "object",
        "properties": {"age": {"type": "string"}, "bio": {"multipleOf": 2}}
    }));
    let others = without(&[
        "age", "bio", "label", "note", "phone", "score", "street", "url",
    ]);
    json!({"anyOf": [
        {"properties": {"unit": {"type": "string"}}},
        {"oneOf": [
            {"oneOf": [
                {},
                {"required": ["phone", "score", "url"]},
                {"required": ["age", "bio", "city", "code", "email", "unit"]}
            ]},
            {"not": {"anyOf": objects}}
        ]},
        {"not": {"oneOf": [
            {"oneOf": [
                {"required": ["age", "bio"]},
                {"pattern": "0"},
                {"type": "object", "required": ["phone"], "properties": {"note": false, "score": false}}
            ]},
            {"anyOf": others}
        ]}}
    ]})
}

/// Objects with all address keys or all contact keys, but not both, and values of other types.
fn address_or_contact_keys() -> Value {
    json!({"not": {"oneOf": [
        {"required": ["city", "country", "street", "zip"]},
        {"not": {"type": "object", "required": ["email", "name", "phone"]}}
    ]}})
}

/// An object of at most three keys whose note is text, or a whole contact.
fn short_note_or_contact() -> Value {
    json!({"anyOf": [
        {"properties": {"note": {"type": "string"}}, "maxProperties": 3},
        {"required": ["age", "city", "country", "email", "name", "phone", "street", "title", "zip"]}
    ]})
}

/// Among others, a contact with a note in place of its city, and strings holding every letter of a
/// code.
fn contact_with_note_or_code() -> Value {
    json!({"oneOf": [
        {"required": ["id"]},
        {"oneOf": [
            {"type": "string", "maxLength": 0},
            {},
            {"required": ["age", "country", "email", "name", "note", "phone", "street", "title", "zip"]}
        ]},
        {"allOf": [
            {"pattern": "a"},
            {"pattern": "b"},
            {"pattern": "c"},
            {"pattern": "d"},
            {"pattern": "e"},
            {"pattern": "f"},
            {"pattern": "g"},
            {"pattern": "h"}
        ]}
    ]})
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

// A `oneOf` that canonicalization keeps as written: anything at all, or objects with one of two sets
// of string properties. A value is valid when it is no object or breaks both sets.
fn one_of_overlapping_objects() -> Value {
    json!({"oneOf": [
        {},
        {"type": "object", "properties": {"a": {"type": "string"}, "b": {"type": "string"}, "c": {"type": "string"}, "d": {"type": "string"}, "e": {"type": "string"}}},
        {"type": "object", "properties": {"f": {"type": "string"}, "g": {"type": "string"}, "h": {"type": "string"}, "i": {"type": "string"}, "j": {"type": "string"}}}
    ]})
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
    &json!({"type": "object", "required": ["choice"]}),
    &json!({"type": "object"});
    "a required key the argument may leave out"
)]
#[test_case(
    &json!({"type": "object", "properties": {"size": {"type": "integer"}}}),
    &json!({"type": "object", "properties": {"size": {"type": "string"}}});
    "a property the argument fills with another type"
)]
#[test_case(
    &json!({"type": "object", "properties": {"inner": {"type": "object", "required": ["key"]}}}),
    &json!({"type": "object", "properties": {"inner": {"type": "object"}}});
    "a required key of a property"
)]
#[test_case(
    &json!({"type": "object", "properties": {"inner": {"$ref": "#/$defs/Inner"}}, "$defs": {"Inner": {"type": "object", "properties": {"size": {"type": "integer"}}}}}),
    &json!({"type": "object", "properties": {"inner": {"type": "object", "properties": {"size": {"type": "string"}}}}});
    "a property of a referenced property"
)]
#[test_case(
    &json!({"type": "object", "required": ["b", "c"], "properties": {"c": nested_under_required_properties(json!({"type": "integer"}), 10)}}),
    &json!({"type": "object", "required": ["c"], "properties": {"c": nested_under_required_properties(json!({"type": "integer"}), 10)}});
    "a required key beside deeply nested objects both sides share"
)]
#[test_case(
    &json!({"type": "object", "maxProperties": 3, "required": ["choice"], "properties": {"size": {"type": "integer"}}}),
    &json!({"type": "object", "required": ["choice"], "properties": {"size": {"type": "integer"}, "choice": undecided_choice()}});
    "a size limit beside the same choice"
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
#[test_case(&json!({"version": 1}); "the version the covering side names")]
#[test_case(&json!({"version": 2, "name": 3}); "another version")]
#[test_case(&json!(5); "a value that is no object")]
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

// The property holding the choice is itself undecided, so the refutation rests on one restriction
// of that property.
#[test]
fn covers_refutes_through_one_restriction_of_a_property_holding_an_undecided_choice() {
    let choice: Vec<Value> = (0..12)
        .map(|index| {
            let required = if index % 2 == 0 {
                json!([])
            } else {
                json!(["kind", "number"])
            };
            json!({
                "properties": {
                    "kind": {"enum": [format!("kind-{index}")]},
                    "number": {"maxLength": 5 + index},
                    format!("code-{index}"): {"type": "string"}
                },
                "required": required
            })
        })
        .collect();
    let outer = json!({"type": "object", "properties": {"inner": {
        "type": "object",
        "required": ["holder", "choice"],
        "properties": {"holder": {"type": "string"}, "choice": {"oneOf": choice}}
    }}});
    let inner = json!({"type": "object", "properties": {"inner": {"type": "object", "properties": {"iban": {"type": "string"}}}}});
    let outer = canonicalize(&outer).expect("canonicalizes");
    let inner = canonicalize(&inner).expect("canonicalizes");
    assert_eq!(outer.covers(&inner).expect("compares"), Containment::No);
}

// The argument leaves the key of the choice unrestricted, so a value the choice rejects under that
// key refutes the coverage without the exclusion being worked out.
#[test_case(&json!({"type": "object", "required": ["choice"], "properties": {"size": {"type": "integer"}}}); "the same restrictions")]
#[test_case(&json!({"type": "object", "required": ["choice", "size"], "properties": {"size": {"const": 1}}}); "narrower restrictions")]
fn covers_refutes_through_a_value_an_undecided_choice_rejects(inner: &Value) {
    let outer = json!({"type": "object", "required": ["choice"], "properties": {"size": {"type": "integer"}, "choice": undecided_choice()}});
    let outer = canonicalize(&outer).expect("canonicalizes");
    let inner = canonicalize(inner).expect("canonicalizes");
    assert_eq!(outer.covers(&inner).expect("compares"), Containment::No);
}

#[test]
fn covers_refutes_a_format_dropped_beside_a_property_narrowed_in_a_branch_of_a_union() {
    let read = |record: &Value| {
        options()
            .should_validate_formats(true)
            .canonicalize(&union_of_two_records(record))
            .expect("canonicalizes")
    };
    let outer = read(
        &json!({"properties": {"sent": {"type": "string", "format": "ipv4"}, "unit": {"type": "string"}}}),
    );
    let inner = read(&json!({"properties": {"sent": {"type": "string"}, "unit": {"const": "kg"}}}));
    assert_eq!(outer.covers(&inner).expect("compares"), Containment::No);
}

// `snowflake` has no checker, so a value holding a string under `id` proves nothing either way
// unless such formats are ignored.
#[test_case(&[], false, Containment::No; "a refuting value that leaves the key out")]
#[test_case(&["id"], false, Containment::Unknown(UnknownContainmentReason::CounterexampleNotFound); "every refuting value holds the key")]
#[test_case(&["id"], true, Containment::No; "every refuting value holds the key and unknown formats are ignored")]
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

// `snowflake` has no checker, and only the pointer to the document root says a value holds it. The
// root rejects some values of the other keys whatever a checker says.
#[test_case(false, Containment::Unknown(UnknownContainmentReason::DifferenceNotExpressible); "every refuting value holds the format")]
#[test_case(true, Containment::No; "a value of another key refutes")]
fn covers_reads_a_format_without_a_checker_under_the_document_root(
    other_keys: bool,
    expected: Containment,
) {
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
        "properties": {"child": {"type": "object", "required": ["id"], "properties": {"id": {"type": "string"}}, "additionalProperties": other_keys}},
        "additionalProperties": other_keys
    }));
    assert_eq!(outer.covers(&inner).expect("compares"), expected);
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

#[test_case(true; "the wider side asks first")]
#[test_case(false; "the narrower side asks first")]
fn covers_decides_a_recursive_pair_alike_in_either_order(wider_first: bool) {
    let list = |leaf: Value| {
        json!({"$ref": "#/$defs/T", "$defs": {"T": {
            "type": "object",
            "properties": {"next": {"$ref": "#/$defs/T"}, "v": leaf}
        }}})
    };
    let wide = canonicalize(&list(json!({"type": "integer"}))).expect("canonicalizes");
    let narrow =
        canonicalize(&list(json!({"type": "integer", "minimum": 0}))).expect("canonicalizes");
    let results = if wider_first {
        let wide_covers = wide.covers(&narrow).expect("compares");
        (wide_covers, narrow.covers(&wide).expect("compares"))
    } else {
        let narrow_covers = narrow.covers(&wide).expect("compares");
        (wide.covers(&narrow).expect("compares"), narrow_covers)
    };
    assert_eq!(results.0, Containment::Yes);
    // `{"v": -1}` is a value the narrow side refuses.
    assert_ne!(results.1, Containment::Yes);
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

// Comparing two branches of the result asks for the intersection being computed.
#[test_case(CanonicalSchema::intersect, |left, right| left && right; "intersect")]
#[test_case(CanonicalSchema::subtract, |left, right| left && !right; "subtract")]
fn combining_an_object_with_a_recursive_schema_that_leads_back_to_itself(
    combine: fn(
        &CanonicalSchema,
        &CanonicalSchema,
    ) -> Result<CanonicalSchema, CanonicalizationError>,
    expected: fn(bool, bool) -> bool,
) {
    let object = json!({"type": "object"});
    let recursive = json!({
        "anyOf": [{}, {"$ref": "#/$defs/only"}],
        "unevaluatedItems": false,
        "$defs": {
            "base": {"properties": {"next": {"$ref": "#"}}},
            "both": {"allOf": [{"$ref": "#/$defs/base"}, {"$ref": "#/$defs/object"}]},
            "object": {"type": "object", "dependentSchemas": {"next": {"$ref": "#/$defs/base"}}},
            "only": {
                "$ref": "#/$defs/object",
                "not": {"$ref": "#/$defs/both"},
                "unevaluatedItems": false
            }
        }
    });
    let combined = combine(
        &canonicalize(&object).expect("canonicalizes"),
        &canonicalize(&recursive).expect("canonicalizes"),
    )
    .expect("combines")
    .to_json_schema();
    for instance in [
        json!({}),
        json!({"next": {}}),
        json!({"next": []}),
        json!({"next": [1]}),
        json!({"next": {"next": [1]}}),
        json!([]),
        json!([1]),
        json!("text"),
    ] {
        assert_eq!(
            jsonschema::is_valid(&combined, &instance),
            expected(
                jsonschema::is_valid(&object, &instance),
                jsonschema::is_valid(&recursive, &instance)
            ),
            "{instance}"
        );
    }
}

#[test_case(&json!({
    "anyOf": [
        {"type": "array", "contains": {"type": "null"}},
        {"type": "array", "items": {"$ref": "#/$defs/a"}}
    ],
    "$defs": {"a": {"type": "integer"}}
}); "array union of a contains branch and a referencing items branch")]
#[test_case(&json!({
    "anyOf": [
        {"type": "array", "contains": {"type": "null"}},
        {"type": "array", "items": {"type": "integer"}}
    ]
}); "array union of a contains branch and an items branch")]
#[test_case(&json!({
    "anyOf": [
        {"type": "array", "contains": {"type": "string"}},
        {"type": "array", "prefixItems": [{"type": "integer"}]}
    ]
}); "array union of a contains branch and a prefix branch")]
#[test_case(&json!({
    "anyOf": [
        {"type": "array", "contains": {"type": "null"}, "minItems": 2},
        {"type": "array", "items": {"type": "string"}, "maxItems": 3}
    ]
}); "array union of sized contains and items branches")]
#[test_case(&json!({
    "anyOf": [
        {"type": "array", "contains": {"type": "null"}},
        {"type": "array", "contains": {"type": "boolean"}}
    ]
}); "array union of two contains branches")]
#[test_case(&json!({"type": "array", "contains": {"type": "null"}}); "single array leaf with contains")]
#[test_case(&json!({"type": "array", "items": {"$ref": "#/$defs/a"}, "$defs": {"a": {"type": "integer"}}}); "array items behind a reference")]
#[test_case(&json!({"$ref": "#/$defs/a", "$defs": {"a": {"type": "integer", "minimum": 0}}}); "a pointer standing for the whole schema")]
#[test_case(&json!({"type": "array", "prefixItems": [{"type": "integer"}], "items": {"type": "string"}}); "array with a prefix and a tail")]
#[test_case(&json!({
    "anyOf": [
        {"type": "object", "properties": {"a": {"type": "integer"}}, "required": ["a"]},
        {"type": "object", "properties": {"b": {"type": "string"}}, "required": ["b"]}
    ]
}); "object union of two required-key branches")]
#[test_case(&json!({
    "anyOf": [
        {"type": "object", "additionalProperties": {"$ref": "#/$defs/a"}},
        {"type": "object", "required": ["b"]}
    ],
    "$defs": {"a": {"type": "integer"}}
}); "object union of a referencing value branch and a required-key branch")]
#[test_case(&json!({"anyOf": [{"type": "string", "minLength": 2}, {"type": "string", "pattern": "^a"}]}); "string union of a length branch and a pattern branch")]
#[test_case(&json!({"anyOf": [{"type": "string", "format": "date"}, {"type": "string", "maxLength": 4}]}); "string union of a format branch and a length branch")]
#[test_case(&json!({"anyOf": [{"type": "array", "contains": {"type": "null"}}, {"type": "string", "pattern": "^a"}, {"type": "integer", "minimum": 3}]}); "union across three types")]
fn covers_proves_a_schema_covers_itself(schema: &Value) {
    let canonical = canonicalize(schema).expect("canonicalizes");
    assert_eq!(
        canonical.covers(&canonical).expect("compares"),
        Containment::Yes
    );
}

// Two pointers are compared through the bodies they name, so which of them is written as a pointer
// decides nothing.
#[test]
fn covers_reads_distinct_references_through_their_targets() {
    let root = canonicalize(&json!({
        "type": "object",
        "$defs": {"A": {"type": "string"}, "B": {"type": "string"}},
        "properties": {"a": {"$ref": "#/$defs/A"}, "b": {"$ref": "#/$defs/B"}}
    }))
    .expect("canonicalizes");
    let CanonicalView::Object(view) = root.view() else {
        panic!("expected an Object view");
    };
    let left = view.properties.get("a").expect("property a").clone();
    let right = view.properties.get("b").expect("property b").clone();
    assert_eq!(left.covers(&right).expect("compares"), Containment::Yes);
}

// Two documents holding one schema under different URIs name equal targets apart, and which name
// orders first decides nothing.
#[test_case(
    &json!({"S": {"additionalProperties": {"$ref": "#/components/schemas/X"}}, "X": {"type": "string"}}),
    &json!({"S": {"additionalProperties": {"$ref": "#/components/schemas/X"}}, "X": {"type": "string"}}),
    "urn:a", "urn:b";
    "additional properties, covering side orders first"
)]
#[test_case(
    &json!({"S": {"additionalProperties": {"$ref": "#/components/schemas/X"}}, "X": {"type": "string"}}),
    &json!({"S": {"additionalProperties": {"$ref": "#/components/schemas/X"}}, "X": {"type": "string"}}),
    "urn:b", "urn:a";
    "additional properties, covering side orders second"
)]
#[test_case(
    &json!({"S": {"propertyNames": {"$ref": "#/components/schemas/X"}}, "X": {"type": "string"}}),
    &json!({"S": {"propertyNames": {"$ref": "#/components/schemas/X"}}, "X": {"type": "string"}}),
    "urn:a", "urn:b";
    "property names, covering side orders first"
)]
#[test_case(
    &json!({"S": {"propertyNames": {"$ref": "#/components/schemas/X"}}, "X": {"type": "string"}}),
    &json!({"S": {"propertyNames": {"$ref": "#/components/schemas/X"}}, "X": {"type": "string"}}),
    "urn:b", "urn:a";
    "property names, covering side orders second"
)]
#[test_case(
    &json!({
        "S": {"properties": {
            "c": {"additionalProperties": {"$ref": "#/components/schemas/A"}},
            "o": {"$ref": "#/components/schemas/O"}
        }},
        "A": {},
        "O": {"properties": {"w": {"$ref": "#/components/schemas/W"}}},
        "W": {"type": "object"}
    }),
    &json!({
        "S": {"properties": {
            "c": {"additionalProperties": {"$ref": "#/components/schemas/A"}},
            "o": {"$ref": "#/components/schemas/O"}
        }},
        "A": {"type": "object"},
        "O": {"properties": {
            "s": {"$ref": "#/components/schemas/T"},
            "w": {"$ref": "#/components/schemas/W"}
        }},
        "T": {},
        "W": {"type": "object"}
    }),
    "urn:a", "urn:b";
    "equal target below two targets that differ, covering side orders first"
)]
#[test_case(
    &json!({
        "S": {"properties": {
            "c": {"additionalProperties": {"$ref": "#/components/schemas/A"}},
            "o": {"$ref": "#/components/schemas/O"}
        }},
        "A": {},
        "O": {"properties": {"w": {"$ref": "#/components/schemas/W"}}},
        "W": {"type": "object"}
    }),
    &json!({
        "S": {"properties": {
            "c": {"additionalProperties": {"$ref": "#/components/schemas/A"}},
            "o": {"$ref": "#/components/schemas/O"}
        }},
        "A": {"type": "object"},
        "O": {"properties": {
            "s": {"$ref": "#/components/schemas/T"},
            "w": {"$ref": "#/components/schemas/W"}
        }},
        "T": {},
        "W": {"type": "object"}
    }),
    "urn:b", "urn:a";
    "equal target below two targets that differ, covering side orders second"
)]
#[test_case(
    &json!({
        "S": {"additionalProperties": {"$ref": "#/components/schemas/X"}},
        "X": {"type": "object", "properties": {"next": {"$ref": "#/components/schemas/X"}}}
    }),
    &json!({
        "S": {"additionalProperties": {"$ref": "#/components/schemas/X"}},
        "X": {"type": "object", "properties": {"next": {"$ref": "#/components/schemas/X"}}}
    }),
    "urn:a", "urn:b";
    "recursive target, covering side orders first"
)]
#[test_case(
    &json!({
        "S": {"additionalProperties": {"$ref": "#/components/schemas/X"}},
        "X": {"type": "object", "properties": {"next": {"$ref": "#/components/schemas/X"}}}
    }),
    &json!({
        "S": {"additionalProperties": {"$ref": "#/components/schemas/X"}},
        "X": {"type": "object", "properties": {"next": {"$ref": "#/components/schemas/X"}}}
    }),
    "urn:b", "urn:a";
    "recursive target, covering side orders second"
)]
#[test_case(
    &json!({
        "S": {"additionalProperties": {"$ref": "#/components/schemas/X"}},
        "X": {"type": "object", "properties": {"next": {"$ref": "#/components/schemas/Y"}}},
        "Y": {"type": "object", "properties": {"next": {"$ref": "#/components/schemas/X"}}}
    }),
    &json!({
        "S": {"additionalProperties": {"$ref": "#/components/schemas/X"}},
        "X": {"type": "object", "properties": {"next": {"$ref": "#/components/schemas/X"}}}
    }),
    "urn:a", "urn:b";
    "one cycle written in two steps and in one"
)]
#[test_case(
    &json!({
        "S": {"additionalProperties": {"$ref": "#/components/schemas/C"}},
        "C": {"$ref": "#/components/schemas/D"},
        "D": {"type": "string"}
    }),
    &json!({
        "S": {"additionalProperties": {"$ref": "#/components/schemas/D"}},
        "D": {"type": "string"}
    }),
    "urn:a", "urn:b";
    "target through a definition that is one reference, covering side orders first"
)]
#[test_case(
    &json!({
        "S": {"additionalProperties": {"$ref": "#/components/schemas/C"}},
        "C": {"$ref": "#/components/schemas/D"},
        "D": {"type": "string"}
    }),
    &json!({
        "S": {"additionalProperties": {"$ref": "#/components/schemas/D"}},
        "D": {"type": "string"}
    }),
    "urn:b", "urn:a";
    "target through a definition that is one reference, covering side orders second"
)]
#[test_case(
    &json!({
        "S": {"additionalProperties": {"$ref": "#/components/schemas/D"}},
        "D": {"type": "string"}
    }),
    &json!({
        "S": {"additionalProperties": {"$ref": "#/components/schemas/C"}},
        "C": {"$ref": "#/components/schemas/D"},
        "D": {"type": "string"}
    }),
    "urn:a", "urn:b";
    "target through a definition that is one reference on the covered side, covering side orders first"
)]
#[test_case(
    &json!({
        "S": {"additionalProperties": {"$ref": "#/components/schemas/D"}},
        "D": {"type": "string"}
    }),
    &json!({
        "S": {"additionalProperties": {"$ref": "#/components/schemas/C"}},
        "C": {"$ref": "#/components/schemas/D"},
        "D": {"type": "string"}
    }),
    "urn:b", "urn:a";
    "target through a definition that is one reference on the covered side, covering side orders second"
)]
#[test_case(
    &json!({
        "S": {"propertyNames": {"$ref": "#/components/schemas/C"}},
        "C": {"$ref": "#/components/schemas/D"},
        "D": {"type": "string"}
    }),
    &json!({
        "S": {"propertyNames": {"$ref": "#/components/schemas/D"}},
        "D": {"type": "string"}
    }),
    "urn:a", "urn:b";
    "key names through a definition that is one reference, covering side orders first"
)]
#[test_case(
    &json!({
        "S": {"propertyNames": {"$ref": "#/components/schemas/C"}},
        "C": {"$ref": "#/components/schemas/D"},
        "D": {"type": "string"}
    }),
    &json!({
        "S": {"propertyNames": {"$ref": "#/components/schemas/D"}},
        "D": {"type": "string"}
    }),
    "urn:b", "urn:a";
    "key names through a definition that is one reference, covering side orders second"
)]
#[test_case(
    &json!({
        "S": {"propertyNames": {"$ref": "#/components/schemas/D"}},
        "D": {"type": "string"}
    }),
    &json!({
        "S": {"propertyNames": {"$ref": "#/components/schemas/C"}},
        "C": {"$ref": "#/components/schemas/D"},
        "D": {"type": "string"}
    }),
    "urn:a", "urn:b";
    "key names through a definition that is one reference on the covered side, covering side orders first"
)]
#[test_case(
    &json!({
        "S": {"propertyNames": {"$ref": "#/components/schemas/D"}},
        "D": {"type": "string"}
    }),
    &json!({
        "S": {"propertyNames": {"$ref": "#/components/schemas/C"}},
        "C": {"$ref": "#/components/schemas/D"},
        "D": {"type": "string"}
    }),
    "urn:b", "urn:a";
    "key names through a definition that is one reference on the covered side, covering side orders second"
)]
#[test_case(
    &json!({
        "S": {"additionalProperties": {"$ref": "#/components/schemas/D"}},
        "D": {"type": "string"}
    }),
    &json!({
        "S": {"additionalProperties": {"$ref": "#/components/schemas/B"}},
        "B": {"$ref": "#/components/schemas/C"},
        "C": {"$ref": "#/components/schemas/D"},
        "D": {"type": "string"}
    }),
    "urn:a", "urn:b";
    "target through two definitions that are one reference each"
)]
#[test_case(
    &json!({
        "S": {"additionalProperties": {"$ref": "#/components/schemas/A"}},
        "A": {"anyOf": [{"$ref": "#/components/schemas/C"}, {"$ref": "#/components/schemas/D"}]},
        "C": {"$ref": "#/components/schemas/D"},
        "D": {"type": "string"}
    }),
    &json!({
        "S": {"additionalProperties": {"$ref": "#/components/schemas/D"}},
        "D": {"type": "string"}
    }),
    "urn:a", "urn:b";
    "target through a union of two names for it, covering side orders first"
)]
#[test_case(
    &json!({
        "S": {"additionalProperties": {"$ref": "#/components/schemas/A"}},
        "A": {"anyOf": [{"$ref": "#/components/schemas/C"}, {"$ref": "#/components/schemas/D"}]},
        "C": {"$ref": "#/components/schemas/D"},
        "D": {"type": "string"}
    }),
    &json!({
        "S": {"additionalProperties": {"$ref": "#/components/schemas/D"}},
        "D": {"type": "string"}
    }),
    "urn:b", "urn:a";
    "target through a union of two names for it, covering side orders second"
)]
#[test_case(
    &json!({
        "S": {"$ref": "#/components/schemas/T"},
        "T": {"additionalProperties": {"$ref": "#/components/schemas/U"}},
        "U": {"type": "string"}
    }),
    &json!({
        "S": {"$ref": "#/components/schemas/T"},
        "T": {"additionalProperties": {"$ref": "#/components/schemas/U"}},
        "U": {"type": "string"}
    }),
    "urn:a", "urn:b";
    "definition that is one reference ordering before its target"
)]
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
    "urn:b", "urn:a";
    "recursive target through a definition that is one reference, covering side orders second"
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

// Two cycles that unfold differently keep their names, so neither is read as the other.
#[test_case("urn:a", "urn:b"; "narrower side orders first")]
#[test_case("urn:b", "urn:a"; "narrower side orders second")]
fn covers_tells_apart_recursive_targets_that_differ_below(narrow_uri: &str, wide_uri: &str) {
    let narrow = json!({"components": {"schemas": {
        "S": {"additionalProperties": {"$ref": "#/components/schemas/X"}},
        "X": {"type": "object", "properties": {
            "next": {"$ref": "#/components/schemas/X"},
            "leaf": {"type": "string"}
        }}
    }}});
    let wide = json!({"components": {"schemas": {
        "S": {"additionalProperties": {"$ref": "#/components/schemas/X"}},
        "X": {"type": "object", "properties": {
            "next": {"$ref": "#/components/schemas/X"},
            "leaf": {}
        }}
    }}});
    let registry = Registry::new()
        .add(narrow_uri, &narrow)
        .expect("resource URI is valid")
        .add(wide_uri, &wide)
        .expect("resource URI is valid")
        .prepare()
        .expect("registry prepares");
    let canonical = |uri: &str| {
        options()
            .with_registry(&registry)
            .canonicalize(&json!({"$ref": format!("{uri}#/components/schemas/S")}))
            .expect("canonicalizes")
    };
    let (narrow, wide) = (canonical(narrow_uri), canonical(wide_uri));
    assert_eq!(narrow.covers(&wide).expect("compares"), Containment::No);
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
#[test_case(&json!({"additionalProperties": {"$ref": "#/$defs/D"}}), &json!({"type": "string"}); "additional properties of any type")]
#[test_case(&json!({"type": "object", "patternProperties": {"^a": {"$ref": "#/$defs/D"}}}), &json!({"type": "string"}); "pattern properties")]
#[test_case(&json!({"type": "object", "additionalProperties": {"$ref": "#/$defs/D"}}), &json!({"type": "object", "required": ["a"]}); "object target")]
#[test_case(&json!({"type": "object", "additionalProperties": {"$ref": "#/$defs/D"}}), &json!({"enum": ["a", "b"]}); "enum target")]
#[test_case(&json!({"type": "object", "additionalProperties": {"$ref": "#/$defs/D"}}), &json!({"not": {}}); "target accepting nothing")]
#[test_case(&json!({"type": "object", "additionalProperties": {"type": "array", "items": {"type": "object", "additionalProperties": {"$ref": "#/$defs/D"}}}}), &json!({"type": "string"}); "below an array")]
#[test_case(&json!({"type": "object", "additionalProperties": {"anyOf": [{"$ref": "#/$defs/D"}, {"type": "null"}]}}), &json!({"type": "object", "required": ["a"]}); "in a union")]
#[test_case(&json!({"type": "object", "propertyNames": {"$ref": "#/$defs/D"}}), &json!({"type": "string", "maxLength": 5}); "key names")]
#[test_case(&json!({"type": "object", "propertyNames": {"$ref": "#/$defs/D"}}), &json!({"pattern": "^a"}); "key names by a target of any type")]
#[test_case(&json!({"type": "object", "propertyNames": {"$ref": "#/$defs/D"}}), &json!({"enum": ["a", "b"]}); "key names by an enum target")]
#[test_case(&json!({"type": "object", "propertyNames": {"$ref": "#/$defs/D"}}), &json!({"enum": ["a", 1]}); "key names by an enum target with a value no key is")]
#[test_case(&json!({"type": "object", "additionalProperties": {"$ref": "#/$defs/D"}}), &json!({}); "additional properties by a target accepting everything")]
#[test_case(&json!({"type": "object", "patternProperties": {"^a": {"$ref": "#/$defs/D"}}}), &json!({}); "pattern properties by a target accepting everything")]
#[test_case(&json!({"type": "object", "propertyNames": {"$ref": "#/$defs/D"}}), &json!({"type": "string"}); "key names by a target accepting every string")]
#[test_case(&json!({"type": "object", "additionalProperties": {"anyOf": [{"$ref": "#/$defs/D"}, {"type": "integer"}]}}), &json!({"type": "string"}); "in a union with a type that merges with the target")]
#[test_case(&json!({"type": "object", "additionalProperties": {"oneOf": [{"$ref": "#/$defs/D"}, {"type": "integer"}]}}), &json!({"type": "string"}); "in a choice")]
#[test_case(&json!({"not": {"type": "object", "propertyNames": {"$ref": "#/$defs/D"}}}), &json!({"type": "string"}); "negated key names by a target accepting every string")]
#[test_case(&json!({"not": {"type": "object", "additionalProperties": {"$ref": "#/$defs/D"}}}), &json!({}); "negated additional properties by a target accepting everything")]
#[test_case(&json!({"not": {"type": "object", "patternProperties": {"^a": {"$ref": "#/$defs/D"}}}}), &json!({}); "negated pattern properties by a target accepting everything")]
#[test_case(&json!({"type": "object", "additionalProperties": {"type": "array", "items": {"$ref": "#/$defs/D"}}}), &json!({}); "items below an object by a target accepting everything")]
#[test_case(&json!({"type": "object", "additionalProperties": {"type": "array", "contains": {"$ref": "#/$defs/D"}}}), &json!({}); "contains below an object by a target accepting everything")]
#[test_case(&json!({"type": "object", "additionalProperties": {"type": "object", "additionalProperties": {"$ref": "#/$defs/D"}}}), &json!({}); "additional properties below an object by a target accepting everything")]
#[test_case(&json!({"type": "object", "additionalProperties": {"anyOf": [{"$ref": "#/$defs/D"}, {"type": "integer"}]}}), &json!({}); "in a union by a target accepting everything")]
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

// A copy wider than the schema the pointer names keeps the values the pointer rejects.
#[test_case(&json!({"type": "object", "additionalProperties": {"$ref": "#/$defs/D"}}), &json!({"type": "object", "additionalProperties": {"type": "string"}}); "additional properties")]
#[test_case(&json!({"type": "object", "patternProperties": {"^a": {"$ref": "#/$defs/D"}}}), &json!({"type": "object", "patternProperties": {"^a": {"type": "string"}}}); "pattern properties")]
fn subtract_keeps_what_a_narrower_pointer_target_rejects(referenced: &Value, inline: &Value) {
    let mut with_target = referenced.clone();
    with_target["$defs"] = json!({"D": {"type": "string", "maxLength": 5}});
    let referenced = canonicalize(&with_target).expect("canonicalizes");
    let inline = canonicalize(inline).expect("canonicalizes");
    assert_eq!(
        inline
            .subtract(&referenced)
            .expect("subtracts")
            .satisfiability(),
        Satisfiability::Yes
    );
    assert_eq!(
        referenced
            .subtract(&inline)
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

// A target that names another target is read to the end.
#[test]
fn covers_reads_a_pointer_through_the_pointers_its_target_holds() {
    let referenced = canonicalize(&json!({
        "$defs": {
            "D": {"type": "object", "additionalProperties": {"$ref": "#/$defs/E"}},
            "E": {"type": "string"}
        },
        "type": "object",
        "additionalProperties": {"$ref": "#/$defs/D"}
    }))
    .expect("canonicalizes");
    let inline = canonicalize(&json!({
        "type": "object",
        "additionalProperties": {"type": "object", "additionalProperties": {"type": "string"}}
    }))
    .expect("canonicalizes");
    assert_eq!(
        referenced.covers(&inline).expect("compares"),
        Containment::Yes
    );
    assert_eq!(
        inline.covers(&referenced).expect("compares"),
        Containment::Yes
    );
}

// A value one side takes and the other turns down refutes the coverage, whichever side names its
// property schema through a pointer.
#[test_case(
    &json!({
        "$defs": {"D": {"type": "string", "maxLength": 5}},
        "type": "object",
        "additionalProperties": {"$ref": "#/$defs/D"}
    }),
    &json!({"type": "object", "additionalProperties": {"type": "string"}}),
    Containment::No,
    Containment::Yes;
    "additional properties pointer against a wider copy"
)]
#[test_case(
    &json!({
        "$defs": {"D": {"type": "string", "maxLength": 5}},
        "type": "object",
        "patternProperties": {"^a": {"$ref": "#/$defs/D"}}
    }),
    &json!({"type": "object", "patternProperties": {"^a": {"type": "string"}}}),
    Containment::No,
    Containment::Yes;
    "pattern properties pointer against a wider copy"
)]
#[test_case(
    &json!({
        "$defs": {"D": {"$ref": "#/$defs/E"}, "E": {"type": "string", "maxLength": 5}},
        "type": "object",
        "additionalProperties": {"$ref": "#/$defs/D"}
    }),
    &json!({"type": "object", "additionalProperties": {"type": "string"}}),
    Containment::No,
    Containment::Yes;
    "pointer to a pointer against a wider copy"
)]
#[test_case(
    &json!({
        "$defs": {"D": {"type": "string", "maxLength": 5}},
        "type": "object",
        "additionalProperties": {"type": "object", "properties": {"x": {"$ref": "#/$defs/D"}}}
    }),
    &json!({
        "type": "object",
        "additionalProperties": {"type": "object", "properties": {"x": {"type": "string"}}}
    }),
    Containment::No,
    Containment::Yes;
    "pointer one property below against a wider copy"
)]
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
    &json!({
        "$defs": {"D": {"type": "string", "maxLength": 5}},
        "type": "object",
        "additionalProperties": {"anyOf": [{"$ref": "#/$defs/D"}, {"type": "integer"}]}
    }),
    &json!({"type": "object", "additionalProperties": {"type": ["string", "integer"]}}),
    Containment::No,
    Containment::Yes;
    "pointer in a union against a wider copy"
)]
#[test_case(
    &json!({
        "$defs": {"D": {"type": "string", "maxLength": 5}},
        "type": "object",
        "additionalProperties": {"type": "array", "items": {"$ref": "#/$defs/D"}}
    }),
    &json!({"type": "object", "additionalProperties": {"type": "array"}}),
    Containment::No,
    Containment::Yes;
    "pointer under items against a wider copy"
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
        "properties": {"a": {}},
        "required": ["a"],
        "maxProperties": 1,
        "additionalProperties": {"$ref": "#/$defs/D"}
    }),
    &json!({
        "type": "object",
        "properties": {"a": {}},
        "required": ["a"],
        "maxProperties": 1,
        "additionalProperties": {"type": "string"}
    }),
    Containment::Yes,
    Containment::Yes;
    "no room for an undeclared key"
)]
#[test_case(
    &json!({
        "$defs": {"D": {"type": "string", "maxLength": 5}},
        "type": "object",
        "properties": {"a": {}},
        "propertyNames": {"const": "a"},
        "additionalProperties": {"$ref": "#/$defs/D"}
    }),
    &json!({
        "type": "object",
        "properties": {"a": {}},
        "propertyNames": {"const": "a"},
        "additionalProperties": {"type": "string"}
    }),
    Containment::Yes,
    Containment::Yes;
    "no name left for an undeclared key"
)]
#[test_case(
    &json!({
        "$defs": {"D": {"type": "string", "maxLength": 5}},
        "type": "object",
        "additionalProperties": {"$ref": "#/$defs/D"}
    }),
    &json!({"type": "object", "additionalProperties": {"type": "string", "maxLength": 3}}),
    Containment::Yes,
    Containment::No;
    "additional properties pointer against a narrower copy"
)]
#[test_case(
    &json!({
        "$defs": {"D": {"type": "string", "maxLength": 5}},
        "type": "object",
        "propertyNames": {"$ref": "#/$defs/D"}
    }),
    &json!({"type": "object"}),
    Containment::No,
    Containment::Yes;
    "property names pointer against every name"
)]
#[test_case(
    &json!({
        "$defs": {"D": {"type": "string", "maxLength": 5}},
        "type": "object",
        "propertyNames": {"$ref": "#/$defs/D"}
    }),
    &json!({"type": "object", "propertyNames": {"type": "string", "maxLength": 7}}),
    Containment::No,
    Containment::Yes;
    "property names pointer against a wider copy"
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
        "$defs": {"D": {"$ref": "#/$defs/E"}, "E": {"type": "string", "maxLength": 5}},
        "type": "object",
        "propertyNames": {"$ref": "#/$defs/D"}
    }),
    &json!({"type": "object"}),
    Containment::No,
    Containment::Yes;
    "property names pointer to a pointer against every name"
)]
#[test_case(
    &json!({
        "$defs": {"D": {"type": "string", "pattern": "^x"}},
        "type": "object",
        "propertyNames": {"$ref": "#/$defs/D"}
    }),
    &json!({"type": "object"}),
    Containment::No,
    Containment::Yes;
    "property names pointer to a pattern against every name"
)]
#[test_case(
    &json!({
        "$defs": {"D": {"type": "string", "pattern": "^x"}},
        "type": "object",
        "propertyNames": {"$ref": "#/$defs/D"}
    }),
    &json!({"type": "object", "propertyNames": {"type": "string", "pattern": "^x"}}),
    Containment::Yes,
    Containment::Yes;
    "property names pointer to a pattern against a copy"
)]
#[test_case(
    &json!({
        "$defs": {"D": {"type": "string"}},
        "type": "object",
        "propertyNames": {"$ref": "#/$defs/D"}
    }),
    &json!({"type": "object"}),
    Containment::Yes,
    Containment::Yes;
    "property names pointer to every string"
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
#[test_case(
    &json!({
        "$defs": {"D": {"type": "string", "maxLength": 5}},
        "type": "object",
        "propertyNames": {"$ref": "#/$defs/D"}
    }),
    &json!({"type": "object", "maxProperties": 0}),
    Containment::Yes,
    Containment::No;
    "property names pointer against the empty object"
)]
#[test_case(
    &json!({
        "$defs": {"D": {"type": "integer"}},
        "type": "object",
        "required": ["a"],
        "not": {"propertyNames": {"$ref": "#/$defs/D"}}
    }),
    &json!({"type": "object", "required": ["a"], "minProperties": 3}),
    Containment::Yes,
    Containment::No;
    "required key breaking a property names pointer no name satisfies"
)]
#[test_case(&node_reading_its_own_root(&json!({})), &node_reading_its_own_root(&json!({"required": ["span"]})), Containment::Yes, Containment::No; "a required property on a document reading its own root")]
#[test_case(&node_reading_its_own_root(&json!({})), &node_reading_its_own_root(&json!({"minProperties": 1})), Containment::Yes, Containment::No; "a size on a document reading its own root")]
#[test_case(&definition_reading_the_document_root(&json!({})), &definition_reading_the_document_root(&json!({"required": ["span"]})), Containment::Yes, Containment::No; "a required property on a definition reading the document root")]
#[test_case(&definition_reading_the_document_root(&json!({})), &definition_reading_the_document_root(&json!({"minProperties": 1})), Containment::Yes, Containment::No; "a size on a definition reading the document root")]
#[test_case(&nested_under_required_properties(json!({"type": "string"}), 5), &nested_under_required_properties(json!({"type": "string", "maxLength": 5}), 5), Containment::Yes, Containment::No; "a leaf narrowed five objects deep")]
#[test_case(&nested_under_required_properties(json!({"type": "string"}), 6), &nested_under_required_properties(json!({"type": "string", "maxLength": 5}), 6), Containment::Yes, Containment::No; "a leaf narrowed six objects deep")]
#[test_case(&nested_under_required_properties(json!({"type": "string"}), 12), &nested_under_required_properties(json!({"type": "string", "maxLength": 5}), 12), Containment::Yes, Containment::No; "a leaf narrowed twelve objects deep")]
#[test_case(&json!({"properties": {"a": {}}}), &json!({"properties": {"a": {"additionalProperties": {"type": "string"}}}}), Containment::Yes, Containment::No; "values additionalProperties describes under a property")]
#[test_case(&json!({"properties": {"a": {}}}), &json!({"properties": {"a": {"patternProperties": {"^a": {"type": "string"}}}}}), Containment::Yes, Containment::No; "values patternProperties describes under a property")]
#[test_case(&recursive_node(&json!({})), &recursive_node(&json!({"required": ["span"]})), Containment::Yes, Containment::No; "a required property on a recursive definition")]
#[test_case(&recursive_node(&json!({})), &recursive_node(&json!({"minProperties": 1})), Containment::Yes, Containment::No; "a size on a recursive definition")]
#[test_case(&expression_tree("anyOf", &["expr"]), &expression_tree("anyOf", &["expr", "span"]), Containment::Yes, Containment::No; "a required property above a recursive anyOf")]
#[test_case(&expression_tree("oneOf", &["expr"]), &expression_tree("oneOf", &["expr", "span"]), Containment::Yes, Containment::No; "a required property above a recursive oneOf")]
#[test_case(&expression_tree_with_entries("anyOf", &["expr"]), &expression_tree_with_entries("anyOf", &["expr", "span"]), Containment::Yes, Containment::No; "a recursive anyOf whose cycle passes another definition")]
#[test_case(&expression_tree_with_entries("oneOf", &["expr"]), &expression_tree_with_entries("oneOf", &["expr", "span"]), Containment::Yes, Containment::No; "a recursive oneOf whose cycle passes another definition")]
#[test_case(&expression_tree_of_many_kinds(32, &["expr"], &json!({"type": "integer"})), &expression_tree_of_many_kinds(32, &["expr", "span"], &json!({"type": "integer"})), Containment::Yes, Containment::No; "a recursive oneOf between many kinds")]
#[test_case(&choice_between_two_kinds(&json!({}), &json!({})), &choice_between_two_kinds(&json!({"type": "string"}), &json!({})), Containment::Yes, Containment::No; "a value narrowed in the first kind of a required choice")]
#[test_case(&choice_between_two_kinds(&json!({}), &json!({})), &choice_between_two_kinds(&json!({}), &json!({"type": "string"})), Containment::Yes, Containment::No; "a value narrowed in the second kind of a required choice")]
#[test_case(&closed_recursive_tree(&json!({"comment": {"type": "string"}})), &closed_recursive_tree(&json!({})), Containment::Yes, Containment::No; "an optional property added to a closed recursive object")]
#[test_case(&json!({"additionalProperties": false, "properties": {"text": {}}}), &json!({"additionalProperties": false}), Containment::Yes, Containment::No; "an optional property of any value added to a closed object")]
#[test_case(&json!({"properties": {"include": {"type": "array", "items": {"type": "string"}, "maxItems": 150}}}), &json!({"properties": {"include": {"type": "array", "items": {"type": "string"}, "maxItems": 100}}}), Containment::Yes, Containment::No; "a raised limit on a long array")]
#[test_case(&json!({"type": "object", "properties": {"name": {"type": "string"}}, "additionalProperties": {"type": "object", "additionalProperties": false, "properties": {"a": {}, "b": {}}}}), &json!({"type": "object", "properties": {"name": {"type": "string"}}, "additionalProperties": {"type": "object", "additionalProperties": false, "properties": {"b": {}}}}), Containment::Yes, Containment::No; "a property added to a closed object under additionalProperties")]
#[test_case(&json!({"type": "object", "patternProperties": {"^x": {"type": "object", "additionalProperties": false, "properties": {"a": {}, "b": {}}}}}), &json!({"type": "object", "patternProperties": {"^x": {"type": "object", "additionalProperties": false, "properties": {"b": {}}}}}), Containment::Yes, Containment::No; "a property added to a closed object under patternProperties")]
#[test_case(&json!({"type": "object", "additionalProperties": {"type": "string"}}), &json!({"type": "object", "patternProperties": {".*": {"type": "string"}}}), Containment::Yes, Containment::Yes; "a pattern matching every key beside additionalProperties")]
#[test_case(&json!({"type": "object", "additionalProperties": {"type": "string"}}), &json!({"type": "object", "patternProperties": {".*": {"type": "string"}}, "additionalProperties": false}), Containment::Yes, Containment::Yes; "a pattern matching every key in a closed object")]
#[test_case(&json!({"type": "object", "properties": {"a": {"type": "integer"}}, "additionalProperties": {"type": "string"}}), &json!({"type": "object", "properties": {"a": {"type": "integer"}}, "patternProperties": {".*": {"type": "string"}}}), Containment::Yes, Containment::No; "a pattern matching every key over a named property")]
#[test_case(&report_beside_a_wide_definition(&json!({"text": {}})), &report_beside_a_wide_definition(&json!({})), Containment::Yes, Containment::No; "a property added to a closed object beside a wide definition")]
#[test_case(&json!({"additionalProperties": false, "properties": {"a": {}, "b": {}, "c": {}, "d": {}, "e": {}, "f": {}, "g": {}, "h": {}, "i": {}}}), &json!({"additionalProperties": false, "properties": {"a": {}, "b": {}, "c": {}, "d": {}, "e": {}, "f": {}, "g": {}, "h": {}}}), Containment::Yes, Containment::No; "a property added after eight others to a closed object")]
// A value that is no object matches every untyped branch, so the choice turns it away as the typed
// branches do.
#[test_case(&choice_between_tagged_objects(&json!({"oneOf": [{"$ref": "#/$defs/a"}, {"$ref": "#/$defs/b"}]}), true), &choice_between_tagged_objects(&json!({"oneOf": [{"$ref": "#/$defs/a"}, {"$ref": "#/$defs/b"}]}), false), Containment::Yes, Containment::Yes; "typed and untyped targets of a choice between references at the root")]
#[test_case(&choice_between_tagged_objects(&json!({"type": "array", "items": {"oneOf": [{"$ref": "#/$defs/a"}, {"$ref": "#/$defs/b"}]}}), true), &choice_between_tagged_objects(&json!({"type": "array", "items": {"oneOf": [{"$ref": "#/$defs/a"}, {"$ref": "#/$defs/b"}]}}), false), Containment::Yes, Containment::Yes; "typed and untyped targets of a choice between references under items")]
#[test_case(&tree_of_tagged_nodes("anyOf", &["kind"], &["leaf"]), &tree_of_tagged_nodes("anyOf", &["kind", "children"], &["leaf"]), Containment::Yes, Containment::No; "a required property added to an anyOf alternative")]
#[test_case(&tree_of_tagged_nodes("anyOf", &["kind"], &["leaf", "note"]), &tree_of_tagged_nodes("anyOf", &["kind"], &["leaf"]), Containment::Yes, Containment::No; "an anyOf alternative removed")]
#[test_case(&tree_of_tagged_nodes("oneOf", &["kind"], &["leaf"]), &tree_of_tagged_nodes("oneOf", &["kind", "children"], &["leaf"]), Containment::Yes, Containment::No; "a required property added to a oneOf alternative")]
#[test_case(&tree_of_tagged_nodes("oneOf", &["kind"], &["leaf", "note"]), &tree_of_tagged_nodes("oneOf", &["kind"], &["leaf"]), Containment::Yes, Containment::No; "a oneOf alternative removed")]
#[test_case(&one_of_tagged_objects(18, false, false), &one_of_tagged_objects(18, true, false), Containment::Yes, Containment::Yes; "type added to every alternative of a wide oneOf")]
#[test_case(&one_of_tagged_objects(18, false, true), &one_of_tagged_objects(18, true, true), Containment::Yes, Containment::Yes; "type added to every referenced alternative of a wide oneOf")]
#[test_case(&one_of_tagged_objects(19, false, false), &one_of_tagged_objects(18, false, false), Containment::Yes, Containment::No; "an alternative removed from a wide oneOf without type")]
#[test_case(&one_of_references_to_form_inputs(&[]), &one_of_references_to_form_inputs(&["time"]), Containment::Yes, Containment::Yes; "type added to one referenced alternative of a oneOf")]
#[test_case(&document_of_nested_documents(20, &["kind", "object", "field"]), &document_of_nested_documents(20, &["kind", "object", "field", "span"]), Containment::Yes, Containment::No; "a required property added to a node of a document that many nodes hold again")]
#[test_case(&json!({"type": "object", "properties": {"child": {"$ref": "#"}}}), &json!({"type": "object", "properties": {"child": {"type": "string"}}}), Containment::No, Containment::No; "a property holding the root narrowed to a string")]
#[test_case(&json!({"$dynamicAnchor": "node", "type": "object", "properties": {"children": {"type": "array", "items": {"$dynamicRef": "#node"}}}, "$defs": {"leaf": {"$dynamicAnchor": "leaf", "type": "string"}}}), &json!({"$dynamicAnchor": "node", "type": "object", "properties": {"children": {"type": "array", "items": {"$dynamicRef": "#leaf"}}}, "$defs": {"leaf": {"$dynamicAnchor": "leaf", "type": "string"}}}), Containment::No, Containment::No; "a dynamic reference switched from the root to another anchor")]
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

// A pointer to a recursive target stays unread, beside one that is read.
#[test]
fn covers_reads_a_pointer_beside_one_to_a_recursive_target() {
    let node = json!({"type": "object", "properties": {"next": {"$ref": "#/$defs/Node"}}});
    let referenced = canonicalize(&json!({
        "$defs": {"D": {"type": "string"}, "Node": node},
        "type": "object",
        "properties": {"node": {"$ref": "#/$defs/Node"}},
        "additionalProperties": {"$ref": "#/$defs/D"}
    }))
    .expect("canonicalizes");
    let inline = canonicalize(&json!({
        "$defs": {"Node": node},
        "type": "object",
        "properties": {"node": {"$ref": "#/$defs/Node"}},
        "additionalProperties": {"type": "string"}
    }))
    .expect("canonicalizes");
    assert_eq!(
        referenced.covers(&inline).expect("compares"),
        Containment::Yes
    );
    assert_eq!(
        inline.covers(&referenced).expect("compares"),
        Containment::Yes
    );
}

#[test_case(false; "raw on the left")]
#[test_case(true; "raw on the right")]
fn covers_rejects_a_raw_operand(swap: bool) {
    let raw = canonicalize(&unsupported()).expect("canonicalizes");
    let modeled = canonicalize(&json!({"type": "string"})).expect("canonicalizes");
    let (left, right) = if swap {
        (&modeled, &raw)
    } else {
        (&raw, &modeled)
    };
    assert!(matches!(
        left.covers(right),
        Err(CanonicalizationError::UnsupportedOperand)
    ));
}

fn read_with_formats(draft: Draft, schema: &Value) -> CanonicalSchema {
    options()
        .with_draft(draft)
        .should_validate_formats(true)
        .canonicalize(schema)
        .expect("canonicalizes")
}

fn under(draft: Draft, schema: &Value) -> CanonicalSchema {
    options()
        .with_draft(draft)
        .canonicalize(schema)
        .expect("canonicalizes")
}

#[test_case(Draft::Draft4, Draft::Draft7, &json!({"type": "object", "properties": {"name": {"type": "string", "minLength": 1}}, "required": ["name"]}); "draft 4 and draft 7")]
#[test_case(Draft::Draft6, Draft::Draft202012, &json!({"type": "array", "items": {"type": "integer", "minimum": 0}, "contains": {"const": 1}}); "draft 6 and draft 2020-12")]
#[test_case(Draft::Draft7, Draft::Draft201909, &json!({"$ref": "#/definitions/node", "definitions": {"node": {"type": "object", "properties": {"next": {"$ref": "#/definitions/node"}}}}}); "draft 7 and draft 2019-09 over a recursive definition")]
#[test_case(Draft::Draft4, Draft::Draft202012, &json!({"type": "number", "multipleOf": 0.5, "maximum": 10}); "draft 4 and draft 2020-12 over numbers")]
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

#[test]
fn covers_reads_exclusive_bounds_as_each_draft_writes_them() {
    let draft4 = under(
        Draft::Draft4,
        &json!({"type": "number", "minimum": 5, "exclusiveMinimum": true}),
    );
    let draft7 = under(
        Draft::Draft7,
        &json!({"type": "number", "exclusiveMinimum": 5}),
    );
    assert_eq!(
        draft4.covers(&draft7).expect("comparable"),
        Containment::Yes
    );
    assert_eq!(
        draft7.covers(&draft4).expect("comparable"),
        Containment::Yes
    );
}

#[test_case(&json!({"type": "number", "multipleOf": 1, "not": {"type": "integer"}}); "a whole number")]
#[test_case(&json!({"type": "number", "multipleOf": 5, "minimum": 3, "not": {"type": "integer"}}); "a multiple above a minimum")]
#[test_case(&json!({"type": "object", "required": ["count"], "properties": {"count": {"type": "number", "multipleOf": 1, "not": {"type": "integer"}}}}); "a whole number under a required key")]
fn draft_4_holds_a_whole_number_that_is_no_integer(schema: &Value) {
    assert_eq!(
        under(Draft::Draft4, schema).satisfiability(),
        Satisfiability::Yes
    );
}

// Draft 4 rejects `1.0` as an integer and every later draft accepts it.
#[test_case(&json!({"type": "integer"}); "an integer")]
#[test_case(&json!({"type": ["integer", "string"]}); "an integer in a type list")]
#[test_case(&json!({"type": "integer", "minimum": 0, "multipleOf": 5}); "a restricted integer")]
#[test_case(&json!({"type": "object", "properties": {"count": {"$ref": "#/definitions/count"}}, "required": ["count"], "definitions": {"count": {"type": "integer"}}}); "an integer behind a reference")]
#[test_case(&json!({"type": "array", "items": {"type": "integer"}, "minItems": 1}); "an integer inside an array")]
#[test_case(&json!({"anyOf": [{"type": "integer", "minimum": 0}, {"type": "string", "maxLength": 3}]}); "an integer in a union of branches")]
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

// Draft 7 asserts `format` and Draft 2020-12 only annotates with it.
#[test]
fn covers_reads_format_as_each_draft_asserts_it() {
    let schema = json!({"type": "string", "format": "ipv4"});
    let draft7 = under(Draft::Draft7, &schema);
    let latest = under(Draft::Draft202012, &schema);
    assert_eq!(
        latest.covers(&draft7).expect("comparable"),
        Containment::Yes
    );
    assert_eq!(draft7.covers(&latest).expect("comparable"), Containment::No);
}

#[test]
fn covers_finds_a_change_made_together_with_a_draft_change() {
    let old = under(Draft::Draft4, &json!({"type": "string"}));
    let new = under(Draft::Draft7, &json!({"type": "string", "maxLength": 10}));
    assert_eq!(old.covers(&new).expect("comparable"), Containment::Yes);
    assert_eq!(new.covers(&old).expect("comparable"), Containment::No);
}

// The earlier draft does not check the format, or accepts `ab--cd` as a `hostname`.
#[test_case(Draft::Draft7, "hostname", Draft::Draft6, "http://json-schema.org/draft-06/schema#"; "a draft 7 hostname under draft 6")]
#[test_case(Draft::Draft7, "hostname", Draft::Draft4, "http://json-schema.org/draft-04/schema#"; "a draft 7 hostname under draft 4")]
#[test_case(Draft::Draft7, "iri", Draft::Draft6, "http://json-schema.org/draft-06/schema#"; "an iri under draft 6")]
#[test_case(Draft::Draft6, "json-pointer", Draft::Draft4, "http://json-schema.org/draft-04/schema#"; "a json pointer under draft 4")]
fn subtract_keeps_a_format_the_earlier_draft_reads_differently(
    later: Draft,
    format: &str,
    earlier: Draft,
    uri: &str,
) {
    let formatted = under(later, &json!({"type": "string", "format": format}));
    let short = under(earlier, &json!({"type": "string", "maxLength": 4}));
    let difference = formatted
        .subtract(&short)
        .expect("subtracts")
        .to_json_schema();
    assert_eq!(
        difference,
        json!({
            "$schema": uri,
            "allOf": [{
                "$id": "urn:jsonschema:asserted-format:0",
                "$schema": "http://json-schema.org/draft-07/schema#",
                "type": "string",
                "format": format,
                "minLength": 5
            }]
        })
    );
    assert_eq!(under(earlier, &difference).to_json_schema(), difference);
}

// No draft reads both formats as the difference holds them, and none that asserts `format` by
// default checks a `duration`.
#[test_case(
    &under(Draft::Draft6, &json!({"type": "string", "format": "hostname"})),
    &under(Draft::Draft7, &json!({"type": "string", "format": "hostname"}));
    "a hostname of draft 6 that is none of draft 7"
)]
#[test_case(
    &read_with_formats(Draft::Draft202012, &json!({"type": "string", "format": "duration"})),
    &under(Draft::Draft7, &json!({"type": "string", "maxLength": 4}));
    "a duration under draft 7"
)]
fn subtract_declines_a_format_no_draft_can_write(left: &CanonicalSchema, right: &CanonicalSchema) {
    assert!(matches!(
        left.subtract(right),
        Err(CanonicalizationError::UnsupportedResult)
    ));
}

// Only Draft 4 can say "a whole number that is no integer", so the difference is written under it.
#[test]
fn subtract_writes_a_difference_with_draft_4_under_draft_4() {
    let draft4 = under(Draft::Draft4, &json!({"type": "integer"}));
    let draft7 = under(Draft::Draft7, &json!({"type": "integer"}));
    assert_eq!(
        draft7
            .subtract(&draft4)
            .expect("subtracts")
            .to_json_schema(),
        json!({
            "$schema": "http://json-schema.org/draft-04/schema#",
            "type": "number",
            "multipleOf": 1,
            "not": {"type": "integer"}
        })
    );
    assert_eq!(
        draft4
            .subtract(&draft7)
            .expect("subtracts")
            .satisfiability(),
        Satisfiability::No
    );
}

#[test_case(Draft::Draft4, "http://json-schema.org/draft-04/schema#"; "draft 4")]
#[test_case(Draft::Draft6, "http://json-schema.org/draft-06/schema#"; "draft 6")]
fn subtract_writes_draft_7_encoded_content_under_an_earlier_draft(earlier: Draft, uri: &str) {
    let encoded = under(
        Draft::Draft7,
        &json!({"type": "string", "contentEncoding": "base64"}),
    );
    let short = under(earlier, &json!({"type": "string", "maxLength": 4}));
    assert_eq!(
        encoded
            .subtract(&short)
            .expect("subtracts")
            .to_json_schema(),
        json!({
            "$schema": uri,
            "allOf": [{
                "$id": "urn:jsonschema:asserted-content:0",
                "$schema": "http://json-schema.org/draft-07/schema#",
                "type": "string",
                "minLength": 5,
                "contentEncoding": "base64"
            }]
        })
    );
}

#[test_case(&json!({"type": "string"}), Containment::Yes, Containment::No; "every string")]
#[test_case(&json!({"type": "string", "contentEncoding": "base64"}), Containment::Yes, Containment::No; "the encoding")]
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

// A media type nothing checks reads as satisfied, so the listed string proves no coverage, whatever
// the other property requires of its own string.
#[test]
fn an_unchecked_media_type_of_encoded_content_is_not_that_of_the_string_itself() {
    let encoded = under(
        Draft::Draft7,
        &json!({"type": "object", "properties": {"a": {
            "type": "string",
            "contentEncoding": "base64",
            "contentMediaType": "application/x-nope"
        }}}),
    );
    let listed = under(
        Draft::Draft7,
        &json!({"type": "object", "properties": {
            "a": {"const": "Zm9v"},
            "b": {"type": "string", "contentMediaType": "application/x-nope"}
        }}),
    );
    assert_eq!(
        encoded.covers(&listed).expect("comparable"),
        Containment::Unknown(UnknownContainmentReason::DifferenceNotExpressible)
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
    Draft::Draft202012, &json!({"type": "array", "contains": {"type": "string"}, "minContains": 2}),
    Draft::Draft7, &json!({"type": "null"});
    "a count of matching elements against draft 7"
)]
#[test_case(
    Draft::Draft202012, &json!({"type": "array", "items": {"type": "array", "contains": {"type": "string"}, "minContains": 2}}),
    Draft::Draft7, &json!({"type": "null"});
    "a count under items against draft 7"
)]
#[test_case(
    Draft::Draft202012, &json!({"type": "array", "prefixItems": [{"type": "array", "contains": {"type": "string"}, "minContains": 2}]}),
    Draft::Draft7, &json!({"type": "null"});
    "a count under prefixItems against draft 7"
)]
#[test_case(
    Draft::Draft202012, &json!({"type": "array", "contains": {"type": "array", "contains": {"type": "string"}, "minContains": 2}}),
    Draft::Draft7, &json!({"type": "null"});
    "a count under contains against draft 7"
)]
#[test_case(
    Draft::Draft202012, &json!({"type": "object", "properties": {"a": {"type": "array", "contains": {"type": "string"}, "minContains": 2}}}),
    Draft::Draft7, &json!({"type": "null"});
    "a count under a property against draft 7"
)]
#[test_case(
    Draft::Draft202012, &json!({"type": "object", "patternProperties": {"^x": {"type": "array", "contains": {"type": "string"}, "minContains": 2}}}),
    Draft::Draft7, &json!({"type": "null"});
    "a count under patternProperties against draft 7"
)]
#[test_case(
    Draft::Draft202012, &json!({"type": "object", "additionalProperties": {"type": "array", "contains": {"type": "string"}, "minContains": 2}}),
    Draft::Draft7, &json!({"type": "null"});
    "a count under additionalProperties against draft 7"
)]
#[test_case(
    Draft::Draft202012, &json!({"not": {"type": "object", "additionalProperties": {"type": "array", "contains": {"type": "string"}, "minContains": 2}}}),
    Draft::Draft7, &json!({"type": "null"});
    "a count under a negated object against draft 7"
)]
#[test_case(
    Draft::Draft202012, &json!({"anyOf": [{"type": "array", "contains": {"type": "string"}, "minContains": 2}, {"type": "array", "maxItems": 1}]}),
    Draft::Draft7, &json!({"type": "null"});
    "a count in an anyOf branch against draft 7"
)]
#[test_case(
    Draft::Draft202012,
    &json!({
        "type": "array",
        "items": {"not": {"allOf": [{"$ref": "#/$defs/nested"}, {"type": "array", "contains": {"type": "string"}, "minContains": 2}]}},
        "$defs": {"nested": {"type": "array", "items": {"$ref": "#/$defs/nested"}}}
    }),
    Draft::Draft7, &json!({"type": "null"});
    "a count under a negated allOf against draft 7"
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
#[test_case(
    &json!({"type": "array", "items": {"type": "integer"}}),
    &json!({
        "$schema": "http://json-schema.org/draft-04/schema#",
        "type": "array",
        "items": {"type": "number", "multipleOf": 1}
    });
    "whole numbers under items"
)]
fn subtract_writes_a_nested_difference_under_draft_4(left: &Value, expected: &Value) {
    let difference = under(Draft::Draft7, left)
        .subtract(&under(Draft::Draft4, &json!({"type": "null"})))
        .expect("subtracts");
    assert_eq!(&difference.to_json_schema(), expected);
}

#[test]
fn subtract_finds_a_change_made_together_with_a_draft_change() {
    let old = under(Draft::Draft7, &json!({"type": "string"}));
    let new = under(
        Draft::Draft202012,
        &json!({"type": "string", "maxLength": 10}),
    );
    assert_eq!(
        old.subtract(&new).expect("subtracts").to_json_schema(),
        json!({
            "$schema": "http://json-schema.org/draft-07/schema#",
            "type": "string",
            "minLength": 11
        })
    );
    assert_eq!(
        new.subtract(&old).expect("subtracts").satisfiability(),
        Satisfiability::No
    );
}

// Two documents binding one `$defs` key differently are compared all the same: `A` on the right is
// every string of length four or more, which the strings on the left cover.
#[test]
fn covers_reads_through_two_definitions_of_one_name() {
    let left = canonicalize(&json!({
        "$defs": {"A": {"type": "string"}},
        "$ref": "#/$defs/A"
    }))
    .expect("canonicalizes");
    let right = canonicalize(&json!({
        "$defs": {"A": {"type": "string", "minLength": 4}},
        "$ref": "#/$defs/A"
    }))
    .expect("canonicalizes");

    assert_eq!(left.covers(&right).expect("covers"), Containment::Yes);
    assert_eq!(right.covers(&left).expect("covers"), Containment::No);
}

#[test_case(
    &json!({"type": "string", "minLength": 5}),
    &json!({"anyOf": [
        {"type": ["null", "boolean", "number", "array", "object"]},
        {"type": "string", "maxLength": 4}
    ]});
    "string leaf"
)]
#[test_case(
    &json!({"type": "number", "minimum": 5}),
    &json!({"anyOf": [
        {"type": ["null", "boolean", "string", "array", "object"]},
        {"type": "number", "exclusiveMaximum": 5}
    ]});
    "number leaf"
)]
#[test_case(
    &json!({"type": "object", "required": ["a"]}),
    &json!({"anyOf": [
        {"type": ["null", "boolean", "number", "string", "array"]},
        {"type": "object", "properties": {"a": false}}
    ]});
    "object leaf"
)]
#[test_case(
    &json!({"$defs": {"a": {"type": "string"}}, "oneOf": [{"$ref": "#/$defs/a"}, {"type": "integer"}]}),
    &json!({
        "anyOf": [
            {"type": ["null", "boolean", "array", "object"]},
            {"type": "number", "not": {"multipleOf": 1}}
        ]
    });
    "choice between disjoint branches"
)]
#[test_case(
    &json!({
        "$defs": {"a": {"type": "string", "minLength": 3}},
        "oneOf": [{"$ref": "#/$defs/a"}, {"type": "string", "maxLength": 5}]
    }),
    // Every string satisfies `minLength: 3` or `maxLength: 5`, so the negation is every non-string
    // beside the strings satisfying both - merged into one window, leaving the definition dead.
    &json!({
        "anyOf": [
            {"type": ["null", "boolean", "number", "array", "object"]},
            {"type": "string", "minLength": 3, "maxLength": 5}
        ]
    });
    "choice between overlapping branches"
)]
// A pointer at a choice resolves like any other, so the negation takes the pointer's place and
// the target it named drops out of the definitions.
#[test_case(
    &json!({
        "$defs": {
            "a": {"type": "string"},
            "node": {"oneOf": [{"$ref": "#/$defs/a"}, {"type": "integer"}]}
        },
        "$ref": "#/$defs/node"
    }),
    &json!({
        "anyOf": [
            {"type": ["null", "boolean", "array", "object"]},
            {"type": "number", "not": {"multipleOf": 1}}
        ]
    });
    "pointer at a choice"
)]
// A pointer back to a target already being negated keeps its negation symbolic, so the walk
// writes one level and stops instead of unrolling a cycle that has no end.
#[test_case(
    &json!({
        "$defs": {"A": {"type": "object", "properties": {"a": {"$ref": "#/$defs/A"}}}},
        "$ref": "#/$defs/A"
    }),
    &json!({
        "$defs": {"A": {"type": "object", "properties": {"a": {"$ref": "#/$defs/A"}}}},
        "anyOf": [
            {"type": ["null", "boolean", "number", "string", "array"]},
            {"type": "object", "required": ["a"],
             "properties": {"a": {"not": {"$ref": "#/$defs/A"}}}}
        ]
    });
    "self-recursive reference"
)]
#[test_case(
    &json!({
        "$defs": {
            "A": {"type": "object", "properties": {"b": {"$ref": "#/$defs/B"}}},
            "B": {"type": "object", "properties": {"a": {"$ref": "#/$defs/A"}}}
        },
        "$ref": "#/$defs/A"
    }),
    &json!({
        "$defs": {
            "A": {"type": "object", "properties": {"b": {"$ref": "#/$defs/B"}}},
            "B": {"type": "object", "properties": {"a": {"$ref": "#/$defs/A"}}}
        },
        "anyOf": [
            {"type": ["null", "boolean", "number", "string", "array"]},
            {"type": "object", "required": ["b"], "properties": {"b": {"anyOf": [
                {"type": ["null", "boolean", "number", "string", "array"]},
                {"type": "object", "required": ["a"],
                 "properties": {"a": {"not": {"$ref": "#/$defs/A"}}}}
            ]}}}
        ]
    });
    "mutually recursive references"
)]
#[test_case(
    &json!({
        "$defs": {"A": {"type": "array", "items": {"$ref": "#/$defs/A"}}},
        "$ref": "#/$defs/A"
    }),
    &json!({
        "$defs": {"A": {"type": "array", "items": {"$ref": "#/$defs/A"}}},
        "anyOf": [
            {"type": ["null", "boolean", "number", "string", "object"]},
            {"type": "array", "contains": {"not": {"$ref": "#/$defs/A"}}}
        ]
    });
    "recursive array reference"
)]
#[test_case(
    &json!({
        "$defs": {"node": {"oneOf": [
            {"type": "string"},
            {"type": "object", "properties": {"next": {"$ref": "#/$defs/node"}}, "required": ["next"]}
        ]}},
        "$ref": "#/$defs/node"
    }),
    &json!({
        "$defs": {"node": {"anyOf": [
            {"type": "string"},
            {"type": "object", "required": ["next"],
             "properties": {"next": {"$ref": "#/$defs/node"}}}
        ]}},
        "anyOf": [
            {"type": ["null", "boolean", "number", "array"]},
            {"type": "object", "properties": {"next": {"not": {"$ref": "#/$defs/node"}}}}
        ]
    });
    "recursive choice reference"
)]
#[test_case(
    &json!({
        "$defs": {
            "left": {"oneOf": [
                {"type": "string"},
                {"type": "object", "properties": {"next": {"$ref": "#/$defs/right"}}, "required": ["next"]}
            ]},
            "right": {"oneOf": [
                {"type": "integer"},
                {"type": "object", "properties": {"back": {"$ref": "#/$defs/left"}}, "required": ["back"]}
            ]}
        },
        "$ref": "#/$defs/left"
    }),
    &json!({
        "$defs": {
            "left": {"anyOf": [
                {"type": "string"},
                {"type": "object", "required": ["next"],
                 "properties": {"next": {"$ref": "#/$defs/right"}}}
            ]},
            "right": {"anyOf": [
                {"type": "integer"},
                {"type": "object", "required": ["back"],
                 "properties": {"back": {"$ref": "#/$defs/left"}}}
            ]}
        },
        "anyOf": [
            {"type": ["null", "boolean", "number", "array"]},
            {"type": "object", "properties": {"next": {"anyOf": [
                {"type": ["null", "boolean", "string", "array"]},
                {"type": "number", "not": {"multipleOf": 1}},
                {"type": "object", "properties": {"back": {"not": {"$ref": "#/$defs/left"}}}}
            ]}}}
        ]
    });
    "mutually recursive choice references"
)]
fn negate_produces_the_negation(schema: &Value, expected: &Value) {
    let canonical = canonicalize(schema).expect("canonicalizes");
    let mut expected = expected.as_object().expect("object").clone();
    expected.insert(
        "$schema".into(),
        json!("https://json-schema.org/draft/2020-12/schema"),
    );
    assert_eq!(
        canonical.negate().expect("negates").to_json_schema(),
        Value::Object(expected)
    );
}

#[test_case(
    &json!({"type": "object", "additionalProperties": {"type": "string"}}),
    &json!({"anyOf": [
        {"type": ["null", "boolean", "number", "string", "array"]},
        {"type": "object", "not": {"additionalProperties": {"type": "string"}}}
    ]});
    "an additionalProperties schema"
)]
#[test_case(
    &json!({"type": "object", "properties": {"a": {"type": "string"}}, "additionalProperties": false}),
    &json!({"anyOf": [
        {"type": ["null", "boolean", "number", "string", "array"]},
        {"type": "object", "not": {"properties": {"a": {}}, "additionalProperties": false}},
        {"type": "object", "required": ["a"],
         "properties": {"a": {"type": ["null", "boolean", "number", "array", "object"]}}}
    ]});
    "closed object"
)]
#[test_case(
    &json!({"type": "array", "items": {"type": "string"}}),
    &json!({"anyOf": [
        {"type": ["null", "boolean", "number", "string", "object"]},
        {"type": "array",
         "not": {"items": {"not": {"type": ["null", "boolean", "number", "array", "object"]}}}}
    ]});
    "element schema"
)]
#[test_case(
    &json!({"type": "array", "items": {"type": "string"}, "maxItems": 2}),
    &json!({"anyOf": [
        {"type": ["null", "boolean", "number", "string", "object"]},
        {"type": "array",
         "not": {"items": {"not": {"type": ["null", "boolean", "number", "array", "object"]}}}},
        {"type": "array", "minItems": 3}
    ]});
    "element schema beside a size bound"
)]
fn negate_produces_the_draft_4_negation(schema: &Value, expected: &Value) {
    let canonical = options()
        .with_draft(Draft::Draft4)
        .canonicalize(schema)
        .expect("canonicalizes");
    let mut expected = expected.as_object().expect("object").clone();
    expected.insert(
        "$schema".into(),
        json!("http://json-schema.org/draft-04/schema#"),
    );
    assert_eq!(
        canonical.negate().expect("negates").to_json_schema(),
        Value::Object(expected)
    );
}

#[test_case(&json!({"type": "string", "minLength": 5}); "string leaf")]
#[test_case(&json!({"type": "number", "minimum": 5}); "number leaf")]
#[test_case(&json!({"type": "object", "required": ["a"]}); "object leaf")]
#[test_case(&json!({"const": 1.5}); "numeric constant")]
#[test_case(&json!({"type": "array", "items": {"type": "string"}}); "array element schema")]
#[test_case(&json!({"type": "array", "maxItems": 2, "items": {"type": "string"}}); "array element schema beside a size bound")]
#[test_case(&json!({"const": "a"}); "string constant")]
#[test_case(&json!({"enum": ["a", "b"]}); "string value set")]
#[test_case(&json!({"type": "string", "minLength": 2}); "excluded value under a window")]
#[test_case(&json!({"type": "array", "contains": {"type": "string"}}); "array contains requirement")]
#[test_case(&json!({"type": "array", "contains": {"const": "a"}}); "array contains requirement on a value")]
#[test_case(
    &json!({"type": "array", "minItems": 1, "contains": {"type": "string"}});
    "array contains requirement beside a size bound"
)]
#[test_case(
    &json!({"type": "array", "items": {"type": "string"}, "contains": {"const": "a"}});
    "array contains requirement beside an element schema"
)]
#[test_case(
    &json!({"$schema": "http://json-schema.org/draft-04/schema#", "type": "array", "items": {"type": "string"}});
    "draft 4 array element schema"
)]
#[test_case(
    &json!({"$schema": "http://json-schema.org/draft-04/schema#", "items": {"type": "string"}});
    "draft 4 untyped array element schema"
)]
#[test_case(
    &json!({"$schema": "http://json-schema.org/draft-04/schema#", "type": "array",
        "items": {"type": "string"}, "minItems": 1, "maxItems": 4});
    "draft 4 array element schema in a length window"
)]
#[test_case(&json!({"type": "array", "uniqueItems": true}); "array distinctness requirement")]
#[test_case(
    &json!({"type": "array", "uniqueItems": true, "minItems": 3});
    "array distinctness requirement above minItems"
)]
#[test_case(
    &json!({"type": "array", "allOf": [{"not": {"type": "array", "uniqueItems": true}}]});
    "array repeat requirement"
)]
#[test_case(&json!({"type": "array", "prefixItems": [{"type": "string"}]}); "array tuple")]
#[test_case(
    &json!({"type": "array", "prefixItems": [{"type": "string"}, {"type": "integer"}]});
    "two-position array tuple"
)]
#[test_case(
    &json!({"type": "array", "prefixItems": [{"type": "string"}], "items": false});
    "array tuple with a closed tail"
)]
#[test_case(
    &json!({"type": "array", "prefixItems": [{"type": "string"}], "minItems": 1, "maxItems": 2});
    "array tuple within a size window"
)]
#[test_case(&json!({"type": "integer"}); "integer leaf")]
#[test_case(&json!({"type": "integer", "minimum": 0}); "bounded integer leaf")]
#[test_case(
    &json!({"$schema": "http://json-schema.org/draft-04/schema#", "type": "integer"});
    "draft 4 integer leaf"
)]
#[test_case(&json!({"type": "integer", "multipleOf": 3}); "integer leaf with a divisor")]
#[test_case(&json!({"type": "number", "multipleOf": 0.5}); "number leaf with a divisor")]
#[test_case(
    &json!({"$schema": "http://json-schema.org/draft-04/schema#", "type": "integer", "enum": [1, 2]});
    "draft 4 typed group"
)]
#[test_case(&reference_chain_schema(); "reference chain")]
#[test_case(
    &json!({"$defs": {"a": {"type": "string"}}, "oneOf": [{"$ref": "#/$defs/a"}, {"type": "integer"}]});
    "choice between disjoint branches"
)]
#[test_case(
    &json!({
        "$defs": {"a": {"type": "string", "minLength": 5}},
        "oneOf": [{"$ref": "#/$defs/a"}, {"type": "string"}]
    });
    "choice between overlapping branches"
)]
#[test_case(&json!({"type": "object", "propertyNames": {"enum": ["a", "b"]}}); "key constraint")]
#[test_case(&json!({"type": "object", "propertyNames": {"pattern": "^a"}}); "key pattern constraint")]
#[test_case(
    &json!({"type": "object", "properties": {"a": {"type": "string"}}, "additionalProperties": false});
    "closed object with a declared property"
)]
#[test_case(&json!({"type": "object", "additionalProperties": {"type": "string"}}); "an additionalProperties schema")]
#[test_case(
    &json!({"type": "object", "properties": {"a": {"type": "integer"}}, "additionalProperties": {"type": "string"}});
    "an additionalProperties schema beside a declared property"
)]
#[test_case(
    &json!({
        "$defs": {"A": {"type": "object", "properties": {"a": {"$ref": "#/$defs/A"}}}},
        "$ref": "#/$defs/A"
    });
    "self-recursive reference"
)]
#[test_case(
    &json!({
        "$defs": {
            "A": {"type": "object", "properties": {"b": {"$ref": "#/$defs/B"}}},
            "B": {"type": "object", "properties": {"a": {"$ref": "#/$defs/A"}}}
        },
        "$ref": "#/$defs/A"
    });
    "mutually recursive references"
)]
#[test_case(
    &json!({
        "$defs": {"A": {"type": "array", "items": {"$ref": "#/$defs/A"}}},
        "$ref": "#/$defs/A"
    });
    "recursive array reference"
)]
#[test_case(
    &json!({
        "$defs": {"node": {"oneOf": [
            {"type": "string"},
            {"type": "object", "properties": {"next": {"$ref": "#/$defs/node"}}, "required": ["next"]}
        ]}},
        "$ref": "#/$defs/node"
    });
    "recursive choice reference"
)]
#[test_case(
    &json!({"type": "array", "minItems": 2, "maxItems": 2,
        "prefixItems": [{"type": "string"}, {"type": "integer"}], "items": {"type": "boolean"}});
    "array tuple with a tail beyond its maxItems"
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
    &json!({"type": "array", "contains": {"type": "string"}, "minContains": 2});
    "a counted contains"
)]
#[test_case(
    &json!({"type": "object", "properties": {"a": {"$ref": "#"}}});
    "root self-reference"
)]
#[test_case(
    &json!({"type": "object", "properties": {"a": {"not": {"$ref": "#"}}}});
    "negated root self-reference"
)]
#[test_case(
    &json!({
        "$defs": {"A": {"not": {"$ref": "#/$defs/A"}}},
        "$ref": "#/$defs/A"
    });
    "reference through its own negation"
)]
#[test_case(
    &json!({"type": "array", "prefixItems": [{"type": "string"}], "items": {"type": "integer"}});
    "array tuple with an open tail"
)]
#[test_case(
    &json!({"type": "array", "prefixItems": [{"enum": [[1]]}]});
    "array tuple over an array value"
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

// Each definition resolves twice per level, so the negation's size doubles with depth; the walk
// declines rather than writing a negation exponentially larger than the source.
#[test]
fn negate_declines_past_the_resolution_budget() {
    let mut definitions = Map::new();
    definitions.insert("d0".into(), json!({"type": "string"}));
    for level in 1..13 {
        definitions.insert(
            format!("d{level}"),
            json!({"type": "object", "properties": {
                "left": {"$ref": format!("#/$defs/d{}", level - 1)},
                "right": {"$ref": format!("#/$defs/d{}", level - 1)}
            }}),
        );
    }
    let schema = json!({"$defs": definitions, "$ref": "#/$defs/d12"});
    assert!(matches!(
        canonicalize(&schema).expect("canonicalizes").negate(),
        Err(CanonicalizationError::UnsupportedResult)
    ));
}

fn choice_over_pointers(count: usize) -> Value {
    let mut definitions = Map::new();
    let mut branches = Vec::new();
    for index in 0..count {
        definitions.insert(
            format!("d{index}"),
            json!({"type": "object", "required": [format!("k{index}")]}),
        );
        branches.push(json!({"$ref": format!("#/$defs/d{index}")}));
    }
    json!({"$defs": definitions, "oneOf": branches})
}

// Every pair of branches an intersection cannot rule out becomes a branch of the negation, so the
// result grows with the square of the branch count and the walk declines once it outgrows use.
#[test]
fn negate_declines_past_the_overlap_budget() {
    assert!(canonicalize(&choice_over_pointers(11))
        .expect("canonicalizes")
        .negate()
        .is_ok());
    assert!(matches!(
        canonicalize(&choice_over_pointers(12))
            .expect("canonicalizes")
            .negate(),
        Err(CanonicalizationError::UnsupportedResult)
    ));
}

// A fully resolved negation names no definitions, so it holds none - and a handle with an
// empty map stays combinable with documents holding their own.
#[test]
fn negating_a_negation_drops_dead_definitions_and_intersects() {
    let negation = canonicalize(&json!({
        "$defs": {"A": {"type": "string"}},
        "$ref": "#/$defs/A"
    }))
    .expect("canonicalizes")
    .negate()
    .expect("negates");
    assert_eq!(negation.definitions().len(), 0);
    let other = canonicalize(&json!({
        "$defs": {"B": {"type": "integer"}},
        "type": "object",
        "properties": {"b": {"$ref": "#/$defs/B"}}
    }))
    .expect("canonicalizes");
    let intersection = negation.intersect(&other).expect("intersects");
    assert_eq!(
        intersection.to_json_schema(),
        json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "$defs": {"B": {"type": "integer"}},
            "type": "object",
            "properties": {"b": {"$ref": "#/$defs/B"}}
        })
    );
}

#[test]
fn negate_resolves_a_reference() {
    let schema = canonicalize(&json!({
        "$defs": {"A": {"type": "string"}},
        "$ref": "#/$defs/A"
    }))
    .expect("canonicalizes");
    let negation = schema.negate().expect("negates");
    assert_eq!(
        negation.to_json_schema(),
        json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "type": ["null", "boolean", "number", "array", "object"]
        })
    );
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

// A negated pointer inside a property resolves too: the merge runs wherever `not` is parsed, not
// only at the document root.
#[test]
fn negated_pointer_inside_a_property_resolves() {
    let canonical = canonicalize(&json!({
        "$defs": {"a": {"type": "string", "minLength": 2}},
        "type": "object",
        "properties": {"p": {"not": {"allOf": [{"$ref": "#/$defs/a"}, {"description": "x"}]}}}
    }))
    .expect("canonicalizes");
    assert_eq!(
        canonical.to_json_schema(),
        json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "type": "object",
            "properties": {"p": {"anyOf": [
                {"type": ["null", "boolean", "number", "array", "object"]},
                {"type": "string", "maxLength": 1}
            ]}}
        })
    );
}

fn reference_chain_schema() -> Value {
    json!({
        "$defs": {
            "outer": {
                "type": "object",
                "properties": {"inner": {"$ref": "#/$defs/inner"}},
                "required": ["inner"]
            },
            "inner": {
                "type": "object",
                "properties": {"x": {"type": "string"}},
                "required": ["x"]
            }
        },
        "$ref": "#/$defs/outer"
    })
}

// Negating a pointer chain resolves every hop, so both definitions' negations inline.
#[test]
fn negate_resolves_a_reference_chain() {
    let schema = canonicalize(&reference_chain_schema()).expect("canonicalizes");
    let negation = schema.negate().expect("negates").to_json_schema();
    assert_eq!(
        negation,
        json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "anyOf": [
                {"type": ["null", "boolean", "number", "string", "array"]},
                {
                    "type": "object",
                    "properties": {"inner": {"anyOf": [
                        {"type": ["null", "boolean", "number", "string", "array"]},
                        {
                            "type": "object",
                            "properties": {"x": {"type": ["null", "boolean", "number", "array", "object"]}}
                        }
                    ]}}
                }
            ]
        })
    );
}

#[test]
fn negated_key_constraint_keeps_the_definition() {
    // The reference reaches "#/$defs/K" only through the raw `not`, so parsing must walk the
    // requirement the `not` produces to keep the definition from being pruned as unreachable.
    let canonical = canonicalize(&json!({
        "$defs": {"K": {"enum": ["a", "b"]}},
        "not": {"type": "object", "propertyNames": {"$ref": "#/$defs/K"}}
    }))
    .expect("canonicalizes");
    assert!(canonical.definition("#/$defs/K").is_some());
    jsonschema::validator_for(&canonical.to_json_schema()).expect("emitted schema builds");
}

#[test]
fn negated_additional_schema_keeps_the_definition() {
    // The reference reaches "#/$defs/V" only through the raw `not`, so parsing must walk the
    // requirement the `not` produces to keep the definition from being pruned as unreachable.
    let canonical = canonicalize(&json!({
        "$defs": {"V": {"type": "string"}},
        "not": {"type": "object", "additionalProperties": {"$ref": "#/$defs/V"}}
    }))
    .expect("canonicalizes");
    assert!(canonical.definition("#/$defs/V").is_some());
    jsonschema::validator_for(&canonical.to_json_schema()).expect("emitted schema builds");
}

#[test_case(&json!({"const": "a"}); "string constant")]
#[test_case(&json!({"enum": ["a", "b"]}); "string value set")]
#[test_case(&json!({"type": "string", "minLength": 2}); "string window")]
#[test_case(&json!({"type": "object", "propertyNames": {"enum": ["a", "b"]}}); "key constraint")]
#[test_case(
    &json!({"type": "object", "properties": {"a": {"type": "string"}}, "additionalProperties": false});
    "closed object with a declared property"
)]
#[test_case(
    &json!({"type": "object", "propertyNames": {"pattern": "^a"}});
    "key pattern constraint"
)]
#[test_case(&json!({"type": "object", "additionalProperties": {"type": "string"}}); "an additionalProperties schema")]
#[test_case(
    &json!({"type": "object", "properties": {"a": {"type": "integer"}}, "additionalProperties": {"type": "string"}});
    "an additionalProperties schema beside a declared property"
)]
#[test_case(&json!({"type": "array", "prefixItems": [{"type": "string"}]}); "array tuple")]
fn negate_is_an_involution(schema: &Value) {
    let canonical = canonicalize(schema).expect("canonicalizes");
    let doubled = canonical
        .negate()
        .expect("negates")
        .negate()
        .expect("negates back");
    assert_eq!(doubled, canonical);
}

// "abc" has length 3, so it always fails `maxLength: 2`: the requirement is implied by the required
// key, and the form without it accepts the same values as the directly written one.
#[test]
fn required_key_violation_merges_when_it_always_fails_property_names() {
    let composed = canonicalize(&json!({"allOf": [
        {"not": {"type": "object", "propertyNames": {"maxLength": 2}}},
        {"type": "object", "required": ["abc"]}
    ]}))
    .expect("canonicalizes");
    let direct =
        canonicalize(&json!({"type": "object", "required": ["abc"]})).expect("canonicalizes");
    assert_eq!(composed.to_json_schema(), direct.to_json_schema());
}

// "ab" has length 2, which `maxLength: 2` accepts, so the required key alone cannot satisfy the
// requirement: it must survive.
#[test]
fn required_key_violation_stays_when_it_can_satisfy_property_names() {
    let composed = canonicalize(&json!({"allOf": [
        {"not": {"type": "object", "propertyNames": {"maxLength": 2}}},
        {"type": "object", "required": ["ab"]}
    ]}))
    .expect("canonicalizes");
    let CanonicalView::Object(view) = composed.view() else {
        panic!("expected an Object view");
    };
    assert_eq!(view.violations.len(), 1);
    assert!(matches!(
        view.violations[0],
        ObjectViolationView::NameFails(_)
    ));
}

// A required key the requirement accepts cannot itself hold the violation, and `maxProperties`
// gives it no room for a second key to hold it instead: no object can validate.
#[test_case(
    &json!({"type": "object", "maxProperties": 1, "minProperties": 1, "required": ["a"],
            "properties": {"a": {"type": "string"}},
            "not": {"type": "object", "propertyNames": {"enum": ["a", "b"]}}}),
    Satisfiability::No;
    "no room for the name-fails requirement beyond the required key"
)]
#[test_case(
    &json!({"type": "object", "maxProperties": 2, "minProperties": 1, "required": ["a"],
            "properties": {"a": {"type": "string"}},
            "not": {"type": "object", "propertyNames": {"enum": ["a", "b"]}}}),
    Satisfiability::Yes;
    "a second slot accepts the violating key"
)]
#[test_case(
    // `{"c": null}`: one property, the required key present, and outside `{a, b}` as required.
    &json!({"type": "object", "maxProperties": 1, "minProperties": 1, "required": ["c"],
            "properties": {"a": {"type": "string"}},
            "not": {"type": "object", "propertyNames": {"enum": ["a", "b"]}}}),
    Satisfiability::Yes;
    "the required key itself already holds the violation"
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

#[test_case(&json!({"type": "object", "propertyNames": {"enum": ["a", "b"]}}); "key constraint")]
#[test_case(
    &json!({"type": "object", "properties": {"a": {"type": "string"}}, "additionalProperties": false});
    "closed object with a declared property"
)]
#[test_case(
    &json!({"type": "object", "propertyNames": {"pattern": "^a"}});
    "key pattern constraint"
)]
#[test_case(&json!({"type": "object", "additionalProperties": {"type": "string"}}); "an additionalProperties schema")]
#[test_case(
    &json!({"type": "object", "properties": {"a": {"type": "integer"}}, "additionalProperties": {"type": "string"}});
    "an additionalProperties schema beside a declared property"
)]
fn negation_intersects_to_nothing(schema: &Value) {
    let canonical = canonicalize(schema).expect("canonicalizes");
    let negation = canonical.negate().expect("negates");
    let intersection = canonical.intersect(&negation).expect("intersects");
    assert_eq!(intersection.satisfiability(), Satisfiability::No);
}

// Each definition refers to the next one twice, which doubles the paths to the last one per level.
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
    assert_eq!(canonical.kind(), CanonicalKind::Reference);
}

// Item-cover twin of the property-cover fanout test above.
#[test]
fn unevaluated_items_beside_a_fanout_reference_graph_does_not_blow_up() {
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
        "unevaluatedItems": false
    });
    let canonical = canonicalize(&schema).expect("canonicalizes without erroring");
    assert_eq!(canonical.kind(), CanonicalKind::Reference);
}

// A $ref target the cover computation cannot fully evaluate - either it fetches raw JSON that isn't
// a schema (only reachable via an external registry resource, which bypasses the inline metaschema
// check `$defs` gets), or it declares a different draft - both leave the document Raw.
#[test_case(&json!(5), "unevaluatedProperties"; "non-schema property target")]
#[test_case(&json!(5), "unevaluatedItems"; "non-schema item target")]
#[test_case(
    &json!({"$schema": "http://json-schema.org/draft-07/schema#", "type": "object"}),
    "unevaluatedProperties";
    "cross-draft property target"
)]
#[test_case(
    &json!({"$schema": "http://json-schema.org/draft-07/schema#", "type": "array"}),
    "unevaluatedItems";
    "cross-draft item target"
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

/// The names a document emits under `$defs`, sorted.
fn emitted_definition_names(schema: &CanonicalSchema) -> Vec<String> {
    let document = schema.to_json_schema();
    let mut names: Vec<String> = document
        .get("$defs")
        .and_then(Value::as_object)
        .map(|entries| entries.keys().cloned().collect())
        .unwrap_or_default();
    names.sort();
    names
}

#[test]
fn a_definition_emits_only_what_it_names() {
    let canonical = canonicalize(&json!({
        "type": "object",
        "properties": {"a": {"$ref": "#/$defs/a"}, "z": {"$ref": "#/$defs/z"}},
        "$defs": {
            "a": {"type": "object", "properties": {"inner": {"$ref": "#/$defs/a_inner"}}},
            "a_inner": {"type": "string"},
            "z": {"type": "object", "properties": {"inner": {"$ref": "#/$defs/z_inner"}}},
            "z_inner": {"type": "integer"}
        }
    }))
    .expect("canonicalizes");

    assert_eq!(
        emitted_definition_names(&canonical),
        vec!["a", "a_inner", "z", "z_inner"],
        "the document names every one of them"
    );
    let branch = canonical
        .definition("#/$defs/a")
        .expect("definition is here");
    assert_eq!(emitted_definition_names(&branch), vec!["a_inner"]);
}

#[test]
fn a_definition_emits_the_whole_chain_it_names() {
    let canonical = canonicalize(&json!({
        "$ref": "#/$defs/a",
        "$defs": {
            "a": {"type": "object", "properties": {"b": {"$ref": "#/$defs/b"}}},
            "b": {"$ref": "#/$defs/c"},
            "c": {"type": "string"},
            "other": {"type": "integer"},
            "names_other": {"$ref": "#/$defs/other"}
        }
    }))
    .expect("canonicalizes");

    let branch = canonical
        .definition("#/$defs/a")
        .expect("definition is here");
    assert_eq!(emitted_definition_names(&branch), vec!["b", "c"]);
}

#[test]
fn a_definition_in_a_cycle_emits_the_cycle() {
    let canonical = canonicalize(&json!({
        "$ref": "#/$defs/a",
        "$defs": {
            "a": {"type": "object", "properties": {"next": {"$ref": "#/$defs/b"}}},
            "b": {"type": "object", "properties": {"next": {"$ref": "#/$defs/a"}}},
            "unrelated": {"type": "integer"},
            "names_unrelated": {"$ref": "#/$defs/unrelated"}
        }
    }))
    .expect("canonicalizes");

    let branch = canonical
        .definition("#/$defs/a")
        .expect("definition is here");
    assert_eq!(emitted_definition_names(&branch), vec!["a", "b"]);
}

#[test]
fn a_definition_naming_the_document_keeps_what_the_document_names() {
    let canonical = canonicalize(&json!({
        "type": "object",
        "properties": {"self": {"$ref": "#/$defs/points_at_root"}, "kept": {"$ref": "#/$defs/kept"}},
        "$defs": {
            "points_at_root": {"type": "object", "properties": {"up": {"$ref": "#"}}},
            "kept": {"type": "string"},
            "aside": {"type": "integer"},
            "names_aside": {"$ref": "#/$defs/aside"}
        }
    }))
    .expect("canonicalizes");

    // Emitting this one re-homes the document as a definition of its own, and what the document
    // names has to travel with it.
    let branch = canonical
        .definition("#/$defs/points_at_root")
        .expect("definition is here");
    let names = emitted_definition_names(&branch);
    assert!(
        names.contains(&"kept".to_string()) && names.contains(&"points_at_root".to_string()),
        "the re-homed document and what it names are missing: {names:?}"
    );
    assert!(
        !names.contains(&"aside".to_string()),
        "nothing reaches `aside`: {names:?}"
    );
}

#[test_case("#/$defs/a"; "a plain definition")]
#[test_case("#/$defs/points_at_root"; "a definition naming the document")]
fn an_emitted_definition_stands_on_its_own(pointer: &str) {
    let canonical = canonicalize(&json!({
        "type": "object",
        "properties": {"a": {"$ref": "#/$defs/a"}, "self": {"$ref": "#/$defs/points_at_root"}},
        "$defs": {
            "a": {"type": "object", "properties": {"inner": {"$ref": "#/$defs/a_inner"}}},
            "a_inner": {"type": "string"},
            "points_at_root": {"type": "object", "properties": {"up": {"$ref": "#"}}}
        }
    }))
    .expect("canonicalizes");

    // Every pointer the emitted document still names has to resolve inside it.
    let emitted = canonical
        .definition(pointer)
        .expect("definition is here")
        .to_json_schema();
    canonicalize(&emitted).expect("the emitted definition canonicalizes on its own");
    validator_for(&emitted).expect("the emitted definition compiles on its own");
}

// A member the receiver accepts as `1` but not as `1.0` is no refutation: under Draft 4 the
// intersection pins a whole number to its integer form, which the member outlives by matching
// the decimal one too - and the member itself is accepted all the same.
#[test_case(&json!({"not": {"type": "integer", "minimum": -2}}), &json!({"enum": [-3]}), Containment::Yes; "a member below a negated minimum")]
#[test_case(&json!({"not": {"type": "integer", "maximum": 2}}), &json!({"enum": [5]}), Containment::Yes; "a member above a negated maximum")]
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

// The root a result keeps names the targets that root reads, so pruning against the result alone
// would leave it pointing at a definition the document no longer holds.
#[test]
fn a_kept_root_keeps_the_definitions_it_names() {
    let left = canonicalize(&json!({
        "$defs": {"D": {"type": "string"}},
        "type": "object",
        "properties": {"q": {"$ref": "#/$defs/D"}, "r": {"$ref": "#"}}
    }))
    .expect("canonicalizes");
    let right = canonicalize(&json!({"type": "integer"})).expect("canonicalizes");

    let result = left.intersect(&right).expect("intersects");
    let root = result.definition("#").expect("the root is a definition");
    validator_for(&root.to_json_schema()).expect("the emitted root resolves its own pointers");
}

// `#` names a root, not a whole document: two handles sharing one root bind it to the same node
// however their maps differ, which is what chaining a set operation with its own operand does.
#[test]
fn a_result_combines_with_its_own_operand() {
    let recursive = json!({
        "type": "object",
        "properties": {"r": {"$ref": "#"}, "a": {"$ref": "#/$defs/A"}},
        "$defs": {"A": {"type": "string"}}
    });
    let left = canonicalize(&recursive).expect("canonicalizes");
    let right = canonicalize(&recursive).expect("canonicalizes");

    let united = left.union(&right).expect("unions");
    assert_eq!(united.union(&left).expect("unions"), united);
    assert_eq!(united.covers(&left).expect("covers"), Containment::Yes);
}

// Two documents binding `#` to different roots stay incomparable: the pointer cannot name both.
#[test]
fn operands_reading_different_document_roots_are_refused() {
    let left = canonicalize(&json!({
        "type": "object", "properties": {"r": {"$ref": "#"}}, "maxProperties": 1
    }))
    .expect("canonicalizes");
    let right = canonicalize(&json!({
        "type": "object", "properties": {"r": {"$ref": "#"}}, "minProperties": 1
    }))
    .expect("canonicalizes");

    assert!(matches!(
        left.union(&right),
        Err(CanonicalizationError::IncompatibleOperands(
            OperandMismatch::DocumentRoots
        ))
    ));
}

// Parsing drops what a document never names, so an entry neither version keeps cannot collide.
#[test]
fn a_definition_the_document_never_names_is_not_kept() {
    let with_spare = |spare: Value| {
        canonicalize(&json!({
            "$defs": {"Used": {"type": "string"}, "Spare": spare},
            "$ref": "#/$defs/Used"
        }))
        .expect("canonicalizes")
    };
    let old = with_spare(json!({"type": "integer"}));
    let new = with_spare(json!({"type": "boolean"}));
    assert_eq!(old.definitions().len(), 1, "the spare entry is unreachable");

    assert_eq!(
        old.subtract(&new).expect("subtracts").satisfiability(),
        Satisfiability::No
    );
}

// A key renamed apart takes every key that refers to it along, or those would collide in turn -
// here neither node names the edited entry, and both reach it through the root.
#[test]
fn a_rename_updates_the_keys_that_refer_to_it() {
    let version = |ty: &str| {
        canonicalize(&json!({
            "$defs": {"alias": {"$ref": "#/$defs/x"}, "x": {"type": ty}},
            "$ref": "#/$defs/alias"
        }))
        .expect("canonicalizes")
    };
    let old = version("integer");
    let new = version("string");

    // The two entries accept different objects, so neither covers the other.
    assert_eq!(old.covers(&new).expect("covers"), Containment::No);
    assert_eq!(new.covers(&old).expect("covers"), Containment::No);
    let difference = old.subtract(&new).expect("subtracts");
    assert_combination_parity(
        &old.to_json_schema(),
        &new.to_json_schema(),
        &difference,
        |left, right| left && !right,
        &[json!(1), json!("a"), json!(null), json!({})],
    );
}

// A `$defs` key is a name private to its document, so two versions may bind it differently: the
// clashing key is renamed apart and the operation returns, which is what editing a shared component
// looks like.
#[test]
fn an_edited_definition_both_versions_have_is_renamed_apart() {
    let old = json!({"$defs": {"Name": {"type": "string"}}, "$ref": "#/$defs/Name"});
    let new = json!({
        "$defs": {"Name": {"type": "string", "maxLength": 50}}, "$ref": "#/$defs/Name"
    });
    let (before, after) = (
        canonicalize(&old).expect("canonicalizes"),
        canonicalize(&new).expect("canonicalizes"),
    );

    // The strings the edit turned away, and nothing gained the other way round.
    assert_eq!(
        before.subtract(&after).expect("subtracts").to_json_schema(),
        json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "type": "string",
            "minLength": 51
        })
    );
    assert_eq!(
        after.subtract(&before).expect("subtracts").satisfiability(),
        Satisfiability::No
    );
    assert_eq!(before.covers(&after).expect("covers"), Containment::Yes);
    assert_eq!(after.covers(&before).expect("covers"), Containment::No);
    // Renaming is decided by the two bodies, so neither operand's position changes the result.
    assert_eq!(
        before.union(&after).expect("unions"),
        after.union(&before).expect("unions")
    );
}

// Operands sharing no value, and operands one of which holds the other, have a difference the form
// writes outright - whatever asking for the other side's negation would have cost.
#[test_case(
    &json!({"type": "boolean"}),
    &json!({"type": "object", "patternProperties": {"^a": {"type": "string"}}}),
    &json!({"$schema": "https://json-schema.org/draft/2020-12/schema", "type": "boolean"});
    "operands sharing no value"
)]
#[test_case(
    &json!({"type": "object", "patternProperties": {"^a": {"type": "string"}}}),
    &json!({"type": "object"}),
    &json!({"$schema": "https://json-schema.org/draft/2020-12/schema", "not": {}});
    "an operand the other one holds"
)]
fn a_difference_needing_no_negation_is_written_outright(
    left: &Value,
    right: &Value,
    expected: &Value,
) {
    let left = canonicalize(left).expect("canonicalizes");
    let right = canonicalize(right).expect("canonicalizes");
    assert_eq!(
        &left.subtract(&right).expect("subtracts").to_json_schema(),
        expected
    );
}

// A pointer and the schema it references accept the same values, so both give the same result.
#[test]
fn satisfiability_reads_through_a_reference() {
    let pointer = canonicalize(&json!({
        "$defs": {"s": {"type": "string"}}, "$ref": "#/$defs/s"
    }))
    .expect("canonicalizes");
    assert_eq!(pointer.satisfiability(), Satisfiability::Yes);

    // A target naming itself in place is not read through: the branch beside it holds the value.
    let recursive = canonicalize(&json!({
        "$defs": {"r": {"anyOf": [{"$ref": "#/$defs/r"}, {"type": "string"}]}},
        "$ref": "#/$defs/r"
    }))
    .expect("canonicalizes");
    assert_eq!(recursive.satisfiability(), Satisfiability::Yes);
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

// Cycle membership is a property of the graph, so renaming the keys cannot change which targets a
// walk reads through - and with it, what the canonical form of the document is.
#[test]
fn a_cycle_with_a_chord_is_found_whatever_its_keys_are_called() {
    let document = |a: &str, b: &str, c: &str| {
        json!({
            "$defs": {
                a: {"anyOf": [{"$ref": format!("#/$defs/{b}")}, {"$ref": format!("#/$defs/{c}")}]},
                b: {"type": "object", "properties": {"p": {"$ref": format!("#/$defs/{c}")}}},
                c: {"type": "object", "properties": {"q": {"$ref": format!("#/$defs/{a}")}}}
            },
            "$ref": format!("#/$defs/{b}")
        })
    };
    let objects = canonicalize(&json!({"type": "object"})).expect("canonicalizes");
    let named = canonicalize(&document("a", "b", "c")).expect("canonicalizes");
    let renamed = canonicalize(&document("m", "n", "l")).expect("canonicalizes");

    assert_eq!(
        objects.covers(&named).expect("covers"),
        objects.covers(&renamed).expect("covers")
    );
}

// A walk that could only approximate an intersection gives no verdict: `covers` reads each of its
// three results only where that result's own walk finished exactly.
#[test]
fn coverage_over_an_intersection_the_form_cannot_express_rests_on_a_value() {
    let additional = canonicalize(&json!({
        "type": "object",
        "properties": {"ab": {"minLength": 1}},
        "additionalProperties": {"type": "string"}
    }))
    .expect("canonicalizes");
    let patterns = canonicalize(&json!({
        "type": "object",
        "patternProperties": {"^a": {"maxLength": 9}}
    }))
    .expect("canonicalizes");

    // Their intersection is what the form cannot express.
    assert!(matches!(
        additional.intersect(&patterns),
        Err(CanonicalizationError::UnsupportedResult)
    ));
    // Each way is refused on a value the argument takes and the receiver does not: `{"b": 1}`,
    // which `additionalProperties` turns away for not being a string, and `{"a": "aaaaaaaaaa"}`, a
    // key matching the pattern with a value past its `maxLength`.
    assert_eq!(
        additional.covers(&patterns).expect("covers"),
        Containment::No
    );
    assert_eq!(
        patterns.covers(&additional).expect("covers"),
        Containment::No
    );
    // The negation keeps the pattern keyword under `not`, so the difference exists: a key matching
    // the pattern with a value past its `maxLength`, and nothing the pattern map accepts.
    let difference = additional.subtract(&patterns).expect("subtracts");
    let validator = jsonschema::validator_for(&difference.to_json_schema()).expect("builds");
    assert!(validator.is_valid(&json!({"ab": "0123456789x"})));
    assert!(!validator.is_valid(&json!({"b": "x"})));
    assert!(!validator.is_valid(&json!({"ab": "x"})));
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

// De Morgan leaves `#` naming the document the negation was written in, so it stays there rather
// than binding the pointer to itself.
#[test]
fn a_negation_reading_the_document_root_stays_in_its_document() {
    let canonical = canonicalize(&json!({
        "type": "object",
        "properties": {"p": {"$ref": "#"}},
        "required": ["p"],
        "maxProperties": 1
    }))
    .expect("canonicalizes");

    let negation = canonical.negate().expect("negates");
    let emitted = negation.to_json_schema();
    validator_for(&emitted).expect("the negation resolves its own pointers");
    assert_eq!(
        negation.negate().expect("negates back"),
        canonical,
        "double negation restores the schema"
    );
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

#[test]
fn a_branch_accepting_everything_is_the_whole_union() {
    let everything = canonicalize(&json!(true)).expect("canonicalizes");
    let strings = canonicalize(&json!({"type": "string"})).expect("canonicalizes");
    assert_eq!(everything.union(&strings).expect("unions"), everything);
}

// `additionalProperties` applies only to the keys nothing else declares: where the key constraint
// accepts nothing the pattern map does not match, no key is left for it.
#[test]
fn an_additional_schema_no_key_reaches_says_nothing() {
    let patterned = json!({
        "type": "object",
        "propertyNames": {"pattern": "^a"},
        "patternProperties": {"^a": {"type": "integer"}},
        "additionalProperties": {"type": "string"},
        "maxProperties": 1
    });
    let canonical = canonicalize(&patterned).expect("canonicalizes");
    assert!(
        canonical
            .to_json_schema()
            .get("additionalProperties")
            .is_none(),
        "`additionalProperties` is dropped: {}",
        canonical.to_json_schema()
    );

    // A pattern map missing some accepted key leaves `additionalProperties` a key to apply to, so
    // it stays.
    let partly_patterned = canonicalize(&json!({
        "type": "object",
        "propertyNames": {"pattern": "^a"},
        "patternProperties": {"^ab": {"type": "integer"}},
        "additionalProperties": {"type": "string"}
    }))
    .expect("canonicalizes");
    assert!(
        partly_patterned
            .to_json_schema()
            .get("additionalProperties")
            .is_some(),
        "`additionalProperties` still applies to a key: {}",
        partly_patterned.to_json_schema()
    );

    // The intersection with an `additionalProperties` of its own describes the values both sides
    // take.
    let integers = canonicalize(&json!({
        "type": "object", "additionalProperties": {"type": "integer"}, "minProperties": 1
    }))
    .expect("canonicalizes");
    let intersection = integers.intersect(&canonical).expect("intersects");
    assert_combination_parity(
        &patterned,
        &integers.to_json_schema(),
        &intersection,
        |left, right| left && right,
        &[
            json!({"a": 1}),
            json!({"ab": 2}),
            json!({"a": "s"}),
            json!({}),
            json!({"b": 1}),
        ],
    );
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

// A side the other leaves whole is returned as the pointer, whichever exit reached it.
#[test]
fn an_intersection_hands_a_pointer_back_from_every_exit() {
    let document = json!({
        "$defs": {"s": {"type": "string", "minLength": 2}},
        "type": "object",
        "properties": {"a": {"$ref": "#/$defs/s"}, "b": {"$ref": "#/$defs/s"}}
    });
    let canonical = canonicalize(&document).expect("canonicalizes");
    let CanonicalView::Object(view) = canonical.view() else {
        panic!("expected an Object view");
    };
    let pointer = view.properties.get("a").expect("property a").clone();
    let strings = canonicalize(&json!({"type": "string"})).expect("canonicalizes");

    // The pointer decides the pair against a wider schema, and the target stays shared.
    let intersection = strings.intersect(&pointer).expect("intersects");
    assert_eq!(intersection.kind(), CanonicalKind::Reference);
    assert_eq!(
        intersection,
        pointer.intersect(&strings).expect("intersects")
    );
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

// Extracting a repeated subschema into `$defs` changes no value, and the comparison says so - which
// is what makes the difference usable as a review of the refactoring.
#[test_case(
    &json!({
        "$defs": {"User": {"type": "object", "properties": {"id": {"type": "integer"}}, "required": ["id"]}},
        "type": "object",
        "properties": {"user": {"$ref": "#/$defs/User"}, "admin": {"$ref": "#/$defs/User"}}
    });
    "both sites extracted"
)]
#[test_case(
    &json!({
        "$defs": {"User": {"type": "object", "properties": {"id": {"type": "integer"}}, "required": ["id"]}},
        "type": "object",
        "properties": {
            "user": {"$ref": "#/$defs/User"},
            "admin": {"type": "object", "properties": {"id": {"type": "integer"}}, "required": ["id"]}
        }
    });
    "one site extracted"
)]
#[test_case(
    &json!({
        "$defs": {
            "User": {"$ref": "#/$defs/Base"},
            "Base": {"type": "object", "properties": {"id": {"type": "integer"}}, "required": ["id"]}
        },
        "type": "object",
        "properties": {"user": {"$ref": "#/$defs/User"}, "admin": {"$ref": "#/$defs/User"}}
    });
    "extracted behind a pointer chain"
)]
fn extracting_a_subschema_changes_no_value(extracted: &Value) {
    let inline = canonicalize(&json!({
        "type": "object",
        "properties": {
            "user": {"type": "object", "properties": {"id": {"type": "integer"}}, "required": ["id"]},
            "admin": {"type": "object", "properties": {"id": {"type": "integer"}}, "required": ["id"]}
        }
    }))
    .expect("canonicalizes");
    let extracted = canonicalize(extracted).expect("canonicalizes");

    assert_eq!(
        inline.covers(&extracted).expect("compares"),
        Containment::Yes
    );
    assert_eq!(
        extracted.covers(&inline).expect("compares"),
        Containment::Yes
    );
    for (name, difference) in [
        ("lost", inline.subtract(&extracted)),
        ("gained", extracted.subtract(&inline)),
    ] {
        assert_eq!(
            difference.expect("subtracts").satisfiability(),
            Satisfiability::No,
            "the refactoring {name} values"
        );
    }
}

// An extraction that edited the schema on the way is never reported as no change. The
// engine may decline to decide - a negation it cannot express leaves the difference `Unknown` - but
// it must not report that nothing moved.
#[test_case(
    &json!({"type": "object", "properties": {"id": {"type": "integer"}}}),
    &[json!({"user": {}, "admin": {}})];
    "the required key was dropped"
)]
#[test_case(
    &json!({"type": "object", "properties": {"id": {"type": "string"}}, "required": ["id"]}),
    &[json!({"user": {"id": 1}, "admin": {"id": 1}}), json!({"user": {"id": "a"}, "admin": {"id": "a"}})];
    "the property type was changed"
)]
fn an_extraction_that_edited_the_schema_is_never_reported_as_no_change(
    body: &Value,
    moved: &[Value],
) {
    let source = json!({
        "type": "object",
        "properties": {
            "user": {"type": "object", "properties": {"id": {"type": "integer"}}, "required": ["id"]},
            "admin": {"type": "object", "properties": {"id": {"type": "integer"}}, "required": ["id"]}
        }
    });
    let edited = json!({
        "$defs": {"User": body},
        "type": "object",
        "properties": {"user": {"$ref": "#/$defs/User"}, "admin": {"$ref": "#/$defs/User"}}
    });
    // The instances show the two accept different values.
    let (before, after) = (
        validator_for(&source).expect("builds"),
        validator_for(&edited).expect("builds"),
    );
    assert!(
        moved
            .iter()
            .any(|instance| before.is_valid(instance) != after.is_valid(instance)),
        "the case moves no value"
    );

    let inline = canonicalize(&source).expect("canonicalizes");
    let extracted = canonicalize(&edited).expect("canonicalizes");
    // Undecided is allowed here; agreeing that nothing moved is not.
    assert_ne!(
        (
            inline.covers(&extracted).expect("compares"),
            extracted.covers(&inline).expect("compares")
        ),
        (Containment::Yes, Containment::Yes)
    );
    // An empty difference states that the change turned nothing away, so every moved value has
    // to be one the difference itself keeps.
    for difference in [inline.subtract(&extracted), extracted.subtract(&inline)]
        .into_iter()
        .flatten()
        .filter(|difference| difference.satisfiability() == Satisfiability::No)
    {
        let empty = validator_for(&difference.to_json_schema()).expect("builds");
        for instance in moved {
            assert!(
                !before.is_valid(instance) || after.is_valid(instance) || empty.is_valid(instance),
                "a value the change turns away fell out of the difference: {instance}"
            );
        }
    }
}

// The same bound reached through a difference the caller never wrote out.
#[test]
fn a_bound_a_difference_computed_decides_nothing() {
    let wide =
        canonicalize(&json!({"type": "string", "maxLength": 18_446_744_073_709_551_614_u64}))
            .expect("canonicalizes");
    let patterned =
        canonicalize(&json!({"type": "string", "pattern": "^a"})).expect("canonicalizes");
    assert_eq!(
        wide.covers(&patterned).expect("covers"),
        Containment::Unknown(UnknownContainmentReason::CounterexampleNotFound)
    );
}

// `A op A` is `A` however `A` is written, and the constants leave their operand alone. The
// identities are checked on the operands the caller holds, so reading a pointer through cannot
// simplify the result further than the node handed in.
#[test_case(
    &json!({"type": "object", "properties": {"q": {"anyOf": [{"type": "object", "required": ["a"]},
                                                             {"$ref": "#/$defs/t"}]}},
            "$defs": {"t": {"type": "integer", "multipleOf": 2}}});
    "a pointer under a union under a property"
)]
#[test_case(
    &json!({"$defs": {"x": {"anyOf": [{"type": "string"}, {"type": "integer"}]}}, "$ref": "#/$defs/x"});
    "a pointer at a union"
)]
#[test_case(&json!({"type": "string", "minLength": 2}); "a plain leaf")]
fn the_set_identities_keep_the_form_the_caller_holds(schema: &Value) {
    let canonical = canonicalize(schema).expect("canonicalizes");
    let nothing = canonicalize(&json!(false)).expect("canonicalizes");
    let everything = canonicalize(&json!(true)).expect("canonicalizes");

    for (law, result) in [
        ("a | a", canonical.union(&canonical)),
        ("a & a", canonical.intersect(&canonical)),
        ("a | nothing", canonical.union(&nothing)),
        ("a & everything", canonical.intersect(&everything)),
        ("a \\ nothing", canonical.subtract(&nothing)),
    ] {
        assert_eq!(result.expect("holds"), canonical, "`{law}` does not hold");
    }
    assert_eq!(
        canonical
            .subtract(&canonical)
            .expect("subtracts")
            .satisfiability(),
        Satisfiability::No
    );
    // The definitions travel with the form, so an identity never sheds the targets it still names.
    assert_eq!(
        canonical
            .intersect(&canonical)
            .expect("holds")
            .definitions()
            .len(),
        canonical.definitions().len()
    );
}

// Two pointers at one body accept the same values, so the difference returns the same result
// either way - the intersection keeps whichever form is canonical, which need not be the operand's
// own.
#[test]
fn a_difference_between_two_names_for_one_body_is_empty_either_way() {
    let named = |uri: &str| {
        canonicalize(&json!({
            "$defs": {"a": {"type": "string", "minLength": 2}, "b": {"type": "string", "minLength": 2}},
            "$ref": uri
        }))
        .expect("canonicalizes")
    };
    let (first, second) = (named("#/$defs/a"), named("#/$defs/b"));

    for difference in [first.subtract(&second), second.subtract(&first)] {
        assert_eq!(
            difference.expect("subtracts").satisfiability(),
            Satisfiability::No
        );
    }
}

// A pattern entry declares the keys it matches, so an `additionalProperties: false` does not close the map down to
// the named keys alone - those matches would be excluded with it.
#[test]
fn an_excluding_additional_schema_beside_a_pattern_map_keeps_the_keys_the_patterns_match() {
    let additional = json!({"type": "object", "additionalProperties": {"type": "integer"}});
    let patterned = json!({
        "type": "object",
        "additionalProperties": {"type": "string"},
        "patternProperties": {"^a": {"type": "integer"}}
    });
    let intersection = canonicalize(&additional)
        .expect("canonicalizes")
        .intersect(&canonicalize(&patterned).expect("canonicalizes"))
        .expect("intersects");

    assert_combination_parity(
        &additional,
        &patterned,
        &intersection,
        |left, right| left && right,
        &[
            json!({"a": 2}),
            json!({"b": 2}),
            json!({"a": "s"}),
            json!({}),
        ],
    );
}

// A requirement needs a key present to break its rule, and a leaf whose every accepted key is
// excluded leaves no slot for one - so it accepts nothing rather than the empty object. The two
// only overlap where `maxProperties` drops below what the slot check saw when it read it, which is
// what this pair reaches: the difference moves a requirement from the negation onto a leaf a
// pattern entry closed.
#[test]
fn a_difference_moving_a_requirement_onto_a_closed_leaf_agrees_with_the_validators() {
    let named_b = json!({"type": "object", "propertyNames": {"enum": ["b"]}});
    let closed = json!({
        "anyOf": [
            {"type": "object", "properties": {"a": {"type": "null"}}, "required": ["a"],
             "additionalProperties": false},
            {"type": "object", "patternProperties": {"^a": false}}
        ]
    });
    let difference = canonicalize(&closed)
        .expect("canonicalizes")
        .subtract(&canonicalize(&named_b).expect("canonicalizes"))
        .expect("subtracts");

    assert_combination_parity(
        &closed,
        &named_b,
        &difference,
        |left, right| left && !right,
        &[
            json!({"a": null}),
            json!({"a": 1}),
            json!({"b": 1}),
            json!({"b": null}),
            json!({"c": 1}),
            json!({}),
        ],
    );
}

// Under Draft 4 a member equals a value the `integer` type turns away: `{"a": 1}` and `{"a": 1.0}`
// are one member, and a schema requiring an integer takes only the first. A requirement that the
// value fail such a schema is satisfied by one of the two, so the member is accepted in part -
// reading it as satisfied outright would hand back a difference holding a value both operands
// accept.
#[test]
fn a_draft_4_member_half_a_requirement_accepts_is_not_accepted_whole() {
    let taken = json!({"$defs": {"t": {"minimum": -2, "type": "integer"}}, "enum": [{"a": 1}]});
    let removed = json!({
        "$defs": {"t": {"minimum": -2, "type": "integer"}},
        "type": "object",
        "additionalProperties": {"$ref": "#/$defs/t"}
    });
    let difference = canonical_draft4(&taken)
        .subtract(&canonical_draft4(&removed))
        .expect("subtracts");

    assert_combination_parity(
        &draft4(&taken),
        &draft4(&removed),
        &difference,
        |left, right| left && !right,
        &[
            json!({"a": 1}),
            json!({"a": 1.0}),
            json!({"a": "x"}),
            json!({}),
        ],
    );
}

// Renaming rewrites whatever holds the reference, so the result is the same wherever in a document
// the edited entry is reached from.
#[test_case(
    &json!({"$defs": {"held": {"not": {"$ref": "#/$defs/x"}}, "x": {"type": "TYPE"}},
            "$ref": "#/$defs/held"});
    "reached through a negation"
)]
#[test_case(
    &json!({"$defs": {"held": {"type": "object", "properties": {"p": {"$ref": "#/$defs/x"}}},
                      "x": {"type": "TYPE"}},
            "$ref": "#/$defs/held"});
    "reached through a property"
)]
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
#[test_case(
    &json!({"$defs": {"held": {"type": "array", "contains": {"$ref": "#/$defs/x"}},
                      "x": {"type": "TYPE"}},
            "$ref": "#/$defs/held"});
    "reached through an array requirement"
)]
#[test_case(
    &json!({"$defs": {"held": {"anyOf": [{"$ref": "#/$defs/x"}, {"type": "null"}]},
                      "x": {"type": "TYPE"}},
            "$ref": "#/$defs/held"});
    "reached through a union branch"
)]
// The rename follows the references back, so a key reached from two places is renamed once.
#[test_case(
    &json!({
        "$defs": {
            "x": {"type": "TYPE"},
            "left": {"type": "object", "properties": {"p": {"$ref": "#/$defs/x"}}},
            "right": {"type": "array", "items": {"$ref": "#/$defs/x"}},
            "both": {"anyOf": [{"$ref": "#/$defs/left"}, {"$ref": "#/$defs/right"}]},
            // Reached from nothing that is renamed, so it is left exactly as it was.
            "apart": {"not": {"type": "null"}}
        },
        "anyOf": [{"$ref": "#/$defs/both"}, {"$ref": "#/$defs/apart"}]
    });
    "reached from two entries"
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
#[test_case(
    |_| json!({"$ref": "https://example.com/shared#v"}),
    |ty| vec![(
        "https://example.com/shared",
        json!({"$id": "https://example.com/shared", "$anchor": "v", "type": ty}),
    )];
    "a resource retrieved with two bodies"
)]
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

// A requirement a negation leaves behind holds a reference of its own, which the rename rewrites
// like any other.
#[test]
fn a_rename_rewrites_the_requirements_a_negation_left() {
    let version = |pattern: &str| {
        json!({
            "$defs": {"keys": {"type": "string", "pattern": pattern},
                      "held": {"not": {"type": "object", "propertyNames": {"$ref": "#/$defs/keys"}}}},
            "$ref": "#/$defs/held"
        })
    };
    let (old, new) = (version("^a"), version("^b"));
    let difference = canonicalize(&old)
        .expect("canonicalizes")
        .subtract(&canonicalize(&new).expect("canonicalizes"))
        .expect("subtracts");
    assert_combination_parity(
        &old,
        &new,
        &difference,
        |old, new| old && !new,
        &[json!({"a": 1}), json!({"b": 1}), json!({}), json!(1)],
    );
}

// A node holding no `$ref` sees nothing of its document, so two written the same way are one schema
// whichever documents they came out of - and comparing them walks neither document.
#[test]
fn nodes_holding_no_reference_compare_across_documents() {
    let entry = |uri: &str, extra: Value| {
        let source = with_keywords(
            json!({"$defs": {uri: {"type": "string", "minLength": 2}}}),
            &extra,
        );
        canonicalize(&source)
            .expect("canonicalizes")
            .definition(&format!("#/$defs/{uri}"))
            .expect("the entry is a definition")
    };
    let here = entry("a", json!({"$ref": "#/$defs/a"}));
    let there = entry("b", json!({"$ref": "#/$defs/b"}));

    assert_eq!(here, there);
    assert_eq!(here.cmp(&there), Ordering::Equal);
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
    PatternSyntax::Ecma262,
    &json!({"const": "3"});
    "ecma 262 digit class"
)]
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
    PatternSyntax::Ecma262,
    &json!({"type": "object", "properties": {"foo": {"type": "string"}}});
    "ecma 262 exact key"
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
#[test_case(options, Containment::Yes; "default engine")]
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
#[test_case(options().with_pattern_options(PatternOptions::regex()), Satisfiability::No; "regex engine")]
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

// `fancy-regex` parses a syntax of its own, so its patterns are not compared.
#[test_case(
    &json!({"type": "string", "pattern": "^a", "not": {"pattern": "^b"}}),
    &json!({"type": "string", "pattern": "^a", "allOf": [{"not": {"pattern": "^b"}}]});
    "an excluded pattern"
)]
#[test_case(
    &json!({"type": "string", "allOf": [{"pattern": "^a"}, {"pattern": "^b"}]}),
    &json!({"type": "string", "allOf": [{"pattern": "^a"}, {"pattern": "^b"}]});
    "two required patterns"
)]
#[test_case(
    &json!({"type": "string", "anyOf": [{"pattern": "^a"}, {"pattern": "^b"}]}),
    &json!({"anyOf": [{"type": "string", "pattern": "^a"}, {"type": "string", "pattern": "^b"}]});
    "a union of patterns"
)]
fn fancy_regex_syntax_keeps_every_pattern(schema: &Value, expected: &Value) {
    let canonical = options()
        .with_pattern_options(PatternOptions::fancy_regex().syntax(PatternSyntax::Engine))
        .canonicalize(schema)
        .expect("canonicalizes");
    let mut output = canonical.to_json_schema();
    output.as_object_mut().expect("an object").remove("$schema");
    assert_eq!(&output, expected);
}

#[test]
fn engine_syntax_rejects_ecma_only_pattern() {
    let error = options()
        .with_pattern_options(PatternOptions::regex().syntax(PatternSyntax::Engine))
        .canonicalize(&json!({"pattern": r"^\cJ$"}))
        .unwrap_err();
    assert!(matches!(
        error,
        CanonicalizationError::InvalidPattern { .. }
    ));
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
#[test_case("unevaluatedItems", &json!({"prefixItems": [{"type": "integer"}]}); "items")]
#[test_case("unevaluatedProperties", &json!({"properties": {"a": {"type": "integer"}}}); "properties")]
fn unevaluated_beside_a_long_reference_chain_canonicalizes_on_small_stack(
    unevaluated: &str,
    evaluated: &Value,
) {
    let mut definitions = Map::new();
    for index in 0..CHAIN_LENGTH {
        let mut definition = evaluated.clone();
        if index + 1 < CHAIN_LENGTH {
            definition["$ref"] = json!(format!("#/$defs/L{}", index + 1));
        }
        definitions.insert(format!("L{index}"), definition);
    }
    let schema = json!({"$defs": definitions, "$ref": "#/$defs/L0", unevaluated: false});
    let mut closed = evaluated.clone();
    closed[unevaluated] = json!(false);
    let canonical = std::thread::Builder::new()
        .stack_size(SMALL_STACK_SIZE)
        .spawn(move || canonicalize(&schema).expect("canonicalizes"))
        .expect("the thread starts")
        .join()
        .expect("the thread finishes");
    assert_eq!(canonical, canonicalize(&closed).expect("canonicalizes"));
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

// Once ignored, a format without a checker restricts nothing, while one with a checker still does.
#[test_case("only-ok", false, Containment::Unknown(UnknownContainmentReason::DifferenceNotExpressible); "a format without a checker")]
#[test_case("only-ok", true, Containment::Yes; "an ignored format without a checker")]
#[test_case("email", true, Containment::No; "a format with a checker")]
fn covers_reads_an_unknown_format_as_told(
    format: &str,
    ignore_unknown_formats: bool,
    expected: Containment,
) {
    let read = |schema: &Value| {
        options()
            .should_validate_formats(true)
            .should_ignore_unknown_formats(ignore_unknown_formats)
            .canonicalize(schema)
            .expect("canonicalizes")
    };
    let outer = read(&json!({"type": "string", "format": format}));
    let inner = read(&json!({"type": "string"}));
    assert_eq!(outer.covers(&inner).expect("compares"), expected);
}

// The format stays in the output either way; ignored, it no longer keeps the value beside it.
#[test_case(false, &json!({"anyOf": [{"type": "string", "format": "only-ok"}, {"const": "nope"}]}); "a format without a checker")]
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

// The built-in checks for `date` and `uuid` have no string in common, and `ipv4` accepts no string
// longer than 15.
#[test_case(&json!({"type": "string", "allOf": [{"format": "date"}, {"format": "uuid"}]}), Satisfiability::Unknown(UnknownSatisfiabilityReason::ExampleNotFound); "two formats")]
#[test_case(&json!({"type": "string", "format": "ipv4", "minLength": 20}), Satisfiability::Unknown(UnknownSatisfiabilityReason::ExampleNotFound); "a format beside a length")]
#[test_case(&json!({"type": "string", "not": {"format": "ipv4"}}), Satisfiability::Unknown(UnknownSatisfiabilityReason::ExampleNotFound); "an excluded format")]
#[test_case(&json!({"type": "integer", "format": "ipv4"}), Satisfiability::Yes; "a check of strings on integers")]
#[test_case(&json!({"type": "integer", "not": {"format": "int32"}}), Satisfiability::Unknown(UnknownSatisfiabilityReason::UnsupportedSchema); "an excluded check of numbers")]
#[test_case(&json!({"const": 5, "format": "int32"}), Satisfiability::Unknown(UnknownSatisfiabilityReason::UnsupportedSchema); "a check of numbers beside a number")]
#[test_case(&json!({"type": ["string", "null"], "format": "int32"}), Satisfiability::Yes; "a check of numbers on other types")]
#[test_case(&json!({"const": "a", "format": "date"}), Satisfiability::Unknown(UnknownSatisfiabilityReason::UnsupportedSchema); "a check beside a string")]
#[test_case(&json!({"enum": ["a", "b"], "allOf": [{"not": {"format": "date"}}]}), Satisfiability::Unknown(UnknownSatisfiabilityReason::UnsupportedSchema); "an excluded check beside strings")]
#[test_case(&json!({"const": ["a"], "items": {"format": "date"}}), Satisfiability::Unknown(UnknownSatisfiabilityReason::UnsupportedSchema); "a check beside a string in an array")]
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

#[test_case(Draft::Draft202012, &json!({"type": "string", "format": "uuid"}); "a format the draft knows")]
#[test_case(Draft::Draft7, &json!({"type": "string", "format": "uuid"}); "a format a later draft knows")]
#[test_case(Draft::Draft202012, &json!({"type": "integer", "format": "int32"}); "a check of numbers")]
#[test_case(Draft::Draft202012, &json!({"anyOf": [{"type": "string", "format": "uuid"}, {"const": "a"}]}); "a format beside a value in another branch")]
#[test_case(Draft::Draft202012, &json!({"type": "string", "allOf": [{"not": {"format": "uuid"}}]}); "an excluded format")]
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
