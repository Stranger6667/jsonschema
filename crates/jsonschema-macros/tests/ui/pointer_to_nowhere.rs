#[jsonschema::validator(schema = r#"{"$defs":{"Name":{"type":"string"}}}"#, pointer = "/$defs/Missing")]
struct Validator;

fn main() {}
