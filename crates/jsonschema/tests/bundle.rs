use jsonschema::{Draft, OpenApi, ReferencingError, Registry, Retrieve, Uri};
use serde_json::{json, Value};
use std::error::Error;
use test_case::test_case;

const TEST_ROOT_URI: &str = "urn:jsonschema:test:root";

fn registry_from_resources<'a>(resources: &'a [(&str, Value)]) -> Registry<'a> {
    let mut registry = jsonschema::Registry::new();
    for (uri, schema) in resources {
        registry = registry
            .add(*uri, schema)
            .expect("resource should be accepted");
    }
    registry.prepare().expect("registry build failed")
}

fn try_bundle_with_resources(
    root: &Value,
    resources: &[(&str, Value)],
) -> Result<Value, ReferencingError> {
    let registry = registry_from_resources(resources);
    jsonschema::options()
        .with_registry(&registry)
        .with_base_uri(TEST_ROOT_URI)
        .bundle(root)
}

fn validator_with_resources(root: &Value, resources: &[(&str, Value)]) -> jsonschema::Validator {
    let registry = registry_from_resources(resources);
    jsonschema::options()
        .with_registry(&registry)
        .with_base_uri(TEST_ROOT_URI)
        .build(root)
        .expect("distributed compile failed")
}

#[cfg(all(feature = "resolve-async", not(target_arch = "wasm32")))]
mod async_tests {
    use super::*;

    #[tokio::test]
    async fn test_async_bundle_single_external_ref() {
        let schema = json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "$ref": "https://example.com/person.json"
        });
        let registry = jsonschema::Registry::new()
            .add("https://example.com/person.json", person_schema())
            .expect("resource should be accepted")
            .prepare()
            .expect("registry build failed");
        let bundled = jsonschema::async_options()
            .with_registry(&registry)
            .with_base_uri(TEST_ROOT_URI)
            .bundle(&schema)
            .await
            .expect("async bundle failed");

        assert_eq!(bundled["$ref"], json!("https://example.com/person.json"));
        let defs = bundled["$defs"].as_object().unwrap();
        assert!(!defs["https://example.com/person.json"].is_null());
    }

    #[tokio::test]
    async fn test_async_bundle_no_external_refs() {
        let schema = json!({"type": "integer", "minimum": 0});
        let bundled = jsonschema::async_bundle(&schema)
            .await
            .expect("async bundle failed");
        assert_eq!(bundled, schema);
        assert!(bundled.get("$defs").is_none());
    }

    #[tokio::test]
    async fn test_async_bundle_unresolvable_ref() {
        let schema = json!({"$ref": "https://example.com/missing.json"});
        let result = jsonschema::async_bundle(&schema).await;
        assert!(
            matches!(result, Err(ReferencingError::Unretrievable { .. })),
            "expected Unretrievable, got: {result:?}"
        );
    }
}

fn person_schema() -> Value {
    json!({
        "$id": "https://example.com/person.json",
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "type": "object",
        "properties": { "name": { "type": "string" } },
        "required": ["name"]
    })
}

#[test]
fn test_bundle_no_external_refs() {
    let schema = json!({"type": "string"});
    let bundled = jsonschema::bundle(&schema).expect("bundle failed");
    assert!(bundled.get("$defs").is_none());
    assert_eq!(bundled.get("type"), Some(&json!("string")));
}

#[test]
fn test_bundle_single_external_ref() {
    let schema = json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "$ref": "https://example.com/person.json"
    });
    let bundled = try_bundle_with_resources(
        &schema,
        &[("https://example.com/person.json", person_schema())],
    )
    .expect("bundle failed");

    // $ref MUST NOT be rewritten (spec requirement)
    assert_eq!(bundled["$ref"], json!("https://example.com/person.json"));
    let defs = bundled["$defs"].as_object().unwrap();
    assert!(!defs["https://example.com/person.json"].is_null());
    // embedded resource MUST have $id
    let embedded = &defs["https://example.com/person.json"];
    assert_eq!(embedded["$id"], json!("https://example.com/person.json"));
}

#[test]
fn test_bundle_validates_identically() {
    let schema = json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "$ref": "https://example.com/person.json"
    });
    let bundled = try_bundle_with_resources(
        &schema,
        &[("https://example.com/person.json", person_schema())],
    )
    .expect("bundle failed");

    let validator = jsonschema::validator_for(&bundled).expect("compile bundled failed");
    assert!(validator.is_valid(&json!({"name": "Alice"})));
    assert!(!validator.is_valid(&json!({"age": 30})));
}

#[test]
fn test_bundle_unresolvable_ref() {
    let schema = json!({"$ref": "https://example.com/missing.json"});
    let result = jsonschema::bundle(&schema);
    assert!(matches!(
        result,
        Err(ReferencingError::Unretrievable { .. })
    ));
}

#[test]
fn test_bundle_transitive_refs() {
    let address_schema = json!({
        "$id": "https://example.com/address.json",
        "type": "object",
        "properties": { "street": { "type": "string" } }
    });
    let person_with_address = json!({
        "$id": "https://example.com/person.json",
        "type": "object",
        "properties": {
            "name": { "type": "string" },
            "address": { "$ref": "https://example.com/address.json" }
        }
    });
    let root = json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "$ref": "https://example.com/person.json"
    });
    let bundled = try_bundle_with_resources(
        &root,
        &[
            ("https://example.com/person.json", person_with_address),
            ("https://example.com/address.json", address_schema),
        ],
    )
    .expect("bundle failed");

    let defs = bundled["$defs"].as_object().unwrap();
    assert!(
        !defs["https://example.com/person.json"].is_null(),
        "person missing"
    );
    assert!(
        !defs["https://example.com/address.json"].is_null(),
        "address missing"
    );
}

#[test]
fn test_bundle_circular_ref() {
    let node_schema = json!({
        "$id": "https://example.com/node.json",
        "type": "object",
        "properties": {
            "child": { "$ref": "https://example.com/node.json" }
        }
    });
    let root = json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "$ref": "https://example.com/node.json"
    });
    let bundled =
        try_bundle_with_resources(&root, &[("https://example.com/node.json", node_schema)])
            .expect("bundle failed");

    let defs = bundled["$defs"].as_object().unwrap();
    assert_eq!(defs.len(), 1, "node.json should appear exactly once");
    assert!(!defs["https://example.com/node.json"].is_null());
}

fn resource_with_defs() -> Value {
    json!({
        "$id": "https://example.com/a.json",
        "$defs": {"X": {"type": "string"}},
        "type": "object"
    })
}

fn resource_with_anchor() -> Value {
    json!({
        "$id": "https://example.com/a.json",
        "$defs": {"X": {"$anchor": "name", "type": "string"}},
        "type": "object"
    })
}

fn draft4_resource_with_definitions() -> Value {
    json!({
        "$schema": "http://json-schema.org/draft-04/schema#",
        "id": "https://example.com/a.json",
        "definitions": {"X": {"type": "string"}},
        "type": "object"
    })
}

// A `$ref` with a JSON pointer fragment embeds the whole referenced resource and stays unchanged.
#[test_case(
    &json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "properties": {"p": {"$ref": "https://example.com/a.json#/$defs/X"}}
    }),
    &resource_with_defs(),
    &json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "properties": {"p": {"$ref": "https://example.com/a.json#/$defs/X"}},
        "$defs": {"https://example.com/a.json": resource_with_defs()}
    }),
    &json!({"p": "text"}),
    &json!({"p": {}});
    "pointer fragment"
)]
#[test_case(
    &json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "properties": {
            "p": {"$ref": "https://example.com/a.json#/$defs/X"},
            "w": {"$ref": "https://example.com/a.json"}
        }
    }),
    &resource_with_defs(),
    &json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "properties": {
            "p": {"$ref": "https://example.com/a.json#/$defs/X"},
            "w": {"$ref": "https://example.com/a.json"}
        },
        "$defs": {"https://example.com/a.json": resource_with_defs()}
    }),
    &json!({"p": "text", "w": {}}),
    &json!({"w": "text"});
    "pointer fragment before whole resource"
)]
#[test_case(
    &json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "properties": {
            "a": {"$ref": "https://example.com/a.json"},
            "b": {"$ref": "https://example.com/a.json#/$defs/X"}
        }
    }),
    &resource_with_defs(),
    &json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "properties": {
            "a": {"$ref": "https://example.com/a.json"},
            "b": {"$ref": "https://example.com/a.json#/$defs/X"}
        },
        "$defs": {"https://example.com/a.json": resource_with_defs()}
    }),
    &json!({"a": {}, "b": "text"}),
    &json!({"b": {}});
    "whole resource before pointer fragment"
)]
#[test_case(
    &json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "$id": "https://example.com/root.json",
        "properties": {"p": {"$ref": "a.json#/$defs/X"}}
    }),
    &resource_with_defs(),
    &json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "$id": "https://example.com/root.json",
        "properties": {"p": {"$ref": "a.json#/$defs/X"}},
        "$defs": {"https://example.com/a.json": resource_with_defs()}
    }),
    &json!({"p": "text"}),
    &json!({"p": {}});
    "relative reference"
)]
#[test_case(
    &json!({
        "$schema": "http://json-schema.org/draft-04/schema#",
        "properties": {"p": {"$ref": "https://example.com/a.json#/definitions/X"}}
    }),
    &draft4_resource_with_definitions(),
    &json!({
        "$schema": "http://json-schema.org/draft-04/schema#",
        "properties": {"p": {"$ref": "https://example.com/a.json#/definitions/X"}},
        "definitions": {"https://example.com/a.json": draft4_resource_with_definitions()}
    }),
    &json!({"p": "text"}),
    &json!({"p": {}});
    "draft 4"
)]
#[test_case(
    &json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "properties": {
            "p": {"$ref": "https://example.com/a.json#name"},
            "w": {"$ref": "https://example.com/a.json"}
        }
    }),
    &resource_with_anchor(),
    &json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "properties": {
            "p": {"$ref": "https://example.com/a.json#name"},
            "w": {"$ref": "https://example.com/a.json"}
        },
        "$defs": {"https://example.com/a.json": resource_with_anchor()}
    }),
    &json!({"p": "text", "w": {}}),
    &json!({"w": "text"});
    "anchor fragment before whole resource"
)]
fn test_bundle_fragment_qualified_external_ref(
    root: &Value,
    resource: &Value,
    expected: &Value,
    valid: &Value,
    invalid: &Value,
) {
    let resources = [("https://example.com/a.json", resource.clone())];
    let bundled = try_bundle_with_resources(root, &resources).expect("bundle failed");
    assert_eq!(&bundled, expected);
    assert_bundle_parity(
        root,
        &resources,
        std::slice::from_ref(valid),
        std::slice::from_ref(invalid),
    );
}

// A boolean resource cannot hold `$id`, so it is embedded as the object schema it equals.
#[test_case(
    &json!(false),
    &json!({"$id": "https://example.com/a.json", "not": {}}),
    &[json!({})],
    &[json!({"p": 1})];
    "false"
)]
#[test_case(
    &json!(true),
    &json!({"$id": "https://example.com/a.json"}),
    &[json!({"p": 1})],
    &[];
    "true"
)]
fn test_bundle_boolean_resource(
    resource: &Value,
    embedded: &Value,
    valid: &[Value],
    invalid: &[Value],
) {
    let root = json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "properties": {"p": {"$ref": "https://example.com/a.json"}}
    });
    let resources = [("https://example.com/a.json", resource.clone())];
    let bundled = try_bundle_with_resources(&root, &resources).expect("bundle failed");
    assert_eq!(
        bundled,
        json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "properties": {"p": {"$ref": "https://example.com/a.json"}},
            "$defs": {"https://example.com/a.json": embedded}
        })
    );
    assert_bundle_parity(&root, &resources, valid, invalid);
}

// A relative `$ref` inside an embedded document pulls in its target.
#[test]
fn test_bundle_relative_ref_inside_external_schema() {
    // address.json uses a relative $ref to country.json
    let country_schema = json!({
        "$id": "https://example.com/schemas/country.json",
        "type": "string",
        "enum": ["US", "UK", "CA"]
    });
    let address_schema = json!({
        "$id": "https://example.com/schemas/address.json",
        "type": "object",
        "properties": {
            "street": { "type": "string" },
            "country": { "$ref": "country.json" }
        }
    });
    let root = json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "$ref": "https://example.com/schemas/address.json"
    });
    let bundled = try_bundle_with_resources(
        &root,
        &[
            ("https://example.com/schemas/address.json", address_schema),
            ("https://example.com/schemas/country.json", country_schema),
        ],
    )
    .expect("bundle failed");

    let defs = bundled["$defs"].as_object().unwrap();
    assert!(
        !defs["https://example.com/schemas/address.json"].is_null(),
        "address missing"
    );
    assert!(
        !defs["https://example.com/schemas/country.json"].is_null(),
        "country missing (transitive)"
    );
}

