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

    /// Outcomes of the bundled and the dereferenced schema.
    fn rewritten(&self) -> Vec<(String, Result<(), String>)> {
        let documents = self.documents.as_object().expect("documents by address");
        let retriever = jsonschema::options().with_retriever(Recorder::new(&self.documents));
        let mut outcomes = self.rewrite(&retriever, "retriever");
        let registry = Registry::new()
            .extend(documents)
            .and_then(RegistryBuilder::prepare);
        match registry {
            Ok(registry) => {
                let options = jsonschema::options().offline().with_registry(&registry);
                outcomes.extend(self.rewrite(&options, "registry"));
            }
            Err(error) => outcomes.push(("registry".to_string(), Err(error.to_string()))),
        }
        outcomes
    }

    fn rewrite(
        &self,
        options: &ValidationOptions<'_>,
        source: &str,
    ) -> Vec<(String, Result<(), String>)> {
        let compare = |options: &ValidationOptions<'_>, schema: &Value| {
            options
                .build(schema)
                .map_err(|error| error.to_string())
                .and_then(|validator| self.compare(&validator))
        };
        // A bundle needs no other documents
        let bundled = options
            .bundle(&self.root)
            .map_err(|error| error.to_string())
            .and_then(|schema| compare(&jsonschema::options().offline(), &schema));
        let dereferenced = options
            .dereference(&self.root)
            .map_err(|error| error.to_string())
            .and_then(|schema| compare(options, &schema));
        vec![
            (format!("bundle, {source}"), bundled),
            (format!("dereference, {source}"), dereferenced),
        ]
    }

    fn problems(&self) -> Vec<(String, String)> {
        problems(self.outcomes())
    }
}

fn problems(outcomes: Vec<(String, Result<(), String>)>) -> Vec<(String, String)> {
    outcomes
        .into_iter()
        .filter_map(|(reader, outcome)| Some((reader, outcome.err()?)))
        .collect()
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
    root: json!({
        "$id": "http://x/root.json",
        "allOf": [{"$ref": "leaf.json"}, {"$ref": "http://x/root.json#/unknown/u"}],
        "unknown": {"u": {"$defs": {"l": {"$id": "leaf.json", "type": "integer"}}}},
    }),
    documents: json!({}),
    accepted: json!([1]),
    rejected: json!(["a"]),
    requested: &[],
}; "identifier below an unknown keyword of the root")]
#[test_case(&Row {
    root: json!({"$ref": "http://x/doc.json"}),
    documents: json!({"http://x/doc.json": {
        "allOf": [{"$ref": "leaf.json"}, {"$ref": "http://x/doc.json#/unknown/u"}],
        "unknown": {"u": {"$ref": "http://x/doc.json#/other/o"}},
        "other": {"o": {"$defs": {"l": {"$id": "leaf.json", "type": "integer"}}}},
    }}),
    accepted: json!([1]),
    rejected: json!(["a"]),
    requested: &["http://x/doc.json"],
}; "identifier two references below an unknown keyword")]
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
    root: json!({"$ref": "http://x/api.json#%2Fcomponents%2Fschemas%2FA"}),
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
}; "percent-encoded pointer into an open api document")]
#[test_case(&Row {
    root: json!({"$ref": "http://x/doc.json#%2F$defs%2Fa"}),
    documents: json!({"http://x/doc.json": {"$defs": {"a": {"type": "integer"}}}}),
    accepted: json!([1]),
    rejected: json!(["a"]),
    requested: &["http://x/doc.json"],
}; "percent-encoded pointer into another document")]
#[test_case(&Row {
    root: json!({"$ref": "#%2F$defs%2Fa", "$defs": {"a": {"type": "integer"}}}),
    documents: json!({}),
    accepted: json!([1]),
    rejected: json!(["a"]),
    requested: &[],
}; "percent-encoded pointer in the root")]
#[test_case(&Row {
    root: json!({"$ref": "http://x/doc.json#%2Fpaths%2F~1x/responses/200"}),
    documents: json!({
        "http://x/doc.json": {"paths": {"/x": {"responses": {"200": {"$ref": "leaf.json"}}}}},
        "http://x/leaf.json": {"type": "integer"},
    }),
    accepted: json!([1]),
    rejected: json!(["a"]),
    requested: &["http://x/doc.json", "http://x/leaf.json"],
}; "percent-encoded pointer below unknown keywords of another document")]
#[test_case(&Row {
    root: json!({"$ref": "#%2Fresponses%2F200", "responses": {"200": {"$ref": "http://x/leaf.json"}}}),
    documents: json!({"http://x/leaf.json": {"type": "integer"}}),
    accepted: json!([1]),
    rejected: json!(["a"]),
    requested: &["http://x/leaf.json"],
}; "percent-encoded pointer below unknown keywords of the root")]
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
#[test_case(&naming_nothing(
    json!({"allOf": [{"$ref": "http://x/a.json"}, {"$ref": "http://x/b.json"}]}),
    json!({
        "http://x/a.json": {"$id": "http://x/shared", "$defs": {"v": {"$anchor": "name"}}},
        "http://x/b.json": {"$id": "http://x/shared", "$ref": "#name"},
    }),
); "anchor of a document with the same identifier")]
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

/// References to two documents, whose values go under `a` and `b`.
fn both(documents: Value, accepted: Value, rejected: Value) -> Row {
    Row {
        root: json!({"properties": {"a": {"$ref": "http://x/a.json"}, "b": {"$ref": "http://x/dir/b.json"}}}),
        documents,
        accepted,
        rejected,
        requested: &["http://x/a.json", "http://x/dir/b.json"],
    }
}

