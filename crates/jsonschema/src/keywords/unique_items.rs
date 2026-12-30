use crate::{
    compiler,
    error::ValidationError,
    keywords::{
        helpers::{keyword_type_error, AcceptingKeyword},
        BuiltinKeyword, CompilationResult, CompiledKeyword, KeywordResult,
    },
    paths::{KeywordLocation, LazyLocation, RefTracker},
    types::JsonType,
    validator::{Validate, ValidationContext},
    Array, Json, Node,
};
use serde_json::{Map, Value};

fn has_unique_items<F: Json>(instance: &F::Node<'_>) -> bool {
    let Some(array) = instance.as_array() else {
        return true;
    };
    array.is_unique()
}

pub(crate) struct UniqueItemsValidator {
    location: KeywordLocation,
}

impl UniqueItemsValidator {
    #[inline]
    pub(crate) fn compile<'a, F: Json>(location: KeywordLocation) -> CompilationResult<'a, F> {
        Ok(Box::new(UniqueItemsValidator { location }))
    }
}

impl<F: Json> Validate<F> for UniqueItemsValidator {
    fn is_valid(&self, instance: &F::Node<'_>, _ctx: &mut ValidationContext) -> bool {
        has_unique_items::<F>(instance)
    }

    fn validate<'i>(
        &self,
        instance: &F::Node<'i>,
        location: &LazyLocation,
        tracker: Option<&RefTracker>,
        _ctx: &mut ValidationContext,
    ) -> Result<(), ValidationError<'i>> {
        if has_unique_items::<F>(instance) {
            Ok(())
        } else {
            Err(ValidationError::unique_items(
                self.location.clone(),
                crate::paths::capture_evaluation_path(tracker, &self.location),
                location.into(),
                instance.lazy_value(),
            ))
        }
    }
}

#[inline]
pub(crate) fn compile<'a, F: Json>(
    ctx: &compiler::Context<F>,
    _: &'a Map<String, Value>,
    schema: &'a Value,
) -> KeywordResult<'a, F> {
    match schema {
        Value::Bool(true) => {
            UniqueItemsValidator::compile(ctx.keyword_location(BuiltinKeyword::UniqueItems))
                .map(CompiledKeyword::Check)
        }
        Value::Bool(false) => Ok(CompiledKeyword::EvaluateOnly(AcceptingKeyword::Disabled)),
        _ => Err(keyword_type_error(
            ctx,
            "uniqueItems",
            schema,
            JsonType::Boolean,
        )),
    }
}

#[cfg(test)]
mod tests {
    use crate::tests_util;
    use serde_json::json;
    #[cfg(not(target_arch = "wasm32"))]
    use serde_json::{Map, Value};
    #[cfg(not(target_arch = "wasm32"))]
    use test_case::test_case;

    /// Nesting of the compared items: one stack frame per level would not fit `SMALL_STACK_SIZE`.
    #[cfg(not(target_arch = "wasm32"))]
    const DEPTH: usize = 100_000;
    #[cfg(not(target_arch = "wasm32"))]
    const SMALL_STACK_SIZE: usize = 256 * 1024;

    #[cfg(not(target_arch = "wasm32"))]
    #[derive(Clone, Copy)]
    enum Container {
        Array,
        Object,
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn nested(container: Container, leaf: Value) -> Value {
        let mut value = leaf;
        for _ in 0..DEPTH {
            value = match container {
                Container::Array => Value::Array(vec![value]),
                Container::Object => Value::Object(Map::from_iter([("key".to_string(), value)])),
            };
        }
        value
    }

    // Dropping a deeply nested `Value` recurses once per level.
    #[cfg(not(target_arch = "wasm32"))]
    fn drop_without_recursion(value: Value) {
        let mut pending = vec![value];
        while let Some(value) = pending.pop() {
            match value {
                Value::Array(items) => pending.extend(items),
                Value::Object(members) => {
                    pending.extend(members.into_iter().map(|(_, value)| value));
                }
                _ => {}
            }
        }
    }