#[test]
fn test_bundle_inner_ref_not_rewritten() {
    // `$ref` values inside embedded schemas stay as written; the spec requires it.
    let leaf = json!({ "$id": "https://example.com/leaf", "type": "number", "minimum": 0 });
    let middle = json!({ "$id": "https://example.com/middle", "$ref": "https://example.com/leaf", "maximum": 100 });
    let root = json!({ "$schema": "https://json-schema.org/draft/2020-12/schema", "$ref": "https://example.com/middle" });

    let bundled = try_bundle_with_resources(
        &root,
        &[
            ("https://example.com/leaf", leaf),
            ("https://example.com/middle", middle),
        ],
    )
    .expect("bundle failed");

    assert_eq!(
        bundled["$ref"],
        json!("https://example.com/middle"),
        "root $ref must not be rewritten"
    );
    assert_eq!(
        bundled["$defs"]["https://example.com/middle"]["$ref"],
        json!("https://example.com/leaf"),
        "inner $ref inside embedded resource must not be rewritten"
    );
}

#[test]
fn test_bundle_resolves_ref_with_nested_id_scope() {
    let nested_dependency = json!({
        "$id": "https://example.com/A/b.json",
        "type": "integer"
    });
    let root = json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "$defs": {
            "A": {
                "$id": "https://example.com/A/",
                "$ref": "b.json"
            }
        }
    });

    let bundled = try_bundle_with_resources(
        &root,
        &[("https://example.com/A/b.json", nested_dependency)],
    )
    .expect("bundle failed");

    let defs = bundled["$defs"].as_object().unwrap();
    assert!(!defs["A"].is_null());
    assert!(
        !defs["https://example.com/A/b.json"].is_null(),
        "nested dependency was not embedded"
    );
}

#[test_case("http://json-schema.org/draft-04/schema#", "id", "definitions"; "draft 4")]
#[test_case("http://json-schema.org/draft-07/schema#", "$id", "definitions"; "draft 7")]
#[test_case("https://json-schema.org/draft/2020-12/schema", "$id", "$defs"; "draft 2020-12")]
fn test_bundle_embeds_resource_with_relative_id_under_its_absolute_uri(
    dialect: &str,
    id_keyword: &str,
    definitions: &str,
) {
    let root = json!({"$schema": dialect, "allOf": [{"$ref": "https://example.com/api/count"}]});
    let resources = [(
        "https://example.com/api/root",
        json!({
            "$schema": dialect,
            definitions: {"count": {id_keyword: "count", "type": "integer"}}
        }),
    )];

    let bundled = try_bundle_with_resources(&root, &resources).expect("bundle failed");

    assert_eq!(
        bundled[definitions],
        json!({
            "https://example.com/api/count": {
                id_keyword: "https://example.com/api/count",
                "type": "integer"
            }
        })
    );
    assert_bundle_parity(&root, &resources, &[json!(1)], &[json!("a")]);
}

#[test_case("http://json-schema.org/draft-04/schema#", "http://json-schema.org/draft-04/schema#", "id", &json!(5); "draft 4")]
#[test_case("http://json-schema.org/draft-06/schema#", "http://json-schema.org/draft-06/schema#", "$id", &json!(5); "draft 6")]
#[test_case("http://json-schema.org/draft-07/schema#", "http://json-schema.org/draft-07/schema#", "$id", &json!(5); "draft 7")]
#[test_case("https://json-schema.org/draft/2019-09/schema", "https://json-schema.org/draft/2019-09/schema", "$id", &json!(5); "draft 2019-09")]
#[test_case("https://json-schema.org/draft/2020-12/schema", "https://json-schema.org/draft/2020-12/schema", "$id", &json!(5); "draft 2020-12")]
#[test_case("https://json-schema.org/draft/2020-12/schema", "https://json-schema.org/draft/2020-12/schema", "$id", &json!(null); "null")]
#[test_case("http://json-schema.org/draft-07/schema#", "http://json-schema.org/draft-04/schema#", "id", &json!(5); "draft 4 in draft 7")]
#[test_case("http://json-schema.org/draft-04/schema#", "http://json-schema.org/draft-07/schema#", "$id", &json!(5); "draft 7 in draft 4")]
fn test_bundle_embeds_resource_whose_id_is_not_a_string(
    root_dialect: &str,
    dialect: &str,
    id_keyword: &str,
    id: &Value,
) {
    let resources = [(
        "https://example.com/count",
        json!({"$schema": dialect, id_keyword: id, "type": "integer"}),
    )];
    let root = json!({
        "$schema": root_dialect,
        "properties": {"count": {"$ref": "https://example.com/count"}}
    });

    assert_bundle_parity(
        &root,
        &resources,
        &[json!({"count": 1})],
        &[json!({"count": "a"})],
    );
}

// In Drafts 4-7 an identifier that is only a fragment names an anchor, and the resource has no URI.
#[test_case("http://json-schema.org/draft-04/schema#", "http://json-schema.org/draft-04/schema#", "id"; "draft 4")]
#[test_case("http://json-schema.org/draft-06/schema#", "http://json-schema.org/draft-06/schema#", "$id"; "draft 6")]
#[test_case("http://json-schema.org/draft-07/schema#", "http://json-schema.org/draft-07/schema#", "$id"; "draft 7")]
#[test_case("http://json-schema.org/draft-07/schema#", "http://json-schema.org/draft-04/schema#", "id"; "draft 4 in draft 7")]
#[test_case("http://json-schema.org/draft-04/schema#", "http://json-schema.org/draft-07/schema#", "$id"; "draft 7 in draft 4")]
#[test_case("https://json-schema.org/draft/2020-12/schema", "http://json-schema.org/draft-04/schema#", "id"; "draft 4 in draft 2020-12")]
#[test_case("https://json-schema.org/draft/2020-12/schema", "http://json-schema.org/draft-07/schema#", "$id"; "draft 7 in draft 2020-12")]
fn test_bundle_embeds_resource_whose_id_is_only_a_fragment(
    root_dialect: &str,
    dialect: &str,
    id_keyword: &str,
) {
    let resources = [(
        "https://example.com/tree",
        json!({
            "$schema": dialect,
            id_keyword: "#tree",
            "type": "object",
            "properties": {"child": {"$ref": "#tree"}},
            "definitions": {"name": {"type": "string"}}
        }),
    )];
    let root = json!({
        "$schema": root_dialect,
        "properties": {
            "whole": {"$ref": "https://example.com/tree"},
            "anchor": {"$ref": "https://example.com/tree#tree"},
            "pointer": {"$ref": "https://example.com/tree#/definitions/name"}
        }
    });

    assert_bundle_parity(
        &root,
        &resources,
        &[json!({"whole": {"child": {}}, "anchor": {"child": {}}, "pointer": "name"})],
        &[
            json!({"whole": {"child": 1}}),
            json!({"anchor": {"child": 1}}),
            json!({"pointer": 1}),
        ],
    );
}

#[test_case("#count"; "only a fragment")]
#[test_case("https://example.com/count#count"; "uri and a fragment")]
fn test_bundle_keeps_the_anchor_in_an_id(identifier: &str) {
    let dialect = "http://json-schema.org/draft-07/schema#";
    let root = json!({"$schema": dialect, "allOf": [{"$ref": "https://example.com/count#count"}]});
    let resources = [(
        "https://example.com/count",
        json!({"$schema": dialect, "$id": identifier, "type": "integer"}),
    )];

    let bundled = try_bundle_with_resources(&root, &resources).expect("bundle failed");

    assert_eq!(
        bundled,
        json!({
            "$schema": dialect,
            "allOf": [{"$ref": "https://example.com/count#count"}],
            "definitions": {
                "https://example.com/count": {
                    "$schema": dialect,
                    "$id": "https://example.com/count",
                    "type": "integer",
                    "definitions": {
                        "https://example.com/count#count": {"$id": "#count", "allOf": [{"$ref": "#"}]}
                    }
                }
            }
        })
    );
}

#[test]
fn test_bundle_replaces_a_pointer_in_an_id() {
    let dialect = "http://json-schema.org/draft-07/schema#";
    let root = json!({"$schema": dialect, "allOf": [{"$ref": "https://example.com/count"}]});
    let resources = [(
        "https://example.com/count",
        json!({"$schema": dialect, "$id": "https://example.com/count#/definitions/count", "type": "integer"}),
    )];

    let bundled = try_bundle_with_resources(&root, &resources).expect("bundle failed");

    assert_eq!(
        bundled,
        json!({
            "$schema": dialect,
            "allOf": [{"$ref": "https://example.com/count"}],
            "definitions": {
                "https://example.com/count": {
                    "$schema": dialect,
                    "$id": "https://example.com/count",
                    "type": "integer"
                }
            }
        })
    );
}

// From Draft 2019-09 on, `$id` names no anchor, so the fragment is not kept.
#[test_case("https://json-schema.org/draft/2019-09/schema"; "draft 2019-09")]
#[test_case("https://json-schema.org/draft/2020-12/schema"; "draft 2020-12")]
fn test_bundle_drops_an_id_that_is_only_a_fragment(dialect: &str) {
    let root = json!({"$schema": dialect, "allOf": [{"$ref": "https://example.com/count"}]});
    let resources = [(
        "https://example.com/count",
        json!({"$schema": dialect, "$id": "#count", "type": "integer"}),
    )];

    let bundled = try_bundle_with_resources(&root, &resources).expect("bundle failed");

    assert_eq!(
        bundled,
        json!({
            "$schema": dialect,
            "allOf": [{"$ref": "https://example.com/count"}],
            "$defs": {
                "https://example.com/count": {
                    "$schema": dialect,
                    "$id": "https://example.com/count",
                    "type": "integer"
                }
            }
        })
    );
}

fn named_schema() -> Value {
    json!({
        "$id": "https://example.com/api/root",
        "minLength": 1,
        "$defs": {"name": {"$anchor": "name", "minLength": 1}}
    })
}

#[test_case("https://example.com/schema.json", "https://example.com/api/root"; "whole resource")]
#[test_case("https://example.com/schema.json#/$defs/name", "https://example.com/api/root#/$defs/name"; "json pointer")]
#[test_case("https://example.com/schema.json#name", "https://example.com/api/root#name"; "anchor")]
#[test_case("schema.json#name", "https://example.com/api/root#name"; "relative")]
fn test_bundle_points_reference_by_another_uri_at_the_id_of_its_resource(
    reference: &str,
    expected: &str,
) {
    let root = json!({"$id": "https://example.com/main.json", "type": "string", "$ref": reference});
    let resources = [("https://example.com/schema.json", named_schema())];

    let bundled = try_bundle_with_resources(&root, &resources).expect("bundle failed");

    assert_eq!(
        bundled,
        json!({
            "$id": "https://example.com/main.json",
            "type": "string",
            "$ref": expected,
            "$defs": {"https://example.com/api/root": named_schema()}
        })
    );
    assert_bundle_parity(&root, &resources, &[json!("a")], &[json!(""), json!(1)]);
}

// Only a `$ref` keyword is a reference; the same text in a keyword value is data
#[test]
fn test_bundle_points_every_reference_by_another_uri_at_the_id_of_its_resource() {
    let root = json!({
        "allOf": [
            {"$ref": "https://example.com/schema.json#name"},
            {"$ref": "https://example.com/schema.json"}
        ],
        "default": {"$ref": "https://example.com/schema.json"}
    });
    let resources = [("https://example.com/schema.json", named_schema())];

    let bundled = try_bundle_with_resources(&root, &resources).expect("bundle failed");

    assert_eq!(
        bundled,
        json!({
            "allOf": [
                {"$ref": "https://example.com/api/root#name"},
                {"$ref": "https://example.com/api/root"}
            ],
            "default": {"$ref": "https://example.com/schema.json"},
            "$defs": {"https://example.com/api/root": named_schema()}
        })
    );
    assert_bundle_parity(&root, &resources, &[json!("a")], &[json!("")]);
}

#[test]
fn test_bundle_points_reference_by_another_uri_inside_embedded_resource_at_its_id() {
    let root = json!({"$ref": "https://example.com/api/tree"});
    let tree = |child: &str| {
        json!({
            "$id": "https://example.com/api/tree",
            "type": "object",
            "properties": {"child": {"$ref": child}}
        })
    };
    let resources = [(
        "https://example.com/tree.json",
        tree("https://example.com/tree.json"),
    )];

    let bundled = try_bundle_with_resources(&root, &resources).expect("bundle failed");

    assert_eq!(
        bundled,
        json!({
            "$ref": "https://example.com/api/tree",
            "$defs": {"https://example.com/api/tree": tree("https://example.com/api/tree")}
        })
    );
    assert_bundle_parity(
        &root,
        &resources,
        &[json!({"child": {"child": {}}})],
        &[json!({"child": 1}), json!({"child": {"child": 1}})],
    );
}