/// An integer goes under `a` and a string under `b`.
#[allow(clippy::needless_pass_by_value)]
fn integer_and_string(first: Value, second: Value) -> Row {
    both(
        json!({"http://x/a.json": first, "http://x/dir/b.json": second}),
        json!([{"a": 1}, {"b": "s"}]),
        json!([{"a": "s"}, {"b": 1}]),
    )
}

#[test_case(&integer_and_string(
    json!({"$id": "http://x/shared", "type": "integer"}),
    json!({"$id": "../shared#", "type": "string"}),
); "no references")]
#[test_case(&integer_and_string(
    json!({"$id": "http://x/shared", "$ref": "#/$defs/v", "$defs": {"v": {"type": "integer"}}}),
    json!({"$id": "http://x/shared", "$ref": "#/$defs/v", "$defs": {"v": {"type": "string"}}}),
); "json pointers")]
#[test_case(&integer_and_string(
    json!({"$id": "http://x/shared", "$ref": "#v", "$defs": {"v": {"$anchor": "v", "type": "integer"}}}),
    json!({"$id": "http://x/shared", "$ref": "#v", "$defs": {"v": {"$anchor": "v", "type": "string"}}}),
); "anchors")]
#[test_case(&integer_and_string(
    json!({"$id": "http://x/shared", "$dynamicRef": "#v", "$defs": {"v": {"$dynamicAnchor": "v", "type": "integer"}}}),
    json!({"$id": "http://x/shared", "$dynamicRef": "#v", "$defs": {"v": {"$dynamicAnchor": "v", "type": "string"}}}),
); "dynamic anchors")]
#[test_case(&integer_and_string(
    json!({"$schema": DRAFT7, "$id": "http://x/shared", "allOf": [{"$ref": "#v"}], "definitions": {"v": {"$id": "#v", "type": "integer"}}}),
    json!({"$schema": DRAFT7, "$id": "http://x/shared", "allOf": [{"$ref": "#v"}], "definitions": {"v": {"$id": "#v", "type": "string"}}}),
); "anchors in draft 7")]
#[test_case(&integer_and_string(
    json!({"$schema": DRAFT4, "id": "http://x/shared", "type": "integer"}),
    json!({"$schema": DRAFT7, "$id": "http://x/shared", "type": "string"}),
); "two drafts")]
#[test_case(&integer_and_string(
    json!({"$schema": DRAFT7, "$id": "http://x/shared#main", "type": "integer"}),
    json!({"$schema": DRAFT7, "$id": "http://x/shared#main", "type": "string"}),
); "identifiers with an anchor")]
#[test_case(&integer_and_string(
    json!({"$id": "urn:x:shared", "$ref": "#v", "$defs": {"v": {"$anchor": "v", "type": "integer"}}}),
    json!({"$id": "urn:x:shared", "$ref": "#v", "$defs": {"v": {"$anchor": "v", "type": "string"}}}),
); "anchors below a urn")]
#[test_case(&integer_and_string(
    json!({"$id": "/dir/d/shared", "$ref": "v", "$defs": {"v": {"$id": "v", "type": "integer"}}}),
    json!({"$id": "d/shared", "$ref": "w", "$defs": {"w": {"$id": "w", "type": "string"}}}),
); "embedded resources")]
#[test_case(&integer_and_string(
    json!({"$id": "/dir/d/shared", "$ref": "#/x/v", "x": {"v": {"$ref": "#v", "$defs": {"v": {"$anchor": "v", "type": "integer"}}}}}),
    json!({"$id": "d/shared", "$ref": "#/x/v", "x": {"v": {"$ref": "#v", "$defs": {"v": {"$anchor": "v", "type": "string"}}}}}),
); "anchors outside schema keywords")]
#[test_case(&integer_and_string(
    json!({"$id": "/dir/d/shared", "$ref": "#/then", "then": {"$ref": "d/v", "$defs": {"v": {"$id": "d/v", "type": "integer"}}}}),
    json!({"$id": "d/shared", "$ref": "#/then", "then": {"$ref": "d/w", "$defs": {"w": {"$id": "d/w", "type": "string"}}}}),
); "then without if")]
#[test_case(&integer_and_string(
    json!({"$id": "http://x/shared", "$ref": "shared#/$defs/v", "$defs": {"v": {"type": "integer"}}}),
    json!({"$id": "http://x/shared", "$ref": "http://x/shared#v", "$defs": {"v": {"$anchor": "v", "type": "string"}}}),
); "references to their own uri")]
#[test_case(&integer_and_string(
    json!({"$id": "http://x/shared", "$ref": "d/n", "$defs": {"n": {"$id": "d/n", "$ref": "../shared#/$defs/v"}, "v": {"type": "integer"}}}),
    json!({"$id": "http://x/shared", "$ref": "#v", "$defs": {"v": {"$anchor": "v", "type": "string"}}}),
); "embedded resource of the first refers to its document")]
#[test_case(&integer_and_string(
    json!({"$id": "http://x/shared", "$ref": "#v", "$defs": {"v": {"$anchor": "v", "type": "integer"}}}),
    json!({"$id": "http://x/shared", "$ref": "d/n", "$defs": {"n": {"$id": "d/n", "$ref": "../shared#/$defs/v"}, "v": {"type": "string"}}}),
); "embedded resource of the second refers to its document")]
#[test_case(&both(
    json!({
        "http://x/a.json": {"$schema": DRAFT201909, "$id": "http://x/shared", "type": ["integer", "object"], "additionalProperties": {"$recursiveRef": "#"}},
        "http://x/dir/b.json": {"$schema": DRAFT201909, "$id": "http://x/shared", "type": ["string", "object"], "additionalProperties": {"$recursiveRef": "#"}},
    }),
    json!([{"a": {"v": 1}}, {"b": {"v": "s"}}]),
    json!([{"a": {"v": "s"}}, {"b": {"v": 1}}]),
); "recursive references")]
#[test_case(&both(
    json!({
        "http://x/a.json": {"$schema": DRAFT201909, "$id": "http://x/shared", "$recursiveAnchor": true, "type": ["integer", "object"], "properties": {"b": {"$ref": "dir/b.json"}}},
        "http://x/dir/b.json": {"$schema": DRAFT201909, "$id": "http://x/shared", "$recursiveAnchor": true, "type": ["string", "object"], "properties": {"v": {"$recursiveRef": "#"}}},
    }),
    json!([{"a": {"b": {"v": 1}}}, {"b": {"v": "s"}}]),
    json!([{"a": {"b": {"v": "s"}}}, {"b": {"v": 1}}]),
); "recursive reference to the outermost document")]
#[test_case(&Row {
    requested: &["http://x/a.json", "http://x/d/leaf.json", "http://x/dir/b.json"],
    ..both(
        json!({
            "http://x/a.json": {"$id": "d/shared", "$ref": "leaf.json"},
            "http://x/dir/b.json": {"$id": "/d/shared", "$ref": "leaf.json", "minimum": 1},
            "http://x/d/leaf.json": {"type": "integer"},
        }),
        json!([{"a": 0}, {"b": 1}]),
        json!([{"a": "s"}, {"b": 0}, {"b": "s"}]),
    )
}; "relative references")]
#[test_case(&Row {
    requested: &["http://x/a.json", "http://x/dir/b.json", "http://x/dir/d/leaf.json"],
    ..both(
        json!({
            "http://x/a.json": {"$id": "/dir/d/shared", "type": "integer"},
            "http://x/dir/b.json": {"$id": "d/shared", "$ref": "#/$defs/v/then", "$defs": {"v": {"$id": "v", "then": {"$ref": "leaf.json"}}}},
            "http://x/dir/d/leaf.json": {"type": "string"},
        }),
        json!([{"a": 1}, {"b": "s"}]),
        json!([{"a": "s"}, {"b": 1}]),
    )
}; "relative reference in an embedded resource")]
#[test_case(&Row {
    root: json!({"properties": {
        "a": {"$ref": "http://x/a.json"}, "b": {"$ref": "http://x/dir/b.json"}, "c": {"$ref": "http://x/c.json"}
    }}),
    requested: &["http://x/a.json", "http://x/c.json", "http://x/dir/b.json"],
    ..both(
        json!({
            "http://x/a.json": {"$id": "http://x/shared", "$ref": "#v", "$defs": {"v": {"$anchor": "v", "type": "integer"}}},
            "http://x/dir/b.json": {"$id": "http://x/shared", "$ref": "#v", "$defs": {"v": {"$anchor": "v", "type": "string"}}},
            "http://x/c.json": {"$id": "http://x/shared", "$ref": "#v", "$defs": {"v": {"$anchor": "v", "type": "integer"}}},
        }),
        json!([{"a": 1, "b": "s", "c": 1}]),
        json!([{"a": "s"}, {"b": 1}, {"c": "s"}]),
    )
}; "two of three are equal")]
#[test_case(&Row {
    root: json!({"$id": "http://x/shared", "$ref": "#v", "properties": {"a": {"$ref": "http://x/a.json"}}, "$defs": {"v": {"$anchor": "v", "type": "object"}}}),
    documents: json!({"http://x/a.json": {"$id": "http://x/shared", "$ref": "#v", "$defs": {"v": {"$anchor": "v", "type": "integer"}}}}),
    accepted: json!([{"a": 1}]),
    rejected: json!([1, {"a": "s"}]),
    requested: &["http://x/a.json"],
}; "root and a document")]
#[test_case(&Row {
    root: json!({"$ref": "http://x/a.json"}),
    documents: json!({
        "http://x/a.json": {"$id": "http://x/shared", "$ref": "#v", "properties": {"b": {"$ref": "dir/b.json"}}, "$defs": {"v": {"$anchor": "v", "type": "object"}}},
        "http://x/dir/b.json": {"$id": "http://x/shared", "$ref": "#v", "$defs": {"v": {"$anchor": "v", "type": "string"}}},
    }),
    accepted: json!([{"b": "s"}]),
    rejected: json!([1, {"b": 1}]),
    requested: &["http://x/a.json", "http://x/dir/b.json"],
}; "one document refers to the other")]
#[test_case(&Row {
    root: json!({"properties": {"a": {"$ref": "http://x/a.json"}, "b": {"$ref": "http://x/shared"}}}),
    requested: &["http://x/a.json", "http://x/shared"],
    ..both(
        json!({
            "http://x/a.json": {"$schema": DRAFT7, "$id": "http://x/shared#a", "type": "integer"},
            "http://x/shared": {"type": "string"},
        }),
        json!([{"a": 1, "b": "s"}]),
        json!([{"a": "s"}, {"b": 1}]),
    )
}; "anchor in the uri of another document")]
fn documents_with_one_identifier_stay_apart(row: &Row) {
    assert_eq!(row.problems(), []);
    assert_eq!(problems(row.rewritten()), []);
}

