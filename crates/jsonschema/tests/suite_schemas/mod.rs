// The official suite's schemas and where they hold subschemas, read from the meta-schema files.

use std::{
    collections::{BTreeMap, BTreeSet},
    error::Error,
};

use jsonschema::{Draft, Retrieve, Uri, ValidationOptions};
use referencing::write_escaped_str;
use serde_json::{json, Value};
use testsuite::{loader::validate_formats, Case};

pub(crate) const SUITE: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/suite");
pub(crate) const DRAFT_7: &str = "http://json-schema.org/draft-07/schema#";
pub(crate) const DRAFT_202012: &str = "https://json-schema.org/draft/2020-12/schema";

#[derive(Clone)]
pub(crate) struct Documents(pub(crate) BTreeMap<String, Value>);

impl Retrieve for Documents {
    fn retrieve(&self, uri: &Uri<String>) -> Result<Value, Box<dyn Error + Send + Sync>> {
        self.0
            .get(uri.as_str())
            .cloned()
            .ok_or_else(|| format!("Unknown document: {uri}").into())
    }
}

/// The subschemas a keyword holds.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Holds {
    One,
    List,
    Map,
}

pub(crate) struct Dialect {
    pub(crate) draft: Draft,
    pub(crate) name: &'static str,
    pub(crate) uri: &'static str,
    pub(crate) id: &'static str,
    pub(crate) definitions: &'static str,
    positions: BTreeMap<String, BTreeSet<Holds>>,
}

impl Dialect {
    pub(crate) fn new(draft: Draft) -> Self {
        let (name, uri, sources): (_, _, &[&str]) = match draft {
            Draft::Draft4 => (
                "draft4",
                "http://json-schema.org/draft-04/schema#",
                &[include_str!("../../../jsonschema-referencing/metaschemas/draft4.json")],
            ),
            Draft::Draft6 => (
                "draft6",
                "http://json-schema.org/draft-06/schema#",
                &[include_str!("../../../jsonschema-referencing/metaschemas/draft6.json")],
            ),
            Draft::Draft7 => (
                "draft7",
                DRAFT_7,
                &[include_str!("../../../jsonschema-referencing/metaschemas/draft7.json")],
            ),
            Draft::Draft201909 => (
                "draft2019-09",
                "https://json-schema.org/draft/2019-09/schema",
                &[
                    include_str!("../../../jsonschema-referencing/metaschemas/draft2019-09/schema.json"),
                    include_str!("../../../jsonschema-referencing/metaschemas/draft2019-09/meta/applicator.json"),
                    include_str!("../../../jsonschema-referencing/metaschemas/draft2019-09/meta/content.json"),
                    include_str!("../../../jsonschema-referencing/metaschemas/draft2019-09/meta/core.json"),
                ],
            ),
            Draft::Draft202012 => (
                "draft2020-12",
                DRAFT_202012,
                &[
                    include_str!("../../../jsonschema-referencing/metaschemas/draft2020-12/schema.json"),
                    include_str!("../../../jsonschema-referencing/metaschemas/draft2020-12/meta/applicator.json"),
                    include_str!("../../../jsonschema-referencing/metaschemas/draft2020-12/meta/content.json"),
                    include_str!("../../../jsonschema-referencing/metaschemas/draft2020-12/meta/core.json"),
                    include_str!("../../../jsonschema-referencing/metaschemas/draft2020-12/meta/unevaluated.json"),
                ],
            ),
            _ => unreachable!("no other draft is under test"),
        };
        let mut positions: BTreeMap<String, BTreeSet<Holds>> = BTreeMap::new();
        for source in sources {
            let meta_schema: Value = serde_json::from_str(source).expect("meta-schema is JSON");
            for (keyword, definition) in meta_schema["properties"].as_object().expect("properties")
            {
                collect_holds(definition, positions.entry(keyword.clone()).or_default());
            }
        }
        positions.retain(|_, holds| !holds.is_empty());
        let legacy = draft < Draft::Draft201909;
        Self {
            draft,
            name,
            uri,
            id: if draft == Draft::Draft4 { "id" } else { "$id" },
            definitions: if legacy { "definitions" } else { "$defs" },
            positions,
        }
    }

