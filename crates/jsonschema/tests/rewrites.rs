//! `bundle` and `dereference` of every official suite schema with one subschema behind a `$ref`.
#![cfg(not(target_arch = "wasm32"))]

use std::{
    collections::{BTreeMap, BTreeSet},
    error::Error,
    iter,
};

use jsonschema::{Draft, Registry, RegistryBuilder, Retrieve, Uri, ValidationOptions, Validator};
use referencing::{uri::pointer_reference, write_escaped_str};
use serde_json::{json, Map, Value};
use test_case::test_case;
use testsuite::{
    loader::{load_files, validate_formats},
    Case,
};

const SUITE: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/suite");
const DOCUMENT: &str = "http://rewrites.test/document.json";
const BASE_URI: &str = "http://rewrites.test/root.json";
const DRAFT_7: &str = "http://json-schema.org/draft-07/schema#";
const DRAFT_202012: &str = "https://json-schema.org/draft/2020-12/schema";
const OTHER_ID: &str = "http://rewrites.test/other/name.json";

#[derive(Clone)]
struct Documents(BTreeMap<String, Value>);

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

struct Dialect {
    draft: Draft,
    /// The place of the draft in `KnownFailure::failures`.
    index: usize,
    name: &'static str,
    uri: &'static str,
    id: &'static str,
    definitions: &'static str,
    positions: BTreeMap<String, BTreeSet<Holds>>,
}