#[test_case(&json!({"minimum": 1}), &json!({"minimum": 1.0}); "zero fraction")]
#[test_case(&json!({"$id": "http://x/shared"}), &json!({"$id": "shared"}); "relative identifier")]
#[test_case(&json!({"$id": "http://x/shared"}), &json!({"$id": "http://x/shared#"}); "empty fragment")]
#[test_case(&json!({}), &json!({"title": "A", "description": "B", "$comment": "C"}); "descriptions")]
#[test_case(
    &json!({"properties": {"v": {"title": "A"}}, "allOf": [{"title": "A"}]}),
    &json!({"properties": {"v": {"title": "B"}}, "allOf": [{}]});
    "descriptions in subschemas"
)]
#[test_case(
    &json!({"dependencies": {"a": {"title": "A"}, "b": ["c"]}}),
    &json!({"dependencies": {"a": {"title": "B"}, "b": ["c"]}});
    "descriptions in dependencies"
)]
fn reference_to_one_document_written_in_two_ways_is_followed(first: &Value, second: &Value) {
    let document = |keywords: &Value| {
        let mut document = json!({"$id": "http://x/shared", "type": "integer"});
        for (keyword, value) in keywords.as_object().expect("keywords") {
            document[keyword] = value.clone();
        }
        document
    };
    let row = Row {
        root: json!({"$ref": "http://x/shared", "not": {"allOf": [{"$ref": "http://x/a.json"}, {"maximum": 5}]}}),
        documents: json!({"http://x/shared": document(first), "http://x/a.json": document(second)}),
        accepted: json!([6]),
        rejected: json!([5, "s"]),
        requested: &["http://x/a.json", "http://x/shared"],
    };
    assert_eq!(row.problems(), []);
    assert_eq!(problems(row.rewritten()), []);
}

