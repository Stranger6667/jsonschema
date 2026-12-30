use crate::{
    compiler,
    error::ValidationError,
    keywords::{CompilationResult, CompiledKeyword, KeywordResult},
    node::SchemaNode,
    paths::{LazyLocation, Location, RefTracker},
    validator::{Validate, ValidationContext},
    Json, Node, SerdeJson,
};
use serde_json::{Map, Value};
use std::sync::Arc;

/// A copy of the outermost `not` schema, which every `not` written in it reports from.
#[derive(Clone)]
pub(crate) struct NegatedSchema {
    outermost: Arc<Value>,
    /// Length of the location of `outermost`.
    start: usize,
}

impl NegatedSchema {
    pub(crate) fn new(schema: &Value, location: &Location) -> Self {
        NegatedSchema {
            outermost: Arc::new(schema.clone()),
            start: location.as_str().len(),
        }
    }

    /// The schema at `location`, which is `outermost` or below it.
    fn at(&self, location: &Location) -> Arc<Value> {
        let pointer = &location.as_str()[self.start..];
        if pointer.is_empty() {
            return Arc::clone(&self.outermost);
        }
        let schema = self.outermost.pointer(pointer);
        Arc::new(schema.expect("a location inside the schema").clone())
    }
}

pub(crate) struct NotValidator<F: Json> {
    // needed only for error representation
    negated: NegatedSchema,
    node: SchemaNode<F>,
}

impl NotValidator<SerdeJson> {
    #[inline]
    pub(crate) fn compile<'a, F: Json>(
        ctx: &compiler::Context<F>,
        schema: &'a Value,
    ) -> CompilationResult<'a, F> {
        let ctx = ctx.new_at_location("not");
        let negated = ctx.negated_schema(schema);
        let ctx = ctx.inside_negated(negated.clone());
        let node = compiler::compile(&ctx, ctx.as_resource_ref(schema))?;
        Ok(Box::new(NotValidator { negated, node }))
    }
}

impl<F: Json> Validate<F> for NotValidator<F> {
    fn is_valid(&self, instance: &F::Node<'_>, ctx: &mut ValidationContext) -> bool {
        !self.node.is_valid_child(instance, ctx)
    }

    fn validate<'i>(
        &self,
        instance: &F::Node<'i>,
        location: &LazyLocation,
        tracker: Option<&RefTracker>,
        ctx: &mut ValidationContext,
    ) -> Result<(), ValidationError<'i>> {
        if self.is_valid(instance, ctx) {
            Ok(())
        } else {
            Err(ValidationError::not(
                self.node.location().clone(),
                crate::paths::capture_evaluation_path(tracker, self.node.location()),
                location.into(),
                instance.lazy_value(),
                self.negated.at(self.node.location()),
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
    NotValidator::compile(ctx, schema).map(CompiledKeyword::Check)
}

#[cfg(test)]
mod tests {
    use crate::{error::ValidationErrorKind, tests_util};
    use serde_json::{json, Value};
    use test_case::test_case;

    #[test]
    fn location() {
        tests_util::assert_schema_location(
            &json!({"not": {"type": "string"}}),
            &json!("foo"),
            "/not",
        );
    }

    // `$ref` reaches a `not` written in another one, compiled with it.
    #[test_case(&json!({"properties": {"a/~b": {"not": {"type": "string"}}}}), "#/$defs/Outer/not/properties/a~1~0b"; "in a property with an escaped name")]
    #[test_case(&json!({"allOf": [{}, {"not": {"type": "string"}}]}), "#/$defs/Outer/not/allOf/1"; "in an array")]
    fn nested_not_reports_its_own_schema(negated: &Value, reference: &str) {
        let mut negated = negated.clone();
        negated["required"] = json!(["b"]);
        let schema = json!({
            "$defs": {"Outer": {"not": negated}},
            "allOf": [{"$ref": "#/$defs/Outer"}],
            "properties": {"a": {"$ref": reference}}
        });
        let validator = crate::validator_for(&schema).expect("the schema compiles");
        let instance = json!({"a": "text"});
        let error = validator.validate(&instance).expect_err("`a` is a string");
        let ValidationErrorKind::Not { schema } = error.kind() else {
            panic!("unexpected error: {error}");
        };
        assert_eq!(**schema, json!({"type": "string"}));
    }

    #[test]
    fn malformed() {
        tests_util::assert_compile_error(
            &json!({"not": 5}),
            "5 is not of types \"boolean\", \"object\"",
            "/not",
        );
    }
}
