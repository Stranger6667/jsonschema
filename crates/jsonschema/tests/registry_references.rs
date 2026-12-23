//! References that only a registry can follow: requests, embedded identifiers and dynamic scopes.
#![cfg(not(target_arch = "wasm32"))]

use std::{
    collections::{BTreeMap, BTreeSet},
    error::Error,
    sync::{Arc, Mutex},
};

use jsonschema::{
    canonical, Draft, Registry, RegistryBuilder, Retrieve, Uri, ValidationOptions, Validator,
};
use referencing::uri;
use serde_json::{json, Value};
use test_case::test_case;

/// Keeps every requested address.
#[derive(Clone)]
struct Recorder {
    documents: Arc<BTreeMap<String, Value>>,
    requested: Arc<Mutex<BTreeSet<String>>>,
}

impl Recorder {
    fn new(documents: &Value) -> Self {
        let documents = documents.as_object().expect("documents by address");
        Self {
            documents: Arc::new(documents.clone().into_iter().collect()),
            requested: Arc::default(),
        }
    }

    fn requested(&self) -> Vec<String> {
        let requested = self.requested.lock().expect("no panic while recording");
        requested.iter().cloned().collect()
    }

    fn answer(&self, uri: &Uri<String>) -> Result<Value, Box<dyn Error + Send + Sync>> {
        self.requested
            .lock()
            .expect("no panic while recording")
            .insert(uri.to_string());
        let document = self.documents.get(uri.as_str()).cloned();
        document.ok_or_else(|| "unknown document".into())
    }
}

impl Retrieve for Recorder {
    fn retrieve(&self, uri: &Uri<String>) -> Result<Value, Box<dyn Error + Send + Sync>> {
        self.answer(uri)
    }
}

#[cfg(feature = "resolve-async")]
#[async_trait::async_trait]
impl jsonschema::AsyncRetrieve for Recorder {
    async fn retrieve(&self, uri: &Uri<String>) -> Result<Value, Box<dyn Error + Send + Sync>> {
        self.answer(uri)
    }
}

#[cfg(feature = "resolve-async")]
fn build_async(root: &Value, recorder: &Recorder) -> Result<Validator, String> {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .build()
        .expect("runtime builds");
    let options = jsonschema::async_options().with_retriever(recorder.clone());
    runtime
        .block_on(options.build(root))
        .map_err(|error| error.to_string())
}

/// The schema under test and what it should accept and request.
struct Row {
    root: Value,
    documents: Value,
    accepted: Value,
    rejected: Value,
    requested: &'static [&'static str],
}

impl Row {
    fn compare(&self, validator: &Validator) -> Result<(), String> {
        let instances = |values: &Value| values.as_array().expect("a list").clone();
        for instance in instances(&self.accepted) {
            validator
                .validate(&instance)
                .map_err(|error| format!("rejects {instance}: {error}"))?;
        }
        for instance in instances(&self.rejected) {
            if validator.is_valid(&instance) {
                return Err(format!("accepts {instance}"));
            }
        }
        Ok(())
    }

    fn read(&self, options: &ValidationOptions<'_>) -> Vec<(&'static str, Result<(), String>)> {
        let build = options
            .build(&self.root)
            .map_err(|error| error.to_string())
            .and_then(|validator| self.compare(&validator));
        let map = options
            .build_map(&self.root)
            .map_err(|error| error.to_string())
            .and_then(|map| self.compare(map.get("#").ok_or("no root entry")?));
        vec![("build", build), ("build_map", map)]
    }

