#[jsonschema::validator(
    schema = r#"{"$ref": "json-schema:///shared"}"#,
    resources = {
        "json-schema:///a" => { schema = r#"{"$id": "json-schema:///shared", "type": "string"}"# },
        "json-schema:///b" => { schema = r#"{"$id": "json-schema:///shared", "type": "integer"}"# },
    }
)]
struct Validator;

fn main() {}
