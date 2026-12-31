#![allow(clippy::float_cmp, clippy::cast_sign_loss)]

use crate::LazyInstance;
use std::borrow::Cow;

use serde_json::{json, Map, Value};

use crate::{
    compiler::{self, DeferredAbsoluteLocation},
    evaluation::{
        format_keyword_location, Annotations, ChildList, ErrorDescription, EvaluationNode,
        InstancePosition,
    },
    keywords::{if_::evaluate_condition, BoxedValidator, CompiledKeyword},
    node::SchemaNode,
    paths::{KeywordLocation, LazyLocation, Location, RefTracker},
    types::JsonType,
    validator::{EvaluationResult, Validate, ValidationContext},
    Json, Node, ValidationError,
};
use jsonschema_graph::keyword_value::{self, InvalidKeywordValue};
use referencing::Uri;
use std::sync::{Arc, OnceLock};

/// The compilation error for a `keyword` that does not take its value.
pub(crate) fn invalid_value<'a, F: Json>(
    ctx: &compiler::Context<F>,
    keyword: &str,
    error: InvalidKeywordValue<'a>,
) -> ValidationError<'a> {
    invalid_value_at(ctx.location().join(keyword), error)
}

/// The compilation error for a value that the keyword at `location` does not take.
pub(crate) fn invalid_value_at(
    location: Location,
    error: InvalidKeywordValue<'_>,
) -> ValidationError<'_> {
    let instance = |value| LazyInstance::Ready(Cow::Borrowed(value));
    let schema_path = location.clone();
    match error {
        InvalidKeywordValue::Type { value, expected } => {
            let mut types = expected.iter();
            if let (Some(ty), None) = (types.next(), types.next()) {
                ValidationError::single_type_error(
                    schema_path,
                    location,
                    Location::new(),
                    instance(value),
                    ty,
                )
            } else {
                ValidationError::multiple_type_error(
                    schema_path,
                    location,
                    Location::new(),
                    instance(value),
                    expected,
                )
            }
        }
        InvalidKeywordValue::UnknownTypeName(value) => ValidationError::compile_error(
            schema_path,
            location,
            Location::new(),
            instance(value),
            "Unexpected type",
        ),
        InvalidKeywordValue::UnknownListedTypeName(value) => ValidationError::enumeration(
            schema_path,
            location,
            Location::new(),
            instance(value),
            &Arc::new(json!([
                "array", "boolean", "integer", "null", "number", "object", "string"
            ])),
        ),
        InvalidKeywordValue::EmptyArray(value) => {
            ValidationError::min_items(schema_path, location, Location::new(), instance(value), 1)
        }
        InvalidKeywordValue::BelowZero(value) => ValidationError::minimum(
            schema_path,
            location,
            Location::new(),
            instance(value),
            0.into(),
        ),
        InvalidKeywordValue::ZeroOrBelow(value) => ValidationError::exclusive_minimum(
            schema_path,
            location,
            Location::new(),
            instance(value),
            0.into(),
        ),
    }
}

/// The value of `keyword` in `parent` as a bound on a size.
#[inline]
pub(crate) fn size_beside<'a, F: Json>(
    parent: &'a Map<String, Value>,
    ctx: &compiler::Context<F>,
    keyword: &str,
) -> Result<Option<u64>, ValidationError<'a>> {
    ctx.built_in_keyword(parent, keyword)
        .map(|value| keyword_value::size(ctx.draft(), value))
        .transpose()
        .map_err(|error| invalid_value(ctx, keyword, error))
}

/// A keyword that accepts every instance, so only `evaluate` runs it.
pub(crate) enum AcceptingKeyword<F: Json> {
    /// Applies a subschema that accepts every value.
    Subschema(BoxedValidator<F>),
    /// An `if` without `then` and `else`.
    Condition(SchemaNode<F>),
    /// Describes instances of the type.
    Annotation(JsonType, Annotations),
    /// Its value turns it off.
    Disabled,
}