#[test]
fn test_bundle_points_reference_at_the_absolute_form_of_a_relative_id() {
    let root = json!({"$ref": "https://example.com/schemas/schema.json"});
    let resources = [(
        "https://example.com/schemas/schema.json",
        json!({"$id": "api/root", "type": "string"}),
    )];

    let bundled = try_bundle_with_resources(&root, &resources).expect("bundle failed");

    assert_eq!(
        bundled,
        json!({
            "$ref": "https://example.com/schemas/api/root",
            "$defs": {"https://example.com/schemas/api/root": {
                "$id": "https://example.com/schemas/api/root",
                "type": "string"
            }}
        })
    );
    assert_bundle_parity(&root, &resources, &[json!("a")], &[json!(1)]);
}

fn tree_schema() -> Value {
    json!({
        "$id": "https://example.com/api/tree",
        "$dynamicAnchor": "node",
        "type": "string",
        "$defs": {"list": {"type": "array", "items": {"$dynamicRef": "#node"}}}
    })
}

#[test_case("https://example.com/api/tree#node", &json!("a"), &json!(1); "dynamic anchor")]
#[test_case("https://example.com/api/tree", &json!("a"), &json!(1); "whole resource")]
#[test_case("https://example.com/api/tree#/$defs/list", &json!(["a"]), &json!([1]); "json pointer")]
fn test_bundle_embeds_resource_of_dynamic_reference(
    reference: &str,
    valid: &Value,
    invalid: &Value,
) {
    let root = json!({"$dynamicRef": reference});
    let resources = [("https://example.com/api/tree", tree_schema())];

    let bundled = try_bundle_with_resources(&root, &resources).expect("bundle failed");

    assert_eq!(
        bundled,
        json!({
            "$dynamicRef": reference,
            "$defs": {"https://example.com/api/tree": tree_schema()}
        })
    );
    assert_bundle_parity(
        &root,
        &resources,
        std::slice::from_ref(valid),
        std::slice::from_ref(invalid),
    );
}

#[test_case("https://example.com/api/remote.json"; "whole resource")]
#[test_case("https://example.com/api/remote.json#node"; "dynamic anchor")]
fn test_bundle_embeds_resource_with_dynamic_reference_and_directory_id(reference: &str) {
    assert_bundle_parity(
        &json!({"$dynamicRef": reference}),
        &[(
            "https://example.com/api/remote.json",
            json!({
                "$id": "tree/",
                "$dynamicAnchor": "node",
                "type": ["array", "string"],
                "items": {"$dynamicRef": "#node"}
            }),
        )],
        &[json!([["a"]])],
        &[json!([[1]])],
    );
}

#[test]
fn test_bundle_points_dynamic_reference_by_another_uri_at_the_id_of_its_resource() {
    let root = json!({"$dynamicRef": "https://example.com/tree.json#node"});
    let resources = [("https://example.com/tree.json", tree_schema())];

    let bundled = try_bundle_with_resources(&root, &resources).expect("bundle failed");

    assert_eq!(
        bundled,
        json!({
            "$dynamicRef": "https://example.com/api/tree#node",
            "$defs": {"https://example.com/api/tree": tree_schema()}
        })
    );
    assert_bundle_parity(&root, &resources, &[json!("a")], &[json!(1)]);
}

// Before draft 2020-12 `$dynamicRef` is not a keyword
#[test]
fn test_bundle_ignores_dynamic_reference_in_draft_2019_09() {
    let root = json!({
        "$schema": "https://json-schema.org/draft/2019-09/schema",
        "$dynamicRef": "https://example.com/missing.json"
    });

    let bundled = try_bundle_with_resources(&root, &[]).expect("bundle failed");

    assert_eq!(bundled, root);
}

// A resource that already lives in the root document is referenced in place, not copied
#[test_case("child/" ; "relative")]
#[test_case("https://example.com/root/child/" ; "absolute")]
fn test_bundle_ref_to_resource_inside_root(id: &str) {
    let dependency = json!({"type": "integer"});
    let root = json!({
        "$id": "https://example.com/root/",
        "$ref": "child/",
        "$defs": {"child": {"$id": id, "allOf": [{"$ref": "dependency"}]}}
    });
    let resources = [("https://example.com/root/child/dependency", dependency)];

    let bundled = try_bundle_with_resources(&root, &resources).expect("bundle failed");

    assert_eq!(
        bundled,
        json!({
            "$id": "https://example.com/root/",
            "$ref": "child/",
            "$defs": {
                "child": {"$id": id, "allOf": [{"$ref": "dependency"}]},
                "https://example.com/root/child/dependency": {
                    "$id": "https://example.com/root/child/dependency",
                    "type": "integer"
                }
            }
        })
    );
    assert_bundle_parity(&root, &resources, &[json!(1)], &[json!("a")]);
}

#[test]
fn test_bundle_ignores_ref_inside_const_annotation_payload() {
    let schema = json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "const": {
            "$ref": "https://example.com/not-a-schema"
        }
    });

    let bundled = jsonschema::bundle(&schema).expect("bundle failed");
    assert_eq!(bundled, schema);
    assert!(bundled.get("$defs").is_none());
}

#[test]
fn test_bundle_supports_legacy_drafts_using_definitions() {
    for schema_uri in [
        "http://json-schema.org/draft-04/schema#",
        "http://json-schema.org/draft-06/schema#",
        "http://json-schema.org/draft-07/schema#",
    ] {
        let schema = json!({
            "$schema": schema_uri,
            "$ref": "https://example.com/person.json"
        });
        let bundled = try_bundle_with_resources(
            &schema,
            &[(
                "https://example.com/person.json",
                json!({
                    "$id": "https://example.com/person.json",
                    "$schema": schema_uri,
                    "type": "object",
                    "properties": { "name": { "type": "string" } }
                }),
            )],
        )
        .expect("bundle failed");

        assert!(
            bundled.get("$defs").is_none(),
            "unexpected $defs for {schema_uri}"
        );
        let definitions = bundled["definitions"].as_object().unwrap();
        assert!(
            !definitions["https://example.com/person.json"].is_null(),
            "missing bundled resource for {schema_uri}"
        );
    }
}

#[test]
fn test_bundle_draft4_embedded_resource_uses_id_keyword() {
    let root = json!({
        "$schema": "http://json-schema.org/draft-04/schema#",
        "$ref": "https://example.com/integer.json"
    });
    let bundled = try_bundle_with_resources(
        &root,
        &[(
            "https://example.com/integer.json",
            json!({
                "$schema": "http://json-schema.org/draft-04/schema#",
                "type": "integer"
            }),
        )],
    )
    .expect("bundle failed");

    let embedded = &bundled["definitions"]["https://example.com/integer.json"];
    assert_eq!(embedded["id"], json!("https://example.com/integer.json"));
    assert!(embedded["$id"].is_null());
}

#[test]
fn test_parity_legacy_drafts() {
    for schema_uri in [
        "http://json-schema.org/draft-04/schema#",
        "http://json-schema.org/draft-06/schema#",
        "http://json-schema.org/draft-07/schema#",
    ] {
        let root = json!({
            "$schema": schema_uri,
            "$ref": "https://example.com/legacy-non-negative.json"
        });
        let external = json!({
            "$schema": schema_uri,
            "type": "integer",
            "minimum": 0
        });

        assert_bundle_parity(
            &root,
            &[("https://example.com/legacy-non-negative.json", external)],
            &[json!(0), json!(5)],
            &[json!(-1), json!("x"), json!(1.5)],
        );
    }
}

#[test]
fn test_parity_mixed_root_draft7_external_draft4() {
    let root = json!({
        "$schema": "http://json-schema.org/draft-07/schema#",
        "$ref": "https://example.com/mixed-schema.json"
    });
    let external = json!({
        "$schema": "http://json-schema.org/draft-04/schema#",
        "type": "integer",
        "minimum": 0
    });

    assert_bundle_parity(
        &root,
        &[("https://example.com/mixed-schema.json", external)],
        &[json!(0), json!(10)],
        &[json!(-1), json!("oops"), json!(1.2)],
    );
}

#[test]
fn test_parity_mixed_root_draft4_external_draft7() {
    let root = json!({
        "$schema": "http://json-schema.org/draft-04/schema#",
        "$ref": "https://example.com/mixed-schema.json"
    });
    let external = json!({
        "$schema": "http://json-schema.org/draft-07/schema#",
        "type": "integer",
        "minimum": 0
    });

    assert_bundle_parity(
        &root,
        &[("https://example.com/mixed-schema.json", external)],
        &[json!(0), json!(10)],
        &[json!(-1), json!("oops"), json!(1.2)],
    );
}

#[test]
fn test_parity_mixed_root_draft4_external_draft7_const() {
    let root = json!({
        "$schema": "http://json-schema.org/draft-04/schema#",
        "$ref": "https://example.com/mixed-const.json"
    });
    let external = json!({
        "$schema": "http://json-schema.org/draft-07/schema#",
        "const": 1
    });

    assert_bundle_parity(
        &root,
        &[("https://example.com/mixed-const.json", external)],
        &[json!(1)],
        &[json!(2)],
    );
}

#[test]
fn test_bundle_202012_reuses_existing_definitions_container() {
    let root = json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "type": "object",
        "properties": {
            "local": { "$ref": "#/definitions/localInt" },
            "external": { "$ref": "https://example.com/ext.json" }
        },
        "definitions": {
            "localInt": { "type": "integer" }
        }
    });
    let external = json!({
        "$id": "https://example.com/ext.json",
        "type": "string"
    });

    let bundled = try_bundle_with_resources(&root, &[("https://example.com/ext.json", external)])
        .expect("bundle failed");

    assert!(bundled.get("$defs").is_none(), "unexpected $defs created");
    let definitions = bundled["definitions"].as_object().unwrap();
    assert!(!definitions["localInt"].is_null());
    assert!(!definitions["https://example.com/ext.json"].is_null());

    let validator = jsonschema::validator_for(&bundled).expect("bundled compile failed");
    assert!(validator.is_valid(&json!({"local": 1, "external": "ok"})));
    assert!(!validator.is_valid(&json!({"local": "x", "external": "ok"})));
}

#[test]
fn test_bundle_draft7_keeps_existing_defs_but_adds_definitions_for_resolution() {
    let root = json!({
        "$schema": "http://json-schema.org/draft-07/schema#",
        "$ref": "https://example.com/ext.json",
        "$defs": {
            "kept": { "type": "string" }
        }
    });

    let bundled = try_bundle_with_resources(
        &root,
        &[(
            "https://example.com/ext.json",
            json!({
                "$schema": "http://json-schema.org/draft-07/schema#",
                "type": "integer"
            }),
        )],
    )
    .expect("bundle failed");

    assert!(bundled["$defs"].is_object(), "existing $defs should stay");
    assert!(
        !bundled["definitions"]["https://example.com/ext.json"].is_null(),
        "draft-07 bundles must embed into definitions for resolvability"
    );

    let validator = jsonschema::validator_for(&bundled).expect("bundled compile failed");
    assert!(validator.is_valid(&json!(1)));
    assert!(!validator.is_valid(&json!("x")));
}

fn assert_bundle_parity(
    root: &Value,
    resources: &[(&str, Value)],
    valid_instances: &[Value],
    invalid_instances: &[Value],
) {
    let distributed = validator_with_resources(root, resources);
    let bundled = try_bundle_with_resources(root, resources).expect("bundle failed");
    let bundled_validator = jsonschema::validator_for(&bundled).expect("bundled compile failed");

    for instance in valid_instances {
        assert!(
            distributed.is_valid(instance),
            "distributed rejected valid: {instance}"
        );
        assert!(
            bundled_validator.is_valid(instance),
            "bundled rejected valid: {instance}"
        );
    }
    for instance in invalid_instances {
        assert!(
            !distributed.is_valid(instance),
            "distributed accepted invalid: {instance}"
        );
        assert!(
            !bundled_validator.is_valid(instance),
            "bundled accepted invalid: {instance}"
        );
    }
}

// The example from <https://json-schema.org/blog/posts/bundling-json-schema-compound-documents>.
#[test]
fn test_parity_blog_post_integer_non_negative() {
    let integer = json!({
        "$id": "https://example.com/integer",
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "type": "integer"
    });
    let non_negative = json!({
        "$id": "https://example.com/non-negative",
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "$ref": "https://example.com/integer",
        "minimum": 0
    });
    let root = json!({
        "$id": "https://example.com/root",
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "$ref": "https://example.com/non-negative"
    });

    assert_bundle_parity(
        &root,
        &[
            ("https://example.com/integer", integer),
            ("https://example.com/non-negative", non_negative),
        ],
        &[json!(5), json!(0), json!(100)],
        &[json!(-1), json!("hello"), json!(1.5)],
    );
}

