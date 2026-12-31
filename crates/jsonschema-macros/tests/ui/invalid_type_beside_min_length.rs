#[jsonschema::validator(schema = r#"{"type":42,"minLength":1}"#)]
struct Validator;

fn main() {}
