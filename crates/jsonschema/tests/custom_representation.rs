// `tokio::test` needs a runtime unavailable on wasm targets.
#![cfg(all(feature = "resolve-async", not(target_arch = "wasm32")))]
use std::{borrow::Cow, cell::Cell};

use jsonschema::{
    canonical,
    json::{Array, Json, JsonNumber, Node, NodeIdentity, Object, Reborrow},
    AsyncRetrieve, JsonType, Keyword, Uri, ValidationError,
};
use serde_json::{json, Value};
use test_case::test_case;

thread_local! {
    // Arrays and objects turned into `serde_json` values on this thread.
    static MATERIALIZED_CONTAINERS: Cell<usize> = const { Cell::new(0) };
}

#[derive(Default)]
enum ToyValue {
    #[default]
    Null,
    Boolean(bool),
    Number(f64),
    String(String),
    Array(Vec<ToyValue>),
    Object(Vec<(String, ToyValue)>),
}

impl ToyValue {
    fn from_value(value: &Value) -> Self {
        match value {
            Value::Null => ToyValue::Null,
            Value::Bool(boolean) => ToyValue::Boolean(*boolean),
            Value::Number(number) => ToyValue::Number(number.as_f64().expect("finite")),
            Value::String(string) => ToyValue::String(string.clone()),
            Value::Array(items) => {
                ToyValue::Array(items.iter().map(ToyValue::from_value).collect())
            }
            Value::Object(members) => ToyValue::Object(
                members
                    .iter()
                    .map(|(name, value)| (name.clone(), ToyValue::from_value(value)))
                    .collect(),
            ),
        }
    }
}

struct ToyJson;

impl Reborrow for ToyJson {
    fn reborrow<'short, 'long: 'short>(node: &'long ToyValue) -> &'short ToyValue {
        node
    }
}

impl Json for ToyJson {
    type Node<'a> = &'a ToyValue;
    type PreparedKey = String;
    type StringBuffer = ToyValue;

    fn prepare_key(key: &str) -> String {
        key.to_owned()
    }

    fn with_string_node<T>(
        buffer: &mut ToyValue,
        string: &str,
        f: impl FnOnce(&ToyValue) -> T,
    ) -> T {
        *buffer = ToyValue::String(string.to_owned());
        f(buffer)
    }
}

struct ToyNumber(f64);

impl JsonNumber for ToyNumber {
    // Guarded by the fract/sign checks; out-of-range floats do not occur in these tests.
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    fn as_u64(&self) -> Option<u64> {
        (self.0.fract() == 0.0 && self.0 >= 0.0).then_some(self.0 as u64)
    }
    #[allow(clippy::cast_possible_truncation)]
    fn as_i64(&self) -> Option<i64> {
        (self.0.fract() == 0.0).then_some(self.0 as i64)
    }
    fn as_f64(&self) -> Option<f64> {
        Some(self.0)
    }
    fn as_str(&self) -> Cow<'_, str> {
        Cow::Owned(self.0.to_string())
    }
    fn to_number(&self) -> Cow<'_, serde_json::Number> {
        Cow::Owned(serde_json::Number::from_f64(self.0).expect("finite"))
    }
}