#[test]
fn test_parity_nested_object_refs() {
    let address = json!({
        "$id": "https://example.com/address",
        "type": "object",
        "properties": {
            "street": { "type": "string" },
            "city": { "type": "string" }
        },
        "required": ["street", "city"]
    });
    let person = json!({
        "$id": "https://example.com/person",
        "type": "object",
        "properties": {
            "name": { "type": "string" },
            "address": { "$ref": "https://example.com/address" }
        },
        "required": ["name"]
    });
    let root = json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "$ref": "https://example.com/person"
    });

    assert_bundle_parity(
        &root,
        &[
            ("https://example.com/address", address),
            ("https://example.com/person", person),
        ],
        &[
            json!({"name": "Alice"}),
            json!({"name": "Bob", "address": {"street": "1 Main St", "city": "NYC"}}),
        ],
        &[
            json!({"address": {"street": "x", "city": "y"}}), // missing name
            json!({"name": "Alice", "address": {"street": "x"}}), // address missing city
        ],
    );
}

// Bundling into a root that has `$defs` keeps its own entries.
#[test]
fn test_parity_merge_with_existing_defs() {
    let external = json!({
        "$id": "https://example.com/string-type",
        "type": "string"
    });
    let root = json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "type": "object",
        "properties": {
            "a": { "$ref": "#/$defs/local" },
            "b": { "$ref": "https://example.com/string-type" }
        },
        "$defs": {
            "local": { "type": "integer" }
        }
    });

    assert_bundle_parity(
        &root,
        &[("https://example.com/string-type", external)],
        &[json!({"a": 1, "b": "hello"})],
        &[json!({"a": "x", "b": "hello"}), json!({"a": 1, "b": 42})],
    );
}

const DRAFT_4: &str = "http://json-schema.org/draft-04/schema#";
const DRAFT_7: &str = "http://json-schema.org/draft-07/schema#";
const DRAFT_202012: &str = "https://json-schema.org/draft/2020-12/schema";
const COUNT_URI: &str = "https://example.com/count";
const META_URI: &str = "https://example.com/meta";

// The definition keeps its name, because other references may point at it.
#[test_case(
    &json!({"$schema": DRAFT_4, "allOf": [{"$ref": COUNT_URI}], "definitions": {COUNT_URI: {"type": "string"}}}),
    &json!({"$schema": DRAFT_4, "type": "integer"}),
    &json!({"definitions": {
        COUNT_URI: {"type": "string"},
        "https://example.com/count_2": {"$schema": DRAFT_4, "id": COUNT_URI, "type": "integer"}
    }});
    "draft 4"
)]
#[test_case(
    &json!({"$schema": DRAFT_7, "allOf": [{"$ref": COUNT_URI}], "definitions": {COUNT_URI: {"type": "string"}}}),
    &json!({"$schema": DRAFT_7, "type": "integer"}),
    &json!({"definitions": {
        COUNT_URI: {"type": "string"},
        "https://example.com/count_2": {"$schema": DRAFT_7, "$id": COUNT_URI, "type": "integer"}
    }});
    "draft 7"
)]
#[test_case(
    &json!({"allOf": [{"$ref": COUNT_URI}], "$defs": {COUNT_URI: {"type": "string"}}}),
    &json!({"type": "integer"}),
    &json!({"$defs": {
        COUNT_URI: {"type": "string"},
        "https://example.com/count_2": {"$id": COUNT_URI, "type": "integer"}
    }});
    "draft 2020-12"
)]
#[test_case(
    &json!({"allOf": [{"$ref": COUNT_URI}], "definitions": {COUNT_URI: {"type": "string"}}}),
    &json!({"type": "integer"}),
    &json!({"definitions": {
        COUNT_URI: {"type": "string"},
        "https://example.com/count_2": {"$id": COUNT_URI, "type": "integer"}
    }});
    "definitions in draft 2020-12"
)]
#[test_case(
    &json!({"allOf": [{"$ref": COUNT_URI}], "$defs": {COUNT_URI: true}}),
    &json!({"type": "integer"}),
    &json!({"$defs": {
        COUNT_URI: true,
        "https://example.com/count_2": {"$id": COUNT_URI, "type": "integer"}
    }});
    "boolean definition"
)]
#[test_case(
    &json!({"allOf": [{"$ref": COUNT_URI}], "$defs": {COUNT_URI: {"type": "integer"}}}),
    &json!({"type": "integer"}),
    &json!({"$defs": {
        COUNT_URI: {"type": "integer"},
        "https://example.com/count_2": {"$id": COUNT_URI, "type": "integer"}
    }});
    "definition without the identifier"
)]
#[test_case(
    &json!({"allOf": [{"$ref": COUNT_URI}], "$defs": {COUNT_URI: {"$id": "https://example.com/name", "type": "string"}}}),
    &json!({"type": "integer"}),
    &json!({"$defs": {
        COUNT_URI: {"$id": "https://example.com/name", "type": "string"},
        "https://example.com/count_2": {"$id": COUNT_URI, "type": "integer"}
    }});
    "definition with another identifier"
)]
#[test_case(
    &json!({
        "allOf": [{"$ref": COUNT_URI}],
        "$defs": {COUNT_URI: {"type": "string"}, "https://example.com/count_2": {"type": "string"}}
    }),
    &json!({"type": "integer"}),
    &json!({"$defs": {
        COUNT_URI: {"type": "string"},
        "https://example.com/count_2": {"type": "string"},
        "https://example.com/count_3": {"$id": COUNT_URI, "type": "integer"}
    }});
    "next name taken"
)]
fn test_bundle_embeds_resource_when_another_definition_has_its_uri_as_the_name(
    root: &Value,
    resource: &Value,
    definitions: &Value,
) {
    let resources = [(COUNT_URI, resource.clone())];

    let bundled = try_bundle_with_resources(root, &resources).expect("bundle failed");

    let mut expected = root.clone();
    for (keyword, entries) in definitions.as_object().expect("an object") {
        expected[keyword] = entries.clone();
    }
    assert_eq!(bundled, expected);
    assert_eq!(
        try_bundle_with_resources(&bundled, &resources).expect("bundle failed"),
        bundled
    );
    assert_bundle_parity(root, &resources, &[json!(1)], &[json!("a")]);
}

#[test_case("https://json-schema.org/draft/2019-09/schema"; "draft 2019-09")]
#[test_case("https://json-schema.org/draft/2020-12/schema"; "draft 2020-12")]
fn test_bundle_embeds_resource_referenced_from_dependencies(draft: &str) {
    let root = json!({"$schema": draft, "dependencies": {"a": {"$ref": COUNT_URI}, "b": ["c"]}});
    let resources = [(COUNT_URI, json!({"$schema": draft, "required": ["b"]}))];

    let bundled = try_bundle_with_resources(&root, &resources).expect("bundle failed");

    let mut expected = root.clone();
    expected["$defs"] = json!({COUNT_URI: {"$schema": draft, "$id": COUNT_URI, "required": ["b"]}});
    assert_eq!(bundled, expected);
    assert_bundle_parity(
        &root,
        &resources,
        &[json!({"a": 1, "b": 1, "c": 1})],
        &[json!({"a": 1})],
    );
}

// The definition keeps its name, because other references may point at it.
#[test_case(
    &json!({"$schema": DRAFT_4, "id": "#count", "type": "integer", "definitions": {
        "https://example.com/count#count": {"type": "string"}
    }}),
    &json!({"$schema": DRAFT_4, "id": COUNT_URI, "type": "integer", "definitions": {
        "https://example.com/count#count": {"type": "string"},
        "https://example.com/count#count_2": {"id": "#count", "allOf": [{"$ref": "#"}]}
    }});
    "draft 4"
)]
#[test_case(
    &json!({"$schema": DRAFT_7, "$id": "#count", "type": "integer", "definitions": {
        "https://example.com/count#count": {"type": "string"},
        "https://example.com/count#count_2": {"type": "string"}
    }}),
    &json!({"$schema": DRAFT_7, "$id": COUNT_URI, "type": "integer", "definitions": {
        "https://example.com/count#count": {"type": "string"},
        "https://example.com/count#count_2": {"type": "string"},
        "https://example.com/count#count_3": {"$id": "#count", "allOf": [{"$ref": "#"}]}
    }});
    "next name taken"
)]
fn test_bundle_keeps_the_anchor_in_an_id_when_a_definition_has_its_uri_as_the_name(
    resource: &Value,
    embedded: &Value,
) {
    let schema = &resource["$schema"];
    let reference = json!({"$ref": "https://example.com/count#count"});
    let root = json!({"$schema": schema, "allOf": [reference]});
    let resources = [(COUNT_URI, resource.clone())];

    let bundled = try_bundle_with_resources(&root, &resources).expect("bundle failed");

    assert_eq!(
        bundled,
        json!({
            "$schema": schema,
            "allOf": [reference],
            "definitions": {COUNT_URI: embedded}
        })
    );
    assert_bundle_parity(&root, &resources, &[json!(1)], &[json!("a")]);
}

#[test]
fn test_bundle_keeps_the_name_of_a_resource_when_another_one_needs_a_new_name() {
    let root = json!({
        "allOf": [{"$ref": COUNT_URI}, {"$ref": "https://example.com/count_2"}],
        "$defs": {COUNT_URI: {"type": "string"}}
    });
    let resources = [
        (COUNT_URI, json!({"type": "integer"})),
        ("https://example.com/count_2", json!({"minimum": 1})),
    ];

    let bundled = try_bundle_with_resources(&root, &resources).expect("bundle failed");

    assert_eq!(
        bundled,
        json!({
            "allOf": [{"$ref": COUNT_URI}, {"$ref": "https://example.com/count_2"}],
            "$defs": {
                COUNT_URI: {"type": "string"},
                "https://example.com/count_2": {"$id": "https://example.com/count_2", "minimum": 1},
                "https://example.com/count_3": {"$id": COUNT_URI, "type": "integer"}
            }
        })
    );
    assert_bundle_parity(&root, &resources, &[json!(1)], &[json!("a"), json!(0)]);
}

#[test_case(
    &json!({"$ref": COUNT_URI, "$defs": {COUNT_URI: {"$id": COUNT_URI, "type": "integer"}}});
    "same draft"
)]
#[test_case(
    &json!({"$ref": COUNT_URI, "$defs": {COUNT_URI: {"$schema": DRAFT_4, "id": COUNT_URI, "type": "integer"}}});
    "draft 4 in draft 2020-12"
)]
#[test_case(
    &json!({
        "$schema": DRAFT_4,
        "allOf": [{"$ref": COUNT_URI}],
        "definitions": {COUNT_URI: {"$schema": DRAFT_7, "$id": COUNT_URI, "type": "integer"}}
    });
    "draft 7 in draft 4"
)]
#[test_case(
    &json!({
        "$schema": DRAFT_4,
        "id": "https://example.com/root",
        "allOf": [{"$ref": "count"}],
        "definitions": {COUNT_URI: {"$schema": DRAFT_202012, "$id": "count", "type": "integer"}}
    });
    "relative identifier of draft 2020-12 in draft 4"
)]
fn test_bundle_keeps_a_definition_that_is_the_referenced_resource(root: &Value) {
    let resources = [(COUNT_URI, json!({"type": "integer"}))];

    let bundled = try_bundle_with_resources(root, &resources).expect("bundle failed");

    assert_eq!(&bundled, root);
    assert_bundle_parity(root, &resources, &[json!(1)], &[json!("a")]);
}

#[test]
fn test_bundle_resolves_references_below_a_draft4_identifier() {
    let root = json!({
        "$id": "https://example.com/root",
        "properties": {
            "value": {
                "$schema": DRAFT_4,
                "id": "https://example.com/nested/",
                "allOf": [{"$ref": "item.json"}]
            }
        }
    });
    let resources = [(
        "https://example.com/nested/item.json",
        json!({"type": "string"}),
    )];

    let mut expected = root.clone();
    expected["$defs"] = json!({
        "https://example.com/nested/item.json": {
            "$id": "https://example.com/nested/item.json",
            "type": "string"
        }
    });
    assert_eq!(
        try_bundle_with_resources(&root, &resources).expect("bundle failed"),
        expected
    );
}

#[test]
fn test_bundle_finds_the_referenced_resource_in_the_draft_of_a_custom_meta_schema() {
    let root = json!({
        "$ref": COUNT_URI,
        "$defs": {"count": {"$schema": META_URI, "id": COUNT_URI, "type": "integer"}}
    });
    let resources = [
        (COUNT_URI, json!({"type": "integer"})),
        (META_URI, json!({"$schema": DRAFT_4, "id": META_URI})),
    ];

    let mut expected = root.clone();
    expected["$defs"][META_URI] = json!({"$schema": DRAFT_4, "id": META_URI, "$id": META_URI});
    assert_eq!(
        try_bundle_with_resources(&root, &resources).expect("bundle failed"),
        expected
    );
}

