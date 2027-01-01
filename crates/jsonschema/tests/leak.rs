use jsonschema::{Keyword, ValidationError};
use serde_json::{json, Map, Value};
use std::sync::{Arc, Weak};
use test_case::test_case;

struct DropProbe;

struct ProbeKeyword {
    _probe: Arc<DropProbe>,
}

impl<'i> Keyword<'i> for ProbeKeyword {
    fn validate(&self, _instance: &'i Value) -> Result<(), ValidationError<'i>> {
        Ok(())
    }

    fn is_valid(&self, _instance: &'i Value) -> bool {
        true
    }
}

/// Definitions in a `$ref` cycle longer than the nested `$ref` compilation limit, so the compiler
/// cuts the chain and compiles the rest after its referrers.
const CYCLE_LENGTH: usize = 64;

fn tree_schema() -> Value {
    json!({
        "$defs": {
            "Tree": {
                "type": "object",
                "leak-probe": true,
                "properties": {
                    "value": {"type": "integer"},
                    "children": {
                        "type": "array",
                        "items": {"$ref": "#/$defs/Tree"}
                    }
                }
            }
        },
        "$ref": "#/$defs/Tree"
    })
}

/// Definitions `{name}0` to `{name}{CYCLE_LENGTH - 1}`, each referring to the next and the last
/// to `last`.
fn ref_chain(name: &str, last: &str) -> Map<String, Value> {
    let mut definitions = Map::new();
    for idx in 0..CYCLE_LENGTH {
        let next = if idx + 1 < CYCLE_LENGTH {
            format!("#/$defs/{name}{}", idx + 1)
        } else {
            last.to_string()
        };
        definitions.insert(
            format!("{name}{idx}"),
            json!({"leak-probe": true, "properties": {"next": {"$ref": next}}}),
        );
    }
    definitions
}

fn ref_cycle_schema() -> Value {
    json!({"$defs": ref_chain("C", "#/$defs/C0"), "$ref": "#/$defs/C0"})
}

/// The chain end refers back to its middle, compiled while the end waited.
fn back_into_chain_schema() -> Value {
    let middle = format!("#/$defs/C{}", CYCLE_LENGTH / 2);
    json!({"$defs": ref_chain("C", &middle), "$ref": "#/$defs/C0"})
}

/// The chain end refers back to its start through an anchor, a second name for a compiled node.
fn back_through_anchor_schema() -> Value {
    let mut definitions = ref_chain("C", "#start");
    definitions["C0"]["$anchor"] = json!("start");
    json!({"$defs": definitions, "$ref": "#/$defs/C0"})
}

/// The chain end refers to a definition compiled after the chain was cut, which refers to its start.
fn through_later_definition_schema() -> Value {
    let mut definitions = ref_chain("C", "#/$defs/Later");
    definitions.insert(
        "Later".to_string(),
        json!({"leak-probe": true, "properties": {"next": {"$ref": "#/$defs/C0"}}}),
    );
    json!({
        "$defs": definitions,
        "allOf": [{"$ref": "#/$defs/C0"}, {"$ref": "#/$defs/Later"}]
    })
}

/// Two chains, each cut, the end of one referring into the other and back.
fn across_chains_schema() -> Value {
    let mut definitions = ref_chain("A", &format!("#/$defs/B{}", CYCLE_LENGTH / 2));
    definitions.extend(ref_chain("B", "#/$defs/A0"));
    json!({
        "$defs": definitions,
        "allOf": [{"$ref": "#/$defs/A0"}, {"$ref": "#/$defs/B0"}]
    })
}

/// The schema enters the cycle at a subschema of the chain end, which the end compiles again.
fn into_subschema_schema() -> Value {
    let entry = format!("#/$defs/C{}/properties/next", CYCLE_LENGTH - 1);
    json!({"$defs": ref_chain("C", "#/$defs/C0"), "$ref": entry})
}

/// Definitions applying the next one through `if` without `then` and `else`, the last applying
/// `last`.
fn if_chain_schema(last: &str) -> Value {
    let mut definitions = ref_chain("C", last);
    for definition in definitions.values_mut() {
        definition["if"] = definition["properties"]["next"].take();
        definition["properties"] = json!({});
    }
    json!({"$defs": definitions, "$ref": "#/$defs/C0"})
}

/// Every definition of a cycle refers to its start through `if` without `then` and `else`.
fn back_through_if_schema() -> Value {
    let mut definitions = ref_chain("C", "#/$defs/C0");
    for definition in definitions.values_mut() {
        definition["if"] = json!({"$ref": "#/$defs/C0"});
    }
    json!({"$defs": definitions, "$ref": "#/$defs/C0"})
}

/// A definition under `unevaluatedProperties` that applies itself through `then`.
fn unevaluated_through_then_schema() -> Value {
    json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "$defs": {
            "Node": {
                "properties": {"a": {}},
                "if": {"leak-probe": true, "required": ["z"]},
                "then": {"$ref": "#/$defs/Node"}
            }
        },
        "$ref": "#/$defs/Node",
        "unevaluatedProperties": false
    })
}