impl Dialect {
    fn new(draft: Draft) -> Self {
        let (index, name, uri, sources): (_, _, _, &[&str]) = match draft {
            Draft::Draft4 => (
                0,
                "draft4",
                "http://json-schema.org/draft-04/schema#",
                &[include_str!("../../jsonschema-referencing/metaschemas/draft4.json")],
            ),
            Draft::Draft6 => (
                1,
                "draft6",
                "http://json-schema.org/draft-06/schema#",
                &[include_str!("../../jsonschema-referencing/metaschemas/draft6.json")],
            ),
            Draft::Draft7 => (
                2,
                "draft7",
                DRAFT_7,
                &[include_str!("../../jsonschema-referencing/metaschemas/draft7.json")],
            ),
            Draft::Draft201909 => (
                3,
                "draft2019-09",
                "https://json-schema.org/draft/2019-09/schema",
                &[
                    include_str!("../../jsonschema-referencing/metaschemas/draft2019-09/schema.json"),
                    include_str!("../../jsonschema-referencing/metaschemas/draft2019-09/meta/applicator.json"),
                    include_str!("../../jsonschema-referencing/metaschemas/draft2019-09/meta/content.json"),
                    include_str!("../../jsonschema-referencing/metaschemas/draft2019-09/meta/core.json"),
                ],
            ),
            Draft::Draft202012 => (
                4,
                "draft2020-12",
                DRAFT_202012,
                &[
                    include_str!("../../jsonschema-referencing/metaschemas/draft2020-12/schema.json"),
                    include_str!("../../jsonschema-referencing/metaschemas/draft2020-12/meta/applicator.json"),
                    include_str!("../../jsonschema-referencing/metaschemas/draft2020-12/meta/content.json"),
                    include_str!("../../jsonschema-referencing/metaschemas/draft2020-12/meta/core.json"),
                    include_str!("../../jsonschema-referencing/metaschemas/draft2020-12/meta/unevaluated.json"),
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
            index,
            name,
            uri,
            id: if draft == Draft::Draft4 { "id" } else { "$id" },
            definitions: if legacy { "definitions" } else { "$defs" },
            positions,
        }
    }

    fn ignores_siblings(&self) -> bool {
        self.draft < Draft::Draft201909
    }

    /// JSON Pointers of `schema` and every subschema below it written in this dialect.
    fn subschemas(&self, schema: &Value) -> Vec<String> {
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

/// Where the subschema goes and how it is referenced.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Form {
    /// It is the other document.
    Document,
    /// The other document holds it as a definition.
    Pointer,
    Anchor,
    RelativeId,
    /// `$dynamicRef` is the only reference to the other document.
    DynamicReference,
    /// The other document declares an identifier unlike its address.
    OtherId,
    /// The identifier of the other document is only an anchor.
    FragmentId,
    /// The other document declares another draft.
    OtherDraft,
    OtherDraftPointer,
    /// The other document declares no draft.
    Undeclared,
    /// The definition refers to itself.
    Recursive,
    RecursiveUnderId,
    /// The definition is in the same document and refers to itself.
    LocalRecursive,
    /// The definition is in the same document and has an identifier.
    LocalId,
    /// The reference goes through a keyword that holds no subschemas.
    UnknownKeyword,
    /// A definition is already named by the address of the other document.
    TakenName,
    Annotated,
    /// A `$dynamicRef` names a definition beside the reference, and the other document declares an
    /// identifier.
    UsedDefinitions,
    /// The reference is relative to a base URI that only the options hold.
    BaseUri,
    /// The subschema is in a resource in another draft inside the same document.
    EmbeddedDraft,
    /// A nested resource has a definition with the same name.
    SameFragment,
    /// The other document refers to itself with `$recursiveRef` or `$dynamicRef`.
    DynamicRecursive,
    /// The definition refers to itself, and to another definition beside that reference.
    RecursiveBeside,
    /// `allOf` beside the reference has a branch that refers to itself.
    RecursiveBranch,
    /// `not: {}` beside `$ref`, which Drafts 4 to 7 ignore.
    IgnoredSibling,
    /// Some keywords stay beside the reference, with those they read.
    SplitSiblings,
    /// One keyword stays beside the reference, without those it reads.
    SplitGroup,
}

const FORMS: &[Form] = &[
    Form::Document,
    Form::Pointer,
    Form::Anchor,
    Form::RelativeId,
    Form::DynamicReference,
    Form::OtherId,
    Form::FragmentId,
    Form::OtherDraft,
    Form::OtherDraftPointer,
    Form::Undeclared,
    Form::Recursive,
    Form::RecursiveUnderId,
    Form::LocalRecursive,
    Form::LocalId,
    Form::UnknownKeyword,
    Form::TakenName,
    Form::Annotated,
    Form::UsedDefinitions,
    Form::BaseUri,
    Form::EmbeddedDraft,
    Form::SameFragment,
    Form::DynamicRecursive,
    Form::RecursiveBeside,
    Form::RecursiveBranch,
    Form::IgnoredSibling,
    Form::SplitSiblings,
    Form::SplitGroup,
];

/// Keywords that read each other, so a `$ref` between them would change what they accept.
const GROUPS: &[&[&str]] = &[
    &["if", "then", "else"],
    &["contains", "minContains", "maxContains"],
    &["properties", "patternProperties", "additionalProperties"],
    &["prefixItems", "items", "additionalItems"],
    &["contentEncoding", "contentMediaType", "contentSchema"],
];

/// A subschema replaced by a reference.
struct Replacement {
    reference: Value,
    document: Option<Value>,
    definition: Option<Definition>,
}

/// A subschema added at the top level of the schema.
struct Definition {
    keyword: &'static str,
    name: &'static str,
    subschema: Value,
}

impl Replacement {
    fn external(reference: Value, document: Value) -> Self {
        Self {
            reference,
            document: Some(document),
            definition: None,
        }
    }
}

struct Position<'a> {
    dialect: &'a Dialect,
    schema: &'a Value,
    pointer: &'a str,
    target: &'a Value,
}

impl Position<'_> {
    /// The subschema with `$schema`, as a document of its own.
    fn document(&self) -> Value {
        declare(self.target.clone(), self.uri())
    }

    /// The `$schema` the subschema is written under.
    fn uri(&self) -> &str {
        self.schema
            .get("$schema")
            .and_then(Value::as_str)
            .unwrap_or(self.dialect.uri)
    }

    fn definition_uri(&self) -> String {
        format!("{DOCUMENT}#/{}/rewritten", self.dialect.definitions)
    }

    /// The subschema with one more keyword, unless something beside the keyword makes it ignored.
    fn target_with(&self, keyword: &str, value: Value) -> Option<Value> {
        let mut target = self.target.as_object()?.clone();
        if self.dialect.ignores_siblings() && target.contains_key("$ref") {
            return None;
        }
        target.insert(keyword.to_string(), value);
        Some(Value::Object(target))
    }

    /// The subschema beside a property that refers back to `uri`. It rejects `probe` at every level.
    fn recursive(&self, uri: &str) -> Value {
        json!({
            "allOf": [self.target],
            "properties": {"rewritten": {"$ref": uri}, "probe": {"not": {}}},
            self.dialect.definitions: {"own": {}}
        })
    }

    /// `None` when the subschema cannot be written in this form.
    fn replace(&self, form: Form) -> Option<Replacement> {
        let dialect = self.dialect;
        let whole = json!({"$ref": DOCUMENT});
        let by_pointer = json!({"$ref": self.definition_uri()});
        let local = format!("#/{}/rewritten", dialect.definitions);
        let replacement = match form {
            Form::Document => Replacement::external(whole, self.document()),
            Form::Pointer => Replacement::external(
                by_pointer,
                holding(self.uri(), dialect.definitions, self.target),
            ),
            Form::Anchor => {
                let target = if dialect.ignores_siblings() {
                    self.target_with(dialect.id, json!("#rewritten"))?
                } else {
                    self.target_with("$anchor", json!("rewritten"))?
                };
                Replacement::external(
                    json!({"$ref": format!("{DOCUMENT}#rewritten")}),
                    holding(self.uri(), dialect.definitions, &target),
                )
            }
            Form::RelativeId => {
                let target = self.target_with(dialect.id, json!("nested/rewritten.json"))?;
                Replacement::external(
                    by_pointer,
                    holding(self.uri(), dialect.definitions, &target),
                )
            }
            Form::DynamicReference => {
                if dialect.draft != Draft::Draft202012 {
                    return None;
                }
                Replacement::external(json!({"$dynamicRef": DOCUMENT}), self.document())
            }
            Form::OtherId => {
                let target = self.target_with(dialect.id, json!(OTHER_ID))?;
                Replacement::external(whole, declare(target, self.uri()))
            }
            Form::FragmentId => {
                let target = self.target_with(dialect.id, json!("#rewritten"))?;
                if !dialect.ignores_siblings() {
                    return None;
                }
                Replacement::external(whole, declare(target, self.uri()))
            }
            Form::OtherDraft | Form::OtherDraftPointer | Form::Undeclared => {
                let (uri, definitions) = if dialect.draft == Draft::Draft7 {
                    (DRAFT_202012, "$defs")
                } else {
                    (DRAFT_7, "definitions")
                };
                let target = if form == Form::Undeclared {
                    self.target.clone()
                } else {
                    declare(self.target.clone(), uri)
                };
                if !jsonschema::meta::is_valid(&target) {
                    return None;
                }
                if form == Form::OtherDraftPointer {
                    Replacement::external(
                        json!({"$ref": format!("{DOCUMENT}#/{definitions}/rewritten")}),
                        holding(uri, definitions, self.target),
                    )
                } else {
                    Replacement::external(whole, target)
                }
            }
            Form::Recursive => Replacement::external(
                by_pointer,
                holding(self.uri(), dialect.definitions, &self.recursive(&local)),
            ),
            Form::RecursiveUnderId => {
                let mut target = self.recursive(&format!("../document.json{local}"));
                target[dialect.id] = json!("nested/rewritten.json");
                Replacement::external(
                    by_pointer,
                    holding(self.uri(), dialect.definitions, &json!({"allOf": [target]})),
                )
            }
            Form::LocalRecursive => Replacement {
                reference: json!({"$ref": local}),
                document: None,
                definition: Some(Definition {
                    keyword: dialect.definitions,
                    name: "rewritten",
                    subschema: self.recursive(&local),
                }),
            },
            Form::LocalId => {
                let target = self.target_with(dialect.id, json!("nested/rewritten.json"))?;
                Replacement {
                    reference: json!({"$ref": "nested/rewritten.json"}),
                    document: None,
                    definition: Some(Definition {
                        keyword: dialect.definitions,
                        name: "rewritten",
                        subschema: target,
                    }),
                }
            }
            Form::UnknownKeyword => Replacement {
                definition: Some(Definition {
                    keyword: "components",
                    name: "rewritten",
                    subschema: whole,
                }),
                ..Replacement::external(json!({"$ref": "#/components/rewritten"}), self.document())
            },
            Form::TakenName => Replacement {
                definition: Some(Definition {
                    keyword: dialect.definitions,
                    name: DOCUMENT,
                    subschema: json!({"not": {}}),
                }),
                ..Replacement::external(whole, self.document())
            },
            Form::Annotated => Replacement::external(
                json!({"$ref": DOCUMENT, "title": "Beside", "default": 1, dialect.definitions: {"beside": {}}}),
                self.document(),
            ),
            Form::UsedDefinitions => {
                if dialect.draft != Draft::Draft202012 {
                    return None;
                }
                let target = self.target_with("$anchor", json!("rewritten"))?;
                Replacement::external(
                    json!({"allOf": [
                        {"$dynamicRef": "#rewritten"},
                        {"$ref": DOCUMENT, "$defs": {"rewritten": target}}
                    ]}),
                    json!({"$schema": self.uri(), "$id": OTHER_ID}),
                )
            }
            Form::BaseUri => {
                Replacement::external(json!({"$ref": "document.json"}), self.document())
            }
            Form::EmbeddedDraft => {
                if dialect.ignores_siblings()
                    || !jsonschema::meta::is_valid(&declare(self.target.clone(), DRAFT_7))
                {
                    return None;
                }
                Replacement {
                    reference: json!({
                        "$id": OTHER_ID,
                        "$schema": DRAFT_7,
                        "definitions": {"rewritten": self.target},
                        "allOf": [{"$ref": "#/definitions/rewritten", "not": {}}]
                    }),
                    document: None,
                    definition: None,
                }
            }
            Form::SameFragment => {
                if dialect.ignores_siblings() {
                    return None;
                }
                let nested = json!({
                    "$id": "rewritten.json",
                    "$ref": local,
                    dialect.definitions: {"rewritten": self.target}
                });
                Replacement::external(
                    by_pointer,
                    holding(self.uri(), dialect.definitions, &nested),
                )
            }
            Form::DynamicRecursive => {
                let keyword = match dialect.draft {
                    Draft::Draft201909 => "$recursiveRef",
                    Draft::Draft202012 => "$dynamicRef",
                    _ => return None,
                };
                Replacement::external(
                    whole,
                    json!({
                        "$schema": self.uri(),
                        "allOf": [self.target],
                        "properties": {"rewritten": {keyword: "#"}, "probe": {"not": {}}}
                    }),
                )
            }
            Form::RecursiveBeside => {
                if dialect.ignores_siblings() {
                    return None;
                }
                let mut target = self.recursive(&local);
                target["properties"]["rewritten"]["allOf"] =
                    json!([{"$ref": format!("#/{}/beside", dialect.definitions)}]);
                let mut document = holding(self.uri(), dialect.definitions, &target);
                document[dialect.definitions]["beside"] = self.target.clone();
                Replacement::external(by_pointer, document)
            }
            Form::RecursiveBranch => {
                if dialect.ignores_siblings() {
                    return None;
                }
                let branch = pointer_reference(&format!("{}/allOf/0", self.pointer));
                Replacement::external(
                    json!({"$ref": DOCUMENT, "allOf": [self.recursive(&branch)]}),
                    json!({"$schema": self.uri(), dialect.id: OTHER_ID}),
                )
            }
            Form::IgnoredSibling => {
                if !dialect.ignores_siblings() {
                    return None;
                }
                Replacement::external(json!({"$ref": DOCUMENT, "not": {}}), self.document())
            }
            Form::SplitSiblings | Form::SplitGroup => return None,
        };
        Some(replacement)
    }

    /// One replacement per keyword, which stays beside the reference to the rest.
    fn split_siblings(&self, keep_groups: bool) -> Vec<Replacement> {
        let Some(object) = self.target.as_object() else {
            return Vec::new();
        };
        if self.dialect.ignores_siblings() {
            return Vec::new();
        }
        let same_group = |left: &str, right: &str| {
            GROUPS
                .iter()
                .any(|group| group.contains(&left) && group.contains(&right))
        };
        // These read the whole object, the target of its `$ref` included.
        let reads_all =
            |keyword: &str| matches!(keyword, "unevaluatedItems" | "unevaluatedProperties");
        let mut seen = BTreeSet::new();
        let mut replacements = Vec::new();
        for keyword in object.keys().filter(|keyword| !reads_all(keyword)) {
            if !keep_groups
                && !object
                    .keys()
                    .any(|other| other != keyword && same_group(other, keyword))
            {
                continue;
            }
            let mut beside = Map::new();
            let mut rest = Map::new();
            for (other, value) in object {
                let together = other == keyword || (keep_groups && same_group(other, keyword));
                if together || reads_all(other) {
                    beside.insert(other.clone(), value.clone());
                } else {
                    rest.insert(other.clone(), value.clone());
                }
            }
            if rest.is_empty()
                || beside.contains_key("$ref")
                || !seen.insert(beside.keys().cloned().collect::<Vec<_>>())
            {
                continue;
            }
            beside.insert("$ref".to_string(), json!(DOCUMENT));
            replacements.push(Replacement::external(
                Value::Object(beside),
                declare(Value::Object(rest), self.uri()),
            ));
        }
        replacements
    }

    /// Whether the position is in a subschema with its own identifier, so `#` is not the root.
    fn is_embedded(&self) -> bool {
        self.pointer
            .match_indices('/')
            .skip(1)
            .map(|(end, _)| &self.pointer[..end])
            .any(|parent| {
                self.schema
                    .pointer(parent)
                    .and_then(|parent| parent.get(self.dialect.id)?.as_str())
                    .is_some_and(|id| !id.starts_with('#'))
            })
    }

    /// Whether the position is below a `then` or `else` that has no `if` beside it.
    fn is_ignored(&self) -> bool {
        self.pointer.match_indices('/').any(|(end, _)| {
            let rest = &self.pointer[end + 1..];
            let keyword = rest.split('/').next().unwrap_or_default();
            matches!(keyword, "then" | "else")
                && self
                    .schema
                    .pointer(&self.pointer[..end])
                    .is_some_and(|parent| parent.get("if").is_none() && !parent.is_array())
        })
    }
}

/// A document with `target` as a definition.
fn holding(uri: &str, definitions: &str, target: &Value) -> Value {
    json!({"$schema": uri, definitions: {"rewritten": target}})
}

fn declare(mut schema: Value, uri: &str) -> Value {
    if let Some(schema) = schema.as_object_mut() {
        schema.entry("$schema").or_insert_with(|| json!(uri));
    }
    schema
}

fn has_identifier(value: &Value, matches: &dyn Fn(&str) -> bool) -> bool {
    match value {
        Value::Object(object) => object.iter().any(|(key, value)| {
            (matches!(key.as_str(), "$id" | "id") && value.as_str().is_some_and(matches))
                || has_identifier(value, matches)
        }),
        Value::Array(items) => items.iter().any(|item| has_identifier(item, matches)),
        _ => false,
    }
}

/// Whether moving `value` to another document changes what it means.
fn depends_on_place(value: &Value) -> bool {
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

/// Whether a `$ref` in `value` leads to a place below `pointer`.
fn is_entered(value: &Value, pointer: &str) -> bool {
    match value {
        Value::Object(object) => object.iter().any(|(key, value)| {
            (key == "$ref"
                && value.as_str().is_some_and(|target| {
                    target
                        .split_once('#')
                        .and_then(|(_, fragment)| fragment.strip_prefix(pointer))
                        .is_some_and(|rest| rest.starts_with('/'))
                }))
                || is_entered(value, pointer)
        }),
        Value::Array(items) => items.iter().any(|item| is_entered(item, pointer)),
        _ => false,
    }
}

/// Whether a `$ref` is one that a rewrite writes, not the suite.
fn is_added(uri: &str) -> bool {
    ["rewrites.test", "rewritten", "document.json"]
        .iter()
        .any(|part| uri.contains(part))
}

/// Whether a subschema in `value` has a `$ref` that `matches`; `components` holds none.
fn has_reference(value: &Value, matches: &dyn Fn(&str) -> bool) -> bool {
    match value {
        Value::Object(object) => object.iter().any(|(key, value)| {
            (key == "$ref" && value.as_str().is_some_and(matches))
                || (key != "components" && has_reference(value, matches))
        }),
        Value::Array(items) => items.iter().any(|item| has_reference(item, matches)),
        _ => false,
    }
}

struct Rewrite<'a> {
    case: &'a Case,
    form: Form,
    draft: Draft,
    /// Where the reference is.
    pointer: String,
    schema: Value,
    documents: BTreeMap<String, Value>,
    /// Whether `dereference` may leave the reference to the document.
    keeps_reference: bool,
}

impl Rewrite<'_> {
    fn document(&self) -> Option<&Value> {
        self.documents.get(DOCUMENT)
    }