impl<F: Json> AcceptingKeyword<F> {
    pub(crate) fn evaluate(
        &self,
        instance: &F::Node<'_>,
        location: &LazyLocation,
        instance_location: InstancePosition,
        tracker: Option<&RefTracker>,
        ctx: &mut ValidationContext,
    ) -> EvaluationResult {
        let (annotations, children) = match self {
            AcceptingKeyword::Subschema(validator) => {
                return validator.evaluate_with_location(
                    instance,
                    location,
                    instance_location,
                    tracker,
                    ctx,
                )
            }
            AcceptingKeyword::Condition(condition) => (
                None,
                evaluate_condition(
                    condition,
                    instance,
                    location,
                    instance_location,
                    tracker,
                    ctx,
                )
                .unwrap_or_default(),
            ),
            AcceptingKeyword::Annotation(described, annotation) => (
                (instance.json_type() == *described).then(|| annotation.clone()),
                ChildList::default(),
            ),
            AcceptingKeyword::Disabled => (None, ChildList::default()),
        };
        EvaluationResult::Valid {
            annotations,
            children,
        }
    }
}

/// A keyword that only describes instances of the type `described` by its `value`.
pub(crate) fn annotate<F: Json>(described: JsonType, value: &Value) -> CompiledKeyword<F> {
    CompiledKeyword::EvaluateOnly(AcceptingKeyword::Annotation(
        described,
        Annotations::new(value.clone()),
    ))
}

/// Evaluates a keyword that checks `instance` and describes it by `annotation`.
pub(crate) fn evaluate_annotated<F: Json>(
    validator: &impl Validate<F>,
    instance: &F::Node<'_>,
    ctx: &mut ValidationContext,
    annotation: &Annotations,
) -> EvaluationResult {
    let mut collected = Vec::new();
    // The description depends on the error kind and the instance alone; see `Validate::evaluate`.
    validator.collect_errors(instance, &LazyLocation::new(), None, ctx, &mut collected);
    let errors: Vec<_> = collected
        .iter()
        .map(ErrorDescription::from_validation_error)
        .collect();
    let mut result = if errors.is_empty() {
        EvaluationResult::valid_empty()
    } else {
        EvaluationResult::invalid_empty(errors)
    };
    result.annotate(annotation.clone());
    result
}

/// A schema position with the locations its output reports, rendered on first use.
pub(crate) struct SchemaSite {
    pub(crate) location: KeywordLocation,
    base: Option<DeferredAbsoluteLocation>,
    absolute_location: OnceLock<Option<Arc<Uri<String>>>>,
    schema_location: OnceLock<Arc<str>>,
}

impl SchemaSite {
    pub(crate) fn new<F: Json>(
        ctx: &compiler::Context<F>,
        location: impl Into<KeywordLocation>,
    ) -> Self {
        SchemaSite {
            location: location.into(),
            base: ctx.deferred_absolute_location(),
            absolute_location: OnceLock::new(),
            schema_location: OnceLock::new(),
        }
    }

    /// The resource that the position is in.
    pub(crate) fn base(&self) -> Option<&DeferredAbsoluteLocation> {
        self.base.as_ref()
    }

    pub(crate) fn absolute_location(&self) -> Option<&Arc<Uri<String>>> {
        self.absolute_location
            .get_or_init(|| self.base.as_ref().map(|base| base.resolve(&self.location)))
            .as_ref()
    }

    pub(crate) fn schema_location(&self) -> Arc<str> {
        Arc::clone(
            self.schema_location
                .get_or_init(|| format_keyword_location(&self.location, self.absolute_location())),
        )
    }
}

/// A leaf keyword's output unit: valid and empty, or failing with `error`.
pub(crate) fn unit(
    site: &SchemaSite,
    error: Option<ErrorDescription>,
    instance_location: InstancePosition,
    tracker: Option<&RefTracker>,
    ctx: &mut ValidationContext,
) -> EvaluationNode {
    unit_over(
        site,
        error.into_iter().collect(),
        None,
        ChildList::default(),
        instance_location,
        tracker,
        ctx,
    )
}

/// A `false` subschema failing at the instance at `path`, as a unit at `site`.
pub(crate) fn false_schema_unit<F: Json>(
    ctx: &mut ValidationContext,
    site: &SchemaSite,
    value: &F::Node<'_>,
    path: &LazyLocation,
    tracker: Option<&RefTracker>,
) -> EvaluationNode {
    let error = ErrorDescription::from_validation_error(&ValidationError::false_schema(
        site.location.clone(),
        crate::paths::capture_evaluation_path(tracker, &site.location),
        path.into(),
        value.lazy_value(),
    ));
    let position = ctx.instance_position(path);
    unit_over(
        site,
        vec![error],
        None,
        ChildList::default(),
        position,
        tracker,
        ctx,
    )
}

