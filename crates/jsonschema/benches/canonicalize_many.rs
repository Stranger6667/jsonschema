#[cfg(not(target_arch = "wasm32"))]
mod bench {
    use benchmark::{read_json, FHIR_SCHEMA, SMALL_SCHEMAS};
    use codspeed_criterion_compat::{criterion_group, Criterion};
    use jsonschema::{
        canonical::{self, CanonicalSchema, CanonicalizeOptions},
        PatternOptions,
    };
    use serde_json::{json, Map, Value};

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

    /// An object intersected with a `not` over its required keys: one branch per key, and every
    /// branch repeats all the properties.
    pub(crate) fn bench_negated_required_intersect(c: &mut Criterion) {
        let names: Vec<String> = (0..100).map(|index| format!("field{index}")).collect();
        let properties: Map<String, Value> = names
            .iter()
            .map(|name| (name.clone(), json!({"type": "string"})))
            .collect();
        let object = options()
            .canonicalize(&json!({"type": "object", "properties": properties}))
            .expect("a valid object schema");
        let constraint = options()
            .canonicalize(&json!({"not": {"type": "object", "required": names}}))
            .expect("a valid constraint");
        c.bench_function("canonicalize_many/negated_required_intersect", |b| {
            b.iter_with_large_drop(|| object.intersect(&constraint).expect("intersects"));
        });
    }

    /// An object joined with a `not` over its required keys: one branch per key, each compared with
    /// the wide branch beside it.
    pub(crate) fn bench_negated_required_union(c: &mut Criterion) {
        let names: Vec<String> = (0..50).map(|index| format!("field{index}")).collect();
        let properties: Map<String, Value> = names
            .iter()
            .map(|name| (name.clone(), json!({"type": "string"})))
            .collect();
        let object = options()
            .canonicalize(&json!({"type": "object", "properties": properties}))
            .expect("a valid object schema");
        let constraint = options()
            .canonicalize(&json!({"not": {"type": "object", "required": names}}))
            .expect("a valid constraint");
        c.bench_function("canonicalize_many/negated_required_union", |b| {
            b.iter_with_large_drop(|| object.union(&constraint).expect("unites"));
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

    /// Definitions applying one other definition both to the value and to its first item.
    fn definitions_for_a_value_and_its_first_item(depth: usize) -> Value {
        let mut definitions = Map::new();
        for level in 0..depth {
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
        definitions.insert(format!("Both{depth}"), json!({"required": ["name"]}));
        json!({"$defs": definitions, "$ref": "#/$defs/Both0"})
    }

    fn nested_unevaluated_properties(depth: usize) -> Value {
        (0..depth).fold(
            json!({"properties": {"id": true}}),
            |inner, _| json!({"allOf": [inner], "unevaluatedProperties": false}),
        )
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
            (
                "definitions_for_a_value_and_its_first_item",
                vec![definitions_for_a_value_and_its_first_item(16)],
            ),
            (
                "nested_unevaluated_properties",
                vec![nested_unevaluated_properties(64)],
            ),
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

    /// Objects whose members are of the next definition, which the objects themselves are not.
    /// Each `Rest` applies an object and all that follow. Its name sorts after `Object`, as the
    /// order of names decides how much of the schema the search for an example goes through.
    fn objects_unlike_their_members(depth: usize) -> Value {
        let reference =
            |name: &str, level: usize| json!({"$ref": format!("#/$defs/{name}{level}")});
        let mut definitions = json!({});
        for level in 0..depth {
            let next = reference("Object", level + 1);
            definitions[format!("Object{level}")] =
                json!({"type": "object", "additionalProperties": next, "not": next});
            definitions[format!("Rest{level}")] =
                json!({"allOf": [reference("Rest", level + 1), reference("Object", level)]});
        }
        for name in ["Object", "Rest"] {
            definitions[format!("{name}{depth}")] = json!({"type": "object", "minProperties": 1});
        }
        json!({"$defs": definitions, "$ref": "#/$defs/Rest0"})
    }

    pub(crate) fn bench_objects_unlike_their_members(c: &mut Criterion) {
        let schema = objects_unlike_their_members(20);
        c.bench_function("canonicalize_many/objects_unlike_their_members", |b| {
            b.iter_with_large_drop(|| prepare_and_canonicalize(&schema));
        });
        let schema = prepare_and_canonicalize(&objects_unlike_their_members(14))
            .expect("the schema canonicalizes");
        c.bench_function("satisfiability/objects_unlike_their_members", |b| {
            b.iter(|| schema.satisfiability());
        });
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

    criterion_group!(
        benches,
        bench_canonicalize_many,
        bench_canonicalize_branches,
        bench_constraint_intersect,
        bench_negated_required_intersect,
        bench_negated_required_union,
        bench_canonicalize_definitions,
        bench_always_valid,
        bench_unsatisfiable,
        bench_objects_unlike_their_members,
        bench_unsatisfiable_branches
    );
}

#[cfg(not(target_arch = "wasm32"))]
codspeed_criterion_compat::criterion_main!(bench::benches);

#[cfg(target_arch = "wasm32")]
fn main() {}