    fn id(&self) -> &'static str {
        if self.draft == Draft::Draft4 {
            "id"
        } else {
            "$id"
        }
    }

    fn is_under_ignored_dependencies(&self) -> bool {
        self.draft >= Draft::Draft201909
            && self
                .pointer
                .split('/')
                .any(|segment| segment == "dependencies")
    }

    /// Whether relative references do not resolve against an identifier in the schema.
    fn has_opaque_id(&self) -> bool {
        has_identifier(&self.schema, &|id| id.contains(':') && !id.contains("://"))
    }

    fn has_custom_meta_schema(&self) -> bool {
        iter::once(&self.schema)
            .chain(self.documents.values())
            .filter_map(|schema| schema.get("$schema")?.as_str())
            .any(|uri| uri.starts_with("http://localhost:1234/"))
    }

    fn suite_schema_uses(&self, keyword: &str) -> bool {
        iter::once(&self.case.schema)
            .chain(self.case.external_schemas.values())
            .any(|schema| schema.to_string().contains(&format!("\"{keyword}\":")))
    }
}

fn rewrites<'a>(dialect: &Dialect, case: &'a Case, pointer: &str) -> Vec<Rewrite<'a>> {
    let schema = &case.schema;
    let target = schema.pointer(pointer).expect("pointer is into the schema");
    let position = Position {
        dialect,
        schema,
        pointer,
        target,
    };
    let depends_on_place = depends_on_place(target);
    if !pointer.is_empty() && (depends_on_place || is_entered(schema, pointer)) {
        return Vec::new();
    }
    let is_circular = schema
        .get(dialect.id)
        .and_then(Value::as_str)
        .is_some_and(|id| id.contains(':') && has_reference(target, &|uri| uri.starts_with(id)));
    let mut rewrites = Vec::new();
    for form in FORMS {
        if depends_on_place && *form != Form::Document {
            continue;
        }
        if matches!(form, Form::LocalId | Form::BaseUri) && has_identifier(schema, &|_| true) {
            continue;
        }
        let points_to_root = matches!(
            form,
            Form::LocalRecursive
                | Form::UnknownKeyword
                | Form::UsedDefinitions
                | Form::RecursiveBranch
        );
        if points_to_root && position.is_embedded() {
            continue;
        }
        let replacements = match form {
            Form::SplitSiblings => position.split_siblings(true),
            Form::SplitGroup => position.split_siblings(false),
            form => position.replace(*form).into_iter().collect(),
        };
        for replacement in replacements {
            let mut schema = schema.clone();
            *schema
                .pointer_mut(pointer)
                .expect("pointer is into the schema") = replacement.reference;
            let mut schema = declare(schema, dialect.uri);
            if let Some(definition) = replacement.definition {
                schema[definition.keyword][definition.name] = definition.subschema;
            }
            rewrites.push(Rewrite {
                case,
                form: *form,
                draft: dialect.draft,
                pointer: pointer.to_string(),
                schema,
                documents: replacement
                    .document
                    .map(|document| (DOCUMENT.to_string(), document))
                    .into_iter()
                    .chain(case.external_schemas.iter().map(|(uri, document)| {
                        (uri.clone(), declare(document.clone(), position.uri()))
                    }))
                    .collect(),
                keeps_reference: depends_on_place
                    || is_circular
                    || position.is_ignored()
                    || matches!(
                        form,
                        Form::RelativeId
                            | Form::Recursive
                            | Form::RecursiveUnderId
                            | Form::LocalRecursive
                            | Form::RecursiveBeside
                            | Form::RecursiveBranch
                    ),
            });
        }
    }
    rewrites
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Operation {
    Build,
    Bundle,
    Dereference,
}