/// The same for `unevaluatedItems`.
fn unevaluated_items_through_then_schema() -> Value {
    json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "$defs": {
            "Node": {
                "prefixItems": [{}],
                "if": {"leak-probe": true, "minItems": 3},
                "then": {"$ref": "#/$defs/Node"}
            }
        },
        "$ref": "#/$defs/Node",
        "unevaluatedItems": false
    })
}

/// The schema with `unevaluatedProperties` applies itself through `then`.
fn unevaluated_root_through_then_schema() -> Value {
    json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "properties": {"a": {}},
        "if": {"leak-probe": true, "required": ["z"]},
        "then": {"$ref": "#"},
        "unevaluatedProperties": false
    })
}

/// Definitions applying the next one in place under `unevaluatedProperties` or `unevaluatedItems`,
/// the last applying `last`, so the build cuts the chain and compiles the rest after its referrers.
fn unevaluated_chain(keyword: &str, last: &str) -> Value {
    let (evaluates, condition) = if keyword == "unevaluatedItems" {
        (
            json!({"prefixItems": [{}]}),
            json!({"leak-probe": true, "minItems": 3}),
        )
    } else {
        (
            json!({"properties": {"a": {}}}),
            json!({"leak-probe": true, "required": ["z"]}),
        )
    };
    let mut definitions = Map::new();
    for idx in 0..CYCLE_LENGTH {
        let next = if idx + 1 < CYCLE_LENGTH {
            format!("#/$defs/C{}", idx + 1)
        } else {
            last.to_string()
        };
        let mut definition = evaluates.clone();
        definition["if"] = condition.clone();
        definition["then"] = json!({"$ref": next});
        definitions.insert(format!("C{idx}"), definition);
    }
    json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "$defs": definitions,
        "$ref": "#/$defs/C0",
        keyword: false
    })
}

/// Definitions that each have `keyword` and apply the next one, the last applying the middle one.
fn unevaluated_in_every_definition_schema(keyword: &str) -> Value {
    let mut definitions = Map::new();
    for idx in 0..CYCLE_LENGTH {
        let next = if idx + 1 < CYCLE_LENGTH {
            idx + 1
        } else {
            CYCLE_LENGTH / 2
        };
        definitions.insert(
            format!("C{idx}"),
            json!({
                "allOf": [{"$ref": format!("#/$defs/C{next}")}],
                keyword: {"leak-probe": true}
            }),
        );
    }
    json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "$defs": definitions,
        "$ref": "#/$defs/C0"
    })
}

/// `definitions` at the end of a chain of `allOf` under `unevaluatedItems`, entered at `First`.
fn chain_into(definitions: &Value) -> Value {
    let mut definitions = definitions
        .as_object()
        .expect("definitions are an object")
        .clone();
    for idx in 0..CYCLE_LENGTH {
        let next = if idx + 1 < CYCLE_LENGTH {
            format!("#/$defs/C{}", idx + 1)
        } else {
            "#/$defs/First".to_string()
        };
        definitions.insert(format!("C{idx}"), json!({"allOf": [{"$ref": next}]}));
    }
    json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "$defs": definitions,
        "$ref": "#/$defs/C0",
        "unevaluatedItems": {}
    })
}

/// A definition that refers to both definitions of a cycle.
fn two_references_into_cycle_schema() -> Value {
    chain_into(&json!({
        "First": {"$ref": "#/$defs/Second", "allOf": [{"allOf": [{"$ref": "#/$defs/Third"}]}]},
        "Second": {"allOf": [{"$ref": "#/$defs/Third", "leak-probe": true}]},
        "Third": {"$ref": "#/$defs/Second"}
    }))
}

/// A cycle back to the root through subschemas with their own `unevaluatedItems` and
/// `unevaluatedProperties`.
fn nested_unevaluated_in_cycle_schema() -> Value {
    chain_into(&json!({
        "First": {"allOf": [{"$ref": "#/$defs/Second", "unevaluatedItems": {}}]},
        "Second": {"allOf": [{"$ref": "#/$defs/Third", "leak-probe": true}]},
        "Third": {"allOf": [{"$ref": "#"}], "unevaluatedProperties": {}}
    }))
}