/// A keyword's output unit over `children`, failing with `errors` or with a failing child.
pub(crate) fn unit_over(
    site: &SchemaSite,
    errors: Vec<ErrorDescription>,
    annotations: Option<Annotations>,
    children: ChildList,
    instance_location: InstancePosition,
    tracker: Option<&RefTracker>,
    ctx: &mut ValidationContext,
) -> EvaluationNode {
    let evaluation_path = crate::paths::evaluation_path(tracker, &site.location, ctx);
    if errors.is_empty() && children.all_valid() {
        EvaluationNode::valid(
            evaluation_path,
            site.absolute_location().cloned(),
            site.schema_location(),
            instance_location,
            annotations,
            children,
        )
    } else {
        EvaluationNode::invalid(
            evaluation_path,
            site.absolute_location().cloned(),
            site.schema_location(),
            instance_location,
            annotations,
            errors,
            children,
        )
    }
}

#[cfg(test)]
mod tests {
    use crate::{tests_util, Draft};
    use serde_json::{json, Value};
    use test_case::test_case;

    #[test_case(&json!({"maxItems": -1}), "-1 is less than the minimum of 0", "/maxItems"; "max items negative")]
    #[test_case(&json!({"maxItems": "a"}), "\"a\" is not of type \"integer\"", "/maxItems"; "max items not integer")]
    #[test_case(&json!({"minItems": -1}), "-1 is less than the minimum of 0", "/minItems"; "min items negative")]
    #[test_case(&json!({"maxLength": -1}), "-1 is less than the minimum of 0", "/maxLength"; "max length negative")]
    #[test_case(&json!({"minLength": "a"}), "\"a\" is not of type \"integer\"", "/minLength"; "min length not integer")]
    #[test_case(&json!({"maxProperties": -1}), "-1 is less than the minimum of 0", "/maxProperties"; "max properties negative")]
    #[test_case(&json!({"minProperties": 1.5}), "1.5 is not of type \"integer\"", "/minProperties"; "min properties fractional")]
    #[test_case(&json!({"contains": {}, "minContains": -1}), "-1 is less than the minimum of 0", "/minContains"; "min contains negative")]
    #[test_case(&json!({"contains": {}, "maxContains": "a"}), "\"a\" is not of type \"integer\"", "/maxContains"; "max contains not integer")]
    fn malformed_size_limit(schema: &Value, message: &str, location: &str) {
        tests_util::assert_compile_error(schema, message, location);
    }

    #[test_case(Draft::Draft4, "2.0", Err("2.0 is not of type \"integer\""); "zero fraction in draft 4")]
    #[test_case(Draft::Draft4, "-2.0", Err("-2.0 is not of type \"integer\""); "negative with a zero fraction in draft 4")]
    #[cfg_attr(feature = "arbitrary-precision", test_case(Draft::Draft4, "-9223372036854775809", Err("-9223372036854775809 is less than the minimum of 0"); "negative past i64 in draft 4"))]
    #[cfg_attr(feature = "arbitrary-precision", test_case(Draft::Draft202012, "1e400", Ok("abc"); "past f64"))]
    #[cfg_attr(feature = "arbitrary-precision", test_case(Draft::Draft202012, "4503599627370496.5", Err("4503599627370496.5 is not of type \"integer\""); "fraction that f64 rounds to an integer"))]
    #[cfg_attr(feature = "arbitrary-precision", test_case(Draft::Draft202012, "1e-400", Err("1e-400 is not of type \"integer\""); "fraction that f64 rounds to zero"))]
    fn size_limit_reads_the_number(draft: Draft, limit: &str, longest: Result<&str, &str>) {
        let schema = tests_util::parse_json(&format!(r#"{{"maxLength": {limit}}}"#));
        let result = crate::options()
            .with_draft(draft)
            .without_schema_validation()
            .build(&schema);
        match longest {
            Ok(longest) => assert!(result.expect("Should build").is_valid(&json!(longest))),
            Err(message) => assert_eq!(
                result.expect_err("Should reject the schema").to_string(),
                message
            ),
        }
    }
}