#[test_case(&json!({}); "own name")]
#[test_case(&json!({"https://example.com/total": {"type": "string"}}); "new name")]
fn test_bundle_of_a_bundle_embeds_no_second_copy_of_a_resource_that_is_a_reference(
    definitions: &Value,
) {
    let root = json!({
        "$schema": DRAFT_7,
        "allOf": [{"$ref": "https://example.com/total"}],
        "definitions": definitions
    });
    let resources = [
        (
            "https://example.com/total",
            json!({"$schema": DRAFT_7, "$ref": COUNT_URI}),
        ),
        (COUNT_URI, json!({"$schema": DRAFT_7, "type": "integer"})),
    ];

    let bundled = try_bundle_with_resources(&root, &resources).expect("bundle failed");

    assert_eq!(
        try_bundle_with_resources(&bundled, &resources).expect("bundle failed"),
        bundled
    );
}

const TOTAL_URI: &str = "https://example.com/total";

#[test_case(
    DRAFT_7,
    &json!({"$schema": DRAFT_7, "$ref": COUNT_URI}),
    &json!({"$schema": DRAFT_7, "$id": TOTAL_URI, "allOf": [{"$ref": COUNT_URI}]});
    "draft 7"
)]
#[test_case(
    DRAFT_4,
    &json!({"$schema": DRAFT_4, "$ref": COUNT_URI}),
    &json!({"$schema": DRAFT_4, "id": TOTAL_URI, "allOf": [{"$ref": COUNT_URI}]});
    "draft 4"
)]
#[test_case(
    "http://json-schema.org/draft-06/schema#",
    &json!({"$schema": "http://json-schema.org/draft-06/schema#", "$ref": COUNT_URI}),
    &json!({
        "$schema": "http://json-schema.org/draft-06/schema#",
        "$id": TOTAL_URI,
        "allOf": [{"$ref": COUNT_URI}]
    });
    "draft 6"
)]
#[test_case(
    DRAFT_202012,
    &json!({"$schema": DRAFT_7, "$ref": COUNT_URI}),
    &json!({"$schema": DRAFT_7, "$id": TOTAL_URI, "allOf": [{"$ref": COUNT_URI}]});
    "draft 7 in draft 2020-12"
)]
#[test_case(
    DRAFT_7,
    &json!({"$schema": DRAFT_4, "$ref": COUNT_URI}),
    &json!({"$schema": DRAFT_4, "id": TOTAL_URI, "$id": TOTAL_URI, "allOf": [{"$ref": COUNT_URI}]});
    "draft 4 in draft 7"
)]
#[test_case(
    DRAFT_7,
    &json!({"$schema": DRAFT_7, "$ref": "count"}),
    &json!({"$schema": DRAFT_7, "$id": TOTAL_URI, "allOf": [{"$ref": "count"}]});
    "relative reference"
)]
#[test_case(
    DRAFT_7,
    &json!({"$schema": DRAFT_7, "$ref": "#/definitions/count", "definitions": {"count": {"type": "integer"}}}),
    &json!({
        "$schema": DRAFT_7,
        "$id": TOTAL_URI,
        "allOf": [{"$ref": "#/definitions/count"}],
        "definitions": {"count": {"type": "integer"}}
    });
    "reference to its definition"
)]
#[test_case(
    DRAFT_7,
    &json!({
        "$schema": DRAFT_7,
        "$ref": "#/$defs/count",
        "$defs": {"count": {"$ref": "#/$defs/integer"}, "integer": {"type": "integer"}}
    }),
    &json!({
        "$schema": DRAFT_7,
        "$id": TOTAL_URI,
        "allOf": [{
            "$ref": "#/allOf/0/$defs/count",
            "$defs": {"count": {"$ref": "#/allOf/0/$defs/integer"}, "integer": {"type": "integer"}}
        }]
    });
    "reference under a keyword without subschemas"
)]
#[test_case(
    DRAFT_7,
    &json!({"$schema": DRAFT_7, "$id": "https://example.com/other/", "$ref": "count", "minimum": 5, "if": true, "then": false}),
    &json!({
        "$schema": DRAFT_7,
        "$id": TOTAL_URI,
        "allOf": [{"$ref": "count", "minimum": 5, "if": true, "then": false}]
    });
    "ignored keywords"
)]
#[test_case(
    DRAFT_7,
    &json!({"$schema": DRAFT_7, "$id": "#total", "$ref": COUNT_URI}),
    &json!({"$schema": DRAFT_7, "$id": TOTAL_URI, "allOf": [{"$ref": COUNT_URI}]});
    "ignored anchor"
)]
#[test_case(
    DRAFT_7,
    &json!({"$schema": DRAFT_202012, "$ref": COUNT_URI, "minimum": 0}),
    &json!({"$schema": DRAFT_202012, "$id": TOTAL_URI, "$ref": COUNT_URI, "minimum": 0});
    "draft 2020-12 in draft 7"
)]
fn test_bundle_embeds_resource_that_is_a_reference(
    dialect: &str,
    resource: &Value,
    embedded: &Value,
) {
    let root = json!({"$schema": dialect, "allOf": [{"$ref": TOTAL_URI}]});
    let resources = [
        (TOTAL_URI, resource.clone()),
        (COUNT_URI, json!({"$schema": dialect, "type": "integer"})),
    ];

    let bundled = try_bundle_with_resources(&root, &resources).expect("bundle failed");

    let definitions = if dialect == DRAFT_202012 {
        "$defs"
    } else {
        "definitions"
    };
    assert_eq!(&bundled[definitions][TOTAL_URI], embedded);
    assert_eq!(
        try_bundle_with_resources(&bundled, &resources).expect("bundle failed"),
        bundled
    );
    assert_bundle_parity(&root, &resources, &[json!(1)], &[json!("a")]);
}

#[test_case(
    "https://example.com/total#/properties/size",
    "https://example.com/total#/allOf/0/properties/size";
    "keyword beside the reference"
)]
#[test_case(
    "total#/properties/size",
    "total#/allOf/0/properties/size";
    "relative reference"
)]
#[test_case(
    "https://example.com/total#/allOf/1",
    "https://example.com/total#/allOf/0/allOf/1";
    "branch beside the reference"
)]
#[test_case(
    "https://example.com/total#/not",
    "https://example.com/total#/allOf/0/not";
    "keyword that is the target"
)]
#[test_case(
    "https://example.com/total#/definitions/size",
    "https://example.com/total#/definitions/size";
    "definition"
)]
#[test_case(
    "https://example.com/total#/definitions/local",
    "https://example.com/total#/definitions/local";
    "local reference in a definition"
)]
#[test_case(
    "https://example.com/total#/%64efinitions/size",
    "https://example.com/total#/%64efinitions/size";
    "percent-encoded definition"
)]
#[test_case(
    "https://example.com/total#/components/size",
    "https://example.com/total#/allOf/0/components/size";
    "keyword without subschemas"
)]
#[test_case(
    "https://example.com/total#/%24defs/size",
    "https://example.com/total#/allOf/0/%24defs/size";
    "percent-encoded keyword without subschemas"
)]
fn test_bundle_points_reference_at_a_keyword_that_moves_with_the_reference_beside_it(
    reference: &str,
    expected: &str,
) {
    let size = json!({"type": "string"});
    let root = json!({
        "$schema": DRAFT_7,
        "$id": "https://example.com/root",
        "properties": {"value": {"$ref": reference}}
    });
    let resources = [
        (
            TOTAL_URI,
            json!({
                "$schema": DRAFT_7,
                "$ref": COUNT_URI,
                "properties": {"size": size, "local": {"$ref": "#/not"}},
                "allOf": [true, size],
                "not": size,
                "definitions": {"size": size, "local": {"$ref": "#/properties/size"}},
                "components": {"size": size},
                "$defs": {"size": size}
            }),
        ),
        (COUNT_URI, json!({"$schema": DRAFT_7, "type": "integer"})),
    ];

    let bundled = try_bundle_with_resources(&root, &resources).expect("bundle failed");

    assert_eq!(bundled["properties"]["value"]["$ref"], json!(expected));
    assert_eq!(
        bundled["definitions"][TOTAL_URI],
        json!({
            "$schema": DRAFT_7,
            "$id": TOTAL_URI,
            "allOf": [{
                "$ref": COUNT_URI,
                "properties": {"size": size, "local": {"$ref": "#/allOf/0/not"}},
                "allOf": [true, size],
                "not": size,
                "components": {"size": size},
                "$defs": {"size": size}
            }],
            "definitions": {"size": size, "local": {"$ref": "#/allOf/0/properties/size"}}
        })
    );
    assert_bundle_parity(
        &root,
        &resources,
        &[json!({"value": "a"})],
        &[json!({"value": 1})],
    );
}

#[test]
fn test_bundle_of_a_reference_gives_the_annotations_of_the_schema() {
    let root = json!({"$schema": DRAFT_7, "allOf": [{"$ref": TOTAL_URI}]});
    let resources = [
        (
            TOTAL_URI,
            json!({"$schema": DRAFT_7, "$ref": COUNT_URI, "title": "Total", "x-unit": "items"}),
        ),
        (
            COUNT_URI,
            json!({"$schema": DRAFT_7, "type": "integer", "title": "Count"}),
        ),
    ];
    let annotations = |validator: &jsonschema::Validator| -> Vec<Value> {
        validator
            .evaluate(&json!(1))
            .iter_annotations()
            .map(|entry| entry.annotations.value().clone())
            .collect()
    };

    let bundled = try_bundle_with_resources(&root, &resources).expect("bundle failed");
    let validator = jsonschema::validator_for(&bundled).expect("bundled compile failed");

    assert_eq!(
        annotations(&validator_with_resources(&root, &resources)),
        [json!({"title": "Count"})]
    );
    assert_eq!(annotations(&validator), [json!({"title": "Count"})]);
}

#[test]
fn test_bundle_keeps_references_at_a_keyword_beside_the_reference_of_the_root() {
    let root = json!({
        "$schema": DRAFT_7,
        "$ref": TOTAL_URI,
        "properties": {"size": {"type": "string"}, "local": {"$ref": "#/properties/size"}},
        "definitions": {}
    });
    let total = json!({"$schema": DRAFT_7, "type": "object"});

    let bundled =
        try_bundle_with_resources(&root, &[(TOTAL_URI, total.clone())]).expect("bundle failed");

    let mut expected = root;
    expected["definitions"][TOTAL_URI] = total;
    expected["definitions"][TOTAL_URI]["$id"] = json!(TOTAL_URI);
    assert_eq!(bundled, expected);
}

#[test]
fn test_bundle_embeds_resources_that_are_references_and_lead_to_each_other() {
    let root = json!({"$schema": DRAFT_7, "allOf": [{"$ref": TOTAL_URI}]});
    let resources = [
        (
            TOTAL_URI,
            json!({
                "$schema": DRAFT_7,
                "$ref": COUNT_URI,
                "properties": {"size": {"type": "string"}}
            }),
        ),
        (
            COUNT_URI,
            json!({
                "$schema": DRAFT_7,
                "$ref": "#/definitions/count",
                "definitions": {"count": {
                    "type": ["integer", "object"],
                    "properties": {"next": {"$ref": TOTAL_URI}, "size": {"$ref": "total#/properties/size"}}
                }}
            }),
        ),
    ];

    let bundled = try_bundle_with_resources(&root, &resources).expect("bundle failed");

    assert_eq!(
        bundled["definitions"],
        json!({
            TOTAL_URI: {
                "$schema": DRAFT_7,
                "$id": TOTAL_URI,
                "allOf": [{"$ref": COUNT_URI, "properties": {"size": {"type": "string"}}}]
            },
            COUNT_URI: {
                "$schema": DRAFT_7,
                "$id": COUNT_URI,
                "allOf": [{"$ref": "#/definitions/count"}],
                "definitions": {"count": {
                    "type": ["integer", "object"],
                    "properties": {
                        "next": {"$ref": TOTAL_URI},
                        "size": {"$ref": "total#/allOf/0/properties/size"}
                    }
                }}
            }
        })
    );
    assert_bundle_parity(
        &root,
        &resources,
        &[json!(1), json!({"next": {"next": 1}}), json!({"size": "a"})],
        &[
            json!("a"),
            json!({"next": {"next": "a"}}),
            json!({"size": 1}),
        ],
    );
}