struct KnownFailure {
    operation: Operation,
    reason: &'static str,
    covers: fn(&Rewrite<'_>) -> bool,
    /// How many rewrites fail in Draft 4, 6, 7, 2019-09 and 2020-12.
    failures: [usize; 5],
}

/// A fix lowers the numbers and removes an entry that has only zeros.
const KNOWN_FAILURES: &[KnownFailure] = &[
    KnownFailure {
        operation: Operation::Build,
        reason: "`dependencies` is not read as holding subschemas since Draft 2019-09",
        covers: |rewrite| {
            rewrite.draft == Draft::Draft202012 && rewrite.is_under_ignored_dependencies()
        },
        failures: [0, 0, 0, 0, 125],
    },
    KnownFailure {
        operation: Operation::Bundle,
        reason: "`dependencies` is not read as holding subschemas since Draft 2019-09",
        covers: |rewrite| rewrite.is_under_ignored_dependencies(),
        failures: [0, 0, 0, 120, 14],
    },
    KnownFailure {
        operation: Operation::Dereference,
        reason: "`dependencies` is not read as holding subschemas since Draft 2019-09",
        covers: |rewrite| rewrite.is_under_ignored_dependencies(),
        failures: [0, 0, 0, 99, 12],
    },
    KnownFailure {
        operation: Operation::Build,
        reason: "a document is not retrieved when its reference is under a keyword that holds no subschemas and the identifier of the schema is a URN",
        covers: |rewrite| rewrite.form == Form::UnknownKeyword && rewrite.has_opaque_id(),
        failures: [8, 8, 8, 8, 8],
    },
    KnownFailure {
        operation: Operation::Bundle,
        reason: "a document is left out when its reference is under a keyword that holds no subschemas",
        covers: |rewrite| rewrite.form == Form::UnknownKeyword,
        failures: [374, 515, 599, 1029, 1044],
    },
    KnownFailure {
        operation: Operation::Bundle,
        reason: "a document is left out when a definition already has its URI as the name",
        covers: |rewrite| rewrite.form == Form::TakenName,
        failures: [387, 528, 612, 1053, 1062],
    },
    KnownFailure {
        operation: Operation::Bundle,
        reason: "a Draft 4-7 document that is a `$ref` gets an identifier beside it, which is ignored",
        covers: |rewrite| {
            rewrite.document().is_some_and(|document| {
                document.get("$ref").is_some()
                    && document["$schema"]
                        .as_str()
                        .map_or(rewrite.draft < Draft::Draft201909, |uri| uri.contains("draft-0"))
            })
        },
        failures: [153, 159, 150, 23, 24],
    },
    KnownFailure {
        operation: Operation::Bundle,
        reason: "a custom meta-schema is left out",
        covers: |rewrite| rewrite.has_custom_meta_schema(),
        failures: [0, 0, 0, 99, 109],
    },
    KnownFailure {
        operation: Operation::Bundle,
        reason: "a relative reference is kept when only the options hold its base URI",
        covers: |rewrite| rewrite.form == Form::BaseUri,
        failures: [365, 505, 589, 1006, 1022],
    },
    KnownFailure {
        operation: Operation::Bundle,
        reason: "the draft that a registry gives to a document is lost",
        covers: |rewrite| rewrite.form == Form::Undeclared,
        failures: [14, 13, 17, 12, 12],
    },
    KnownFailure {
        operation: Operation::Dereference,
        reason: "the draft that a registry gives to a document is lost",
        covers: |rewrite| rewrite.form == Form::Undeclared,
        failures: [2, 1, 3, 10, 17],
    },
    KnownFailure {
        operation: Operation::Dereference,
        reason: "a subschema of a document in another draft is inlined without its draft",
        covers: |rewrite| {
            rewrite.form == Form::OtherDraftPointer
                || (rewrite.form == Form::OtherDraft
                    && rewrite.document().is_some_and(|document| document.get("$ref").is_some()))
        },
        failures: [2, 1, 9, 97, 124],
    },
    KnownFailure {
        operation: Operation::Dereference,
        reason: "a target in another draft gives its draft to the `$anchor` beside the reference",
        covers: |rewrite| {
            rewrite.form == Form::UsedDefinitions
                && rewrite.documents.values().any(|document| {
                    document["$schema"].as_str().is_some_and(|uri| uri.contains("draft-0"))
                })
        },
        failures: [0, 0, 0, 0, 1],
    },
    KnownFailure {
        operation: Operation::Dereference,
        reason: "an embedded resource is read in the draft around it",
        covers: |rewrite| rewrite.form == Form::EmbeddedDraft,
        failures: [0, 0, 0, 414, 415],
    },
    KnownFailure {
        operation: Operation::Dereference,
        reason: "a relative identifier with a directory is applied twice",
        covers: |rewrite| rewrite.form == Form::Document && rewrite.suite_schema_uses(rewrite.id()),
        failures: [1, 1, 1, 2, 12],
    },
    KnownFailure {
        operation: Operation::Dereference,
        reason: "a relative identifier does not resolve against the URN of the output",
        covers: |rewrite| {
            matches!(
                rewrite.form,
                Form::RelativeId | Form::RecursiveUnderId | Form::SameFragment
            ) && rewrite.has_opaque_id()
        },
        failures: [17, 17, 17, 33, 33],
    },
    KnownFailure {
        operation: Operation::Dereference,
        reason: "a reference is taken for circular when a nested resource has the same fragment",
        covers: |rewrite| rewrite.form == Form::SameFragment,
        failures: [0, 0, 0, 1053, 1062],
    },
    KnownFailure {
        operation: Operation::Dereference,
        reason: "references beside a circular `$ref` are left as written",
        covers: |rewrite| rewrite.form == Form::RecursiveBeside,
        failures: [0, 0, 0, 1035, 1057],
    },
    KnownFailure {
        operation: Operation::Dereference,
        reason: "inlining into `allOf` moves the branches that references name",
        covers: |rewrite| rewrite.form == Form::RecursiveBranch,
        failures: [0, 0, 0, 311, 322],
    },
    KnownFailure {
        operation: Operation::Dereference,
        reason: "definitions beside a Draft 4-7 `$ref` give way to those of its target",
        covers: |rewrite| {
            rewrite.form == Form::LocalRecursive
                && rewrite.draft < Draft::Draft201909
                && rewrite.pointer.is_empty()
        },
        failures: [195, 263, 313, 0, 0],
    },
    KnownFailure {
        operation: Operation::Dereference,
        reason: "an inlined `$recursiveRef` or `$dynamicRef` names the output, not its document",
        covers: |rewrite| rewrite.form == Form::DynamicRecursive,
        failures: [0, 0, 0, 50, 53],
    },
    KnownFailure {
        operation: Operation::Dereference,
        reason: "a `$dynamicRef` or `$dynamicAnchor` is inlined into a resource it does not belong to",
        covers: |rewrite| rewrite.suite_schema_uses("$dynamicRef") || rewrite.suite_schema_uses("$dynamicAnchor"),
        failures: [0, 0, 0, 0, 191],
    },
];

/// How the answers after an operation differ from those of the rewritten schema.
type Outcome = Result<(), String>;

/// The outcome of every operation that ran.
fn run(rewrite: &Rewrite<'_>, original: &[bool]) -> Vec<(Operation, Outcome)> {
    let case = rewrite.case;
    // References in `$dynamicRef` are not retrieved
    let needs_registry = matches!(rewrite.form, Form::Undeclared | Form::DynamicReference);
    let registry = if needs_registry {
        let registry = Registry::new()
            .extend(&rewrite.documents)
            .and_then(RegistryBuilder::prepare);
        // Documents that refer to the schema itself do not form a registry without it
        let Ok(registry) = registry else {
            return Vec::new();
        };
        Some(registry)
    } else {
        None
    };
    let options = || {
        let options = match &registry {
            Some(registry) => jsonschema::options().with_registry(registry),
            None => jsonschema::options().with_retriever(Documents(rewrite.documents.clone())),
        };
        with_formats(case, options)
    };
    let input_options = || match rewrite.form {
        Form::BaseUri => options().with_base_uri(BASE_URI),
        _ => options(),
    };
    let validator = match input_options().build(&rewrite.schema) {
        Ok(validator) => validator,
        Err(error) => return vec![(Operation::Build, Err(error.to_string()))],
    };
    let expected = answers(case, &validator);
    let same_answers = !matches!(
        rewrite.form,
        Form::OtherDraft
            | Form::OtherDraftPointer
            | Form::Undeclared
            | Form::EmbeddedDraft
            | Form::SplitGroup
    );
    let on_suite_instances = &expected[..case.tests.len()];
    if same_answers && on_suite_instances != original {
        let error = format!("{on_suite_instances:?} instead of {original:?}");
        return vec![(Operation::Build, Err(error))];
    }
    let compare = |options: ValidationOptions<'_>, output: &Value| {
        let validator = options
            .build(output)
            .map_err(|error| format!("{error} in {output}"))?;
        let actual = answers(case, &validator);
        if actual == expected {
            Ok(())
        } else {
            Err(format!("{actual:?} instead of {expected:?} in {output}"))
        }
    };
    let bundle = input_options()
        .bundle(&rewrite.schema)
        .map_err(|error| error.to_string())
        .and_then(|output| {
            if rewrite.documents.is_empty() && output != rewrite.schema {
                return Err(format!("nothing to embed, but got {output}"));
            }
            compare(with_formats(case, jsonschema::options().offline()), &output)
        });
    let dereference = input_options()
        .dereference(&rewrite.schema)
        .map_err(|error| error.to_string())
        .and_then(|output| {
            compare(options(), &output)?;
            if !rewrite.keeps_reference && has_reference(&output, &is_added) {
                return Err(format!("reference left in {output}"));
            }
            Ok(())
        });
    vec![
        (Operation::Build, Ok(())),
        (Operation::Bundle, bundle),
        (Operation::Dereference, dereference),
    ]
}