impl<'a> Node<'a, ToyJson> for &'a ToyValue {
    type Object = &'a [(String, ToyValue)];
    type Array = &'a [ToyValue];
    type Number = ToyNumber;

    fn as_object(&self) -> Option<&'a [(String, ToyValue)]> {
        match self {
            ToyValue::Object(members) => Some(members),
            _ => None,
        }
    }
    fn as_array(&self) -> Option<&'a [ToyValue]> {
        match self {
            ToyValue::Array(items) => Some(items),
            _ => None,
        }
    }
    fn as_string(&self) -> Option<Cow<'a, str>> {
        match self {
            ToyValue::String(string) => Some(Cow::Borrowed(string)),
            _ => None,
        }
    }
    fn as_number(&self) -> Option<ToyNumber> {
        match self {
            ToyValue::Number(number) => Some(ToyNumber(*number)),
            _ => None,
        }
    }
    fn as_boolean(&self) -> Option<bool> {
        match self {
            ToyValue::Boolean(boolean) => Some(*boolean),
            _ => None,
        }
    }
    fn is_null(&self) -> bool {
        matches!(self, ToyValue::Null)
    }
    fn json_type(&self) -> JsonType {
        match self {
            ToyValue::Null => JsonType::Null,
            ToyValue::Boolean(_) => JsonType::Boolean,
            ToyValue::Number(_) => JsonType::Number,
            ToyValue::String(_) => JsonType::String,
            ToyValue::Array(_) => JsonType::Array,
            ToyValue::Object(_) => JsonType::Object,
        }
    }
    fn to_value(&self) -> Cow<'a, Value> {
        if matches!(self, ToyValue::Array(_) | ToyValue::Object(_)) {
            MATERIALIZED_CONTAINERS.set(MATERIALIZED_CONTAINERS.get() + 1);
        }
        Cow::Owned(match self {
            ToyValue::Null => Value::Null,
            ToyValue::Boolean(boolean) => Value::Bool(*boolean),
            ToyValue::Number(number) => serde_json::Number::from_f64(*number)
                .map(Value::Number)
                .expect("finite"),
            ToyValue::String(string) => Value::String(string.clone()),
            ToyValue::Array(items) => Value::Array(
                items
                    .iter()
                    .map(|item| item.to_value().into_owned())
                    .collect(),
            ),
            ToyValue::Object(members) => Value::Object(
                members
                    .iter()
                    .map(|(name, value)| (name.clone(), value.to_value().into_owned()))
                    .collect(),
            ),
        })
    }
    fn identity(&self) -> Option<NodeIdentity> {
        // One object per boolean, as Python shares `True` and `False`.
        if let ToyValue::Boolean(boolean) = self {
            return Some(NodeIdentity::new(usize::from(*boolean) + 1));
        }
        Some(NodeIdentity::new(
            std::ptr::from_ref::<ToyValue>(*self) as usize
        ))
    }
}

impl<'a> Object<'a, ToyJson> for &'a [(String, ToyValue)] {
    type Node = &'a ToyValue;
    type MemberName = &'a str;
    type MembersIter = ToyMembersIter<'a>;

    fn len(&self) -> usize {
        <[(String, ToyValue)]>::len(self)
    }
    fn get(&self, key: &String) -> Option<&'a ToyValue> {
        self.iter()
            .find(|(name, _)| name == key)
            .map(|(_, value)| value)
    }
    fn members(&self) -> ToyMembersIter<'a> {
        ToyMembersIter(self.iter())
    }
}

struct ToyMembersIter<'a>(std::slice::Iter<'a, (String, ToyValue)>);

impl<'a> Iterator for ToyMembersIter<'a> {
    type Item = (&'a str, &'a ToyValue);
    fn next(&mut self) -> Option<Self::Item> {
        self.0.next().map(|(name, value)| (name.as_str(), value))
    }
}

impl<'a> Array<'a, ToyJson> for &'a [ToyValue] {
    type Node = &'a ToyValue;
    type ElementsIter = std::slice::Iter<'a, ToyValue>;

    fn len(&self) -> usize {
        <[ToyValue]>::len(self)
    }
    fn elements(&self) -> std::slice::Iter<'a, ToyValue> {
        self.iter()
    }
}

struct ToyRetriever;

#[cfg_attr(target_family = "wasm", async_trait::async_trait(?Send))]
#[cfg_attr(not(target_family = "wasm"), async_trait::async_trait)]
impl AsyncRetrieve for ToyRetriever {
    async fn retrieve(
        &self,
        uri: &Uri<String>,
    ) -> Result<Value, Box<dyn std::error::Error + Send + Sync>> {
        assert_eq!(uri.as_str(), "https://example.com/name.json");
        Ok(json!({"type": "string", "minLength": 2}))
    }
}

#[tokio::test]
async fn async_build_validates_custom_representation() {
    let schema = json!({
        "type": "object",
        "properties": {"name": {"$ref": "https://example.com/name.json"}},
        "required": ["name"]
    });
    let validator = jsonschema::async_options_for::<ToyJson>()
        .with_retriever(ToyRetriever)
        .build(&schema)
        .await
        .expect("valid schema");

    let valid = ToyValue::Object(vec![("name".into(), ToyValue::String("bob".into()))]);
    let short = ToyValue::Object(vec![("name".into(), ToyValue::String("b".into()))]);
    let wrong_type = ToyValue::Object(vec![("name".into(), ToyValue::Number(1.0))]);
    let missing = ToyValue::Object(vec![]);

    assert!(validator.is_valid(&valid));
    assert!(!validator.is_valid(&short));
    assert!(!validator.is_valid(&wrong_type));
    let error = validator.validate(&missing).expect_err("missing required");
    assert_eq!(error.to_string(), "\"name\" is a required property");
}

