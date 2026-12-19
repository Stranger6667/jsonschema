#[jsonschema::validator(
    openapi = r#"{"openapi":"3.1.0","info":{"title":"Users","version":"1"},"components":{"schemas":{"Name":{"type":"string"}}}}"#,
    pointer = "/info"
)]
struct Validator;

fn main() {}