const SHARED: &str = "Two resources are registered under 'http://x/shared'";

/// `naming` is retrieved after the documents.
#[allow(clippy::needless_pass_by_value)]
fn naming_shared(first: Value, second: Value, naming: Value) -> Row {
    Row {
        root: json!({"allOf": [{"$ref": "http://x/a.json"}, {"$ref": "http://x/b.json"}, {"$ref": "http://x/c.json"}]}),
        requested: &[
            "http://x/a.json",
            "http://x/b.json",
            "http://x/c.json",
            "http://x/d.json",
        ],
        ..naming_nothing(
            json!(null),
            json!({
                "http://x/a.json": first,
                "http://x/b.json": second,
                "http://x/c.json": {"$ref": "d.json"},
                "http://x/d.json": naming,
            }),
        )
    }
}

fn integer_or_string(reference: Value) -> Row {
    naming_shared(
        json!({"$id": "http://x/shared", "type": "integer"}),
        json!({"$id": "shared", "type": "string"}),
        reference,
    )
}

#[test_case(&integer_or_string(json!({"$ref": "http://x/shared"})); "absolute reference")]
#[test_case(&integer_or_string(json!({"$ref": "shared"})); "relative reference")]
#[test_case(&integer_or_string(json!({"$ref": "shared#/$defs/missing"})); "reference with a fragment")]
#[test_case(&integer_or_string(json!({"$dynamicRef": "shared"})); "dynamic reference")]
#[test_case(&naming_shared(
    json!({"$id": "http://x/shared", "$defs": {"n": {"$id": "d/n", "$ref": "../shared#/$defs/v"}, "v": {"type": "integer"}}}),
    json!({"$id": "http://x/shared", "$defs": {"n": {"$id": "d/n", "$ref": "../shared#/$defs/v"}, "v": {"type": "string"}}}),
    json!({}),
); "embedded resources of both documents")]
#[test_case(&naming_shared(
    json!({"$schema": DRAFT4, "id": "http://x/shared#"}),
    json!({"$schema": DRAFT7, "$id": "http://x/shared"}),
    json!({"$ref": "shared"}),
); "two drafts")]
#[test_case(&naming_shared(
    json!({"$schema": DRAFT7, "$id": "http://x/shared#main", "type": "integer"}),
    json!({"$schema": DRAFT7, "$id": "http://x/shared#main", "type": "string"}),
    json!({"$ref": "shared#main"}),
); "identifiers with an anchor")]
#[test_case(&naming_shared(
    json!({"$schema": DRAFT7, "$id": "http://x/shared#first", "type": "integer"}),
    json!({"$schema": DRAFT7, "$id": "http://x/shared#second", "type": "integer"}),
    json!({"$ref": "shared"}),
); "identifiers with different anchors")]
#[test_case(&naming_shared(
    json!({"$id": "http://x/shared", "enum": [1]}),
    json!({"$id": "http://x/shared", "enum": [1, 2]}),
    json!({"$ref": "shared"}),
); "one more item")]
#[test_case(&naming_shared(
    json!({"$id": "http://x/shared"}),
    json!({"$id": "http://x/shared", "type": "integer"}),
    json!({"$ref": "shared"}),
); "one more keyword")]
#[test_case(&naming_shared(
    json!({"$id": "http://x/shared", "minimum": 1}),
    json!({"$id": "http://x/shared", "minimum": 1.5}),
    json!({"$ref": "shared"}),
); "other number")]
#[test_case(&naming_shared(
    json!({"$id": "http://x/shared", "const": {"title": "A"}}),
    json!({"$id": "http://x/shared", "const": {"title": "B"}}),
    json!({"$ref": "shared"}),
); "title in a value")]
#[test_case(&naming_shared(
    json!({"$id": "http://x/shared", "$defs": {"v": {"$id": "v"}}}),
    json!({"$id": "http://x/shared", "$defs": {"v": {"$id": "w"}}}),
    json!({"$ref": "shared"}),
); "other embedded identifier")]
#[test_case(&Row {
    root: json!({"allOf": [{"$ref": "http://x/shared"}, {"$ref": "http://x/a.json"}]}),
    requested: &["http://x/a.json", "http://x/shared"],
    ..naming_nothing(json!(null), json!({
        "http://x/a.json": {"$id": "http://x/shared", "type": "integer"},
        "http://x/shared": {"type": "string"},
    }))
}; "uri of one document is the identifier of the other")]
#[test_case(&Row {
    root: json!({"allOf": [{"$ref": "http://x/shared"}, {"$ref": "http://x/a.json"}]}),
    requested: &["http://x/a.json", "http://x/shared"],
    ..naming_nothing(json!(null), json!({
        "http://x/a.json": {"$id": "http://x/shared", "type": "integer"},
        "http://x/shared": {"$id": "http://x/own", "type": "integer"},
    }))
}; "document at the uri has another identifier")]
#[test_case(&Row {
    root: json!({"$id": "http://x/shared", "allOf": [{"$ref": "http://x/a.json"}, {"$ref": "http://x/b.json"}]}),
    requested: &["http://x/a.json", "http://x/b.json"],
    ..naming_nothing(json!(null), json!({
        "http://x/a.json": {"$id": "http://x/shared", "type": "integer"},
        "http://x/b.json": {"$ref": "shared"},
    }))
}; "identifier of the root")]
#[test_case(&Row {
    root: json!({"allOf": [{"$ref": "http://x/a.json"}, {"$ref": "http://x/b.json"}, {"$ref": "http://x/c.json"}]}),
    requested: &["http://x/a.json", "http://x/b.json", "http://x/c.json"],
    ..naming_nothing(json!(null), json!({
        "http://x/a.json": {"$schema": "http://x/shared"},
        "http://x/b.json": {"$schema": DRAFT202012, "$id": "http://x/shared"},
        "http://x/c.json": {"$schema": DRAFT202012, "$id": "http://x/shared", "type": "object"},
    }))
}; "meta-schema")]
#[test_case(&Row {
    root: json!({"allOf": [{"$ref": "http://x/a.json"}, {"$ref": "http://x/b.json"}]}),
    requested: &["http://x/a.json", "http://x/b.json"],
    ..naming_nothing(json!(null), json!({
        "http://x/a.json": {"$schema": DRAFT7, "$id": "http://x/shared", "type": "string"},
        "http://x/b.json": {"$schema": "http://x/shared", "$id": "http://x/shared", "type": "integer"},
    }))
}; "meta-schema of one of the documents")]
#[test_case(&Row {
    root: json!({"allOf": [
        {"$ref": "http://x/a.json"}, {"$ref": "http://x/b.json"}, {"$ref": "http://x/c.json"},
        {"$ref": "http://x/d.json"}, {"$ref": "http://x/e.json"}
    ]}),
    requested: &["http://x/a.json", "http://x/b.json", "http://x/c.json", "http://x/d.json", "http://x/e.json", "http://x/f.json"],
    ..naming_nothing(json!(null), json!({
        "http://x/a.json": {"$id": "http://x/zoo", "type": "integer"},
        "http://x/b.json": {"$id": "http://x/zoo", "type": "string"},
        "http://x/c.json": {"$id": "http://x/shared", "type": "integer"},
        "http://x/d.json": {"$id": "http://x/shared", "type": "string"},
        "http://x/e.json": {"$ref": "f.json"},
        "http://x/f.json": {"allOf": [{"$ref": "zoo"}, {"$ref": "shared"}]},
    }))
}; "smallest of two identifiers")]
fn reference_to_an_identifier_of_two_documents_is_an_error(row: &Row) {
    let mut outcomes = row.outcomes();
    outcomes.extend(row.rewritten());
    let outcomes: BTreeSet<_> = outcomes.into_iter().map(|(_, outcome)| outcome).collect();
    assert_eq!(outcomes, BTreeSet::from([Err(SHARED.to_string())]));
}

