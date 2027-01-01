#[cfg(not(target_arch = "wasm32"))]
mod bench {
    use std::{collections::BTreeMap, hint::black_box};

    pub(crate) use benchmark::{read_json, Benchmark, SMALL_SCHEMAS};
    pub(crate) use codspeed_criterion_compat::{criterion_group, BenchmarkId, Criterion};
    pub(crate) use jsonschema::{Registry, RegistryBuilder};
    pub(crate) use serde_json::{json, Value};

    pub(crate) fn bench_build(c: &mut Criterion, name: &str, schema: &Value) {
        c.bench_with_input(BenchmarkId::new("build", name), schema, |b, schema| {
            b.iter_with_large_drop(|| jsonschema::validator_for(schema).expect("Valid schema"));
        });
    }

    pub(crate) fn bench_build_map(c: &mut Criterion, name: &str, schema: &Value) {
        c.bench_with_input(BenchmarkId::new("build_map", name), schema, |b, schema| {
            b.iter_with_large_drop(|| jsonschema::validator_map_for(schema).expect("Valid schema"));
        });
    }

    pub(crate) fn bench_is_valid(c: &mut Criterion, name: &str, schema: &Value, instance: &Value) {
        let validator = jsonschema::validator_for(schema).expect("Valid schema");
        c.bench_with_input(
            BenchmarkId::new("is_valid", name),
            instance,
            |b, instance| {
                b.iter(|| black_box(validator.is_valid(instance)));
            },
        );
    }

    // The first validation finishes work that the build leaves out.
    pub(crate) fn bench_build_and_is_valid(
        c: &mut Criterion,
        name: &str,
        schema: &Value,
        instance: &Value,
    ) {
        c.bench_function(&format!("build_and_is_valid/{name}"), |b| {
            b.iter_with_large_drop(|| {
                let validator = jsonschema::validator_for(schema).expect("Valid schema");
                black_box(validator.is_valid(instance));
                validator
            });
        });
    }

    pub(crate) fn bench_validate(c: &mut Criterion, name: &str, schema: &Value, instance: &Value) {
        let validator = jsonschema::validator_for(schema).expect("Valid schema");
        c.bench_with_input(
            BenchmarkId::new("validate", name),
            instance,
            |b, instance| {
                b.iter(|| black_box(validator.validate(instance)));
            },
        );
    }

    pub(crate) fn bench_iter_errors(
        c: &mut Criterion,
        name: &str,
        schema: &Value,
        instance: &Value,
    ) {
        let validator = jsonschema::validator_for(schema).expect("Valid schema");
        c.bench_with_input(
            BenchmarkId::new("iter_errors", name),
            instance,
            |b, instance| {
                b.iter_with_large_drop(|| black_box(validator.iter_errors(instance).count()));
            },
        );
    }

    pub(crate) fn bench_evaluate(c: &mut Criterion, name: &str, schema: &Value, instance: &Value) {
        let validator = jsonschema::validator_for(schema).expect("Valid schema");
        c.bench_with_input(
            BenchmarkId::new("evaluate", name),
            instance,
            |b, instance| {
                b.iter_with_large_drop(|| black_box(validator.evaluate(instance)));
            },
        );
    }

    pub(crate) fn run_benchmarks(c: &mut Criterion) {
        for benchmark in Benchmark::iter() {
            benchmark.run(&mut |name, schema, instances| {
                bench_build(c, name, schema);
                bench_build_map(c, name, schema);
                for instance in instances {
                    let instance_name = format!("{}/{}", name, instance.name);
                    bench_is_valid(c, &instance_name, schema, &instance.data);
                    bench_validate(c, &instance_name, schema, &instance.data);
                    bench_iter_errors(c, &instance_name, schema, &instance.data);
                    bench_evaluate(c, &instance_name, schema, &instance.data);
                }
            });
        }
    }

    // Every nested `c` member is reached through both `properties` and `patternProperties`, and
    // `allOf` re-enters the root at each level.
    pub(crate) fn run_synthetic_benchmarks(c: &mut Criterion) {
        let schema = json!({
            "allOf": [{"$ref": "#"}],
            "properties": {"c": {"$ref": "#"}},
            "patternProperties": {"^c": {"$ref": "#"}}
        });
        let instance = (0..REF_CYCLE_DEPTH).fold(json!({}), |child, _| json!({"c": child}));
        let name = format!("Ref cycle through several keywords/Depth {REF_CYCLE_DEPTH}");
        bench_is_valid(c, &name, &schema, &instance);
        bench_validate(c, &name, &schema, &instance);
        bench_iter_errors(c, &name, &schema, &instance);
    }

