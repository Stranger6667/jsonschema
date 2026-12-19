#[jsonschema::validator(schema = r#"{"required":["name"]}"#, pointer = "/required")]
struct Validator;

fn main() {}