    /// Outcomes by reader and source of the documents.
    fn outcomes(&self) -> Vec<(String, Result<(), String>)> {
        let mut outcomes = Vec::new();
        let recorder = Recorder::new(&self.documents);
        let options = jsonschema::options().with_retriever(recorder.clone());
        for (reader, outcome) in self.read(&options) {
            outcomes.push((format!("{reader}, retriever"), outcome));
        }
        let requested = recorder.requested();
        if requested != self.requested {
            outcomes.push(("requests".to_string(), Err(format!("{requested:?}"))));
        }
        #[cfg(feature = "resolve-async")]
        {
            let recorder = Recorder::new(&self.documents);
            let outcome =
                build_async(&self.root, &recorder).and_then(|validator| self.compare(&validator));
            // The same as with the blocking retriever
            if outcome != outcomes[0].1 {
                let outcome = outcome.and(Err("builds".to_string()));
                outcomes.push(("build, async retriever".to_string(), outcome));
            }
            if recorder.requested() != requested {
                let requested = Err(format!("{:?}", recorder.requested()));
                outcomes.push(("async requests".to_string(), requested));
            }
        }

        let documents = self.documents.as_object().expect("documents by address");
        let empty = Registry::new().prepare().expect("nothing to resolve");
        let registries = [
            ("registry", Registry::new().extend(documents)),
            ("extended registry", empty.extend(documents)),
        ];
        for (source, registry) in registries {
            let registry = match registry.and_then(RegistryBuilder::prepare) {
                Ok(registry) => registry,
                Err(error) => {
                    outcomes.push((source.to_string(), Err(error.to_string())));
                    continue;
                }
            };
            let options = jsonschema::options().offline().with_registry(&registry);
            for (reader, outcome) in self.read(&options) {
                outcomes.push((format!("{reader}, {source}"), outcome));
            }
            let canonical = canonical::options()
                .offline()
                .with_registry(&registry)
                .canonicalize(&self.root)
                .map_err(|error| error.to_string())
                .and_then(|canonical| {
                    options
                        .build(&canonical.to_json_schema())
                        .map_err(|error| error.to_string())
                })
                .and_then(|validator| self.compare(&validator));
            outcomes.push((format!("canonicalize, {source}"), canonical));
        }
        outcomes
    }

    fn problems(&self) -> Vec<(String, String)> {
        self.outcomes()
            .into_iter()
            .filter_map(|(reader, outcome)| Some((reader, outcome.err()?)))
            .collect()
    }
}

const DRAFT4: &str = "http://json-schema.org/draft-04/schema#";
const DRAFT7: &str = "http://json-schema.org/draft-07/schema#";
const DRAFT201909: &str = "https://json-schema.org/draft/2019-09/schema";
const DRAFT202012: &str = "https://json-schema.org/draft/2020-12/schema";