fn registry_with_draft<'a>(resources: &'a [(&str, Value)], draft: Option<Draft>) -> Registry<'a> {
    let mut registry = Registry::new();
    if let Some(draft) = draft {
        registry = registry.draft(draft);
    }
    for (uri, schema) in resources {
        registry = registry
            .add(*uri, schema)
            .expect("resource should be accepted");
    }
    registry.prepare().expect("registry build failed")
}

#[test_case(
    DRAFT_7,
    None,
    &json!({"$ref": COUNT_URI, "minimum": 5}),
    &json!({"$schema": DRAFT_202012, "$id": TOTAL_URI, "$ref": COUNT_URI, "minimum": 5}),
    &json!(7),
    &json!(1);
    "default draft in draft 7"
)]
#[test_case(
    DRAFT_4,
    None,
    &json!({"prefixItems": [{"type": "integer"}]}),
    &json!({
        "$schema": DRAFT_202012,
        "$id": TOTAL_URI,
        "id": TOTAL_URI,
        "prefixItems": [{"type": "integer"}]
    }),
    &json!([1]),
    &json!(["a"]);
    "default draft in draft 4"
)]
#[test_case(
    DRAFT_202012,
    Some(Draft::Draft7),
    &json!({"items": [{"type": "integer"}]}),
    &json!({"$schema": DRAFT_7, "$id": TOTAL_URI, "items": [{"type": "integer"}]}),
    &json!([1]),
    &json!(["a"]);
    "draft 7 in draft 2020-12"
)]
#[test_case(
    DRAFT_202012,
    Some(Draft::Draft7),
    &json!({"$ref": COUNT_URI, "minimum": 5}),
    &json!({"$schema": DRAFT_7, "$id": TOTAL_URI, "allOf": [{"$ref": COUNT_URI, "minimum": 5}]}),
    &json!(1),
    &json!("a");
    "draft 7 reference in draft 2020-12"
)]
#[test_case(
    DRAFT_7,
    Some(Draft::Draft7),
    &json!({"items": [{"type": "integer"}]}),
    &json!({"$id": TOTAL_URI, "items": [{"type": "integer"}]}),
    &json!([1]),
    &json!(["a"]);
    "draft of the root"
)]
#[test_case(
    DRAFT_202012,
    Some(Draft::Draft7),
    &json!({"$schema": DRAFT_202012, "items": [{"type": "integer"}]}),
    &json!({"$schema": DRAFT_7, "$id": TOTAL_URI, "items": [{"type": "integer"}]}),
    &json!([1]),
    &json!(["a"]);
    "draft in place of the declared one"
)]
fn test_bundle_keeps_the_draft_that_a_registry_gives_to_a_resource(
    dialect: &str,
    draft: Option<Draft>,
    resource: &Value,
    embedded: &Value,
    valid: &Value,
    invalid: &Value,
) {
    let root = json!({"$schema": dialect, "allOf": [{"$ref": TOTAL_URI}]});
    let resources = [
        (TOTAL_URI, resource.clone()),
        (COUNT_URI, json!({"type": "integer"})),
    ];
    let registry = registry_with_draft(&resources, draft);
    let bundle = |schema: &Value| {
        jsonschema::options()
            .with_registry(&registry)
            .bundle(schema)
            .expect("bundle failed")
    };
    let distributed = jsonschema::options()
        .with_registry(&registry)
        .build(&root)
        .expect("distributed compile failed");

    let bundled = bundle(&root);

    let definitions = if dialect == DRAFT_202012 {
        "$defs"
    } else {
        "definitions"
    };
    assert_eq!(&bundled[definitions][TOTAL_URI], embedded);
    assert_eq!(bundle(&bundled), bundled);
    let validator = jsonschema::validator_for(&bundled).expect("bundled compile failed");
    for validator in [&distributed, &validator] {
        assert!(validator.is_valid(valid));
        assert!(!validator.is_valid(invalid));
    }
}

#[test_case(&json!(true), &json!({"$id": TOTAL_URI}); "accepts everything")]
#[test_case(&json!(false), &json!({"$id": TOTAL_URI, "not": {}}); "rejects everything")]
fn test_bundle_embeds_boolean_schema_without_a_draft(resource: &Value, embedded: &Value) {
    let root = json!({"$schema": DRAFT_7, "allOf": [{"$ref": TOTAL_URI}]});

    let bundled =
        try_bundle_with_resources(&root, &[(TOTAL_URI, resource.clone())]).expect("bundle failed");

    assert_eq!(&bundled["definitions"][TOTAL_URI], embedded);
}

#[test]
fn test_bundle_keeps_the_custom_meta_schema_of_a_resource() {
    let meta_schema_uri = "https://example.com/meta-schema";
    let root = json!({"$schema": DRAFT_202012, "$ref": TOTAL_URI});
    let resources = [
        (
            meta_schema_uri,
            json!({"$schema": "https://json-schema.org/draft/2019-09/schema", "$id": meta_schema_uri}),
        ),
        (
            TOTAL_URI,
            json!({"$schema": meta_schema_uri, "type": "integer"}),
        ),
    ];
    let registry = registry_with_draft(&resources, Some(Draft::Draft201909));

    let bundled = jsonschema::options()
        .with_registry(&registry)
        .bundle(&root)
        .expect("bundle failed");

    assert_eq!(
        bundled["$defs"][TOTAL_URI],
        json!({"$schema": meta_schema_uri, "$id": TOTAL_URI, "type": "integer"})
    );
}

const META_SCHEMA_URI: &str = "https://example.com/meta-schema";
const BASE_META_SCHEMA_URI: &str = "https://example.com/base-meta-schema";

/// A meta-schema without the validation vocabulary, so `minimum` has no effect under it.
fn meta_schema_without_validation() -> Value {
    json!({
        "$schema": DRAFT_202012,
        "$id": META_SCHEMA_URI,
        "$vocabulary": {
            "https://json-schema.org/draft/2020-12/vocab/core": true,
            "https://json-schema.org/draft/2020-12/vocab/applicator": true
        },
        "$dynamicAnchor": "meta",
        "allOf": [
            {"$ref": "https://json-schema.org/draft/2020-12/meta/core"},
            {"$ref": "https://json-schema.org/draft/2020-12/meta/applicator"}
        ]
    })
}

#[test_case(
    &json!({"$schema": META_SCHEMA_URI, "minimum": 0}),
    &[(META_SCHEMA_URI, meta_schema_without_validation())],
    &json!({
        "$schema": META_SCHEMA_URI,
        "minimum": 0,
        "$defs": {META_SCHEMA_URI: meta_schema_without_validation()}
    });
    "root"
)]
#[test_case(
    &json!({"$schema": format!("{META_SCHEMA_URI}#"), "minimum": 0}),
    &[(META_SCHEMA_URI, meta_schema_without_validation())],
    &json!({
        "$schema": format!("{META_SCHEMA_URI}#"),
        "minimum": 0,
        "$defs": {META_SCHEMA_URI: meta_schema_without_validation()}
    });
    "empty fragment"
)]
#[test_case(
    &json!({"$schema": DRAFT_202012, "$ref": TOTAL_URI}),
    &[
        (META_SCHEMA_URI, meta_schema_without_validation()),
        (TOTAL_URI, json!({"$schema": META_SCHEMA_URI, "$id": TOTAL_URI, "minimum": 0}))
    ],
    &json!({
        "$schema": DRAFT_202012,
        "$ref": TOTAL_URI,
        "$defs": {
            META_SCHEMA_URI: meta_schema_without_validation(),
            TOTAL_URI: {"$schema": META_SCHEMA_URI, "$id": TOTAL_URI, "minimum": 0}
        }
    });
    "embedded document"
)]
#[test_case(
    &json!({"$schema": META_SCHEMA_URI, "allOf": [{"$ref": TOTAL_URI}, {"$ref": COUNT_URI}]}),
    &[
        (META_SCHEMA_URI, meta_schema_without_validation()),
        (TOTAL_URI, json!({"$schema": META_SCHEMA_URI, "$id": TOTAL_URI, "minimum": 0})),
        (COUNT_URI, json!({"$schema": META_SCHEMA_URI, "$id": COUNT_URI, "minimum": 1}))
    ],
    &json!({
        "$schema": META_SCHEMA_URI,
        "allOf": [{"$ref": TOTAL_URI}, {"$ref": COUNT_URI}],
        "$defs": {
            META_SCHEMA_URI: meta_schema_without_validation(),
            TOTAL_URI: {"$schema": META_SCHEMA_URI, "$id": TOTAL_URI, "minimum": 0},
            COUNT_URI: {"$schema": META_SCHEMA_URI, "$id": COUNT_URI, "minimum": 1}
        }
    });
    "several documents"
)]
#[test_case(
    &json!({"$schema": BASE_META_SCHEMA_URI, "minimum": 0}),
    &[(BASE_META_SCHEMA_URI, meta_schema_without_validation())],
    &json!({
        "$schema": META_SCHEMA_URI,
        "minimum": 0,
        "$defs": {META_SCHEMA_URI: meta_schema_without_validation()}
    });
    "other identifier"
)]
#[test_case(
    &json!({
        "$schema": META_SCHEMA_URI,
        "minimum": 0,
        "$defs": {"meta-schema": meta_schema_without_validation()}
    }),
    &[(META_SCHEMA_URI, meta_schema_without_validation())],
    &json!({
        "$schema": META_SCHEMA_URI,
        "minimum": 0,
        "$defs": {"meta-schema": meta_schema_without_validation()}
    });
    "already in the root"
)]
fn test_bundle_embeds_custom_meta_schema(
    root: &Value,
    resources: &[(&str, Value)],
    expected: &Value,
) {
    let bundled = try_bundle_with_resources(root, resources).expect("bundle failed");

    assert_eq!(&bundled, expected);
    assert_eq!(
        jsonschema::bundle(&bundled).expect("bundle failed"),
        bundled
    );
    assert_bundle_parity(root, resources, &[json!(1), json!(-1)], &[]);
}

#[test]
fn test_bundle_embeds_what_a_custom_meta_schema_refers_to() {
    let unit_uri = "https://example.com/unit";
    let root = json!({"$schema": META_SCHEMA_URI, "unit": "m", "minimum": 0});
    let mut base = meta_schema_without_validation();
    base["$id"] = json!(BASE_META_SCHEMA_URI);
    let mut meta_schema = meta_schema_without_validation();
    meta_schema["$schema"] = json!(BASE_META_SCHEMA_URI);
    meta_schema["properties"] = json!({"unit": {"$ref": "unit"}});
    let unit = json!({"$schema": DRAFT_202012, "$id": unit_uri, "type": "string"});
    let resources = [
        (META_SCHEMA_URI, meta_schema.clone()),
        (BASE_META_SCHEMA_URI, base.clone()),
        (unit_uri, unit.clone()),
    ];

    let bundled = try_bundle_with_resources(&root, &resources).expect("bundle failed");

    assert_eq!(
        bundled["$defs"],
        json!({META_SCHEMA_URI: meta_schema, BASE_META_SCHEMA_URI: base, unit_uri: unit})
    );
    assert_bundle_parity(&root, &resources, &[json!(1), json!(-1)], &[]);
}

#[test]
fn test_bundle_keeps_the_draft_of_a_document_under_a_custom_meta_schema() {
    let root = json!({"$schema": META_SCHEMA_URI, "$ref": TOTAL_URI});
    let resources = [
        (META_SCHEMA_URI, meta_schema_without_validation()),
        (TOTAL_URI, json!({"minimum": 0})),
    ];

    let bundled = try_bundle_with_resources(&root, &resources).expect("bundle failed");

    assert_eq!(
        bundled["$defs"][TOTAL_URI],
        json!({"$schema": DRAFT_202012, "$id": TOTAL_URI, "minimum": 0})
    );
    assert_bundle_parity(&root, &resources, &[json!(1)], &[json!(-1)]);
}

struct MetaSchemaRetriever;

impl Retrieve for MetaSchemaRetriever {
    fn retrieve(&self, uri: &Uri<String>) -> Result<Value, Box<dyn Error + Send + Sync>> {
        match uri.as_str() {
            META_SCHEMA_URI => Ok(meta_schema_without_validation()),
            uri => Err(format!("no document at {uri}").into()),
        }
    }
}

#[test]
fn test_bundle_embeds_a_retrieved_custom_meta_schema() {
    let root = json!({"$schema": META_SCHEMA_URI, "minimum": 0});

    let bundled = jsonschema::options()
        .with_retriever(MetaSchemaRetriever)
        .bundle(&root)
        .expect("bundle failed");

    assert_eq!(
        bundled,
        json!({
            "$schema": META_SCHEMA_URI,
            "minimum": 0,
            "$defs": {META_SCHEMA_URI: meta_schema_without_validation()}
        })
    );
    assert!(jsonschema::validator_for(&bundled)
        .expect("bundled compile failed")
        .is_valid(&json!(-1)));
}