    const REF_CYCLE_DEPTH: usize = 16;

    // Every document refers to one shared document next to its own definitions.
    pub(crate) fn run_multi_document_benchmarks(c: &mut Criterion) {
        let mut documents = BTreeMap::from([(
            "https://example.com/common.json".to_string(),
            json!({"$defs": {
                "id": {"type": "string", "pattern": "^[a-z0-9]+$"},
                "link": {"type": "object", "properties": {"to": {"$ref": "#/$defs/id"}}}
            }}),
        )]);
        let mut properties = json!({});
        for index in 0..DOCUMENTS {
            let uri = format!("https://example.com/records/{index}.json");
            properties[format!("record{index}")] = json!({"$ref": uri});
            let record = json!({
                "type": "object",
                "properties": {
                    "id": {"$ref": "../common.json#/$defs/id"},
                    "links": {"type": "array", "items": {"$ref": "../common.json#/$defs/link"}},
                    "size": {"$ref": "#/$defs/size", "description": "In bytes"}
                },
                "$defs": {"size": {"type": "integer", "minimum": 0}}
            });
            documents.insert(uri, record);
        }
        let schema = json!({"type": "object", "properties": properties});
        let registry = Registry::new()
            .extend(&documents)
            .and_then(RegistryBuilder::prepare)
            .expect("Valid documents");
        let options = jsonschema::options().with_registry(&registry);
        c.bench_function(&format!("bundle/{DOCUMENTS} documents"), |b| {
            b.iter_with_large_drop(|| options.bundle(&schema).expect("Valid references"));
        });
        c.bench_function(&format!("dereference/{DOCUMENTS} documents"), |b| {
            b.iter_with_large_drop(|| options.dereference(&schema).expect("Valid references"));
        });
    }

    const DOCUMENTS: usize = 100;

    // API tools build one validator per parameter or property schema, so a build's fixed cost
    // matters more than its cost per keyword.
    pub(crate) fn run_small_schema_benchmarks(c: &mut Criterion) {
        let fixture = read_json(SMALL_SCHEMAS);
        for name in ["parameters", "properties"] {
            // Some fixture schemas refer to definitions of the document they come from.
            let schemas: Vec<&Value> = fixture[name]
                .as_array()
                .expect("the fixture holds this bucket")
                .iter()
                .filter(|schema| jsonschema::validator_for(schema).is_ok())
                .collect();
            c.bench_function(&format!("build_many/{name}"), |b| {
                b.iter_with_large_drop(|| {
                    schemas
                        .iter()
                        .map(|schema| jsonschema::validator_for(schema).expect("Valid schema"))
                        .collect::<Vec<_>>()
                });
            });
        }
        bench_build(c, "true", &json!(true));
        let schema = json!({"type": "string"});
        bench_build(c, "type_string", &schema);
        c.bench_function("build/type_string_16_formats", |b| {
            b.iter_with_large_drop(|| {
                (0..CUSTOM_FORMATS)
                    .fold(jsonschema::options(), |options, index| {
                        options
                            .with_format(format!("custom-{index}"), |value: &str| !value.is_empty())
                    })
                    .build(&schema)
                    .expect("Valid schema")
            });
        });
    }

    const CUSTOM_FORMATS: usize = 16;

    // Many validators are often built from one registry, so a build should not pay for its size.
    pub(crate) fn run_shared_registry_benchmarks(c: &mut Criterion) {
        let document = json!({"type": "integer"});
        let registry = Registry::new()
            .extend(
                (0..SHARED_DOCUMENTS)
                    .map(|index| (format!("https://example.com/{index}.json"), &document)),
            )
            .and_then(RegistryBuilder::prepare)
            .expect("Valid documents");
        let options = jsonschema::options().with_registry(&registry);
        let schema = json!({"$ref": "https://example.com/0.json"});
        c.bench_function(
            &format!("build/shared registry of {SHARED_DOCUMENTS} documents"),
            |b| {
                b.iter_with_large_drop(|| options.build(&schema).expect("Valid schema"));
            },
        );
    }

