#[cfg(not(target_arch = "wasm32"))]
mod bench {
    use codspeed_criterion_compat::{criterion_group, BenchmarkId, Criterion};
    use serde_json::{json, Value};
    use std::hint::black_box;

    fn enum_member(version: u64) -> Value {
        json!({"id": {"kind": "user", "path": ["a", "b", version]}, "tags": [1, 2, 3], "version": version})
    }

    fn unique_items_member(index: u64) -> Value {
        json!({"a": [1, 2, {"b": 3}], "z": index})
    }

    // Integers in the schema are written as floats in the instance: values compare equal by number.
    fn const_case() -> (Value, Value, Value) {
        (
            json!({"const": {"items": [1, {"tags": ["a", "b"], "value": 2}], "meta": {"x": [true, null]}, "name": "n"}}),
            json!({"items": [1.0, {"tags": ["a", "b"], "value": 2.0}], "meta": {"x": [true, null]}, "name": "n"}),
            json!({"items": [1, {"tags": ["a", "b"], "value": 2}], "meta": {"x": [true, null]}, "name": "m"}),
        )
    }

    fn enum_case() -> (Value, Value, Value) {
        (
            json!({"enum": (0..4).map(enum_member).collect::<Vec<_>>()}),
            enum_member(3),
            enum_member(4),
        )
    }

    // Twelve objects, so items are compared pairwise.
    fn unique_items_case() -> (Value, Value, Value) {
        let valid: Vec<Value> = (0..12).map(unique_items_member).collect();
        let mut invalid: Vec<Value> = (0..11).map(unique_items_member).collect();
        invalid.push(json!({"a": [1.0, 2, {"b": 3}], "z": 0}));
        (
            json!({"uniqueItems": true}),
            Value::Array(valid),
            Value::Array(invalid),
        )
    }

    fn bench_is_valid(c: &mut Criterion, name: &str, schema: &Value, instance: &Value) {
        let validator = jsonschema::validator_for(schema).expect("Valid schema");
        c.bench_with_input(
            BenchmarkId::new("is_valid", name),
            instance,
            |b, instance| {
                b.iter(|| black_box(validator.is_valid(instance)));
            },
        );
    }

    fn run_benchmarks(c: &mut Criterion) {
        for (name, (schema, valid, invalid)) in [
            ("const_nested", const_case()),
            ("enum_nested", enum_case()),
            ("unique_items_nested", unique_items_case()),
        ] {
            bench_is_valid(c, &format!("{name}/valid"), &schema, &valid);
            bench_is_valid(c, &format!("{name}/invalid"), &schema, &invalid);
        }
    }

    criterion_group!(benches, run_benchmarks);
}

#[cfg(not(target_arch = "wasm32"))]
codspeed_criterion_compat::criterion_main!(bench::benches);

#[cfg(target_arch = "wasm32")]
fn main() {}
