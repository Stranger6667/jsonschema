#[jsonschema::validator(schema = r#"{"type":"string","maxLength":-1}"#)]
struct Validator;

#[jsonschema::validator(schema = r#"{"maxLength": 1.00000000000000000000001}"#)]
struct RoundedToInteger;

fn main() {}
