#[jsonschema::validator(schema = r##"{"if":{"$ref":"#/$defs/missing"}}"##)]
struct UnresolvableRefInIfWithoutBranchesValidator;

fn main() {}