// Without a registry an explicit draft means that the meta-schema is never retrieved.
#[test]
fn test_bundle_leaves_an_unknown_meta_schema_under_an_explicit_draft() {
    let root = json!({"$schema": META_SCHEMA_URI, "minimum": 0});

    let bundled = jsonschema::options()
        .with_draft(Draft::Draft202012)
        .bundle(&root)
        .expect("bundle failed");

    assert_eq!(bundled, root);
}

#[test]
fn test_bundle_embeds_custom_meta_schema_in_definitions() {
    let root = json!({"$schema": DRAFT_7, "allOf": [{"$ref": TOTAL_URI}]});
    let meta_schema =
        json!({"$schema": DRAFT_7, "$id": META_SCHEMA_URI, "allOf": [{"$ref": DRAFT_7}]});
    let total = json!({
        "$schema": META_SCHEMA_URI,
        "$id": TOTAL_URI,
        "items": [{"type": "integer"}]
    });
    let resources = [
        (META_SCHEMA_URI, meta_schema.clone()),
        (TOTAL_URI, total.clone()),
    ];

    let bundled = try_bundle_with_resources(&root, &resources).expect("bundle failed");

    assert_eq!(
        bundled,
        json!({
            "$schema": DRAFT_7,
            "allOf": [{"$ref": TOTAL_URI}],
            "definitions": {META_SCHEMA_URI: meta_schema, TOTAL_URI: total}
        })
    );
    assert_bundle_parity(&root, &resources, &[json!([1, "a"])], &[json!(["a"])]);
}

#[test]
fn test_bundle_keeps_the_draft_of_a_subschema_with_an_identifier() {
    let root = json!({"$schema": DRAFT_7, "allOf": [{"$ref": TOTAL_URI}]});
    let resources = [(
        NAME_URI,
        json!({
            "$schema": DRAFT_202012,
            "$defs": {"total": {"$id": TOTAL_URI, "prefixItems": [{"type": "integer"}]}}
        }),
    )];

    let bundled = try_bundle_with_resources(&root, &resources).expect("bundle failed");

    assert_eq!(
        bundled["definitions"],
        json!({TOTAL_URI: {
            "$schema": DRAFT_202012,
            "$id": TOTAL_URI,
            "prefixItems": [{"type": "integer"}]
        }})
    );
    assert_bundle_parity(&root, &resources, &[json!([1])], &[json!(["a"])]);
}

// Draft 7 has no `prefixItems`, so only the draft of the target leads to the reference
#[test]
fn test_bundle_reads_a_target_under_a_keyword_without_subschemas_in_its_own_draft() {
    let root = json!({
        "$schema": DRAFT_7,
        "allOf": [{"$ref": "#/components/total"}],
        "components": {
            "total": {"$schema": DRAFT_202012, "prefixItems": [{"$ref": COUNT_URI}]}
        }
    });
    let count = json!({"$schema": DRAFT_7, "$id": COUNT_URI, "type": "integer"});
    let resources = [(COUNT_URI, count.clone())];

    let bundled = try_bundle_with_resources(&root, &resources).expect("bundle failed");

    let mut expected = root.clone();
    expected["definitions"] = json!({COUNT_URI: count});
    assert_eq!(bundled, expected);
    assert_bundle_parity(&root, &resources, &[json!([1])], &[json!(["a"])]);
}

const SIZE_URI: &str = "https://example.com/schemas/size";
const RECORD_URI: &str = "https://example.com/schemas/record";
const BASE_URI: &str = "https://example.com/schemas/root";

fn definitions_keyword(dialect: &str) -> &str {
    if dialect == DRAFT_202012 {
        "$defs"
    } else {
        "definitions"
    }
}

fn bundle_with_base_uri(root: &Value, resources: &[(&str, Value)]) -> Value {
    jsonschema::options()
        .with_registry(&registry_from_resources(resources))
        .with_base_uri(BASE_URI)
        .bundle(root)
        .expect("bundle failed")
}

#[test_case(
    DRAFT_202012,
    &json!({"$schema": DRAFT_202012, "$ref": "size", "maximum": 9}),
    &json!({"$schema": DRAFT_202012, "$id": BASE_URI, "$ref": "size", "maximum": 9}),
    &[SIZE_URI];
    "relative reference"
)]
#[test_case(
    DRAFT_4,
    &json!({"$schema": DRAFT_4, "allOf": [{"$ref": "size"}]}),
    &json!({"$schema": DRAFT_4, "id": BASE_URI, "allOf": [{"$ref": "size"}]}),
    &[SIZE_URI];
    "draft 4"
)]
#[test_case(
    DRAFT_7,
    &json!({"$schema": DRAFT_7, "$ref": "size"}),
    &json!({"$schema": DRAFT_7, "$id": BASE_URI, "allOf": [{"$ref": "size"}]}),
    &[SIZE_URI];
    "draft 7 reference"
)]
#[test_case(
    DRAFT_7,
    &json!({"$schema": DRAFT_7, "$ref": "#/definitions/local",
        "properties": {"size": {"$ref": "size"}},
        "definitions": {"local": {"$ref": "root#/properties/size"}, "other": {"$ref": "#/properties/size"}}
    }),
    &json!({"$schema": DRAFT_7, "$id": BASE_URI,
        "allOf": [{"$ref": "#/definitions/local", "properties": {"size": {"$ref": "size"}}}],
        "definitions": {
            "local": {"$ref": "root#/allOf/0/properties/size"},
            "other": {"$ref": "#/allOf/0/properties/size"}
        }
    }),
    &[SIZE_URI];
    "draft 7 reference with references beside it"
)]
#[test_case(
    DRAFT_7,
    &json!({"$schema": DRAFT_7, "$id": "#root", "allOf": [{"$ref": "size"}]}),
    &json!({"$schema": DRAFT_7, "$id": BASE_URI,
        "allOf": [{"$ref": "size"}],
        "definitions": {format!("{BASE_URI}#root"): {"$id": "#root", "allOf": [{"$ref": "#"}]}}
    }),
    &[SIZE_URI];
    "anchor in draft 7"
)]
#[test_case(
    DRAFT_202012,
    &json!({"$schema": DRAFT_202012, "$id": "../schemas/nested", "$ref": "size"}),
    &json!({"$schema": DRAFT_202012, "$id": "https://example.com/schemas/nested", "$ref": "size"}),
    &[SIZE_URI];
    "relative identifier"
)]
#[test_case(
    DRAFT_202012,
    &json!({"$schema": DRAFT_202012, "allOf": [{"$id": "nested/", "$ref": "../size"}]}),
    &json!({"$schema": DRAFT_202012, "$id": BASE_URI, "allOf": [{"$id": "nested/", "$ref": "../size"}]}),
    &[SIZE_URI];
    "below a relative identifier"
)]
#[test_case(
    DRAFT_202012,
    &json!({"$schema": DRAFT_202012, "$ref": RECORD_URI, "$defs": {"size": {"type": "integer"}}}),
    &json!({"$schema": DRAFT_202012, "$id": BASE_URI, "$ref": RECORD_URI, "$defs": {"size": {"type": "integer"}}}),
    &[RECORD_URI];
    "reference back to the root"
)]
#[test_case(
    DRAFT_202012,
    &json!({"$schema": DRAFT_202012, "$ref": "size", "$defs": {"size": {"$id": "/schemas/size", "type": "integer"}}}),
    &json!({"$schema": DRAFT_202012, "$id": BASE_URI, "$ref": "size", "$defs": {"size": {"$id": "/schemas/size", "type": "integer"}}}),
    &[];
    "identifier with another path"
)]
#[test_case(
    DRAFT_202012,
    &json!({"$schema": DRAFT_202012, "$ref": SIZE_URI, "$defs": {"size": {"$id": "size", "type": "integer"}}}),
    &json!({"$schema": DRAFT_202012, "$id": BASE_URI, "$ref": SIZE_URI, "$defs": {"size": {"$id": "size", "type": "integer"}}}),
    &[];
    "absolute reference to a relative identifier"
)]
fn test_bundle_gives_the_root_its_base_uri(
    dialect: &str,
    root: &Value,
    expected: &Value,
    embedded: &[&str],
) {
    let id = if dialect == DRAFT_4 { "id" } else { "$id" };
    let resources = [
        (
            SIZE_URI,
            json!({"$schema": dialect, id: SIZE_URI, "type": "integer"}),
        ),
        (
            RECORD_URI,
            json!({"$schema": dialect, id: RECORD_URI, "allOf": [{"$ref": "root#/$defs/size"}]}),
        ),
        (BASE_URI, root.clone()),
    ];
    let mut expected = expected.clone();
    for (uri, resource) in &resources {
        if embedded.contains(uri) {
            expected[definitions_keyword(dialect)][*uri] = resource.clone();
        }
    }

    let bundled = bundle_with_base_uri(root, &resources);

    assert_eq!(bundled, expected);
    assert_eq!(bundle_with_base_uri(&bundled, &resources), bundled);
    let validator = jsonschema::options()
        .offline()
        .build(&bundled)
        .expect("bundled compile failed");
    assert!(validator.is_valid(&json!(1)));
    assert!(!validator.is_valid(&json!("a")));
}

#[test_case(&json!({"$ref": "#/$defs/size", "$defs": {"size": {"type": "integer"}}}); "local reference")]
#[test_case(&json!({"$ref": "size", "$defs": {"size": {"$id": "size", "type": "integer"}}}); "relative identifier")]
#[test_case(
    &json!({
        "$id": "https://example.com/other/root",
        "$ref": "size",
        "$defs": {"size": {"$id": "size", "type": "integer"}}
    });
    "absolute identifier"
)]
fn test_bundle_keeps_a_root_that_does_not_need_its_base_uri(root: &Value) {
    assert_eq!(&bundle_with_base_uri(root, &[]), root);
}

struct TupleRetriever;

impl Retrieve for TupleRetriever {
    fn retrieve(&self, _: &Uri<String>) -> Result<Value, Box<dyn Error + Send + Sync>> {
        Ok(json!({"items": [{"type": "integer"}]}))
    }
}

#[test]
fn test_bundle_embeds_a_retrieved_document_in_the_draft_of_the_root() {
    let root = json!({"$schema": DRAFT_7, "allOf": [{"$ref": TOTAL_URI}]});

    let bundled = jsonschema::options()
        .with_retriever(TupleRetriever)
        .bundle(&root)
        .expect("bundle failed");

    assert_eq!(
        bundled["definitions"],
        json!({TOTAL_URI: {"$id": TOTAL_URI, "items": [{"type": "integer"}]}})
    );
}

const NAME_URI: &str = "https://example.com/name";

fn count_schema() -> Value {
    json!({"$schema": DRAFT_202012, "$id": COUNT_URI, "type": "integer"})
}

// `components` holds no subschemas, so only a reference makes a schema of what is in it.
#[test_case(
    &json!({"$ref": "#/components/count", "components": {"count": {"$ref": COUNT_URI}}});
    "local reference"
)]
#[test_case(
    &json!({"$dynamicRef": "#/components/count", "components": {"count": {"$ref": COUNT_URI}}});
    "dynamic reference"
)]
#[test_case(
    &json!({
        "$id": "https://example.com/root",
        "$ref": "https://example.com/root#/components/count",
        "components": {"count": {"$ref": COUNT_URI}}
    });
    "absolute reference to the root"
)]
#[test_case(
    &json!({"$ref": "#/components/count", "components": {"count": {"not": {"not": {"$ref": COUNT_URI}}}}});
    "below the target"
)]
#[test_case(
    &json!({
        "$ref": "#/components/first",
        "components": {"first": {"$ref": "#/components/second"}, "second": {"$ref": COUNT_URI}}
    });
    "through another target"
)]
#[test_case(
    &json!({
        "$ref": "#/components/first",
        "components": {
            "first": {"$ref": COUNT_URI, "properties": {"next": {"$ref": "#/components/second"}}},
            "second": {"properties": {"next": {"$ref": "#/components/first"}}}
        }
    });
    "loop"
)]
#[test_case(
    &json!({
        "$id": "https://example.com/root",
        "$ref": "#/components/count",
        "components": {"count": {"$id": "https://example.com/nested/", "$ref": "count"}}
    });
    "target with an identifier"
)]
#[test_case(
    &json!({
        "$ref": "#/components/count",
        "components": {
            "count": {"$ref": COUNT_URI, "examples": [{"$ref": "https://example.com/missing"}]},
            "data": {"$ref": "https://example.com/missing"}
        }
    });
    "beside data"
)]
#[test_case(
    &json!({"$ref": "#/$defs/group/count", "$defs": {"group": {"count": {"$ref": COUNT_URI}}}});
    "below a definition"
)]
#[test_case(
    &json!({"$ref": "#/$defs/group%2Fcount", "$defs": {"group": {"count": {"$ref": COUNT_URI}}}});
    "below a definition with a percent-encoded pointer"
)]
fn test_bundle_embeds_resource_of_a_reference_under_a_keyword_without_subschemas(root: &Value) {
    let resources = [(COUNT_URI, count_schema())];

    let bundled = try_bundle_with_resources(root, &resources).expect("bundle failed");

    let mut expected = root.clone();
    expected["$defs"][COUNT_URI] = count_schema();
    assert_eq!(bundled, expected);
    assert_bundle_parity(root, &resources, &[json!(1)], &[json!("a")]);
}