#[test_case(&Row {
    root: json!({"allOf": [{"$ref": "http://x/a.json#/$defs/s"}, {"$ref": "http://x/b.json#/$defs/s"}]}),
    documents: json!({
        "http://x/a.json": {"$defs": {"s": {"$id": "http://x/same", "type": "integer"}}},
        "http://x/b.json": {"$defs": {"s": {"$id": "http://x/same", "type": "integer"}}},
    }),
    accepted: json!([1]),
    rejected: json!(["a"]),
    requested: &["http://x/a.json", "http://x/b.json"],
}; "two documents with the same embedded resource")]
#[test_case(&Row {
    root: json!({"$schema": "http://x/meta.json", "properties": {"a": {"$ref": "http://x/meta.json"}}}),
    documents: json!({"http://x/meta.json": {"$schema": DRAFT202012, "$id": "http://x/meta.json", "type": ["object", "boolean"]}}),
    accepted: json!([{"a": true}]),
    rejected: json!([{"a": 1}]),
    requested: &["http://x/meta.json"],
}; "one address in schema and ref")]
#[test_case(&Row {
    root: json!({"$dynamicRef": "#node", "then": {"$dynamicAnchor": "node", "type": "integer"}}),
    documents: json!({}),
    accepted: json!([1]),
    rejected: json!(["a"]),
    requested: &[],
}; "dynamic anchor in then without if")]
#[test_case(&Row {
    root: json!({"$ref": "http://x/doc.json#/components/a/deep/b"}),
    documents: json!({
        "http://x/doc.json": {"components": {"a": {"deep": {"b": {"$ref": "#/components/c"}}}, "c": {"$ref": "leaf.json"}}},
        "http://x/leaf.json": {"type": "integer"},
    }),
    accepted: json!([1]),
    rejected: json!(["a"]),
    requested: &["http://x/doc.json", "http://x/leaf.json"],
}; "chain below an unknown keyword")]
#[test_case(&Row {
    root: json!({"$ref": "http://x/doc.json#/paths/~1x~1%7Bid%7D/responses/200"}),
    documents: json!({
        "http://x/doc.json": {"paths": {"/x/{id}": {"responses": {"200": {"$ref": "leaf.json"}}}}},
        "http://x/leaf.json": {"type": "integer"},
    }),
    accepted: json!([1]),
    rejected: json!(["a"]),
    requested: &["http://x/doc.json", "http://x/leaf.json"],
}; "encoded and numeric keys")]
#[test_case(&Row {
    root: json!({"$ref": "http://x/api.json#/components/schemas/A"}),
    documents: json!({
        "http://x/api.json": {
            "openapi": "3.1.0",
            "info": {"title": "T", "version": "1"},
            "paths": {},
            "components": {"schemas": {"A": {"properties": {"b": {"$ref": "schemas.json#/B"}}}}},
        },
        "http://x/schemas.json": {"B": {"type": "integer"}},
    }),
    accepted: json!([{"b": 1}]),
    rejected: json!([{"b": "a"}]),
    requested: &["http://x/api.json", "http://x/schemas.json"],
}; "open api document")]
#[test_case(&Row {
    root: json!({
        "$schema": DRAFT201909, "$id": "http://x/a", "$recursiveAnchor": true, "$ref": "b", "maxProperties": 1,
        "$defs": {
            "b": {"$id": "b", "$ref": "c"},
            "c": {"$id": "c", "$recursiveAnchor": true, "properties": {"n": {"$recursiveRef": "#"}}}
        }
    }),
    documents: json!({}),
    accepted: json!([{"n": {"n": {}}}]),
    rejected: json!([{"n": {"n": {}, "m": 1}}]),
    requested: &[],
}; "recursive scope through a resource without the anchor")]
#[test_case(&Row {
    root: json!({
        "$id": "http://x/a", "$ref": "b",
        "$defs": {
            "limit": {"$dynamicAnchor": "node", "maxProperties": 1, "$ref": "b"},
            "b": {"$id": "b", "$ref": "c"},
            "c": {"$id": "c", "$dynamicAnchor": "node", "properties": {"n": {"$dynamicRef": "#node"}}}
        }
    }),
    documents: json!({}),
    accepted: json!([{"n": {"n": {}}, "m": 1}]),
    rejected: json!([{"n": {"n": {}, "m": 1}}]),
    requested: &[],
}; "dynamic scope through a resource without the anchor")]
#[test_case(&Row {
    root: json!({
        "$id": "http://x/a", "$ref": "b#item",
        "$defs": {
            "outer": {"$dynamicAnchor": "item", "type": "integer"},
            "b": {"$id": "b", "$dynamicAnchor": "item", "type": "string"}
        }
    }),
    documents: json!({}),
    accepted: json!(["a"]),
    rejected: json!([1]),
    requested: &[],
}; "ref to a dynamic anchor")]
#[test_case(&Row {
    root: json!({"$ref": "http://x/base/tree.json"}),
    documents: json!({
        "http://x/base/tree.json": {"$id": "http://x/other/tree.json", "$dynamicRef": "#node", "$defs": {"n": {"$dynamicAnchor": "node", "$ref": "leaf.json"}}},
        "http://x/other/leaf.json": {"type": "integer"},
    }),
    accepted: json!([1]),
    rejected: json!(["a"]),
    requested: &["http://x/base/tree.json", "http://x/other/leaf.json"],
}; "dynamic anchor in a document with an identifier")]
#[test_case(&Row {
    root: json!({
        "$id": "http://x/",
        "$defs": {"other": {"$id": "k.json", "const": "other"}},
        "oneOf": [
            {"properties": {"kind": {"$id": "inner/", "$ref": "k.json"}}, "required": ["kind"]},
            {"properties": {"kind": {"const": "b"}}, "required": ["kind"]},
            {"properties": {"kind": {"const": "c"}}, "required": ["kind"]}
        ]
    }),
    documents: json!({"http://x/inner/k.json": {"const": "a"}}),
    accepted: json!([{"kind": "a"}, {"kind": "b"}]),
    rejected: json!([{"kind": "other"}]),
    requested: &["http://x/inner/k.json"],
}; "identifier in a branch")]
#[test_case(&Row {
    root: json!({"$id": "http://x/root", "$ref": "#/components/a", "components": {"$id": "sub/", "a": {"$ref": "leaf.json"}}}),
    documents: json!({"http://x/leaf.json": {"type": "integer"}}),
    accepted: json!([1]),
    rejected: json!(["a"]),
    requested: &["http://x/leaf.json"],
}; "identifier in an object that is not a schema")]
#[test_case(&Row {
    root: json!({"$ref": "#/responses/200", "responses": {"200": {"$ref": "http://x/leaf.json"}}}),
    documents: json!({"http://x/leaf.json": {"type": "integer"}}),
    accepted: json!([1]),
    rejected: json!(["a"]),
    requested: &["http://x/leaf.json"],
}; "numeric key in the root")]
#[test_case(&Row {
    root: json!({
        "$id": "http://x/a", "properties": {"p": {"$id": "b", "$ref": "c"}},
        "$defs": {
            "limit": {"$dynamicAnchor": "node", "type": "integer"},
            "c": {"$id": "c", "$dynamicAnchor": "node", "properties": {"n": {"$dynamicRef": "#node"}}}
        }
    }),
    documents: json!({}),
    accepted: json!([{"p": {"n": 1}}]),
    rejected: json!([{"p": {"n": {}}}]),
    requested: &[],
}; "dynamic scope around an embedded resource")]
#[test_case(&Row {
    root: json!({
        "$id": "http://x/a", "$ref": "b",
        "$defs": {
            "first": {"$dynamicAnchor": "first", "$dynamicRef": "c#second"},
            "b": {"$id": "b", "$dynamicRef": "#first", "$defs": {
                "first": {"$dynamicAnchor": "first"},
                "second": {"$dynamicAnchor": "second", "type": "integer"}
            }},
            "c": {"$id": "c", "$dynamicAnchor": "second", "type": "string"}
        }
    }),
    documents: json!({}),
    accepted: json!([1]),
    rejected: json!(["a"]),
    requested: &[],
}; "dynamic scope after a dynamic ref to another resource")]
#[test_case(&Row {
    root: json!({"$schema": DRAFT202012, "$ref": "http://x/t", "required": ["a"]}),
    documents: json!({
        "http://x/t": {"$schema": "http://x/applicator", "type": "integer", "properties": {"a": {"not": {}}}},
        "http://x/applicator": {"$schema": DRAFT202012, "$id": "http://x/applicator", "$vocabulary": {
            "https://json-schema.org/draft/2020-12/vocab/core": true,
            "https://json-schema.org/draft/2020-12/vocab/applicator": true
        }},
    }),
    accepted: json!(["a"]),
    rejected: json!([{}, {"a": 1}]),
    requested: &["http://x/applicator", "http://x/t"],
}; "document without the validation vocabulary")]
#[test_case(&Row {
    root: json!({"dependencies": {"a": {"$ref": "http://x/leaf.json"}}}),
    documents: json!({"http://x/leaf.json": {"required": ["b"]}}),
    accepted: json!([{"a": 1, "b": 1}]),
    rejected: json!([{"a": 1}]),
    requested: &["http://x/leaf.json"],
}; "dependencies")]
#[test_case(&Row {
    root: json!({"allOf": [{"$id": "http://x/inner", "$ref": "#/components/a", "components": {"a": {"$ref": "http://x/leaf.json"}}}]}),
    documents: json!({"http://x/leaf.json": {"type": "integer"}}),
    accepted: json!([1]),
    rejected: json!(["a"]),
    requested: &["http://x/leaf.json"],
}; "unknown keyword in an embedded resource")]
#[test_case(&Row {
    root: json!({"$schema": DRAFT202012, "anyOf": [
        {"$id": "http://x/d4", "id": "http://x/d4", "$schema": DRAFT4, "properties": {"kind": {"const": "a"}}, "required": ["kind"]},
        {"properties": {"kind": {"const": "b"}}, "required": ["kind"]},
        {"properties": {"kind": {"const": "c"}}, "required": ["kind"]}
    ]}),
    documents: json!({}),
    accepted: json!([{"kind": "x"}]),
    rejected: json!([{}]),
    requested: &[],
}; "branch in another draft")]
#[test_case(&Row {
    root: json!({"$ref": "http://x/doc"}),
    documents: json!({
        "http://x/doc": {"$schema": "http://x/meta7", "$ref": "#/definitions/any", "type": "integer", "definitions": {"any": {}}},
        "http://x/meta7": {"$id": "http://x/meta7", "$schema": DRAFT7},
    }),
    accepted: json!(["a"]),
    rejected: json!([]),
    requested: &["http://x/doc", "http://x/meta7"],
}; "document with a custom draft 7 meta-schema")]
#[test_case(&Row {
    root: json!({
        "$schema": DRAFT202012, "$ref": "#/$defs/a", "unevaluatedProperties": false,
        "$defs": {"a": {"$schema": DRAFT7, "$ref": "#/$defs/b", "properties": {"x": true}}, "b": {}}
    }),
    documents: json!({}),
    accepted: json!([{}]),
    rejected: json!([{"x": 1}]),
    requested: &[],
}; "unevaluated properties beside a draft 7 ref")]
#[test_case(&Row {
    root: json!({"$schema": DRAFT202012, "properties": {"a": true, "b": {"$recursiveRef": "#", "unevaluatedProperties": false}}}),
    documents: json!({}),
    accepted: json!([{"b": {}}]),
    rejected: json!([{"b": {"a": 1}}]),
    requested: &[],
}; "unevaluated properties beside a keyword of another draft")]
#[test_case(&Row {
    root: json!({
        "$schema": DRAFT201909, "$id": "http://x/root", "$ref": "d",
        "$defs": {
            "d": {"$id": "d", "properties": {"b": {"$ref": "b"}, "c": {"$ref": "c"}}},
            "b": {"$id": "b", "$recursiveAnchor": true, "type": "object", "$ref": "d"},
            "c": {"$id": "c", "$recursiveAnchor": true, "type": "array", "items": {"$recursiveRef": "#"}}
        }
    }),
    documents: json!({}),
    accepted: json!([{"b": {"c": [{}]}}]),
    rejected: json!([{"b": {"c": [[]]}}]),
    requested: &[],
}; "recursive ref through a target that is still compiling")]
#[test_case(&Row {
    root: json!({"$schema": "http://x/validation", "anyOf": [
        {"$ref": "http://x/t"},
        {"properties": {"kind": {"const": "b"}}, "required": ["kind"]},
        {"properties": {"kind": {"const": "c"}}, "required": ["kind"]}
    ]}),
    documents: json!({
        "http://x/t": {"$schema": "http://x/applicator", "properties": {"kind": {"const": "a"}}, "required": ["kind"]},
        "http://x/validation": {"$schema": DRAFT202012, "$id": "http://x/validation", "$vocabulary": {
            "https://json-schema.org/draft/2020-12/vocab/core": true,
            "https://json-schema.org/draft/2020-12/vocab/applicator": true,
            "https://json-schema.org/draft/2020-12/vocab/validation": true
        }},
        "http://x/applicator": {"$schema": DRAFT202012, "$id": "http://x/applicator", "$vocabulary": {
            "https://json-schema.org/draft/2020-12/vocab/core": true,
            "https://json-schema.org/draft/2020-12/vocab/applicator": true
        }},
    }),
    accepted: json!([{"kind": "z"}]),
    rejected: json!([]),
    requested: &["http://x/applicator", "http://x/t", "http://x/validation"],
}; "branch with other vocabularies")]
#[test_case(&Row {
    root: json!({
        "$schema": DRAFT7, "allOf": [{"$ref": "#foo"}],
        "definitions": {"s": {"$id": "#foo", "type": "integer"}, "t": {"$id": "#foo", "$ref": "#/definitions/u"}, "u": {"type": "string"}}
    }),
    documents: json!({}),
    accepted: json!([1]),
    rejected: json!(["a"]),
    requested: &[],
}; "ignored anchor beside a draft 7 ref")]
#[test_case(&Row {
    root: json!({"$dynamicRef": "http://x/leaf.json"}),
    documents: json!({"http://x/leaf.json": {"type": "integer"}}),
    accepted: json!([1]),
    rejected: json!(["a"]),
    requested: &["http://x/leaf.json"],
}; "dynamic ref to a document")]
#[test_case(&Row {
    root: json!({"$id": "schemas/a.json", "$ref": "b.json"}),
    documents: json!({"json-schema:///schemas/b.json": {"type": "integer"}}),
    accepted: json!([1]),
    rejected: json!(["a"]),
    requested: &["json-schema:///schemas/b.json"],
}; "relative root identifier with a directory")]
#[test_case(&Row {
    root: json!({"$schema": DRAFT7, "$id": "http://x/root", "items": {"x-parts": {"$id": "sub/", "a": {"$ref": "leaf.json"}}}, "allOf": [{"$ref": "#/items/x-parts/a"}]}),
    documents: json!({"http://x/leaf.json": {"type": "integer"}}),
    accepted: json!([1]),
    rejected: json!(["a"]),
    requested: &["http://x/leaf.json"],
}; "identifier in an object below items that is not a schema")]
#[test_case(&Row {
    root: json!({"$id": "http://x/root", "$ref": "nested/inner", "$defs": {"inner": {"$id": "nested/inner", "$dynamicAnchor": "node", "properties": {"child": {"$dynamicRef": "#node"}}, "type": "object"}}}),
    documents: json!({}),
    accepted: json!([{"child": {}}]),
    rejected: json!([{"child": 1}]),
    requested: &[],
}; "dynamic anchor in a resource with a directory")]
#[test_case(&Row {
    root: json!({"$ref": "http://x/outer"}),
    documents: json!({"http://x/outer": {
        "$schema": DRAFT202012, "$id": "http://x/outer", "$recursiveAnchor": true, "type": "object", "properties": {"c": {"$ref": "inner"}},
        "$defs": {"i": {"$id": "inner", "$schema": DRAFT201909, "$recursiveAnchor": true, "properties": {"n": {"$recursiveRef": "#"}}}}
    }}),
    accepted: json!([{"c": {"n": 1}}]),
    rejected: json!([1]),
    requested: &["http://x/outer"],
}; "recursive anchor in a draft without it")]
fn references_are_followed(row: &Row) {
    assert_eq!(row.problems(), []);
}