    const SHARED_DOCUMENTS: usize = 1000;

    // Request bodies are often small, so the per-call cost of each API matters more than the
    // cost per keyword.
    pub(crate) fn run_small_instance_benchmarks(c: &mut Criterion) {
        let schema = json!({
            "type": "object",
            "properties": {
                "email": {"type": "string", "format": "email"},
                "age": {"type": "integer", "minimum": 0},
                "tags": {"type": "array", "items": {"type": "string"}},
                "status": {"enum": ["active", "inactive"]}
            }
        });
        let valid = json!({
            "email": "user@example.com",
            "age": 42,
            "tags": ["a", "b"],
            "status": "active"
        });
        let invalid = json!({
            "email": "user@example.com",
            "age": -1,
            "tags": ["a", 1],
            "status": "deleted"
        });
        for (name, instance) in [("valid", &valid), ("invalid", &invalid)] {
            let name = format!("Small object/{name}");
            bench_is_valid(c, &name, &schema, instance);
            bench_validate(c, &name, &schema, instance);
            bench_iter_errors(c, &name, &schema, instance);
            bench_evaluate(c, &name, &schema, instance);
        }
    }

    // Schemas that repeat a keyword in many branches or levels.
    pub(crate) fn run_repeated_keyword_benchmarks(c: &mut Criterion) {
        // Every branch names few members of the object.
        let schema = json!({
            "allOf": (0..OBJECT_BRANCHES)
                .map(|index| json!({"properties": {format!("field{index}"): {"type": "integer"}}}))
                .collect::<Vec<_>>()
        });
        let instance: Value = (0..2 * OBJECT_BRANCHES)
            .map(|index| (format!("field{index}"), json!(index)))
            .collect();
        let name = format!("Object in {OBJECT_BRANCHES} branches");
        bench_evaluate(c, &name, &schema, &instance);

        // Every branch matches one item and rejects the others.
        let schema = json!({
            "allOf": (0..CONTAINS_BRANCHES)
                .map(|index| json!({"contains": {"const": index}}))
                .collect::<Vec<_>>()
        });
        let instance = json!((0..CONTAINS_BRANCHES).collect::<Vec<_>>());
        let name = format!("contains in {CONTAINS_BRANCHES} branches");
        bench_evaluate(c, &name, &schema, &instance);

        let schema = (0..UNEVALUATED_DEPTH).fold(
            json!({"properties": {"id": true}}),
            |inner, _| json!({"allOf": [inner], "unevaluatedProperties": false}),
        );
        let name = format!("Nested unevaluatedProperties/Depth {UNEVALUATED_DEPTH}");
        bench_build(c, &name, &schema);
        bench_is_valid(c, &name, &schema, &json!({"id": 1}));

        let reference = json!({"$ref": "#/$defs/Record"});
        let schema = json!({
            "$defs": {"Record": {"properties": {"id": {"type": "integer"}}}},
            "allOf": vec![&reference; REFERENCES]
        });
        let name = format!("Definition in {REFERENCES} branches");
        bench_build(c, &name, &schema);

        let properties: Value = (0..DEFINITION_PROPERTIES)
            .map(|index| (format!("field{index}"), json!({"type": "integer"})))
            .collect();
        let schema = json!({
            "$defs": {"Record": {"properties": properties}},
            "allOf": [reference, reference]
        });
        let instance = json!({"field0": 1});
        let name = format!("Definition of {DEFINITION_PROPERTIES} properties in two branches");
        bench_build_and_is_valid(c, &name, &schema, &instance);

        let schema = json!({"pattern": r"\cA".repeat(CONTROL_CHARACTERS)});
        let name = format!("pattern/{CONTROL_CHARACTERS} control character escapes");
        bench_build(c, &name, &schema);
    }

