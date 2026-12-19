#[jsonschema::validator(openapi = r#"{"openapi":"3.1.0","components":{"schemas":{"Name":{"type":"string"}}}}"#)]
struct Validator;

fn main() {}