/// Outcomes for a schema that needs `row.documents` beside a registry with `prepared`.
fn outcomes_beside(prepared: &Value, row: &Row) -> Vec<(String, Result<(), String>)> {
    let registry = registry_of(prepared);
    let mut outcomes = Vec::new();
    let recorder = Recorder::new(&row.documents);
    let options = jsonschema::options()
        .with_registry(&registry)
        .with_retriever(recorder);
    for (reader, outcome) in row.read(&options) {
        outcomes.push((format!("{reader}, retriever"), outcome));
    }
    let documents = row.documents.as_object().expect("documents by address");
    match registry
        .extend(documents)
        .and_then(RegistryBuilder::prepare)
    {
        Ok(extended) => {
            let options = jsonschema::options().offline().with_registry(&extended);
            for (reader, outcome) in row.read(&options) {
                outcomes.push((format!("{reader}, extended"), outcome));
            }
        }
        Err(error) => outcomes.push(("extended".to_string(), Err(error.to_string()))),
    }
    outcomes
}

#[test_case(
    &json!({"http://x/a.json": {"$id": "http://x/shared", "$ref": "#v", "$defs": {"v": {"$anchor": "v", "type": "integer"}}}}),
    json!({"http://x/dir/b.json": {"$id": "http://x/shared", "$ref": "#v", "$defs": {"v": {"$anchor": "v", "type": "string"}}}});
    "second document"
)]
#[test_case(
    &json!({"http://x/dir/b.json": {"$id": "http://x/shared", "$ref": "#v", "$defs": {"v": {"$anchor": "v", "type": "string"}}}}),
    json!({"http://x/a.json": {"$id": "http://x/shared", "$ref": "#v", "$defs": {"v": {"$anchor": "v", "type": "integer"}}}});
    "first document"
)]
#[test_case(
    &json!({
        "http://x/a.json": {"$id": "http://x/shared", "$ref": "#v", "$defs": {"v": {"$anchor": "v", "type": "integer"}}},
        "http://x/dir/b.json": {"$id": "http://x/shared", "$ref": "#v", "$defs": {"v": {"$anchor": "v", "type": "string"}}},
    }),
    json!({});
    "no document"
)]
#[test_case(
    &json!({"http://x/dir/b.json": {"$id": "http://x/shared", "$ref": "d/n", "$defs": {"n": {"$id": "d/n", "$ref": "../shared#/$defs/v"}, "v": {"type": "string"}}}}),
    json!({"http://x/a.json": {"$id": "http://x/shared", "$ref": "#v", "$defs": {"v": {"$anchor": "v", "type": "integer"}}}});
    "embedded resource of the prepared document refers to it"
)]
#[test_case(
    &json!({"http://x/dir/b.json": {"$id": "http://x/shared", "$ref": "#v", "$defs": {"v": {"$anchor": "v", "type": "string"}}}}),
    json!({"http://x/a.json": {"$id": "http://x/shared", "$ref": "d/n", "$defs": {"n": {"$id": "d/n", "$ref": "../shared#/$defs/v"}, "v": {"type": "integer"}}}});
    "embedded resource of the added document refers to it"
)]
#[test_case(
    &json!({
        "http://x/a.json": {"$id": "http://x/shared", "$ref": "#v", "$defs": {"v": {"$anchor": "v", "type": "integer"}}},
        "http://x/dir/b.json": {"$id": "http://x/shared", "$ref": "#v", "$defs": {"v": {"$anchor": "v", "type": "string"}}},
    }),
    json!({"http://x/shared": {"$ref": "#v", "$defs": {"v": {"$anchor": "v", "type": "null"}}}});
    "document stored under the identifier"
)]
#[test_case(
    &json!({
        "http://x/a.json": {"$id": "http://x/shared", "$ref": "#v", "$defs": {"v": {"$anchor": "v", "type": "integer"}}},
        "http://x/dir/b.json": {"$id": "http://x/shared", "$ref": "#v", "$defs": {"v": {"$anchor": "v", "type": "string"}}},
    }),
    json!({"http://x/dir/b.json": {"$id": "http://x/own/b", "$ref": "v"}, "http://x/own/v": {"type": "string"}});
    "replacement with another identifier"
)]
#[test_case(
    &json!({"http://x/dir/b.json": {"$id": "http://x/shared", "$ref": "d/n", "$defs": {"n": {"$id": "d/n", "$ref": "../shared#/$defs/v"}, "v": {"type": "string"}}}}),
    json!({
        "http://x/a.json": {"$id": "http://x/shared", "$ref": "#v", "$defs": {"v": {"$anchor": "v", "type": "integer"}}},
        "http://x/dir/b.json": {"$id": "http://x/shared", "$ref": "d/n", "$defs": {"n": {"$id": "d/n", "$ref": "../shared#/$defs/v"}, "v": {"type": "string"}}},
    });
    "document whose embedded resource refers to it is added again"
)]
fn documents_beside_a_prepared_registry_stay_apart(prepared: &Value, documents: Value) {
    let row = Row {
        documents,
        ..integer_and_string(json!({}), json!({}))
    };
    assert_eq!(problems(outcomes_beside(prepared, &row)), []);
}