    #[test]
    fn location() {
        tests_util::assert_schema_location(
            &json!({"uniqueItems": true}),
            &json!([1, 1]),
            "/uniqueItems",
        );
    }

    // `others` scalars beside the two nested items select how the items are compared.
    #[cfg(not(target_arch = "wasm32"))]
    #[test_case(Container::Array, 0, json!(1), json!(1.0), false; "two equal arrays")]
    #[test_case(Container::Array, 0, json!(1), json!(2), true; "two different arrays")]
    #[test_case(Container::Object, 0, json!(1), json!(1.0), false; "two equal objects")]
    #[test_case(Container::Object, 0, json!(1), json!(2), true; "two different objects")]
    #[test_case(Container::Array, 1, json!(1), json!(1), false; "three items with equal arrays")]
    #[test_case(Container::Object, 1, json!(1), json!(2), true; "three items with different objects")]
    #[test_case(Container::Array, 6, json!(1), json!(1), false; "eight items with equal arrays")]
    #[test_case(Container::Array, 6, json!(1), json!(2), true; "eight items with different arrays")]
    #[test_case(Container::Object, 6, json!(1), json!(1), false; "eight items with equal objects")]
    #[test_case(Container::Object, 6, json!(1), json!(2), true; "eight items with different objects")]
    #[test_case(Container::Array, 20, json!(1), json!(1.0), false; "many items with equal arrays")]
    #[test_case(Container::Array, 20, json!(1), json!(2), true; "many items with different arrays")]
    #[test_case(Container::Object, 20, json!(1), json!(1.0), false; "many items with equal objects")]
    #[test_case(Container::Object, 20, json!(1), json!(2), true; "many items with different objects")]
    #[test_case(Container::Array, 0, json!([1, "a", null, true, [2, {"b": [3]}], {"c": {"d": 4}}]), json!([1.0, "a", null, true, [2, {"b": [3.0]}], {"c": {"d": 4}}]), false; "equal mixed members")]
    #[test_case(Container::Object, 20, json!({"a": [1, "a", null, true, [2]], "b": {"c": 0}}), json!({"a": [1.0, "a", null, true, [2]], "b": {"c": -0.0}}), false; "many items with equal mixed members")]
    #[test_case(Container::Array, 0, json!([1, [2, 3]]), json!([1, [2, 3, 4]]), true; "arrays of different lengths")]
    #[test_case(Container::Array, 0, json!([1, [2, 3]]), json!([1, [2, 4]]), true; "different item in a nested array")]
    #[test_case(Container::Array, 0, json!([1, {"a": 2}]), json!([1, {"a": 2, "b": 3}]), true; "objects of different sizes")]
    #[test_case(Container::Object, 0, json!({"a": 1, "b": {"c": 2}}), json!({"a": 1, "d": {"c": 2}}), true; "different property names")]
    #[test_case(Container::Object, 0, json!({"a": {"b": 1}}), json!({"a": {"b": "1"}}), true; "different member types")]
    #[test_case(Container::Array, 0, json!([[1]]), json!([{"a": 1}]), true; "array against object")]
    #[test_case(Container::Array, 20, json!([[1], {"a": [true]}]), json!([[1], {"a": [false]}]), true; "many items with a different nested member")]
    fn deeply_nested_items(
        container: Container,
        others: u64,
        first_leaf: Value,
        second_leaf: Value,
        expected: bool,
    ) {
        let mut items: Vec<Value> = (0..others).map(|other| json!(other)).collect();
        items.push(nested(container, first_leaf));
        items.push(nested(container, second_leaf));
        let instance = Value::Array(items);
        let validator = crate::validator_for(&json!({"uniqueItems": true})).expect("Valid schema");
        let is_valid = std::thread::scope(|scope| {
            std::thread::Builder::new()
                .stack_size(SMALL_STACK_SIZE)
                .spawn_scoped(scope, || {
                    (
                        validator.is_valid(&instance),
                        validator.validate(&instance).is_ok(),
                    )
                })
                .expect("the thread starts")
                .join()
                .expect("the thread finishes")
        });
        drop_without_recursion(instance);
        assert_eq!(is_valid, (expected, expected));
    }
}
