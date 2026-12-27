#[cfg(not(target_arch = "wasm32"))]
mod bench {
    use benchmark::{read_json, FHIR_SCHEMA, SMALL_SCHEMAS};
    use codspeed_criterion_compat::{criterion_group, Criterion};
    use jsonschema::{
        canonical::{self, CanonicalSchema, CanonicalizeOptions},
        PatternOptions,
    };
    use serde_json::{json, Value};

    /// What a generator canonicalizing an `OpenAPI` document uses: formats assert, and the pattern
    /// engine is the backtracking one with the limits raised.
    fn options() -> CanonicalizeOptions<'static> {
        canonical::options()
            .should_validate_formats(true)
            .with_pattern_options(
                PatternOptions::fancy_regex()
                    .backtrack_limit(usize::MAX)
                    .size_limit(128 * 1024 * 1024)
                    .dfa_size_limit(128 * 1024 * 1024),
            )
    }

    fn bucket(fixture: &Value, name: &str) -> Vec<Value> {
        fixture[name]
            .as_array()
            .expect("the fixture holds this bucket")
            .clone()
    }

    /// The prepare-then-canonicalize pair a generator runs per schema.
    fn prepare_and_canonicalize(schema: &Value) -> Option<CanonicalSchema> {
        options().prepare(schema).ok()?.canonicalize().ok()
    }

    pub(crate) fn bench_canonicalize_many(c: &mut Criterion) {
        let fixture = read_json(SMALL_SCHEMAS);
        for name in ["parameters", "properties"] {
            let schemas = bucket(&fixture, name);
            c.bench_function(&format!("canonicalize_many/{name}"), |b| {
                b.iter_with_large_drop(|| {
                    schemas.iter().filter_map(prepare_and_canonicalize).count()
                });
            });
        }
    }

    /// The pointers of `schema`'s root `oneOf` and `anyOf` branches.
    fn branch_pointers(schema: &Value) -> Vec<String> {
        let mut pointers = Vec::new();
        for key in ["oneOf", "anyOf"] {
            let Some(branches) = schema.get(key).and_then(Value::as_array) else {
                continue;
            };
            for index in 0..branches.len() {
                pointers.push(format!("/{key}/{index}"));
            }
        }
        pointers
    }

    /// A generator of invalid values reads the whole document, then each root branch on its own,
    /// all from one prepared document.
    pub(crate) fn bench_canonicalize_branches(c: &mut Criterion) {
        let schemas = bucket(&read_json(SMALL_SCHEMAS), "branches");
        // Built outside the timed loop: a caller derives these pointers once per document.
        let cases: Vec<(Value, Vec<String>)> = schemas
            .into_iter()
            .map(|schema| {
                let pointers = branch_pointers(&schema);
                (schema, pointers)
            })
            .collect();
        c.bench_function("canonicalize_many/branches", |b| {
            b.iter_with_large_drop(|| {
                let mut reads = 0_usize;
                for (schema, pointers) in &cases {
                    let Ok(prepared) = options().prepare(schema) else {
                        continue;
                    };
                    if prepared.canonicalize().is_ok() {
                        reads += 1;
                    }
                    for pointer in pointers {
                        if prepared.canonicalize_at(pointer).is_ok() {
                            reads += 1;
                        }
                    }
                }
                reads
            });
        });
    }

    /// Each schema intersected with a small constraint, as a generator of valid values does: one
    /// large operand and one tiny one.
    pub(crate) fn bench_constraint_intersect(c: &mut Criterion) {
        let schemas = bucket(&read_json(SMALL_SCHEMAS), "properties");
        let canonical: Vec<CanonicalSchema> = schemas
            .iter()
            .filter_map(prepare_and_canonicalize)
            .take(200)
            .collect();
        let constraint = options()
            .canonicalize(&json!({"type": "object", "required": ["a"]}))
            .expect("a valid constraint");
        c.bench_function("canonicalize_many/constraint_intersect", |b| {
            b.iter_with_large_drop(|| {
                canonical
                    .iter()
                    .filter(|schema| schema.intersect(&constraint).is_ok())
                    .count()
            });
        });
    }

    /// Selection counts worth separating: a few reads cannot amortize work done for the whole
    /// document, many reads can.
    const DEFINITION_COUNTS: [usize; 2] = [3, 40];

    /// Selecting subschemas from one reference-heavy document, which is what a generator walking
    /// an `OpenAPI` document does. Each selection reads the definitions it references, and in
    /// FHIR nearly every definition reaches nearly every other.
    pub(crate) fn bench_canonicalize_definitions(c: &mut Criterion) {
        let document = read_json(FHIR_SCHEMA);
        let names: Vec<&String> = document["definitions"]
            .as_object()
            .expect("the fixture holds definitions")
            .keys()
            .collect();
        for count in DEFINITION_COUNTS {
            let pointers: Vec<String> = names
                .iter()
                .take(count)
                .map(|name| format!("/definitions/{name}"))
                .collect();
            c.bench_function(&format!("canonicalize_many/definitions/{count}"), |b| {
                // Prepared inside: what a document's definitions denote is decided as its
                // subschemas are read, so reusing one across iterations would measure only the
                // reads after the first.
                b.iter_with_large_drop(|| {
                    let Ok(prepared) = options().prepare(&document) else {
                        return 0;
                    };
                    pointers
                        .iter()
                        .filter(|pointer| prepared.canonicalize_at(pointer).is_ok())
                        .count()
                });
            });
        }
    }

    pub(crate) fn bench_always_valid(c: &mut Criterion) {
        let fixture = read_json(SMALL_SCHEMAS);
        for (name, schemas) in [
            ("parameters", bucket(&fixture, "parameters")),
            ("properties", bucket(&fixture, "properties")),
            ("fhir", vec![read_json(FHIR_SCHEMA)]),
        ] {
            c.bench_function(&format!("always_valid/{name}"), |b| {
                b.iter_with_large_drop(|| {
                    schemas
                        .iter()
                        .filter_map(|schema| options().prepare(schema).ok())
                        .map(|prepared| prepared.always_valid())
                        .collect::<Vec<_>>()
                });
            });
        }
    }

    pub(crate) fn bench_unsatisfiable(c: &mut Criterion) {
        let fixture = read_json(SMALL_SCHEMAS);
        for (name, schemas) in [
            ("parameters", bucket(&fixture, "parameters")),
            ("properties", bucket(&fixture, "properties")),
            ("branches", bucket(&fixture, "branches")),
            ("fhir", vec![read_json(FHIR_SCHEMA)]),
            ("one_of_objects", vec![one_of_objects()]),
            ("one_of_wide_objects", vec![one_of_wide_objects()]),
            ("definitions", vec![definitions()]),
        ] {
            c.bench_function(&format!("unsatisfiable/{name}"), |b| {
                b.iter_with_large_drop(|| {
                    schemas
                        .iter()
                        .filter_map(|schema| options().prepare(schema).ok())
                        .filter_map(|prepared| prepared.unsatisfiable().ok())
                        .collect::<Vec<_>>()
                });
            });
        }
    }

    pub(crate) fn bench_unsatisfiable_branches(c: &mut Criterion) {
        let mut schema = one_of_objects();
        // Every root branch is an object, so each one conflicts with this.
        schema["type"] = json!("array");
        c.bench_function("unsatisfiable_branches/one_of_objects", |b| {
            b.iter_with_large_drop(|| {
                options()
                    .prepare(&schema)
                    .ok()
                    .and_then(|prepared| prepared.unsatisfiable_branches().ok())
            });
        });
    }

    /// An `anyOf` of 80 object schemas, most with a `payload` whose `oneOf` has 6 to 9 object
    /// branches. Those branches share most properties and differ in their `type` enum and in
    /// `required`, as tagged unions in API descriptions do, and some pairs of them overlap.
    fn one_of_objects() -> Value {
        const SHARED_REQUIRED: [&str; 4] = ["id", "name", "count", "tags"];
        let branches: Vec<Value> = (0..80)
            .map(|outer| {
                let mut properties = json!({
                    "kind": {"const": format!("kind_{outer}")},
                    "id": {"type": "string", "minLength": 1},
                    "createdAt": {"type": "string", "format": "date-time"},
                });
                if outer % 4 != 0 {
                    let variants: Vec<Value> = (0..6 + outer % 4)
                        .map(|inner| {
                            // Every third branch also takes a tag the others of its kind share,
                            // and only even branches require a tag: both leave regions two
                            // branches share, which the exclusivity has to remove.
                            let mut tags = vec![json!(format!("type_{outer}_{inner}"))];
                            if inner % 3 == 0 {
                                tags.push(json!(format!("legacy_{outer}")));
                            }
                            let mut required = Vec::new();
                            if inner % 2 == 0 {
                                required.push(json!("type"));
                            }
                            required.extend(
                                SHARED_REQUIRED
                                    .iter()
                                    .take(1 + inner % SHARED_REQUIRED.len())
                                    .map(|name| json!(name)),
                            );
                            json!({
                                "type": "object",
                                "properties": {
                                    "type": {"enum": tags},
                                    "id": {"type": "string"},
                                    "name": {"type": "string", "maxLength": 128},
                                    "count": {"type": "integer", "minimum": 0},
                                    "tags": {"type": "array", "items": {"type": "string"}},
                                    "enabled": {"type": "boolean"},
                                    format!("extra_{inner}"): {"type": "number"},
                                },
                                "required": required,
                            })
                        })
                        .collect();
                    properties["payload"] = json!({"oneOf": variants});
                }
                json!({
                    "type": "object",
                    "properties": properties,
                    "required": ["kind", "id"],
                })
            })
            .collect();
        json!({"anyOf": branches})
    }

    /// A `oneOf` of two wide objects, as an API response that is either of two resources: 49 and
    /// 34 properties, 24 and 15 of them required. They share most properties, and their required
    /// `kind` enums overlap in one value, so the two branches overlap. Both have an optional
    /// `attachment` holding one of six tagged objects, whose negation is too wide to expand.
    fn one_of_wide_objects() -> Value {
        fn field(index: usize) -> Value {
            match index % 9 {
                0 => json!({"type": "string"}),
                1 => json!({"type": "string", "format": "date-time"}),
                2 => json!({"type": "integer", "minimum": 0}),
                3 => json!({"type": "string", "enum": ["active", "pending", "archived"]}),
                4 => json!({"type": "boolean"}),
                5 => json!({"type": "array", "items": {"type": "string"}}),
                6 => json!({"type": ["string", "null"], "maxLength": 64}),
                7 => json!({
                    "type": "object",
                    "properties": {"href": {"type": "string", "format": "uri"}},
                }),
                _ => json!({"type": "string", "pattern": "^[A-Z]{2}$"}),
            }
        }
        // `kind`, the fields with the first `required` of them required, and `attachment`.
        fn object(kinds: &[&str], fields: &[(String, Value)], required: usize) -> Value {
            let attachment: Vec<Value> = (0..6)
                .map(|variant| {
                    json!({
                        "type": "object",
                        "properties": {
                            "type": {"const": format!("variant_{variant}")},
                            format!("value_{variant}"): {"type": "string"},
                            "size": {"type": "integer"},
                        },
                        "required": ["type", format!("value_{variant}")],
                    })
                })
                .collect();
            let mut properties = serde_json::Map::new();
            properties.insert("kind".to_string(), json!({"type": "string", "enum": kinds}));
            properties.insert("attachment".to_string(), json!({"oneOf": attachment}));
            properties.extend(fields.iter().cloned());
            let mut required_keys = vec![json!("kind")];
            required_keys.extend(fields[..required].iter().map(|(name, _)| json!(name)));
            json!({"type": "object", "properties": properties, "required": required_keys})
        }
        let first: Vec<(String, Value)> = (0..47)
            .map(|index| (format!("field_{index}"), field(index)))
            .collect();
        let mut second = first[..29].to_vec();
        second.extend((0..3).map(|index| (format!("other_{index}"), field(index * 2))));
        json!({
            "oneOf": [
                object(&["user", "admin", "service"], &first, 23),
                object(&["service", "bot"], &second, 14),
            ]
        })
    }

    /// The component schemas of an API description: 300 definitions that reference earlier ones
    /// only, so the document has no cycle. Most are plain objects with 5 to 20 properties: scalars,
    /// `enum`s, nullable fields, references and arrays of references. Every 33rd extends an
    /// earlier object through `allOf`, and every 50th is a `oneOf` of two tagged objects. The root
    /// is an `anyOf` of references to all of them.
    fn definitions() -> Value {
        const COUNT: usize = 300;
        const PATTERNS: [&str; 6] = [
            "^[A-Z]{2}$",
            "^[a-z0-9-]+$",
            "^\\+?[0-9]{7,15}$",
            "^[A-Za-z0-9._%+-]+@[A-Za-z0-9.-]+\\.[A-Za-z]{2,}$",
            "^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$",
            "^v[0-9]+(\\.[0-9]+){0,2}$",
        ];
        // A fixed pseudo-random choice below `bound`, so the document is the same on every run.
        fn pick(index: usize, salt: usize, bound: usize) -> usize {
            let mut x = (index as u64) << 32 | salt as u64;
            x = x.wrapping_add(0x9E37_79B9_7F4A_7C15);
            x = (x ^ (x >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
            x = (x ^ (x >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
            x ^= x >> 31;
            usize::try_from(x % bound as u64).expect("below a `usize` bound")
        }
        fn name(index: usize) -> String {
            format!("Model{index:03}")
        }
        fn reference(index: usize) -> Value {
            json!({"$ref": format!("#/$defs/{}", name(index))})
        }
        fn field(index: usize, salt: usize) -> Value {
            // References point to earlier definitions only.
            let target = (index > 0).then(|| pick(index, salt + 1000, index));
            match (pick(index, salt, 12), target) {
                (2, _) => json!({"type": "string", "format": "date-time"}),
                (3, _) => json!({"type": "integer", "minimum": 0}),
                (4, _) => json!({"type": "boolean"}),
                (5, _) => {
                    let values: Vec<String> = (0..3 + pick(index, salt + 2000, 3))
                        .map(|value| format!("value_{}_{value}", pick(index, salt, 7)))
                        .collect();
                    json!({"type": "string", "enum": values})
                }
                (6, _) => json!({"type": ["string", "null"], "maxLength": 255}),
                (7, Some(target)) => reference(target),
                (8, Some(target)) => json!({"type": "array", "items": reference(target)}),
                (9, Some(target)) => json!({"anyOf": [reference(target), {"type": "null"}]}),
                (10, _) => json!({
                    "type": "string",
                    "pattern": PATTERNS[pick(index, salt + 3000, PATTERNS.len())],
                }),
                (11, _) => json!({"type": "number"}),
                _ => json!({"type": "string"}),
            }
        }
        // An object with `id` and 4 to 19 more properties, about a third of them required.
        fn object(index: usize, salt: usize, prefix: &str) -> Value {
            let mut properties = serde_json::Map::new();
            let mut required = vec![json!("id")];
            properties.insert("id".to_string(), json!({"type": "string"}));
            for key in 0..4 + pick(index, salt, 16) {
                let field_name = format!("{prefix}_{key}");
                if pick(index, salt + 100 + key, 3) == 0 {
                    required.push(json!(field_name));
                }
                properties.insert(field_name, field(index, salt + 200 + key));
            }
            json!({"type": "object", "properties": properties, "required": required})
        }
        let definitions: serde_json::Map<String, Value> = (0..COUNT)
            .map(|index| {
                let body = if index % 33 == 32 {
                    // Extends a plain object, so the `allOf` merges into one object leaf.
                    let mut base = pick(index, 1, index);
                    while base % 33 == 32 || base % 50 == 25 {
                        base -= 1;
                    }
                    let mut extension = object(index, 0, "extra");
                    extension["required"] = json!(["kind"]);
                    extension["properties"]["kind"] = json!({"type": "string"});
                    json!({"allOf": [reference(base), extension]})
                } else if index % 50 == 25 {
                    let mut first = object(index, 0, "field");
                    first["properties"]["type"] = json!({"const": "first"});
                    let mut second = object(index, 1, "field");
                    second["properties"]["type"] = json!({"const": "second"});
                    for variant in [&mut first, &mut second] {
                        variant["required"]
                            .as_array_mut()
                            .expect("an object lists its required keys")
                            .push(json!("type"));
                    }
                    json!({"oneOf": [first, second]})
                } else {
                    object(index, 0, "field")
                };
                (name(index), body)
            })
            .collect();
        json!({
            "$defs": definitions,
            "anyOf": (0..COUNT).map(reference).collect::<Vec<_>>(),
        })
    }

    criterion_group!(
        benches,
        bench_canonicalize_many,
        bench_canonicalize_branches,
        bench_constraint_intersect,
        bench_canonicalize_definitions,
        bench_always_valid,
        bench_unsatisfiable,
        bench_unsatisfiable_branches
    );
}

#[cfg(not(target_arch = "wasm32"))]
codspeed_criterion_compat::criterion_main!(bench::benches);

#[cfg(target_arch = "wasm32")]
fn main() {}