#[test_case(
    &json!({"http://x/a.json": {"$id": "http://x/shared", "type": "integer"}, "http://x/c.json": {"$ref": "shared"}}),
    json!({"http://x/dir/b.json": {"$id": "http://x/shared", "type": "string"}}),
    &json!({"$ref": "http://x/dir/b.json"});
    "reference in the registry"
)]
#[test_case(
    &json!({"http://x/a.json": {"$id": "http://x/shared", "type": "integer"}}),
    json!({"http://x/dir/b.json": {"$id": "http://x/shared", "type": "string"}}),
    &json!({"allOf": [{"$ref": "http://x/dir/b.json"}, {"$ref": "http://x/shared"}]});
    "reference in the schema"
)]
#[test_case(
    &json!({"http://x/a.json": {"$id": "http://x/shared", "type": "integer"}, "http://x/dir/b.json": {"$id": "http://x/shared", "type": "string"}}),
    json!({}),
    &json!({"$ref": "http://x/shared"});
    "both documents in the registry"
)]
#[test_case(
    &json!({"http://x/shared": {"type": "integer"}}),
    json!({"http://x/dir/b.json": {"$id": "http://x/shared", "type": "string"}}),
    &json!({"allOf": [{"$ref": "http://x/dir/b.json"}, {"$ref": "http://x/shared"}]});
    "identifier is the uri of a document in the registry"
)]
#[test_case(
    &json!({"http://x/shared": {"type": "integer"}}),
    json!({"http://x/dir/b.json": {"$id": "http://x/shared", "$defs": {"n": {"$id": "d/n", "$ref": "../shared"}}}}),
    &json!({"$ref": "http://x/dir/b.json"});
    "embedded resource beside a document in the registry"
)]
#[test_case(
    &json!({"http://x/a.json": {"$id": "http://x/shared", "type": "integer"}, "http://x/c.json": {"$ref": "shared"}}),
    json!({"http://x/dir/b.json": {"$id": "http://x/shared", "$ref": "d/n", "$defs": {"n": {"$id": "d/n", "$ref": "../shared#/$defs/v"}, "v": {"type": "string"}}}}),
    &json!({"$ref": "http://x/dir/b.json"});
    "references in the registry and in the added document"
)]
fn reference_to_an_identifier_of_a_prepared_document_is_an_error(
    prepared: &Value,
    documents: Value,
    root: &Value,
) {
    let row = naming_nothing(root.clone(), documents);
    let outcomes: BTreeSet<_> = outcomes_beside(prepared, &row)
        .into_iter()
        .map(|(_, outcome)| outcome)
        .collect();
    assert_eq!(outcomes, BTreeSet::from([Err(SHARED.to_string())]));
}