struct NonEmptyObject;

impl<'i> Keyword<'i, ToyJson> for NonEmptyObject {
    fn validate(&self, instance: &'i ToyValue) -> Result<(), ValidationError<'i>> {
        if self.is_valid(instance) {
            Ok(())
        } else {
            Err(ValidationError::custom("object is empty"))
        }
    }
    fn is_valid(&self, instance: &'i ToyValue) -> bool {
        instance
            .as_object()
            .is_none_or(|members| !members.is_empty())
    }
}

#[test]
fn custom_keyword_validates_custom_representation() {
    let schema = json!({"type": "object", "nonEmpty": true});
    let validator = jsonschema::options_for::<ToyJson>()
        .with_keyword("nonEmpty", |_, _, _| Ok(Box::new(NonEmptyObject)))
        .build(&schema)
        .expect("valid schema");

    assert!(validator.is_valid(&ToyValue::Object(vec![("a".into(), ToyValue::Null)])));
    let empty = ToyValue::Object(vec![]);
    assert!(!validator.is_valid(&empty));
    let error = validator.validate(&empty).expect_err("empty object");
    assert_eq!(error.to_string(), "object is empty");
}

// The `propertyNames` subschema receives property names as string nodes of the same
// representation, so representation-specific keywords work there too.
#[test]
fn custom_keyword_inside_property_names_validates_names() {
    struct ShortName;

    impl<'i> Keyword<'i, ToyJson> for ShortName {
        fn validate(&self, instance: &'i ToyValue) -> Result<(), ValidationError<'i>> {
            if self.is_valid(instance) {
                Ok(())
            } else {
                Err(ValidationError::custom("name too long"))
            }
        }
        fn is_valid(&self, instance: &'i ToyValue) -> bool {
            instance.as_string().is_none_or(|name| name.len() <= 3)
        }
    }

    let schema = json!({"propertyNames": {"shortName": true}});
    let validator = jsonschema::options_for::<ToyJson>()
        .with_keyword("shortName", |_, _, _| Ok(Box::new(ShortName)))
        .build(&schema)
        .expect("valid schema");

    let short = ToyValue::Object(vec![("abc".into(), ToyValue::Null)]);
    let long = ToyValue::Object(vec![("abcdef".into(), ToyValue::Null)]);
    assert!(validator.is_valid(&short));
    assert!(!validator.is_valid(&long));
    let error = validator.validate(&long).expect_err("name too long");
    assert_eq!(error.to_string(), "name too long");
}

#[tokio::test]
async fn async_build_map_validates_custom_representation() {
    let schema = json!({
        "$defs": {
            "name": {"type": "string", "minLength": 2},
            "point": {"type": "array", "items": {"type": "number"}, "minItems": 2}
        }
    });
    let validators = jsonschema::async_options_for::<ToyJson>()
        .build_map(&schema)
        .await
        .expect("valid schema");

    let name = &validators["#/$defs/name"];
    assert!(name.is_valid(&ToyValue::String("bob".into())));
    assert!(!name.is_valid(&ToyValue::String("b".into())));

    let point = &validators["#/$defs/point"];
    assert!(point.is_valid(&ToyValue::Array(vec![
        ToyValue::Number(1.5),
        ToyValue::Number(2.0),
    ])));
    assert!(!point.is_valid(&ToyValue::Array(vec![ToyValue::Number(1.5)])));
    assert!(!point.is_valid(&ToyValue::Array(vec![
        ToyValue::Boolean(true),
        ToyValue::Null,
    ])));
}

// Property names run through the toy representation's own string nodes.
#[test]
fn property_names_validate_custom_representation() {
    let schema = json!({"propertyNames": {"minLength": 2, "pattern": "^[a-z]+$"}});
    let validator = jsonschema::options_for::<ToyJson>()
        .build(&schema)
        .expect("valid schema");

    let valid = ToyValue::Object(vec![("abc".into(), ToyValue::Null)]);
    let short = ToyValue::Object(vec![("a".into(), ToyValue::Null)]);
    let digits = ToyValue::Object(vec![("123".into(), ToyValue::Null)]);

    assert!(validator.is_valid(&valid));
    assert!(!validator.is_valid(&short));
    assert!(!validator.is_valid(&digits));
    let error = validator.validate(&short).expect_err("short name");
    assert_eq!(error.to_string(), "\"a\" is shorter than 2 characters");
}

// The schema is checked against its meta-schema the same way whatever represents instances.
#[tokio::test]
async fn meta_schema_rejection_with_custom_representation() {
    let schema = json!({"properties": {"a": {"minLength": -1}}});
    let errors = [
        jsonschema::options_for::<ToyJson>()
            .build(&schema)
            .expect_err("negative minLength"),
        jsonschema::async_options_for::<ToyJson>()
            .build(&schema)
            .await
            .expect_err("negative minLength"),
    ];
    for error in errors {
        assert_eq!(
            (
                error.to_string(),
                error.instance_path().as_str(),
                error.evaluation_path().as_str(),
            ),
            (
                "-1 is less than the minimum of 0".to_string(),
                "/properties/a/minLength",
                "/allOf/1/$ref/properties/properties/additionalProperties/$dynamicRef/allOf/3/$ref/properties/minLength/$ref/$ref/minimum",
            )
        );
    }
}

// Canonicalization reads the schema where it is: no array or object of it becomes a `serde_json`
// value.
#[test_case(&json!({"type": "object", "properties": {"a": {"type": "integer", "minimum": 1}}, "required": ["a"]}) ; "properties")]
#[test_case(&json!({"$defs": {"low": {"minimum": 1}}, "allOf": [{"$ref": "#/$defs/low"}, {"maximum": 5}]}) ; "reference into the document")]
#[test_case(&json!({"anyOf": [{"type": "string", "pattern": "^a"}, {"type": "array", "items": {"type": "boolean"}}]}) ; "union of branches")]
#[test_case(&json!({"if": {"type": "object", "required": ["k"]}, "then": {"maxProperties": 2}, "else": {"type": "integer"}}) ; "conditional")]
#[test_case(&json!({"$defs": {"node": {"$id": "https://example.com/node", "type": "object", "properties": {"next": {"$ref": "#"}}}}, "$ref": "https://example.com/node"}) ; "embedded resource")]
#[test_case(&json!({"$defs": {"low": {"minimum": 1}}, "$ref": "#/$defs/low", "maximum": 5, "properties": {"a": {"type": "string"}}}) ; "reference beside keywords")]
#[test_case(&json!({"type": "object", "properties": {"a": {"type": "integer"}}, "unevaluatedProperties": false}) ; "unevaluated properties")]
#[test_case(&json!({"type": "object", "properties": {"$schema": {"type": "string"}}}) ; "property named like a keyword")]
#[test_case(&json!({"$defs": {"a": true, "b": false, "c": true}, "properties": {"x": {"$ref": "#/$defs/a"}, "y": {"$ref": "#/$defs/b"}, "z": {"anyOf": [{"$ref": "#/$defs/c"}, false]}}, "additionalProperties": false}) ; "shared booleans")]
#[test_case(&json!({
    "$defs": {"base": {"properties": {"a": {"type": "integer"}, "b": {"properties": {"c": {"items": {"minimum": 1}}}}}}},
    "properties": {
        "p": {"allOf": [{"$ref": "#/$defs/base"}], "unevaluatedProperties": false},
        "q": {"allOf": [{"$ref": "#/$defs/base"}], "unevaluatedProperties": false},
        "r": {"allOf": [{"$ref": "#/$defs/base"}], "unevaluatedProperties": false}
    }
}) ; "rewrites sharing a target")]
#[test_case(&json!({"type": "object", "allOf": [{"if": {"properties": {"kind": {"const": "a"}}, "required": ["kind"]}, "then": {"properties": {"x": {"type": "integer"}}}}, {"if": {"properties": {"kind": {"const": "b"}}, "required": ["kind"]}, "then": {"properties": {"y": {"type": "string"}}}}]}) ; "cases told apart by a key")]
#[test_case(&json!({"type": "object", "allOf": [{"if": {"properties": {"kind": {"const": "a"}}}, "then": {"required": ["x"]}}, {"if": {"properties": {"kind": {"const": "b"}}}, "then": {"required": ["y"]}}]}) ; "cases told apart by a key that may be missing")]
#[test_case(&json!({"if": {"required": ["a"]}, "then": {"properties": {"b": {"type": "integer"}}}, "unevaluatedProperties": false}) ; "unevaluated properties beside a conditional")]
#[test_case(&json!({"dependentSchemas": {"a": {"properties": {"b": {"maximum": 3}}}}, "unevaluatedProperties": false}) ; "unevaluated properties beside a dependency")]
#[test_case(&json!({"anyOf": [{"properties": {"a": true}}, {"properties": {"b": true}}], "unevaluatedProperties": {"type": "string"}}) ; "unevaluated properties beside disagreeing branches")]
#[test_case(&json!({"type": "array", "contains": {"type": "integer"}, "allOf": [{"prefixItems": [true, {"type": "string"}]}], "unevaluatedItems": {"type": "boolean"}}) ; "unevaluated items beside contains")]
#[test_case(&json!({"properties": {"x": {"allOf": [{"$ref": "#"}], "unevaluatedProperties": false}}, "unevaluatedProperties": false}) ; "rewrite reaching itself")]
#[test_case(&json!({"$defs": {"old": {"$schema": "http://json-schema.org/draft-07/schema#", "type": "string", "items": [{"type": "integer"}]}}, "properties": {"a": {"$ref": "#/$defs/old"}}}) ; "subschema of another draft")]
#[test_case(&json!({"$defs": {"old": {"$schema": "http://json-schema.org/draft-07/schema#", "type": "array", "items": [{"type": "integer"}], "minItems": 1, "maxItems": 3, "uniqueItems": true}}, "properties": {"a": {"$ref": "#/$defs/old"}}}) ; "subschema of another draft with many keywords")]
#[test_case(&json!({"$defs": {"old": {"$id": "https://example.com/old", "$schema": "http://json-schema.org/draft-07/schema#", "properties": {"p": true, "q": false}}}, "properties": {"x": {"$ref": "https://example.com/old"}, "y": true, "z": false}}) ; "shared booleans in another draft")]
fn canonicalize_reads_custom_representation_in_place(schema: &Value) {
    let document = ToyValue::from_value(schema);
    MATERIALIZED_CONTAINERS.set(0);
    let canonical = canonical::options()
        .canonicalize_for::<ToyJson>(&document)
        .expect("canonicalizes");
    assert_eq!(MATERIALIZED_CONTAINERS.get(), 0);
    assert_eq!(
        canonical.to_json_schema(),
        jsonschema::canonicalize(schema)
            .expect("canonicalizes")
            .to_json_schema()
    );
}

