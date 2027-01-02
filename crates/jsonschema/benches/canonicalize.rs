#[cfg(not(target_arch = "wasm32"))]
mod bench {
    use benchmark::{
        read_json, FHIR_SCHEMA, GEOJSON, KUBERNETES, OPEN_API, RECURSIVE_SCHEMA, SWAGGER,
    };
    use codspeed_criterion_compat::{criterion_group, Criterion};
    use serde_json::{json, Map, Value};

    // Each `$def` references the two before it, so canonicalizing the tail resolves a dense chain.
    fn chained_ref_defs(n: usize) -> Value {
        let mut defs = Map::new();
        defs.insert(
            "base".into(),
            json!({"type": "object", "properties": {"id": {"type": "string"}}}),
        );
        for i in 0..n {
            let a = if i == 0 {
                "base".to_string()
            } else {
                format!("d{}", i - 1)
            };
            let b = if i < 2 {
                "base".to_string()
            } else {
                format!("d{}", i - 2)
            };
            defs.insert(
                format!("d{i}"),
                json!({"allOf": [
                    {"$ref": format!("#/$defs/{a}")},
                    {"$ref": format!("#/$defs/{b}")},
                    {"type": "object", "properties": {
                        format!("p{i}"): {"type": "integer", "minimum": i},
                        format!("q{i}"): {"type": "string"},
                    }},
                ]}),
            );
        }
        json!({"$ref": format!("#/$defs/d{}", n - 1), "$defs": defs})
    }

    // An object beside `not` over its own closed form: `outer` properties, each a pointer to a
    // closed object of `inner` string properties.
    fn wide(outer: usize, inner: usize) -> Value {
        let mut defs = Map::new();
        let mut properties = Map::new();
        for i in 0..outer {
            let nested: Map<String, Value> = (0..inner)
                .map(|j| (format!("c{i}_{j}"), json!({"type": "string"})))
                .collect();
            defs.insert(
                format!("d{i}"),
                json!({"type": "object", "properties": nested, "additionalProperties": false}),
            );
            properties.insert(format!("p{i}"), json!({"$ref": format!("#/$defs/d{i}")}));
        }
        json!({
            "$defs": defs,
            "type": "object",
            "properties": properties,
            "not": {"properties": properties, "additionalProperties": false}
        })
    }