#[test_case(&json!({"$id": "http://x/shared", "type": "string"}), &json!({}), &json!("s"); "with one that has it")]
#[test_case(&json!({"type": "string"}), &json!({"http://x/b.json": {"$id": "http://x/shared", "type": "null"}}), &json!(null); "with one without it")]
fn replaced_document_does_not_share_its_identifier(
    replacement: &Value,
    added: &Value,
    accepted: &Value,
) {
    let documents = json!({
        "http://x/a.json": {"$id": "http://x/shared", "type": "integer"},
        "http://x/c.json": {"$ref": "shared"},
    });
    let registry = registry_of(&documents);
    let replaced = registry
        .add("http://x/a.json", replacement)
        .and_then(RegistryBuilder::prepare)
        .expect("one document has the identifier");
    let extended = replaced
        .extend(added.as_object().expect("documents by address"))
        .and_then(RegistryBuilder::prepare)
        .expect("one document has the identifier");
    let validator = jsonschema::options()
        .with_registry(&extended)
        .build(&json!({"$ref": "http://x/shared"}))
        .expect("one document has the identifier");
    let instances = [json!(1), json!("s"), json!(null)];
    let valid: Vec<_> = instances
        .iter()
        .filter(|instance| validator.is_valid(instance))
        .collect();
    assert_eq!(valid, [accepted]);
}

#[test]
fn root_keeps_its_identifier_beside_a_document_with_the_same_one() {
    let root = json!({"$id": "http://x/shared", "$ref": "http://x/a.json"});
    let documents = json!({"http://x/a.json": {"$id": "http://x/shared", "type": "integer"}});
    let bundled = jsonschema::options()
        .with_retriever(Recorder::new(&documents))
        .with_base_uri("http://x/root.json")
        .bundle(&root)
        .expect("bundles");
    assert_eq!(
        bundled,
        json!({
            "$id": "http://x/shared", "$ref": "http://x/a.json",
            "$defs": {"http://x/a.json": {"$id": "http://x/a.json", "type": "integer"}}
        })
    );
}

#[test]
fn root_leaves_its_identifier_to_the_document_that_refers_to_it() {
    let root = json!({
        "$id": "d/shared", "$ref": "#v", "properties": {"a": {"$ref": "http://x/a.json"}},
        "$defs": {"v": {"$anchor": "v", "type": "object"}}
    });
    let documents = json!({"http://x/a.json": {
        "$id": "http://x/d/shared", "$ref": "n",
        "$defs": {"n": {"$id": "n", "$ref": "shared#/$defs/v"}, "v": {"type": "integer"}}
    }});
    let registry = registry_of(&documents);
    let options = jsonschema::options()
        .with_registry(&registry)
        .with_base_uri("http://x/root.json");
    let canonical = canonical::options()
        .with_registry(&registry)
        .with_base_uri("http://x/root.json")
        .canonicalize(&root)
        .expect("canonicalizes")
        .to_json_schema();
    let schemas = [
        options.bundle(&root).expect("bundles"),
        options.dereference(&root).expect("dereferences"),
        canonical,
        root,
    ];
    let instances = [json!({"a": 1}), json!({"a": "s"}), json!(1)];
    let valid = schemas.map(|schema| {
        let validator = options.build(&schema).expect("valid schema");
        instances
            .each_ref()
            .map(|instance| validator.is_valid(instance))
    });
    assert_eq!(valid, [[true, false, false]; 4]);
}