// A subschema written in another draft is checked against that draft's meta-schema.
#[test_case(&json!({"$defs": {"old": {"$schema": "http://json-schema.org/draft-07/schema#", "minLength": -1}}}) ; "inside the subschema")]
#[test_case(&json!({"$defs": {"old": {"$schema": "http://json-schema.org/draft-07/schema#", "type": "string"}}, "maxLength": -1}) ; "beside the subschema")]
#[test_case(&json!({"$schema": "http://json-schema.org/draft-07/schema#", "items": [{"$schema": "http://json-schema.org/draft-04/schema#", "minimum": 1, "exclusiveMinimum": 2}]}) ; "subschema in an array")]
fn canonicalize_rejects_nested_dialect_like_serde(schema: &Value) {
    let document = ToyValue::from_value(schema);
    let paths = |error: canonical::CanonicalizationError| match error {
        canonical::CanonicalizationError::ValidationError(error) => (
            error.instance_path().as_str().to_owned(),
            error.schema_path().as_str().to_owned(),
        ),
        other => panic!("not a meta-schema error: {other}"),
    };
    assert_eq!(
        paths(
            canonical::options()
                .canonicalize_for::<ToyJson>(&document)
                .expect_err("rejected")
        ),
        paths(jsonschema::canonicalize(schema).expect_err("rejected"))
    );
}