    // Each definition extends the two after it, and closed ones extend the first, so `unevaluated`
    // depends on what all of them evaluate.
    fn closed_over_shared_definitions(
        unevaluated: &str,
        evaluated: impl Fn(usize) -> (&'static str, Value),
    ) -> Value {
        const SHARED: usize = 14;
        const CLOSED: usize = 8;
        let mut defs = Map::new();
        for i in 0..SHARED {
            let (keyword, value) = evaluated(i);
            let extended: Vec<Value> = (i + 1..SHARED)
                .take(2)
                .map(|next| json!({"$ref": format!("#/$defs/shared{next}")}))
                .collect();
            let mut shared = json!({keyword: value});
            if !extended.is_empty() {
                shared["allOf"] = json!(extended);
            }
            defs.insert(format!("shared{i}"), shared);
        }
        let mut properties = Map::new();
        for i in 0..CLOSED {
            defs.insert(
                format!("closed{i}"),
                json!({
                    "allOf": [{"$ref": "#/$defs/shared0"}],
                    "properties": {format!("own{i}"): {"type": "string"}},
                    unevaluated: false,
                }),
            );
            properties.insert(
                format!("p{i}"),
                json!({"$ref": format!("#/$defs/closed{i}")}),
            );
        }
        json!({"$defs": defs, "type": "object", "properties": properties})
    }

    // Each definition adds one property to the one after it.
    fn chain_of_extended_definitions(levels: usize, closed: bool) -> Value {
        let mut defs = Map::with_capacity(levels);
        for i in 0..levels {
            let mut level = json!({"properties": {format!("p{i}"): {"type": "integer"}}});
            if i + 1 < levels {
                level["allOf"] = json!([{"$ref": format!("#/$defs/level{}", i + 1)}]);
            }
            if closed {
                level["unevaluatedProperties"] = json!(false);
            }
            defs.insert(format!("level{i}"), level);
        }
        json!({"$defs": defs, "$ref": "#/$defs/level0"})
    }

    // The same chain with each level written inside the previous one.
    fn chain_of_nested_all_of(levels: usize) -> Value {
        let mut schema = json!({"properties": {format!("p{levels}"): {"type": "integer"}}});
        for i in (0..levels).rev() {
            // `json!` would copy all levels below at every level.
            let mut level = Map::new();
            level.insert(
                "properties".to_string(),
                json!({format!("p{i}"): {"type": "integer"}}),
            );
            level.insert("allOf".to_string(), Value::Array(vec![schema]));
            schema = Value::Object(level);
        }
        schema
    }

    // The fixture is a Swagger document, not a schema; rooted at three API objects, canonicalize
    // reads its `definitions` instead of returning `true`.
    fn kubernetes_api_schema() -> Value {
        let mut document = read_json(KUBERNETES);
        json!({
            "anyOf": [
                {"$ref": "#/definitions/io.k8s.api.core.v1.Pod"},
                {"$ref": "#/definitions/io.k8s.api.apps.v1.Deployment"},
                {"$ref": "#/definitions/io.k8s.api.core.v1.Service"},
            ],
            "definitions": document["definitions"].take(),
        })
    }

    pub(crate) fn bench_canonicalize(c: &mut Criterion) {
        let wide_anyof_in_allof = json!({"allOf": [
            {"anyOf": (0..40_usize)
                .map(|i| json!({"type": "integer", "minimum": i, "maximum": i + 10}))
                .collect::<Vec<_>>()},
            {"type": "integer", "minimum": 5},
        ]});

        let deep_allof_chain = {
            let mut s = json!({"type": "integer", "minimum": 0});
            for _ in 0..30 {
                s = json!({"allOf": [s, {"type": "integer", "maximum": 1000}]});
            }
            s
        };

        let many_small_allofs_inside_object = {
            let mut props = Map::with_capacity(50);
            for i in 0..50_usize {
                props.insert(
                    format!("p{i}"),
                    json!({"allOf": [
                        {"type": "integer", "minimum": 0},
                        {"type": "integer", "maximum": 100},
                    ]}),
                );
            }
            json!({"type": "object", "properties": props})
        };

        // Bounds far from zero with `multipleOf: 0.5`: each end snaps onto a multiple, which needs
        // the exact rational the literal names.
        let wide_numeric_grid = json!({
            "type": "number",
            "multipleOf": 0.5,
            "minimum": -1e308,
            "maximum": 1e308,
        });

        // Ranges that neither overlap nor touch, so none merges with another.
        let separate_ranges = |kind: &str, lowest: &str, highest: &str| {
            json!({"anyOf": (0..1000_usize)
                .map(|i| json!({"type": kind, lowest: i * 10, highest: i * 10 + 5}))
                .collect::<Vec<_>>()})
        };
        let separate_integer_ranges = separate_ranges("integer", "minimum", "maximum");
        let separate_number_ranges = separate_ranges("number", "minimum", "maximum");
        let separate_string_lengths = separate_ranges("string", "minLength", "maxLength");
        let separate_array_lengths = separate_ranges("array", "minItems", "maxItems");

        // No branch covers another, which takes comparing the patterns of every two branches.
        let strings_with_several_patterns = json!({"anyOf": (0..32_usize)
            .map(|i| json!({
                "type": "string",
                "minLength": 1 + i % 4,
                "allOf": [{"pattern": format!("^b{i}-")}, {"pattern": "d"}, {"pattern": "e"}]
            }))
            .collect::<Vec<_>>()});

        let object_with_properties = json!({
            "type": "object",
            "properties": {
                "id": {"type": "integer", "minimum": 0},
                "name": {"type": "string", "minLength": 1, "maxLength": 100},
                "tags": {"type": "array", "items": {"type": "string"}},
                "active": {"type": "boolean"},
            },
            "required": ["id", "name"],
            "additionalProperties": false,
        });

        let chained_refs = chained_ref_defs(160);

        // Each `if`/`then` becomes an `anyOf` over the negated condition, and `allOf` multiplies
        // their branches, so the same pair of branches is intersected over and over.
        let negated_branches_in_allof = json!({"allOf": (0..3_usize)
            .map(|i| json!({
                "if": {"type": "object", "properties": {"kind": {
                    "type": "array",
                    "items": {"type": "string"},
                    "anyOf": [
                        {"contains": {"const": format!("c{i}")}},
                        {"contains": {"const": format!("prefix:c{i}")}},
                    ],
                }}},
                "then": {"type": "object", "properties": {
                    "payload": {"type": "string", "minLength": i + 1},
                }},
            }))
            .collect::<Vec<_>>()});

        // `not` over an object turns each property into its own branch, and the union then reads
        // every branch against every other.
        let negated_wide_object = {
            let mut props = Map::with_capacity(128);
            for i in 0..128_usize {
                props.insert(
                    format!("p{i}"),
                    json!({"type": "string", "minLength": i % 3}),
                );
            }
            json!({"not": {"type": "object", "properties": props}})
        };

        // A closed map under `not`: every branch it turns into is read against every other.
        let negated_closed_object = {
            let mut props = Map::with_capacity(64);
            for i in 0..64_usize {
                props.insert(format!("p{i}"), json!({"type": "string"}));
            }
            json!({"not": {
                "type": "object",
                "additionalProperties": false,
                "properties": props,
            }})
        };

        // A closed map whose entries are unions, the shape a linter configuration takes: `not`
        // over it crosses two wide unions before their branches are minimized.
        let negated_closed_object_of_unions = {
            let mut rules = Map::with_capacity(50);
            for i in 0..50_usize {
                rules.insert(
                    format!("R{i}"),
                    json!({"anyOf": [
                        {"enum": ["off", "warning"]},
                        {"type": "object", "additionalProperties": false, "properties": {
                            "severity": {"type": "string"},
                        }},
                    ]}),
                );
            }
            json!({"not": {
                "type": "object",
                "additionalProperties": false,
                "properties": {"rules": {
                    "type": "object",
                    "additionalProperties": false,
                    "properties": rules,
                }},
            }})
        };

        // Every branch accepts the empty object, so each one overlaps all the others.
        let overlapping_open_objects = json!({"type": "array", "items": {"anyOf": (0..64_usize)
            .map(|i| json!({"type": "object", "properties": {format!("p{i}"): {"type": "integer"}}}))
            .collect::<Vec<_>>()}});

        // Each dependency is a union over holding its key or not, and the chain links them all.
        let dependency_chain = {
            let mut dependencies = Map::with_capacity(48);
            for i in 0..48_usize {
                dependencies.insert(format!("f{i}"), json!([format!("f{}", i + 1)]));
            }
            json!({"type": "object", "dependentRequired": dependencies})
        };

        // Every `anyOf` doubles the branches, so the product of all 24 exceeds the budget.
        let all_of_two_way_unions = json!({"allOf": (0..24_usize)
            .map(|i| json!({"anyOf": [
                {"required": [format!("a{i}")]},
                {"required": [format!("b{i}")]},
            ]}))
            .collect::<Vec<_>>()});

        let unevaluated_properties_over_shared_definitions =
            closed_over_shared_definitions("unevaluatedProperties", |i| {
                let properties: Map<String, Value> = (0..8_usize)
                    .map(|j| (format!("s{i}_{j}"), json!({"type": "integer"})))
                    .collect();
                ("properties", json!(properties))
            });
        let unevaluated_items_over_shared_definitions =
            closed_over_shared_definitions("unevaluatedItems", |i| {
                (
                    "prefixItems",
                    json!(vec![json!({"type": "integer"}); i + 1]),
                )
            });

        // Both branches of each level extend the next one, and evaluate the same properties.
        let unevaluated_properties_over_shared_alternatives = {
            const LEVELS: usize = 12;
            let mut defs = Map::with_capacity(LEVELS + 1);
            for i in 0..LEVELS {
                let next = format!("#/$defs/level{}", i + 1);
                defs.insert(
                    format!("level{i}"),
                    json!({"anyOf": [
                        {"$ref": next, "required": ["a"]},
                        {"$ref": next, "required": ["b"]},
                    ]}),
                );
            }
            defs.insert(
                format!("level{LEVELS}"),
                json!({"properties": {"a": {"type": "integer"}, "b": {"type": "string"}}}),
            );
            json!({"$defs": defs, "$ref": "#/$defs/level0", "unevaluatedProperties": false})
        };

        // Every part extends one definition, whose condition decides what is evaluated.
        let unevaluated_properties_over_shared_condition = {
            let mut defs = Map::with_capacity(8);
            defs.insert(
                "base".into(),
                json!({
                    "properties": {"kind": {"type": "string"}},
                    "if": {"required": ["kind"]},
                    "then": {"properties": {"size": {"type": "integer"}}},
                }),
            );
            let mut parts = Vec::with_capacity(7);
            for i in 0..7_usize {
                defs.insert(
                    format!("part{i}"),
                    json!({
                        "allOf": [{"$ref": "#/$defs/base"}],
                        "properties": {format!("p{i}"): {"type": "integer"}},
                    }),
                );
                parts.push(json!({"$ref": format!("#/$defs/part{i}")}));
            }
            json!({"$defs": defs, "allOf": parts, "unevaluatedProperties": false})
        };

        let many_extended_definitions = chain_of_extended_definitions(1600, false);
        let many_nested_all_of = chain_of_nested_all_of(3200);
        let extended_closed_definitions = chain_of_extended_definitions(200, true);
        // A few of the definitions also require one of two properties.
        let extended_definitions_with_alternatives = {
            let mut schema = chain_of_extended_definitions(200, false);
            for i in [0, 67, 134] {
                schema["$defs"][format!("level{i}")]["anyOf"] = json!([
                    {"required": [format!("p{i}")]},
                    {"required": [format!("p{}", i + 1)]},
                ]);
            }
            schema
        };

        let wide_15_40 = wide(15, 40);
        let wide_8_200 = wide(8, 200);

        let open_api = read_json(OPEN_API);
        let swagger = read_json(SWAGGER);
        let geojson = read_json(GEOJSON);
        let recursive = read_json(RECURSIVE_SCHEMA);
        let kubernetes = kubernetes_api_schema();
        let fhir = read_json(FHIR_SCHEMA);

        let cases: &[(&str, &Value)] = &[
            ("wide_anyof_in_allof", &wide_anyof_in_allof),
            ("deep_allof_chain", &deep_allof_chain),
            (
                "many_small_allofs_inside_object",
                &many_small_allofs_inside_object,
            ),
            ("negated_branches_in_allof", &negated_branches_in_allof),
            ("negated_wide_object", &negated_wide_object),
            ("negated_closed_object", &negated_closed_object),
            (
                "negated_closed_object_of_unions",
                &negated_closed_object_of_unions,
            ),
            ("overlapping_open_objects", &overlapping_open_objects),
            ("dependency_chain", &dependency_chain),
            ("all_of_two_way_unions", &all_of_two_way_unions),
            (
                "unevaluated_properties_over_shared_definitions",
                &unevaluated_properties_over_shared_definitions,
            ),
            (
                "unevaluated_items_over_shared_definitions",
                &unevaluated_items_over_shared_definitions,
            ),
            (
                "unevaluated_properties_over_shared_alternatives",
                &unevaluated_properties_over_shared_alternatives,
            ),
            (
                "unevaluated_properties_over_shared_condition",
                &unevaluated_properties_over_shared_condition,
            ),
            ("many_extended_definitions", &many_extended_definitions),
            ("many_nested_all_of", &many_nested_all_of),
            ("extended_closed_definitions", &extended_closed_definitions),
            (
                "extended_definitions_with_alternatives",
                &extended_definitions_with_alternatives,
            ),
            ("wide_15_40", &wide_15_40),
            ("wide_8_200", &wide_8_200),
            ("wide_numeric_grid", &wide_numeric_grid),
            ("separate_integer_ranges", &separate_integer_ranges),
            ("separate_number_ranges", &separate_number_ranges),
            ("separate_string_lengths", &separate_string_lengths),
            ("separate_array_lengths", &separate_array_lengths),
            (
                "strings_with_several_patterns",
                &strings_with_several_patterns,
            ),
            ("object_with_properties", &object_with_properties),
            ("chained_refs", &chained_refs),
            ("open_api", &open_api),
            ("swagger", &swagger),
            ("geojson", &geojson),
            ("recursive", &recursive),
            ("kubernetes", &kubernetes),
            ("fhir", &fhir),
        ];

        for (name, schema) in cases {
            c.bench_function(&format!("canonicalize/{name}"), |b| {
                b.iter_with_large_drop(|| jsonschema::canonicalize(schema).expect("valid schema"));
            });
        }
    }

    fn canonical(schema: &Value) -> jsonschema::canonical::CanonicalSchema {
        jsonschema::canonicalize(schema).expect("valid schema")
    }

    pub(crate) fn bench_emit(c: &mut Criterion) {
        let open_api = canonical(&read_json(OPEN_API));
        let chained_refs = canonical(&chained_ref_defs(160));
        let kubernetes = canonical(&kubernetes_api_schema());
        let fhir = canonical(&read_json(FHIR_SCHEMA));
        let recursive = canonical(&read_json(RECURSIVE_SCHEMA));
        let cases = [
            ("open_api", &open_api),
            ("chained_refs", &chained_refs),
            ("kubernetes", &kubernetes),
            ("fhir", &fhir),
            ("recursive", &recursive),
        ];
        for (name, schema) in cases {
            c.bench_function(&format!("emit/{name}"), |b| {
                b.iter_with_large_drop(|| schema.to_json_schema());
            });
        }
    }

    criterion_group!(benches, bench_canonicalize, bench_emit);
}

#[cfg(not(target_arch = "wasm32"))]
codspeed_criterion_compat::criterion_main!(bench::benches);

#[cfg(target_arch = "wasm32")]
fn main() {}
