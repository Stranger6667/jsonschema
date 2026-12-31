// `tokio::test` needs a runtime unavailable on wasm targets.
#![cfg(all(feature = "resolve-async", not(target_arch = "wasm32")))]
use std::{borrow::Cow, sync::OnceLock};

use jsonschema::{
    json::{Array, Json, JsonNumber, Node, NodeIdentity, Object},
    AsyncRetrieve, JsonType, Keyword, Uri, ValidationError,
};
use serde_json::{json, Map, Value};
use test_case::test_case;

#[derive(Default)]
enum ToyValue {
    #[default]
    Null,
    Boolean(bool),
    Number(f64),
    String(String),
    Array(Vec<ToyValue>),
    Object(Vec<(String, ToyValue)>),
    /// Stands for the value in the cell, which can hold it.
    Shared(&'static OnceLock<ToyValue>),
}

impl ToyValue {
    fn resolved(&self) -> &ToyValue {
        match self {
            ToyValue::Shared(cell) => cell.get().expect("a shared value is set"),
            _ => self,
        }
    }

    fn from_value(value: &Value) -> Self {
        match value {
            Value::Null => ToyValue::Null,
            Value::Bool(boolean) => ToyValue::Boolean(*boolean),
            Value::Number(number) => ToyValue::Number(number.as_f64().expect("fits in f64")),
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

const TWO_POW_53: f64 = 9_007_199_254_740_992.0;

impl JsonNumber for ToyNumber {
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    fn as_u64(&self) -> Option<u64> {
        (self.0.fract() == 0.0 && (0.0..TWO_POW_53).contains(&self.0)).then_some(self.0 as u64)
    }
    #[allow(clippy::cast_possible_truncation)]
    fn as_i64(&self) -> Option<i64> {
        (self.0.fract() == 0.0 && self.0.abs() < TWO_POW_53).then_some(self.0 as i64)
    }
    fn as_f64(&self) -> Option<f64> {
        Some(self.0)
    }
    fn as_str(&self) -> Cow<'_, str> {
        Cow::Owned(format!("{:?}", self.0))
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
        match self.resolved() {
            ToyValue::Object(members) => Some(members),
            _ => None,
        }
    }
    fn as_array(&self) -> Option<&'a [ToyValue]> {
        match self.resolved() {
            ToyValue::Array(items) => Some(items),
            _ => None,
        }
    }
    fn as_string(&self) -> Option<Cow<'a, str>> {
        match self.resolved() {
            ToyValue::String(string) => Some(Cow::Borrowed(string)),
            _ => None,
        }
    }
    fn as_number(&self) -> Option<ToyNumber> {
        match self.resolved() {
            ToyValue::Number(number) => Some(ToyNumber(*number)),
            _ => None,
        }
    }
    fn as_boolean(&self) -> Option<bool> {
        match self.resolved() {
            ToyValue::Boolean(boolean) => Some(*boolean),
            _ => None,
        }
    }
    fn is_null(&self) -> bool {
        matches!(self.resolved(), ToyValue::Null)
    }
    fn json_type(&self) -> JsonType {
        match self.resolved() {
            ToyValue::Null => JsonType::Null,
            ToyValue::Boolean(_) => JsonType::Boolean,
            ToyValue::Number(_) => JsonType::Number,
            ToyValue::String(_) => JsonType::String,
            ToyValue::Array(_) => JsonType::Array,
            ToyValue::Object(_) => JsonType::Object,
            ToyValue::Shared(_) => unreachable!("resolved"),
        }
    }
    fn to_value(&self) -> Cow<'a, Value> {
        Cow::Owned(match self.resolved() {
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
            ToyValue::Shared(_) => unreachable!("resolved"),
        })
    }
    // Only shared values come up again: the others opt out of cycle detection and of keeping
    // results per node.
    fn identity(&self) -> Option<NodeIdentity> {
        match self {
            ToyValue::Shared(cell) => Some(NodeIdentity::new(std::ptr::from_ref(*cell) as usize)),
            _ => None,
        }
    }
    fn push_containers(&self, containers: &mut Vec<Self>) {
        let members = self.as_object().into_iter().flatten();
        containers.extend(
            members
                .map(|(_, value)| value)
                .filter(|value| matches!(value, ToyValue::Shared(_))),
        );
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

// Without an identity, nothing stops a walk that comes back to a schema on one instance, so only
// objects would come back here.
#[test_case(&json!("a"), &[]; "string")]
#[test_case(&json!(1), &[""]; "number")]
#[test_case(&json!([["a"], "b"]), &[]; "nested strings")]
#[test_case(&json!([["a"], [1], 2]), &["/1/0", "/2"]; "nested numbers")]
fn definitions_in_a_loop_validate_values_without_identity(instance: &Value, expected: &[&str]) {
    let schema = json!({
        "$defs": {
            "text": {"type": ["string", "array", "object"], "$ref": "#/$defs/nested"},
            "nested": {
                "if": {"type": "object"},
                "then": {"$ref": "#/$defs/text"},
                "else": {"items": {"$ref": "#/$defs/text"}}
            }
        },
        "$ref": "#/$defs/text"
    });
    let validator = jsonschema::options_for::<ToyJson>()
        .build(&schema)
        .expect("valid schema");
    let instance = ToyValue::from_value(instance);
    let errors: Vec<String> = validator
        .iter_errors(&instance)
        .map(|error| error.instance_path().to_string())
        .collect();
    assert_eq!(errors, expected);
    assert_eq!(validator.is_valid(&instance), expected.is_empty());
    assert_eq!(validator.validate(&instance).is_ok(), expected.is_empty());
}

// Without kept results, each definition doubles the time
#[test_case("string", true; "accepted")]
#[test_case("null", false; "rejected")]
fn many_definitions_validate_an_object_containing_itself(member_type: &str, expected: bool) {
    static OBJECT: OnceLock<ToyValue> = OnceLock::new();
    let count = 64;
    let reference = |index: usize| json!({"$ref": format!("#/$defs/{}", index % count)});
    let mut definitions: Map<String, Value> = (0..count)
        .map(|index| {
            let properties = json!({"a": reference(index + 1), "b": reference(index + 2)});
            (index.to_string(), json!({"properties": properties}))
        })
        .collect();
    definitions["0"]["properties"]["c"] = json!({"type": member_type});
    let validator = jsonschema::options_for::<ToyJson>()
        .build(&json!({"$ref": "#/$defs/0", "$defs": definitions}))
        .expect("valid schema");
    OBJECT.get_or_init(|| {
        ToyValue::Object(vec![
            ("a".into(), ToyValue::Shared(&OBJECT)),
            ("b".into(), ToyValue::Shared(&OBJECT)),
            ("c".into(), ToyValue::String("text".into())),
        ])
    });
    let instance = ToyValue::Shared(&OBJECT);
    assert_eq!(validator.is_valid(&instance), expected);
    assert_eq!(validator.validate(&instance).is_ok(), expected);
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

fn describe(error: &ValidationError<'_>) -> [Value; 5] {
    [
        json!(error.to_string()),
        json!(error.instance_path().as_str()),
        json!(error.schema_path().as_str()),
        json!(error.evaluation_path().as_str()),
        error.instance().clone().into_owned(),
    ]
}

fn tree() -> Value {
    json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "type": "object",
        "properties": {
            "name": {"type": "string"},
            "children": {"type": "array", "items": {"$ref": "#"}}
        },
        "required": ["name"]
    })
}

// Every item reaches `c` four times, and one walk of `c` is long enough to keep its result.
fn shared_definitions() -> Value {
    let repeated = |target: &str, times: usize| {
        let reference = json!({"$ref": format!("#/$defs/{target}")});
        json!({"allOf": vec![reference; times]})
    };
    json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "items": {"$ref": "#/$defs/a"},
        "$defs": {
            "a": repeated("b", 2),
            "b": repeated("c", 2),
            "c": repeated("d", 16),
            "d": repeated("leaf", 2),
            "leaf": {"minLength": 2, "required": ["name"]}
        }
    })
}