fn naming_nothing(root: Value, documents: Value) -> Row {
    Row {
        root,
        documents,
        accepted: json!([]),
        rejected: json!([]),
        requested: &[],
    }
}

#[test_case(&naming_nothing(json!({"$ref": "#/allOf/00", "allOf": [{}]}), json!({})); "index with a leading zero")]
#[test_case(&naming_nothing(json!({"$ref": "#/allOf/+0", "allOf": [{}]}), json!({})); "index with a sign")]
#[test_case(&naming_nothing(json!({"$ref": "#/$defs/missing"}), json!({})); "missing name")]
#[test_case(&naming_nothing(json!({"$ref": "http://x/a.json#missing"}), json!({"http://x/a.json": {}})); "missing anchor in a document")]
#[test_case(&naming_nothing(json!({"$id": "http://x/root", "$ref": "#name"}), json!({"http://x/root": {"$defs": {"s": {"$anchor": "name"}}}})); "anchor of a replaced document")]
fn references_to_nothing_are_errors(row: &Row) {
    let builds: Vec<_> = row
        .outcomes()
        .into_iter()
        .filter(|(reader, outcome)| reader != "requests" && outcome.is_ok())
        .collect();
    assert_eq!(builds, []);
}

fn registry_of(documents: &Value) -> Registry<'_> {
    Registry::new()
        .extend(documents.as_object().expect("documents by address"))
        .and_then(RegistryBuilder::prepare)
        .expect("documents resolve")
}