    // Levels where `unevaluatedProperties` or `unevaluatedItems` checks what the keywords beside it
    // evaluate.
    pub(crate) fn run_nested_unevaluated_benchmarks(c: &mut Criterion) {
        let schema = nested(
            json!({"type": "integer"}),
            |inner| json!({"contains": inner, "unevaluatedItems": false}),
        );
        let name = format!("Nested contains beside unevaluatedItems/Depth {VALUE_DEPTH}");
        bench_is_valid(c, &name, &schema, &nested(json!(1), |inner| json!([inner])));

        let schema = nested(
            json!({"type": "integer"}),
            |inner| json!({"anyOf": [{"properties": {"child": inner}}], "unevaluatedProperties": false}),
        );
        let name = format!("Nested anyOf beside unevaluatedProperties/Depth {VALUE_DEPTH}");
        let instance = nested(json!(1), |inner| json!({"child": inner}));
        bench_is_valid(c, &name, &schema, &instance);

        let schema = nested(
            json!({"type": "integer"}),
            |inner| json!({"unevaluatedItems": inner}),
        );
        let name = format!("Nested unevaluatedItems/Depth {VALUE_DEPTH}, invalid");
        let instance = nested(json!("a"), |inner| json!([inner]));
        bench_is_valid(c, &name, &schema, &instance);

        let schema = definitions(
            CONDITION_DEPTH,
            json!({"type": "integer"}),
            |index, next| {
                if index % 2 == 0 {
                    json!({"anyOf": [next, next], "unevaluatedProperties": false})
                } else {
                    json!({"if": true, "then": next})
                }
            },
        );
        let name = format!("anyOf and then on a string/Depth {CONDITION_DEPTH}, invalid");
        bench_is_valid(c, &name, &schema, &json!("a"));

        let first = json!({"$ref": "#/$defs/Level0", "unevaluatedProperties": true});
        let schema = definitions(
            CYCLE_DEPTH,
            first,
            |_, next| json!({"allOf": [next], "unevaluatedProperties": false}),
        );
        let name = format!("Ref cycle through unevaluatedProperties/{CYCLE_DEPTH} definitions");
        bench_build(c, &name, &schema);

        let schema = (0..SELF_REFERENCE_DEPTH).fold(
            json!({"$ref": "#", "unevaluatedItems": true}),
            |inner, _| json!({"anyOf": [inner], "unevaluatedItems": false}),
        );
        let name = format!("Self-reference below unevaluatedItems/Depth {SELF_REFERENCE_DEPTH}");
        bench_is_valid(c, &name, &schema, &json!([1]));
    }

    // Chains where each definition applies the next one.
    pub(crate) fn run_definition_chain_benchmarks(c: &mut Criterion) {
        let schema = definitions(CHAIN_LENGTH, json!({"type": "object"}), |_, next| {
            next.clone()
        });
        let name = format!("Chain of {CHAIN_LENGTH} definitions");
        bench_build(c, &name, &schema);

        let schema = definitions(
            CHAIN_LENGTH,
            json!({"type": "object"}),
            |_, next| json!({"allOf": [next], "unevaluatedProperties": false}),
        );
        let name = format!("Chain of {CHAIN_LENGTH} definitions with unevaluatedProperties");
        bench_build(c, &name, &schema);

        // The two definitions of each level refer to each other and to those of the next level.
        let reference =
            |side: &str, level: usize| json!({"$ref": format!("#/$defs/{side}{level}")});
        let mut cycles = json!({});
        for level in 0..CYCLE_LEVELS {
            let next = level + 1;
            cycles[format!("Left{level}")] = json!({
                "allOf": [reference("Right", level), reference("Right", next)],
                "additionalProperties": reference("Left", next)
            });
            cycles[format!("Right{level}")] =
                json!({"allOf": [reference("Left", level), reference("Left", next)]});
        }
        for side in ["Left", "Right"] {
            cycles[format!("{side}{CYCLE_LEVELS}")] = json!(true);
        }
        let schema = json!({"$defs": cycles, "$ref": "#/$defs/Left0"});
        let instance =
            (0..CYCLE_LEVELS).fold(json!("a"), |inner, _| json!({"id": 1, "child": inner}));
        let name = format!("Ref cycles that lead to the next one/{CYCLE_LEVELS} levels");
        bench_is_valid(c, &name, &schema, &instance);
    }