fn with_formats<'a, R>(case: &Case, options: ValidationOptions<'a, R>) -> ValidationOptions<'a, R> {
    match validate_formats(case) {
        Some(yes) => options.should_validate_formats(yes),
        None => options,
    }
}

/// Answers for the suite instances, then for the same instances deeper in the recursion.
fn answers(case: &Case, validator: &Validator) -> Vec<bool> {
    let wrap = |instance: &Value| json!({"rewritten": instance});
    let mut instances: Vec<_> = case.tests.iter().map(|test| test.data.clone()).collect();
    instances.push(json!({"probe": true}));
    let nested: Vec<_> = instances.iter().map(wrap).collect();
    let nested_twice: Vec<_> = nested.iter().map(wrap).collect();
    [instances, nested, nested_twice]
        .iter()
        .flatten()
        .map(|instance| validator.is_valid(instance))
        .collect()
}

#[test_case(Draft::Draft4; "draft 4")]
#[test_case(Draft::Draft6; "draft 6")]
#[test_case(Draft::Draft7; "draft 7")]
#[test_case(Draft::Draft201909; "draft 2019-09")]
#[test_case(Draft::Draft202012; "draft 2020-12")]
fn rewritten_suite_schemas_accept_the_same(draft: Draft) {
    let dialect = Dialect::new(draft);
    let mut failures = Vec::new();
    let mut known = [0; KNOWN_FAILURES.len()];
    for file in load_files(SUITE, dialect.name).expect("suite loads") {
        for case in &file.cases {
            let documents = Documents(case.external_schemas.clone().into_iter().collect());
            let original = with_formats(case, jsonschema::options().with_retriever(documents))
                .build(&declare(case.schema.clone(), dialect.uri))
                .expect("suite schema builds");
            let original = &answers(case, &original)[..case.tests.len()];
            for pointer in dialect.subschemas(&case.schema) {
                for rewrite in rewrites(&dialect, case, &pointer) {
                    for (operation, outcome) in run(&rewrite, original) {
                        let Err(error) = outcome else { continue };
                        let mut is_known = false;
                        for (entry, count) in KNOWN_FAILURES.iter().zip(&mut known) {
                            if entry.operation == operation && (entry.covers)(&rewrite) {
                                *count += 1;
                                is_known = true;
                            }
                        }
                        if !is_known {
                            failures.push(format!(
                                "{operation:?}, {:?}: {} / {}\n  schema: {}\n  documents: {}\n  {error}",
                                rewrite.form,
                                file.relative,
                                case.description,
                                rewrite.schema,
                                json!(rewrite.documents),
                            ));
                        }
                    }
                }
            }
        }
    }
    for (entry, count) in KNOWN_FAILURES.iter().zip(known) {
        let expected = entry.failures[dialect.index];
        if count != expected {
            failures.push(format!(
                "{:?}, known: {count} failures instead of {expected}: {}",
                entry.operation, entry.reason
            ));
        }
    }
    assert!(
        failures.is_empty(),
        "{} failures, the first ones:\n{}",
        failures.len(),
        failures
            .iter()
            .take(30)
            .cloned()
            .collect::<Vec<_>>()
            .join("\n")
    );
}