#[test]
fn dynamic_reference_lands_in_the_identified_document() {
    let documents = json!({
        "http://x/base/tree.json": {"$id": "http://x/other/tree.json", "$defs": {"n": {"$dynamicAnchor": "node", "$ref": "leaf.json"}}},
        "http://x/other/leaf.json": {"type": "integer"},
    });
    let registry = registry_of(&documents);
    let resolver = registry.resolver(uri::from_str("http://x/base/tree.json").expect("valid URI"));
    let node = resolver.lookup_dynamic_ref("#node").expect("an anchor");
    let leaf = node.resolver().lookup("leaf.json").expect("a document");
    assert_eq!(leaf.contents(), &documents["http://x/other/leaf.json"]);
}

#[test]
fn registry_target_is_retrieved_for_the_schema_that_names_it() {
    let documents = json!({"http://x/doc.json": {"components": {"a": {"$ref": "leaf.json"}}}});
    let registry = registry_of(&documents);
    let recorder = Recorder::new(&json!({"http://x/leaf.json": {"type": "integer"}}));
    let validator = jsonschema::options()
        .with_registry(&registry)
        .with_retriever(recorder.clone())
        .build(&json!({"$ref": "http://x/doc.json#/components/a"}))
        .expect("the retriever has the document");
    assert!(validator.is_valid(&json!(1)));
    assert!(!validator.is_valid(&json!("a")));
    assert_eq!(recorder.requested(), ["http://x/leaf.json"]);
}