    // Definitions that apply the next one more than once.
    pub(crate) fn run_repeated_definition_benchmarks(c: &mut Criterion) {
        let schema = definitions(
            VALUE_DEPTH,
            json!({"properties": {"child": true}}),
            |_, next| {
                let mut level = json!({"properties": {"child": {"allOf": [next, next]}}});
                level["$ref"] = next["$ref"].clone();
                level
            },
        );
        let name = format!("Definition used for an object and its member/Depth {VALUE_DEPTH}");
        let instance = nested(json!(1), |inner| json!({"child": inner}));
        bench_is_valid(c, &name, &schema, &instance);

        let mut schema = definitions(
            DEFINITION_DEPTH,
            json!({"patternProperties": {"^id": true}}),
            |_, next| json!({"patternProperties": {"^x-": true}, "allOf": [next, next]}),
        );
        schema["unevaluatedProperties"] = json!(false);
        let name = format!("patternProperties in definitions used twice/Depth {DEFINITION_DEPTH}");
        bench_build_and_is_valid(c, &name, &schema, &json!({"id": 1}));

        // Each level also refers back to itself through a definition that refers to itself.
        let mut schema = definitions(
            DEFINITION_DEPTH,
            json!(true),
            |index, next| json!({"allOf": [next, {"$ref": format!("#/$defs/Back{index}")}]}),
        );
        let itself = json!({"$ref": "#/$defs/Itself"});
        for index in 0..DEFINITION_DEPTH {
            let level = json!({"$ref": format!("#/$defs/Level{index}")});
            schema["$defs"][format!("Back{index}")] = json!({"allOf": [itself], "oneOf": [level]});
        }
        schema["$defs"]["Itself"] = json!({"allOf": [itself]});
        let name = format!("Ref cycle beside a self-reference/Depth {DEFINITION_DEPTH}");
        bench_is_valid(c, &name, &schema, &json!({"id": 1}));

        // Both documents of each level refer to both of the next one.
        let uri = |side: &str, level: usize| format!("https://example.com/{side}{level}");
        let mut documents = json!({});
        for level in 0..=DOCUMENT_DEPTH {
            let next = if level == DOCUMENT_DEPTH {
                json!([{"properties": {"child": {"$dynamicRef": "#node"}}}])
            } else {
                json!([{"$ref": uri("left", level + 1)}, {"$ref": uri("right", level + 1)}])
            };
            for side in ["left", "right"] {
                documents[format!("{side}{level}")] =
                    json!({"$id": uri(side, level), "$dynamicAnchor": "node", "allOf": next});
            }
        }
        let schema = json!({"$defs": documents, "$ref": uri("left", 0)});
        let name = format!("$dynamicAnchor in documents used twice/Depth {DOCUMENT_DEPTH}");
        bench_build(c, &name, &schema);
    }

    fn nested(innermost: Value, level: impl Fn(Value) -> Value) -> Value {
        (0..VALUE_DEPTH).fold(innermost, |inner, _| level(inner))
    }

    // Each definition refers to the next one.
    fn definitions(count: usize, last: Value, level: impl Fn(usize, &Value) -> Value) -> Value {
        let mut definitions: BTreeMap<_, _> = (0..count)
            .map(|index| {
                let next = json!({"$ref": format!("#/$defs/Level{}", index + 1)});
                (format!("Level{index}"), level(index, &next))
            })
            .collect();
        definitions.insert(format!("Level{count}"), last);
        json!({"$defs": definitions, "$ref": "#/$defs/Level0"})
    }

    const VALUE_DEPTH: usize = 12;
    const CONDITION_DEPTH: usize = 24;
    const CYCLE_DEPTH: usize = 64;
    const SELF_REFERENCE_DEPTH: usize = 4;
    const DEFINITION_DEPTH: usize = 12;
    const CHAIN_LENGTH: usize = 3200;
    const CYCLE_LEVELS: usize = 32;
    const DOCUMENT_DEPTH: usize = 6;

    const OBJECT_BRANCHES: usize = 128;
    const CONTAINS_BRANCHES: usize = 64;
    const UNEVALUATED_DEPTH: usize = 64;
    const REFERENCES: usize = 256;
    const CONTROL_CHARACTERS: usize = 512;
    const DEFINITION_PROPERTIES: usize = 1024;

    criterion_group!(
        jsonschema,
        run_benchmarks,
        run_synthetic_benchmarks,
        run_multi_document_benchmarks,
        run_small_schema_benchmarks,
        run_shared_registry_benchmarks,
        run_small_instance_benchmarks,
        run_repeated_keyword_benchmarks,
        run_nested_unevaluated_benchmarks,
        run_definition_chain_benchmarks,
        run_repeated_definition_benchmarks
    );
}

#[cfg(not(target_arch = "wasm32"))]
codspeed_criterion_compat::criterion_main!(bench::jsonschema);

#[cfg(target_arch = "wasm32")]
fn main() {}