#[test_case(&json!({"$ref": "#/$defs/a", "$defs": {"a": {"type": "integer"}}}), &json!(1), &json!("s"); "pointer")]
#[test_case(&json!({"type": ["integer", "object"], "properties": {"a": {"$ref": "#"}}}), &json!({"a": 1}), &json!({"a": "s"}); "root")]
#[test_case(&json!({"$ref": "#a", "$defs": {"a": {"$anchor": "a", "type": "integer"}}}), &json!(1), &json!("s"); "anchor")]
#[test_case(&json!({"$dynamicRef": "#a", "$defs": {"a": {"$dynamicAnchor": "a", "type": "integer"}}}), &json!(1), &json!("s"); "dynamic reference")]
#[test_case(&json!({"$schema": "https://json-schema.org/draft/2019-09/schema", "$recursiveAnchor": true, "type": ["integer", "object"], "properties": {"a": {"$id": "inner", "$recursiveAnchor": true, "properties": {"b": {"$recursiveRef": "#"}}}}}), &json!({"a": {"b": 1}}), &json!({"a": {"b": "s"}}); "recursive reference")]
fn fragment_of_the_base_uri_does_not_matter(schema: &Value, valid: &Value, invalid: &Value) {
    let read = |base_uri: &str| {
        let options = jsonschema::options().with_base_uri(base_uri);
        let validator = options.build(schema).expect("valid schema");
        assert!(validator.is_valid(valid));
        assert!(!validator.is_valid(invalid));
        json!([
            validator.evaluate(valid).hierarchical(),
            validator.evaluate(invalid).hierarchical(),
            options.bundle(schema).expect("bundles"),
            options.dereference(schema).expect("dereferences"),
            canonical::options()
                .with_base_uri(base_uri)
                .canonicalize(schema)
                .expect("canonicalizes")
                .to_json_schema(),
        ])
    };
    let expected = read("http://x/root.json");
    assert_eq!(read("http://x/root.json#a"), expected);
    assert_eq!(read("http://x/root.json#/$defs/a"), expected);
}

#[test]
fn one_schema_in_two_drafts_is_ambiguous() {
    let schema = json!({"$id": "http://x/shared", "$ref": "#/definitions/v", "minimum": 5, "definitions": {"v": {}}});
    let prepared = Registry::new()
        .add(
            "http://x/a.json",
            Draft::Draft201909.create_resource_ref(&schema),
        )
        .and_then(|builder| {
            builder.add(
                "http://x/b.json",
                Draft::Draft202012.create_resource_ref(&schema),
            )
        })
        .and_then(|builder| builder.add("http://x/c.json", json!({"$ref": "shared"})))
        .and_then(RegistryBuilder::prepare);
    assert_eq!(
        prepared.map(drop).map_err(|error| error.to_string()),
        Err(SHARED.to_string())
    );
}

#[test]
fn document_added_under_the_identifier_of_a_prepared_one_is_ambiguous() {
    let prepared = json!({"http://x/a.json": {"$id": "http://x/shared", "type": "integer"}, "http://x/c.json": {"$ref": "shared"}});
    let registry = registry_of(&prepared);
    let extended = registry
        .add("http://x/shared", json!({"type": "string"}))
        .and_then(RegistryBuilder::prepare);
    assert_eq!(
        extended.map(drop).map_err(|error| error.to_string()),
        Err(SHARED.to_string())
    );
}

#[test]
fn reference_two_registries_below_makes_an_identifier_ambiguous() {
    let documents = json!({"http://x/a.json": {"$id": "http://x/shared", "type": "integer"}, "http://x/c.json": {"$ref": "shared"}});
    let registry = registry_of(&documents);
    let replaced = registry
        .add("http://x/a.json", json!({"$id": "http://x/shared", "$ref": "d/n", "$defs": {"n": {"$id": "d/n", "$ref": "../shared#/$defs/v"}, "v": {"type": "integer"}}}))
        .and_then(RegistryBuilder::prepare)
        .expect("one document has the identifier");
    let extended = replaced
        .add(
            "http://x/b.json",
            json!({"$id": "http://x/shared", "type": "string"}),
        )
        .and_then(RegistryBuilder::prepare);
    assert_eq!(
        extended.map(drop).map_err(|error| error.to_string()),
        Err(SHARED.to_string())
    );
}

#[test]
fn chosen_draft_does_not_decide_which_meta_schema_is_meant() {
    let vocabulary = "https://json-schema.org/draft/2020-12/vocab/applicator";
    let documents = json!({
        "http://x/a.json": {"$id": "http://x/shared", "$schema": DRAFT202012, "$vocabulary": {vocabulary: true}},
        "http://x/b.json": {"$id": "http://x/shared", "$schema": DRAFT202012, "$vocabulary": {}},
    });
    let registry = registry_of(&documents);
    let built = jsonschema::options()
        .with_draft(Draft::Draft202012)
        .with_registry(&registry)
        .build(&json!({"$schema": "http://x/shared"}));
    assert_eq!(
        built.map(drop).map_err(|error| error.to_string()),
        Err(SHARED.to_string())
    );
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

#[test_case(Draft::Draft7, &json!({"$schema": "http://x/unknown", "type": "integer"}); "absolute")]
#[test_case(Draft::Draft4, &json!({"$schema": "unknown", "id": "urn:example:root", "type": "integer"}); "relative to a urn")]
fn chosen_draft_requests_no_meta_schema(draft: Draft, schema: &Value) {
    let recorder = Recorder::new(&json!({}));
    let validator = jsonschema::options()
        .with_draft(draft)
        .with_retriever(recorder.clone())
        .build(schema)
        .map(|validator| validator.is_valid(&json!("a")));
    assert_eq!(
        (
            validator.map_err(|error| error.to_string()),
            recorder.requested()
        ),
        (Ok(false), vec![])
    );
}