#[test]
fn unknown_meta_schema_leaves_the_canonical_form_as_written() {
    let schema = json!({"$schema": "http://x/unknown", "type": "integer"});
    let documents = json!({});
    let registry = registry_of(&documents);
    let options = canonical::options().offline().with_registry(&registry);
    let canonical = options.canonicalize(&schema).expect("an unknown dialect");
    assert_eq!(canonical.to_json_schema(), schema);
}

#[test]
fn chosen_draft_keeps_the_vocabularies_of_the_meta_schema() {
    let documents = json!({"http://x/applicator": {
        "$id": "http://x/applicator", "$schema": DRAFT202012,
        "$vocabulary": {
            "https://json-schema.org/draft/2020-12/vocab/core": true,
            "https://json-schema.org/draft/2020-12/vocab/applicator": true
        }
    }});
    let registry = registry_of(&documents);
    let schema = json!({
        "$schema": "http://x/applicator", "$ref": "#/$defs/a", "$defs": {"a": {"type": "integer"}}
    });
    let canonical = canonical::options()
        .with_draft(Draft::Draft202012)
        .with_registry(&registry)
        .canonicalize(&schema)
        .expect("canonicalizes");
    let options = jsonschema::options().with_registry(&registry);
    let validator = options
        .build(&canonical.to_json_schema())
        .expect("valid schema");
    assert!(validator.is_valid(&json!("a")));
}

#[test]
fn chosen_draft_requests_no_meta_schema() {
    let recorder = Recorder::new(&json!({}));
    let schema = json!({"$schema": "http://x/unknown", "type": "integer"});
    let validator = jsonschema::options()
        .with_draft(Draft::Draft7)
        .with_retriever(recorder.clone())
        .build(&schema)
        .map(|validator| validator.is_valid(&json!("a")));
    assert_eq!(
        (
            validator.map_err(|error| error.to_string()),
            recorder.requested()
        ),
        (Ok(false), vec![])
    );
}