#[test_case(DRAFT_4, "id", "components"; "draft 4")]
#[test_case("http://json-schema.org/draft-06/schema#", "$id", "components"; "draft 6")]
#[test_case(DRAFT_7, "$id", "components"; "draft 7")]
#[test_case(DRAFT_7, "$id", "$defs"; "keyword of a later draft in draft 7")]
fn test_bundle_embeds_resource_of_a_reference_under_a_keyword_without_subschemas_in_definitions(
    dialect: &str,
    id_keyword: &str,
    keyword: &str,
) {
    let count = json!({"$schema": dialect, id_keyword: COUNT_URI, "type": "integer"});
    let root = json!({
        "$schema": dialect,
        "allOf": [{"$ref": format!("#/{keyword}/count")}],
        keyword: {"count": {"$ref": COUNT_URI}}
    });
    let resources = [(COUNT_URI, count.clone())];

    let bundled = try_bundle_with_resources(&root, &resources).expect("bundle failed");

    let mut expected = root.clone();
    expected["definitions"] = json!({COUNT_URI: count});
    assert_eq!(bundled, expected);
    assert_bundle_parity(&root, &resources, &[json!(1)], &[json!("a")]);
}

#[test_case(
    &json!({"$ref": NAME_URI}),
    &json!({"$id": NAME_URI, "$ref": "#/components/count", "components": {"count": {"$ref": COUNT_URI}}});
    "local reference inside the document"
)]
#[test_case(
    &json!({"$ref": "https://example.com/name#/components/count"}),
    &json!({"$id": NAME_URI, "components": {"count": {"$ref": COUNT_URI}}});
    "reference into the document"
)]
#[test_case(
    &json!({"allOf": [{"$ref": NAME_URI}, {"$ref": "https://example.com/name#/components/count"}]}),
    &json!({"$id": NAME_URI, "components": {"count": {"$ref": COUNT_URI}}});
    "reference into an embedded document"
)]
#[test_case(
    &json!({"$ref": "https://example.com/name#/components/first"}),
    &json!({
        "$id": NAME_URI,
        "components": {
            "first": {"$ref": COUNT_URI, "properties": {"next": {"$ref": "#/components/second"}}},
            "second": {"properties": {"next": {"$ref": "name#/components/first"}}}
        }
    });
    "loop"
)]
fn test_bundle_embeds_resource_of_a_reference_under_a_keyword_without_subschemas_of_a_document(
    root: &Value,
    document: &Value,
) {
    let resources = [(NAME_URI, document.clone()), (COUNT_URI, count_schema())];

    let bundled = try_bundle_with_resources(root, &resources).expect("bundle failed");

    let mut expected = root.clone();
    expected["$defs"] = json!({NAME_URI: document, COUNT_URI: count_schema()});
    assert_eq!(bundled, expected);
    assert_bundle_parity(root, &resources, &[json!(1)], &[json!("a")]);
}

#[test]
fn test_bundle_points_reference_under_a_keyword_without_subschemas_at_the_id_of_its_resource() {
    let by_another_uri = json!({"$ref": "https://example.com/count.json"});
    let by_id = json!({"$ref": COUNT_URI});
    let document = |count: &Value| json!({"$id": NAME_URI, "components": {"count": count, "data": by_another_uri}});
    let root = |count: &Value| {
        json!({
            "allOf": [{"$ref": "#/components/count"}, {"$ref": "https://example.com/name#/components/count"}],
            "components": {"count": count, "data": by_another_uri}
        })
    };
    let resources = [
        (NAME_URI, document(&by_another_uri)),
        ("https://example.com/count.json", count_schema()),
    ];

    let bundled =
        try_bundle_with_resources(&root(&by_another_uri), &resources).expect("bundle failed");

    let mut expected = root(&by_id);
    expected["$defs"] = json!({NAME_URI: document(&by_id), COUNT_URI: count_schema()});
    assert_eq!(bundled, expected);
    assert_bundle_parity(
        &root(&by_another_uri),
        &resources,
        &[json!(1)],
        &[json!("a")],
    );
}

// `$id` counts on the way from `#/components/tree`, but not on the way of the longer pointer
#[test]
fn test_bundle_embeds_every_resource_that_a_reference_names_from_different_base_uris() {
    let root = json!({
        "$id": "https://example.com/root",
        "properties": {
            "tree": {"$ref": "#/components/tree"},
            "leaf": {"$ref": "#/components/tree/properties/leaf"}
        },
        "components": {"tree": {"properties": {"leaf": {"$id": "nested/", "$ref": "count"}}}}
    });
    let resources = [
        (COUNT_URI, count_schema()),
        (
            "https://example.com/nested/count",
            json!({"type": "string"}),
        ),
    ];

    let bundled = try_bundle_with_resources(&root, &resources).expect("bundle failed");

    let mut expected = root.clone();
    expected["$defs"] = json!({
        COUNT_URI: count_schema(),
        "https://example.com/nested/count": {
            "$id": "https://example.com/nested/count",
            "type": "string"
        }
    });
    assert_eq!(bundled, expected);
    assert_bundle_parity(
        &root,
        &resources,
        &[json!({"tree": {"leaf": "a"}, "leaf": 1})],
        &[json!({"tree": {"leaf": 1}}), json!({"leaf": "a"})],
    );
}

#[test_case(&json!({"const": {"$ref": "https://example.com/missing"}}); "const")]
#[test_case(&json!({"enum": [{"$ref": "https://example.com/missing"}]}); "enum")]
#[test_case(&json!({"default": {"$ref": "https://example.com/missing"}}); "default")]
#[test_case(&json!({"examples": [{"$ref": "https://example.com/missing"}]}); "examples")]
#[test_case(&json!({"components": {"count": {"$ref": "https://example.com/missing"}}}); "unknown keyword")]
#[test_case(
    &json!({"components": {
        "first": {"$ref": "#/components/second"},
        "second": {"$ref": "https://example.com/missing"}
    }});
    "reference in data"
)]
#[test_case(&json!({"$ref": "#/components/missing", "components": {}}); "reference that leads nowhere")]
#[test_case(
    &json!({
        "then": {"$ref": "#/components/count"},
        "components": {"count": {"$ref": "https://example.com/missing"}}
    });
    "reference in an ignored branch"
)]
fn test_bundle_keeps_data_as_written(root: &Value) {
    let bundled = try_bundle_with_resources(root, &[]).expect("bundle failed");

    assert_eq!(&bundled, root);
}

// Missing refs reachable from the shared registry fail during registry preparation.
#[test]
fn test_registry_prepare_error_propagates_for_missing_transitive_ref() {
    // `middle` is registered, but it references `leaf` which is not registered.
    let middle = json!({
        "$id": "https://example.com/middle.json",
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "$ref": "https://example.com/leaf.json"
    });
    let result = jsonschema::Registry::new()
        .add("https://example.com/middle.json", middle)
        .expect("resource should be accepted")
        .prepare();
    assert!(
        matches!(result, Err(ReferencingError::Unretrievable { .. })),
        "expected Unretrievable, got: {result:?}"
    );
}

#[test]
fn test_bundle_error_unresolvable_display_and_source() {
    use std::error::Error;
    let err = jsonschema::bundle(&json!({"$ref": "https://example.com/missing.json"}))
        .expect_err("unresolvable ref must fail");
    assert!(
        matches!(err, ReferencingError::Unretrievable { .. }),
        "expected Unretrievable, got: {err:?}"
    );
    let msg = err.to_string();
    assert!(
        msg.contains("https://example.com/missing.json"),
        "unexpected message: {msg}"
    );
    assert!(err.source().is_some(), "Unretrievable must expose a source");
}

#[test_case(
    "htt://example.com/b.json",
    "Resource 'htt://example.com/b.json' is not present in a registry and retrieving it failed: Unknown scheme htt";
    "resource"
)]
#[test_case(
    "https://example.com/a.json#/$defs/Y",
    "Pointer '/$defs/Y' does not exist";
    "pointer into a registered resource"
)]
fn test_bundle_unresolvable_reference_with_registry(reference: &str, message: &str) {
    let resources = [("https://example.com/a.json", resource_with_defs())];
    let error = try_bundle_with_resources(&json!({"$ref": reference}), &resources)
        .expect_err("the reference does not resolve");
    assert_eq!(error.to_string(), message);
}

#[test]
fn test_bundle_error_invalid_schema() {
    let schema = json!({
        "$schema": "https://example.com/custom-meta",
        "type": "string"
    });
    let err = jsonschema::bundle(&schema).expect_err("unknown meta-schema must fail");
    assert!(
        !matches!(err, ReferencingError::Unretrievable { .. }),
        "unexpected Unretrievable, got: {err:?}"
    );
}

const OPENAPI_URI: &str = "https://example.com/openapi.json";

fn openapi_document() -> Value {
    json!({
        "openapi": "3.1.0",
        "components": {"schemas": {
            "Name": {"$anchor": "name", "type": "string"},
            "Pet": {"$id": "https://example.com/pet", "type": "object", "properties": {"name": {"type": "string"}}},
            "Owner": {"$id": "https://example.com/owner", "type": "object", "properties": {"name": {"$ref": "openapi.json#name"}}}
        }}
    })
}

#[test_case(&json!({"$ref": "https://example.com/openapi.json#/components/schemas/Name"}); "pointer into the document")]
#[test_case(&json!({"$ref": "https://example.com/openapi.json#name"}); "anchor of a schema object")]
#[test_case(&json!({"$ref": "https://example.com/owner"}); "schema object that references the document")]
#[test_case(&json!({"then": {"$ref": "https://example.com/openapi.json#name"}}); "ignored branch")]
#[test_case(&json!({"then": {"$ref": "https://example.com/owner"}}); "schema object in an ignored branch")]
#[test_case(
    &json!({"allOf": [{"then": {"$ref": "https://example.com/owner"}}, {"$ref": "https://example.com/owner"}]});
    "schema object in an ignored branch first"
)]
#[test_case(
    &json!({"allOf": [{"$ref": "https://example.com/owner"}, {"then": {"$ref": "https://example.com/owner"}}]});
    "schema object in an ignored branch last"
)]
fn test_bundle_rejects_reference_into_openapi_document(schema: &Value) {
    let document = openapi_document();
    let registry = Registry::new()
        .add(OPENAPI_URI, OpenApi::document(&document))
        .expect("document should be accepted")
        .prepare()
        .expect("registry build failed");
    let error = jsonschema::options()
        .with_registry(&registry)
        .bundle(schema)
        .expect_err("an Open API document is not a schema to embed");
    assert_eq!(
        error.to_string(),
        "Open API document 'https://example.com/openapi.json' is not a schema to embed in a bundle"
    );
}

#[test]
fn test_bundle_names_openapi_document_by_its_base_uri() {
    let document = json!({
        "openapi": "3.2.0",
        "$self": "https://example.com/api/openapi",
        "components": {"schemas": {"Name": {"type": "string"}}}
    });
    let registry = Registry::new()
        .add(OPENAPI_URI, OpenApi::document(&document))
        .expect("document should be accepted")
        .prepare()
        .expect("registry build failed");
    let error = jsonschema::options()
        .with_registry(&registry)
        .bundle(&json!({"$ref": "https://example.com/openapi.json#/components/schemas/Name"}))
        .expect_err("an Open API document is not a schema to embed");
    assert!(matches!(
        error,
        ReferencingError::OpenApiDocumentInBundle { uri } if uri == "https://example.com/api/openapi"
    ));
}

#[test]
fn test_bundle_embeds_openapi_schema_object_with_id() {
    let document = openapi_document();
    let registry = Registry::new()
        .add(OPENAPI_URI, OpenApi::document(&document))
        .expect("document should be accepted")
        .prepare()
        .expect("registry build failed");
    let bundled = jsonschema::options()
        .with_registry(&registry)
        .bundle(&json!({"$ref": "https://example.com/pet"}))
        .expect("bundles");
    assert_eq!(
        bundled,
        json!({
            "$ref": "https://example.com/pet",
            "$defs": {"https://example.com/pet": document["components"]["schemas"]["Pet"]}
        })
    );
}
