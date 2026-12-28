//! Draws documents that refer to each other.
use hegel::{generators as gs, TestCase};
use serde_json::{json, Map, Value};

const DEFINITIONS: [&str; 2] = ["a", "b"];
const NAMES: [&str; 2] = ["a", "b"];
const DEPTH: usize = 2;

/// The keywords that name a schema and hold its definitions in a draft.
#[derive(Clone, Copy)]
struct Dialect {
    uri: &'static str,
    id: &'static str,
    definitions: &'static str,
    ref_overrides_siblings: bool,
}

const DIALECTS: [Dialect; 4] = [
    Dialect {
        uri: "http://json-schema.org/draft-04/schema#",
        id: "id",
        definitions: "definitions",
        ref_overrides_siblings: true,
    },
    Dialect {
        uri: "http://json-schema.org/draft-07/schema#",
        id: "$id",
        definitions: "definitions",
        ref_overrides_siblings: true,
    },
    Dialect {
        uri: "https://json-schema.org/draft/2019-09/schema",
        id: "$id",
        definitions: "$defs",
        ref_overrides_siblings: false,
    },
    Dialect {
        uri: "https://json-schema.org/draft/2020-12/schema",
        id: "$id",
        definitions: "$defs",
        ref_overrides_siblings: false,
    },
];

fn draw_index(tc: &TestCase, length: usize) -> usize {
    tc.draw(gs::integers::<usize>().min_value(0).max_value(length - 1))
}

/// Draws schemas whose `$ref` is a number until every schema it can lead to is known.
struct Documents<'a> {
    tc: &'a TestCase,
    dialect: Dialect,
    identifiers: usize,
}

impl Documents<'_> {
    fn schema(&mut self, depth: usize) -> Value {
        let tc = self.tc;
        let mut schema = Map::new();
        if tc.draw(gs::booleans()) {
            schema.insert("$ref".into(), json!(tc.draw(gs::integers::<u8>())));
        }
        if depth == 0 {
            if schema.is_empty() {
                schema.insert("type".into(), self.type_name());
            }
            return Value::Object(schema);
        }
        if draw_index(tc, 4) == 0 {
            let uri = format!("https://example.com/{}.json", self.identifiers);
            self.identifiers += 1;
            schema.insert(self.dialect.id.into(), json!(uri));
        }
        for _ in 0..draw_index(tc, 3) {
            let (keyword, value) = match draw_index(tc, 5) {
                0 => ("type", self.type_name()),
                1 => {
                    let name = NAMES[draw_index(tc, NAMES.len())];
                    ("properties", json!({ name: self.schema(depth - 1) }))
                }
                2 => ("additionalProperties", self.schema(depth - 1)),
                3 => ("items", self.schema(depth - 1)),
                _ => ("allOf", json!([self.schema(depth - 1)])),
            };
            schema.insert(keyword.into(), value);
        }
        Value::Object(schema)
    }

    fn type_name(&self) -> Value {
        json!(["object", "array", "string"][draw_index(self.tc, 3)])
    }

    fn document(&mut self) -> Value {
        let mut document = self.schema(DEPTH);
        let definitions: Map<_, _> = DEFINITIONS
            .iter()
            .map(|name| ((*name).to_string(), self.schema(DEPTH)))
            .collect();
        // The document has the name that it is retrieved by.
        document
            .as_object_mut()
            .expect("schemas are objects")
            .remove(self.dialect.id);
        document["$schema"] = json!(self.dialect.uri);
        document[self.dialect.definitions] = Value::Object(definitions);
        document
    }

    /// Adds the URIs that lead into the document at `uri`.
    fn add_targets(&self, uri: &str, document: &Value, targets: &mut Vec<String>) {
        for definition in DEFINITIONS {
            targets.push(format!("{uri}#/{}/{definition}", self.dialect.definitions));
        }
        targets.push(uri.to_string());
        self.add_identifiers(document, targets);
    }

    fn add_identifiers(&self, schema: &Value, targets: &mut Vec<String>) {
        match schema {
            Value::Object(object) => {
                let is_ignored = self.dialect.ref_overrides_siblings && object.contains_key("$ref");
                if let (false, Some(Value::String(id))) = (is_ignored, object.get(self.dialect.id))
                {
                    targets.push(id.clone());
                }
                for value in object.values() {
                    self.add_identifiers(value, targets);
                }
            }
            Value::Array(array) => {
                for value in array {
                    self.add_identifiers(value, targets);
                }
            }
            _ => {}
        }
    }
}

fn point_references(schema: &mut Value, targets: &[String]) {
    match schema {
        Value::Object(object) => {
            for (keyword, value) in object {
                match (keyword.as_str(), value.as_u64()) {
                    ("$ref", Some(index)) => {
                        let index = usize::try_from(index).expect("indices are small");
                        *value = json!(targets[index % targets.len()]);
                    }
                    _ => point_references(value, targets),
                }
            }
        }
        Value::Array(array) => {
            for value in array {
                point_references(value, targets);
            }
        }
        _ => {}
    }
}

/// A schema and a document that both can refer to, named `root.json` and `other.json` under
/// `https://example.com/`. The document does not refer to the schema.
pub(crate) fn draw_documents(tc: &TestCase) -> (Value, Value) {
    let dialect = DIALECTS[draw_index(tc, DIALECTS.len())];
    let mut drawn = Documents {
        tc,
        dialect,
        identifiers: 0,
    };
    let mut root = drawn.document();
    let mut other = drawn.document();
    let mut targets = vec!["#".to_string()];
    drawn.add_targets("https://example.com/other.json", &other, &mut targets);
    point_references(&mut other, &targets);
    drawn.add_targets("https://example.com/root.json", &root, &mut targets);
    point_references(&mut root, &targets);
    (root, other)
}

/// An instance with the property names and types that `draw_documents` uses.
pub(crate) fn draw_instance(tc: &TestCase, depth: usize) -> Value {
    match draw_index(tc, if depth == 0 { 2 } else { 4 }) {
        0 => json!("a"),
        1 => json!(1),
        2 => json!([draw_instance(tc, depth - 1)]),
        _ => {
            let mut object = Map::new();
            for name in ["a", "b", "c"] {
                if tc.draw(gs::booleans()) {
                    object.insert(name.into(), draw_instance(tc, depth - 1));
                }
            }
            Value::Object(object)
        }
    }
}
