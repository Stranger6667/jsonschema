use crate::{
    compiler,
    error::ValidationError,
    evaluation::ChildList,
    keywords::CompilationResult,
    node::SchemaNode,
    paths::{LazyLocation, RefTracker},
    validator::{EvaluationResult, Validate, ValidationContext},
    Json, Node, Object,
};
use serde_json::{Map, Value};
use std::{convert::Infallible, ops::ControlFlow};

pub(crate) struct PropertyNamesValidator<F: Json> {
    node: SchemaNode<F>,
}

impl<F: Json> PropertyNamesValidator<F> {
    #[inline]
    pub(crate) fn compile<'a>(
        ctx: &compiler::Context<F>,
        schema: &'a Value,
    ) -> CompilationResult<'a, F> {
        let ctx = ctx.new_at_location("propertyNames");
        Ok(Box::new(PropertyNamesValidator {
            node: compiler::compile(&ctx, ctx.as_resource_ref(schema))?,
        }))
    }
}

impl<F: Json> Validate<F> for PropertyNamesValidator<F> {
    fn is_valid(&self, instance: &F::Node<'_>, ctx: &mut ValidationContext) -> bool {
        if let Some(object) = instance.as_object() {
            let mut buffer = F::StringBuffer::default();
            return object
                .try_for_each_name_node(&mut buffer, |node| {
                    if self.node.is_valid_child(&node, ctx) {
                        ControlFlow::Continue(())
                    } else {
                        ControlFlow::Break(())
                    }
                })
                .is_continue();
        }
        true
    }

    fn validate<'i>(
        &self,
        instance: &F::Node<'i>,
        location: &LazyLocation,
        tracker: Option<&RefTracker>,
        ctx: &mut ValidationContext,
    ) -> Result<(), ValidationError<'i>> {
        if let Some(object) = instance.as_object() {
            let mut buffer = F::StringBuffer::default();
            let flow = object.try_for_each_name_node(&mut buffer, |node| {
                match self.node.validate(&node, location, tracker, ctx) {
                    Ok(()) => ControlFlow::Continue(()),
                    Err(error) => ControlFlow::Break(error.to_owned()),
                }
            });
            if let ControlFlow::Break(error) = flow {
                return Err(ValidationError::property_names(
                    location.into(),
                    instance.lazy_value(),
                    error,
                ));
            }
        }
        Ok(())
    }

    fn collect_errors<'i>(
        &self,
        instance: &F::Node<'i>,
        location: &LazyLocation,
        tracker: Option<&RefTracker>,
        ctx: &mut ValidationContext,
        errors: &mut Vec<ValidationError<'i>>,
    ) {
        let Some(object) = instance.as_object() else {
            return;
        };
        let mut buffer = F::StringBuffer::default();
        let ControlFlow::Continue(()) =
            object.try_for_each_name_node::<Infallible>(&mut buffer, |node| {
                let mut collected = Vec::new();
                self.node
                    .collect_errors(&node, location, tracker, ctx, &mut collected);
                for error in collected {
                    errors.push(ValidationError::property_names(
                        location.into(),
                        instance.lazy_value(),
                        error.to_owned(),
                    ));
                }
                ControlFlow::Continue(())
            });
    }

    fn evaluate(
        &self,
        instance: &F::Node<'_>,
        location: &LazyLocation,
        tracker: Option<&RefTracker>,
        ctx: &mut ValidationContext,
    ) -> EvaluationResult {
        if let Some(object) = instance.as_object() {
            let mut children = ChildList::default();
            let mut buffer = F::StringBuffer::default();
            let ControlFlow::Continue(()) =
                object.try_for_each_name_node::<Infallible>(&mut buffer, |node| {
                    let child = self.node.evaluate_instance(&node, location, tracker, ctx);
                    children.push(ctx.arena(), child);
                    ControlFlow::Continue(())
                });
            EvaluationResult::from_children(children)
        } else {
            EvaluationResult::valid_empty()
        }
    }
}

#[inline]
pub(crate) fn compile<'a, F: Json>(
    ctx: &compiler::Context<F>,
    _: &'a Map<String, Value>,
    schema: &'a Value,
) -> Option<CompilationResult<'a, F>> {
    Some(PropertyNamesValidator::compile(ctx, schema))
}

#[cfg(test)]
mod tests {
    use crate::{error::ValidationErrorKind, tests_util, ValidationError};
    use serde_json::{json, Value};
    use test_case::test_case;

    // The `propertyNames` error and the error it wraps, outermost first.
    fn absolute_locations(error: &ValidationError<'_>) -> Vec<Option<String>> {
        let mut locations = vec![error.absolute_keyword_location().map(ToString::to_string)];
        if let ValidationErrorKind::PropertyNames { error } = error.kind() {
            locations.extend(absolute_locations(error));
        }
        locations
    }

    // A name's error is located at the keyword that rejected it, in that keyword's resource.
    #[test_case(
        &json!({"$id": "http://example.com/root", "$defs": {"other": {"$id": "http://example.com/other", "maxLength": 0}}, "propertyNames": {"$ref": "http://example.com/other"}}),
        "http://example.com/other#/maxLength" ; "ref into another resource"
    )]
    fn absolute_keyword_location(schema: &Value, expected: &str) {
        let validator = crate::validator_for(schema).expect("valid schema");
        let instance = json!({"a": 1});
        let expected = vec![Some(expected.to_string()), Some(expected.to_string())];
        let error = validator.validate(&instance).expect_err("invalid");
        assert_eq!(absolute_locations(&error), expected);
        let locations: Vec<_> = validator
            .iter_errors(&instance)
            .map(|error| absolute_locations(&error))
            .collect();
        assert_eq!(locations, [expected]);
    }

    // A name's error is reported along the path that reached it, `$ref`s included.
    #[test_case(
        &json!({"$defs": {"s": {"pattern": "^a"}}, "propertyNames": {"$ref": "#/$defs/s"}}),
        "/propertyNames/$ref/pattern" ; "ref below propertyNames"
    )]
    #[test_case(
        &json!({"propertyNames": {"pattern": "^a"}}),
        "/propertyNames/pattern" ; "no ref"
    )]
    fn evaluation_path(schema: &Value, expected: &str) {
        let validator = crate::validator_for(schema).expect("valid schema");
        let instance = json!({"bx": 1});
        let error = validator.validate(&instance).expect_err("invalid");
        assert_eq!(error.evaluation_path().as_str(), expected);
        let paths: Vec<_> = validator
            .iter_errors(&instance)
            .map(|error| error.evaluation_path().as_str().to_string())
            .collect();
        assert_eq!(paths, [expected]);
    }

    #[test]
    fn false_rejects_each_name() {
        tests_util::assert_error_locations(
            &json!({"propertyNames": false}),
            &json!({"a": 1, "b": 2}),
            &[
                ("False schema does not allow \"a\"", "", "/propertyNames"),
                ("False schema does not allow \"b\"", "", "/propertyNames"),
            ],
        );
    }
}