    pub(crate) fn ignores_siblings(&self) -> bool {
        self.draft < Draft::Draft201909
    }

    /// JSON Pointers of `schema` and every subschema below it written in this dialect.
    pub(crate) fn subschemas(&self, schema: &Value) -> Vec<String> {
        let mut pointers = Vec::new();
        let mut pending = vec![(String::new(), schema)];
        while let Some((pointer, schema)) = pending.pop() {
            let object = match schema {
                Value::Object(object) => object,
                Value::Bool(_) if self.draft != Draft::Draft4 => {
                    pointers.push(pointer);
                    continue;
                }
                _ => continue,
            };
            if !pointer.is_empty() && object.contains_key("$schema") {
                continue;
            }
            for (keyword, holds) in &self.positions {
                let Some(value) = object.get(keyword) else {
                    continue;
                };
                let pointer = format!("{pointer}/{keyword}");
                match value {
                    Value::Array(items) if holds.contains(&Holds::List) => {
                        for (index, item) in items.iter().enumerate() {
                            pending.push((format!("{pointer}/{index}"), item));
                        }
                    }
                    Value::Object(members) if holds.contains(&Holds::Map) => {
                        for (name, member) in members {
                            let mut pointer = format!("{pointer}/");
                            write_escaped_str(&mut pointer, name);
                            pending.push((pointer, member));
                        }
                    }
                    value if holds.contains(&Holds::One) => pending.push((pointer, value)),
                    _ => {}
                }
            }
            pointers.push(pointer);
        }
        pointers
    }
}

fn collect_holds(definition: &Value, holds: &mut BTreeSet<Holds>) {
    if is_schema_reference(definition) {
        holds.insert(Holds::One);
    }
    if definition["$ref"]
        .as_str()
        .is_some_and(|target| target.ends_with("/schemaArray"))
    {
        holds.insert(Holds::List);
    }
    let member = &definition["additionalProperties"];
    if is_schema_reference(member)
        || member["anyOf"]
            .as_array()
            .is_some_and(|forms| forms.iter().any(is_schema_reference))
    {
        holds.insert(Holds::Map);
    }
    for form in definition["anyOf"].as_array().into_iter().flatten() {
        collect_holds(form, holds);
    }
}

fn is_schema_reference(definition: &Value) -> bool {
    definition["$ref"] == "#"
        || definition["$recursiveRef"] == "#"
        || definition["$dynamicRef"] == "#meta"
}

pub(crate) fn declare(mut schema: Value, uri: &str) -> Value {
    if let Some(schema) = schema.as_object_mut() {
        schema.entry("$schema").or_insert_with(|| json!(uri));
    }
    schema
}

/// Whether moving `value` to another document changes what it means.
pub(crate) fn depends_on_place(value: &Value) -> bool {
    match value {
        Value::Object(object) => object.iter().any(|(key, value)| {
            matches!(
                (key.as_str(), value),
                (
                    "$id"
                        | "id"
                        | "$anchor"
                        | "$dynamicAnchor"
                        | "$dynamicRef"
                        | "$recursiveRef"
                        | "$schema",
                    Value::String(_)
                ) | ("$recursiveAnchor", Value::Bool(_))
            ) || (key == "$ref" && value.as_str().is_some_and(|target| !target.contains(':')))
                || depends_on_place(value)
        }),
        Value::Array(items) => items.iter().any(depends_on_place),
        _ => false,
    }
}

pub(crate) fn with_formats<'a, R>(
    case: &Case,
    options: ValidationOptions<'a, R>,
) -> ValidationOptions<'a, R> {
    match validate_formats(case) {
        Some(yes) => options.should_validate_formats(yes),
        None => options,
    }
}