fn unevaluated_properties() -> Value {
    json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "$ref": "#/$defs/named",
        "properties": {"child": {"$ref": "#"}},
        "unevaluatedProperties": false,
        "$defs": {"named": {"properties": {"name": {"type": "string"}}}}
    })
}

fn unevaluated_items() -> Value {
    json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "$ref": "#/$defs/named",
        "unevaluatedItems": {"type": "array", "$ref": "#"},
        "$defs": {"named": {"prefixItems": [{"type": "string"}]}}
    })
}

#[test_case(&tree(), &json!({"name": "a", "children": [{"name": "b", "children": [{"name": "c"}]}]}), &[]; "recursive reference, accepted")]
#[test_case(&tree(), &json!({"name": "a", "children": [{"children": [{"name": null}]}]}), &["/children/0", "/children/0/children/0/name"]; "recursive reference, rejected")]
#[test_case(&shared_definitions(), &json!(["ab", {"name": true}]), &[]; "shared definitions, accepted")]
#[test_case(&shared_definitions(), &json!(["ab", "a"]), &["/1"; 128]; "shared definitions, rejected string")]
#[test_case(&shared_definitions(), &json!([{"name": true}, {}]), &["/1"; 128]; "shared definitions, rejected object")]
#[test_case(&unevaluated_properties(), &json!({"name": "a", "child": {"name": "b"}}), &[]; "unevaluated properties, accepted")]
#[test_case(&unevaluated_properties(), &json!({"name": "a", "child": {"other": "b"}}), &["/child"]; "unevaluated properties, rejected")]
#[test_case(&unevaluated_items(), &json!(["a", ["b", ["c"]]]), &[]; "unevaluated items, accepted")]
#[test_case(&unevaluated_items(), &json!(["a", ["b", "c"]]), &[""]; "unevaluated items, rejected")]
#[test_case(&json!({"multipleOf": 0.1, "minimum": 0.5}), &json!(1.1), &[]; "fraction, accepted")]
#[test_case(&json!({"multipleOf": 0.1, "maximum": 1}), &json!(1.15), &["", ""]; "fraction, rejected")]
// The float nearest to 1e23 is another integer.
#[cfg_attr(not(feature = "arbitrary-precision"), test_case(&json!({"multipleOf": 5}), &json!(1e23), &[""]; "float with an exponent, rejected"))]
fn nodes_without_identity_validate_like_serde_json(
    schema: &Value,
    instance: &Value,
    rejected: &[&str],
) {
    let expected = jsonschema::validator_for(schema).expect("valid schema");
    let actual = jsonschema::options_for::<ToyJson>()
        .build(schema)
        .expect("valid schema");
    let toy = ToyValue::from_value(instance);

    let errors: Vec<_> = actual.iter_errors(&toy).collect();
    let paths: Vec<_> = errors
        .iter()
        .map(|error| error.instance_path().as_str())
        .collect();
    assert_eq!(paths, rejected);
    assert_eq!(
        errors.iter().map(describe).collect::<Vec<_>>(),
        expected
            .iter_errors(instance)
            .map(|error| describe(&error))
            .collect::<Vec<_>>()
    );
    assert_eq!(actual.is_valid(&toy), rejected.is_empty());
    assert_eq!(
        actual.validate(&toy).map_err(|error| describe(&error)),
        expected
            .validate(instance)
            .map_err(|error| describe(&error))
    );
    assert_eq!(
        json!(actual.evaluate(&toy).hierarchical()),
        json!(expected.evaluate(instance).hierarchical())
    );
}