fn run_validator(probe: Arc<DropProbe>, schema: &Value, instance: &Value) {
    let validator = jsonschema::options()
        .with_keyword("leak-probe", move |_, _, _| {
            Ok(Box::new(ProbeKeyword {
                _probe: Arc::clone(&probe),
            }))
        })
        .build(schema)
        .expect("schema must compile");

    assert!(validator.is_valid(instance));
}

#[test]
fn recursive_validator_releases_tree_on_drop() {
    let probe = Arc::new(DropProbe);
    let weak: Weak<DropProbe> = Arc::downgrade(&probe);

    let instance = json!({
        "value": 1,
        "children": [
            {"value": 2, "children": []},
            {"value": 3, "children": [{"value": 4, "children": []}]}
        ]
    });
    run_validator(probe, &tree_schema(), &instance);

    assert!(
        weak.upgrade().is_none(),
        "recursive validator tree leaked on drop",
    );
}

#[test]
fn long_ref_cycle_releases_tree_on_drop() {
    let probe = Arc::new(DropProbe);
    let weak: Weak<DropProbe> = Arc::downgrade(&probe);

    run_validator(probe, &ref_cycle_schema(), &json!({"next": {"next": {}}}));

    assert!(weak.upgrade().is_none(), "long `$ref` cycle leaked on drop");
}

#[test_case(&back_into_chain_schema(); "back into the chain")]
#[test_case(&back_through_anchor_schema(); "back through an anchor")]
#[test_case(&through_later_definition_schema(); "through a later definition")]
#[test_case(&across_chains_schema(); "across chains")]
#[test_case(&into_subschema_schema(); "into a subschema")]
#[test_case(&if_chain_schema("#/$defs/C0"); "through if to the start")]
#[test_case(&if_chain_schema("#/$defs/C32"); "through if into the middle")]
#[test_case(&back_through_if_schema(); "back through if")]
fn ref_cycle_through_deferred_target_releases_tree_on_drop(schema: &Value) {
    let probe = Arc::new(DropProbe);
    let weak: Weak<DropProbe> = Arc::downgrade(&probe);

    run_validator(probe, schema, &json!({"next": {"next": {}}}));

    assert!(weak.upgrade().is_none(), "`$ref` cycle leaked on drop");
}

#[test_case(&unevaluated_through_then_schema(), &json!({"a": 1}); "unevaluatedProperties through then")]
#[test_case(&unevaluated_items_through_then_schema(), &json!([1]); "unevaluatedItems through then")]
#[test_case(&unevaluated_root_through_then_schema(), &json!({"a": 1}); "back to the schema with unevaluatedProperties")]
#[test_case(&unevaluated_in_every_definition_schema("unevaluatedProperties"), &json!({"a": 1}); "unevaluatedProperties in every definition")]
#[test_case(&unevaluated_in_every_definition_schema("unevaluatedItems"), &json!([1]); "unevaluatedItems in every definition")]
#[test_case(&two_references_into_cycle_schema(), &json!([1]); "two references into the cycle")]
#[test_case(&nested_unevaluated_in_cycle_schema(), &json!([1]); "nested unevaluated keywords in the cycle")]
fn ref_cycle_under_unevaluated_releases_tree_on_drop(schema: &Value, instance: &Value) {
    let probe = Arc::new(DropProbe);
    let weak: Weak<DropProbe> = Arc::downgrade(&probe);

    run_validator(probe, schema, instance);

    assert!(weak.upgrade().is_none(), "`$ref` cycle leaked on drop");
}

#[test_case("unevaluatedProperties", "#/$defs/C0", &json!({"a": 1}); "unevaluatedProperties back to the start")]
#[test_case("unevaluatedProperties", "#/$defs/C32", &json!({"a": 1}); "unevaluatedProperties back into the middle")]
#[test_case("unevaluatedItems", "#/$defs/C0", &json!([1]); "unevaluatedItems back to the start")]
#[test_case("unevaluatedItems", "#/$defs/C32", &json!([1]); "unevaluatedItems back into the middle")]
fn long_ref_cycle_under_unevaluated_releases_tree_on_drop(
    keyword: &str,
    last: &str,
    instance: &Value,
) {
    let probe = Arc::new(DropProbe);
    let weak: Weak<DropProbe> = Arc::downgrade(&probe);

    run_validator(probe, &unevaluated_chain(keyword, last), instance);

    assert!(weak.upgrade().is_none(), "`$ref` cycle leaked on drop");
}
