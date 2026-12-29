use crate::{evaluation::InstancePosition, LazyInstance};
use std::borrow::Cow;

use crate::{
    compiler,
    error::ValidationError,
    evaluation::{ChildList, ErrorDescription},
    keywords::{required, BoxedValidator, CompilationResult},
    node::SchemaNode,
    paths::{LazyLocation, Location, RefTracker},
    types::JsonType,
    validator::{EvaluationResult, Validate, ValidationContext},
    Json, Node, Object, SerdeJson,
};
use serde_json::{Map, Value};

pub(crate) struct DependenciesValidator<F: Json = SerdeJson> {
    dependencies: Vec<(F::PreparedKey, Dependency<F>)>,
}

/// What a property's presence requires.
enum Dependency<F: Json> {
    /// Other properties; their absence fails the keyword's own unit.
    Names(BoxedValidator<F>),
    Schema(SchemaNode<F>),
}

/// The errors of `names`, a `required` check, as errors of the keyword's own unit.
fn missing_names<F: Json>(
    names: &BoxedValidator<F>,
    instance: &F::Node<'_>,
    location: &LazyLocation,
    tracker: Option<&RefTracker>,
    ctx: &mut ValidationContext,
    errors: &mut Vec<ErrorDescription>,
) {
    let mut found = Vec::new();
    names.collect_errors(instance, location, tracker, ctx, &mut found);
    errors.extend(found.iter().map(ErrorDescription::from_validation_error));
}

impl DependenciesValidator {
    #[inline]
    pub(crate) fn compile<'a, F: Json>(
        ctx: &compiler::Context<F>,
        schema: &'a Value,
    ) -> CompilationResult<'a, F> {
        if let Value::Object(map) = schema {
            let kctx = ctx.new_at_location("dependencies");
            let mut dependencies = Vec::with_capacity(map.len());
            for (key, subschema) in map {
                let ctx = kctx.new_at_location(key.as_str());
                let s = match subschema {
                    Value::Array(_) => Dependency::Names(
                        required::compile_with_path(subschema, kctx.location().clone().into())
                            .expect("The required validator compilation does not return None")?,
                    ),
                    _ => {
                        Dependency::Schema(compiler::compile(&ctx, ctx.as_resource_ref(subschema))?)
                    }
                };
                dependencies.push((F::prepare_key(key), s));
            }
            Ok(Box::new(DependenciesValidator { dependencies }))
        } else {
            let location = ctx.location().join("dependencies");
            Err(ValidationError::single_type_error(
                location.clone(),
                location,
                Location::new(),
                LazyInstance::Ready(Cow::Borrowed(schema)),
                JsonType::Object,
            ))
        }
    }
}

impl<F: Json> Validate<F> for DependenciesValidator<F> {
    fn is_valid(&self, instance: &F::Node<'_>, ctx: &mut ValidationContext) -> bool {
        if let Some(object) = instance.as_object() {
            for (property, dependency) in &self.dependencies {
                if object.get(property).is_none() {
                    continue;
                }
                let is_valid = match dependency {
                    Dependency::Names(names) => names.is_valid(instance, ctx),
                    Dependency::Schema(node) => node.is_valid_child(instance, ctx),
                };
                if !is_valid {
                    return false;
                }
            }
            true
        } else {
            true
        }
    }

    fn validate<'i>(
        &self,
        instance: &F::Node<'i>,
        location: &LazyLocation,
        tracker: Option<&RefTracker>,
        ctx: &mut ValidationContext,
    ) -> Result<(), ValidationError<'i>> {
        if let Some(object) = instance.as_object() {
            for (property, dependency) in &self.dependencies {
                if object.get(property).is_some() {
                    match dependency {
                        Dependency::Names(names) => {
                            names.validate(instance, location, tracker, ctx)?;
                        }
                        Dependency::Schema(node) => {
                            node.validate(instance, location, tracker, ctx)?;
                        }
                    }
                }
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
        for (property, dependency) in &self.dependencies {
            if object.get(property).is_some() {
                match dependency {
                    Dependency::Names(names) => {
                        names.collect_errors(instance, location, tracker, ctx, errors);
                    }
                    Dependency::Schema(node) => {
                        node.collect_errors(instance, location, tracker, ctx, errors);
                    }
                }
            }
        }
    }

    fn evaluate_with_location(
        &self,
        instance: &F::Node<'_>,
        location: &LazyLocation,
        instance_location: InstancePosition,
        tracker: Option<&RefTracker>,
        ctx: &mut ValidationContext,
    ) -> EvaluationResult {
        let Some(object) = instance.as_object() else {
            return EvaluationResult::valid_empty();
        };
        let mut errors = Vec::new();
        let mut children = ChildList::default();
        for (property, dependency) in &self.dependencies {
            if object.get(property).is_none() {
                continue;
            }
            match dependency {
                Dependency::Names(names) => {
                    missing_names(names, instance, location, tracker, ctx, &mut errors);
                }
                Dependency::Schema(node) => {
                    let child = node.evaluate_instance_at(
                        instance,
                        location,
                        instance_location,
                        tracker,
                        ctx,
                    );
                    children.push(ctx.arena(), child);
                }
            }
        }
        if errors.is_empty() {
            EvaluationResult::from_children(children)
        } else {
            EvaluationResult::Invalid {
                errors,
                children,
                annotations: None,
            }
        }
    }
}

pub(crate) struct DependentRequiredValidator<F: Json = SerdeJson> {
    dependencies: Vec<(F::PreparedKey, BoxedValidator<F>)>,
}

impl DependentRequiredValidator {
    #[inline]
    pub(crate) fn compile<'a, F: Json>(
        ctx: &compiler::Context<F>,
        schema: &'a Value,
    ) -> CompilationResult<'a, F> {
        if let Value::Object(map) = schema {
            let kctx = ctx.new_at_location("dependentRequired");
            let mut dependencies = Vec::with_capacity(map.len());
            for (key, subschema) in map {
                let ictx = kctx.new_at_location(key.as_str());
                if let Value::Array(dependency_array) = subschema {
                    if !crate::unique::is_unique(dependency_array) {
                        let location = ictx.location().clone();
                        return Err(ValidationError::unique_items(
                            location.clone(),
                            location,
                            Location::new(),
                            LazyInstance::Ready(Cow::Borrowed(subschema)),
                        ));
                    }
                    dependencies.push((
                        F::prepare_key(key),
                        required::compile_with_path(subschema, kctx.location().clone().into())
                            .expect("The required validator compilation does not return None")?,
                    ));
                } else {
                    let location = ictx.location().clone();
                    return Err(ValidationError::single_type_error(
                        location.clone(),
                        location,
                        Location::new(),
                        LazyInstance::Ready(Cow::Borrowed(subschema)),
                        JsonType::Array,
                    ));
                }
            }
            Ok(Box::new(DependentRequiredValidator { dependencies }))
        } else {
            let location = ctx.location().join("dependentRequired");
            Err(ValidationError::single_type_error(
                location.clone(),
                location,
                Location::new(),
                LazyInstance::Ready(Cow::Borrowed(schema)),
                JsonType::Object,
            ))
        }
    }
}
impl<F: Json> Validate<F> for DependentRequiredValidator<F> {
    fn is_valid(&self, instance: &F::Node<'_>, ctx: &mut ValidationContext) -> bool {
        if let Some(object) = instance.as_object() {
            for (property, names) in &self.dependencies {
                if object.get(property).is_some() && !names.is_valid(instance, ctx) {
                    return false;
                }
            }
            true
        } else {
            true
        }
    }

    fn validate<'i>(
        &self,
        instance: &F::Node<'i>,
        location: &LazyLocation,
        tracker: Option<&RefTracker>,
        ctx: &mut ValidationContext,
    ) -> Result<(), ValidationError<'i>> {
        if let Some(object) = instance.as_object() {
            for (property, names) in &self.dependencies {
                if object.get(property).is_some() {
                    names.validate(instance, location, tracker, ctx)?;
                }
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
        for (property, names) in &self.dependencies {
            if object.get(property).is_some() {
                names.collect_errors(instance, location, tracker, ctx, errors);
            }
        }
    }

    fn evaluate(
        &self,
        instance: &F::Node<'_>,
        location: &LazyLocation,
        tracker: Option<&RefTracker>,
        ctx: &mut ValidationContext,
    ) -> EvaluationResult {
        let Some(object) = instance.as_object() else {
            return EvaluationResult::valid_empty();
        };
        let mut errors = Vec::new();
        for (property, names) in &self.dependencies {
            if object.get(property).is_some() {
                missing_names(names, instance, location, tracker, ctx, &mut errors);
            }
        }
        if errors.is_empty() {
            EvaluationResult::valid_empty()
        } else {
            EvaluationResult::invalid_empty(errors)
        }
    }
}

pub(crate) struct DependentSchemasValidator<F: Json = SerdeJson> {
    dependencies: Vec<(F::PreparedKey, SchemaNode<F>)>,
}
impl DependentSchemasValidator {
    #[inline]
    pub(crate) fn compile<'a, F: Json>(
        ctx: &compiler::Context<F>,
        schema: &'a Value,
    ) -> CompilationResult<'a, F> {
        if let Value::Object(map) = schema {
            let ctx = ctx.new_at_location("dependentSchemas");
            let mut dependencies = Vec::with_capacity(map.len());
            for (key, subschema) in map {
                let ctx = ctx.new_at_location(key.as_str());
                let schema_nodes = compiler::compile(&ctx, ctx.as_resource_ref(subschema))?;
                dependencies.push((F::prepare_key(key), schema_nodes));
            }
            Ok(Box::new(DependentSchemasValidator { dependencies }))
        } else {
            let location = ctx.location().join("dependentSchemas");
            Err(ValidationError::single_type_error(
                location.clone(),
                location,
                Location::new(),
                LazyInstance::Ready(Cow::Borrowed(schema)),
                JsonType::Object,
            ))
        }
    }
}
impl<F: Json> Validate<F> for DependentSchemasValidator<F> {
    fn is_valid(&self, instance: &F::Node<'_>, ctx: &mut ValidationContext) -> bool {
        if let Some(object) = instance.as_object() {
            for (property, node) in &self.dependencies {
                if object.get(property).is_some() && !node.is_valid_child(instance, ctx) {
                    return false;
                }
            }
            true
        } else {
            true
        }
    }

    fn validate<'i>(
        &self,
        instance: &F::Node<'i>,
        location: &LazyLocation,
        tracker: Option<&RefTracker>,
        ctx: &mut ValidationContext,
    ) -> Result<(), ValidationError<'i>> {
        if let Some(object) = instance.as_object() {
            for (property, dependency) in &self.dependencies {
                if object.get(property).is_some() {
                    dependency.validate(instance, location, tracker, ctx)?;
                }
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
        for (property, node) in &self.dependencies {
            if object.get(property).is_some() {
                node.collect_errors(instance, location, tracker, ctx, errors);
            }
        }
    }

    fn evaluate_with_location(
        &self,
        instance: &F::Node<'_>,
        location: &LazyLocation,
        instance_location: InstancePosition,
        tracker: Option<&RefTracker>,
        ctx: &mut ValidationContext,
    ) -> EvaluationResult {
        if let Some(object) = instance.as_object() {
            let mut children = ChildList::default();
            for (property, dependency) in &self.dependencies {
                if object.get(property).is_some() {
                    let child = dependency.evaluate_instance_at(
                        instance,
                        location,
                        instance_location,
                        tracker,
                        ctx,
                    );
                    children.push(ctx.arena(), child);
                }
            }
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
    Some(DependenciesValidator::compile(ctx, schema))
}
#[inline]
pub(crate) fn compile_dependent_required<'a, F: Json>(
    ctx: &compiler::Context<F>,
    _: &'a Map<String, Value>,
    schema: &'a Value,
) -> Option<CompilationResult<'a, F>> {
    Some(DependentRequiredValidator::compile(ctx, schema))
}
#[inline]
pub(crate) fn compile_dependent_schemas<'a, F: Json>(
    ctx: &compiler::Context<F>,
    _: &'a Map<String, Value>,
    schema: &'a Value,
) -> Option<CompilationResult<'a, F>> {
    Some(DependentSchemasValidator::compile(ctx, schema))
}
#[cfg(test)]
mod tests {
    use crate::{tests_util, Retrieve, Uri};
    use serde_json::{json, Value};
    use std::error::Error;
    use test_case::test_case;

    const DRAFT4: &str = "http://json-schema.org/draft-04/schema#";
    const DRAFT201909: &str = "https://json-schema.org/draft/2019-09/schema";
    const REQUIRES_B: &str = "https://example.com/requires-b";

    struct RequiresB;

    impl Retrieve for RequiresB {
        fn retrieve(&self, uri: &Uri<String>) -> Result<Value, Box<dyn Error + Send + Sync>> {
            assert_eq!(uri.as_str(), REQUIRES_B);
            Ok(json!({"required": ["b"]}))
        }
    }

    #[test_case(&json!({"dependencies": {"a": {"$ref": REQUIRES_B}}}); "reference to a retrieved document")]
    #[test_case(&json!({"$ref": "https://example.com/embedded", "dependencies": {"x": {"$id": "https://example.com/embedded", "required": ["b"]}}}); "identifier")]
    #[test_case(&json!({"$ref": "#requires-b", "dependencies": {"x": {"$anchor": "requires-b", "required": ["b"]}}}); "anchor")]
    #[test_case(
        &json!({
            "$id": "https://example.com/root",
            "$ref": "#/dependencies/x/not/not",
            "dependencies": {"x": {"$id": "https://example.com/nested/x", "not": {"not": {"$ref": "sibling"}}}},
            "$defs": {"b": {"$id": "https://example.com/nested/sibling", "required": ["b"]}}
        });
        "pointer below an identifier"
    )]
    #[test_case(
        &json!({"dependencies": {"a": {"$schema": DRAFT4, "required": ["b"], "properties": {"b": {"maximum": 2, "exclusiveMaximum": true}}}}});
        "schema of another draft"
    )]
    #[test_case(
        &json!({"$schema": DRAFT201909, "dependencies": {"a": {"$schema": DRAFT4, "required": ["b"], "properties": {"b": {"maximum": 2, "exclusiveMaximum": true}}}}});
        "schema of another draft under 2019-09"
    )]
    fn dependencies_hold_subschemas(schema: &Value) {
        let validator = crate::options()
            .with_retriever(RequiresB)
            .build(schema)
            .expect("Valid schema");
        assert!(validator.is_valid(&json!({"a": 1, "b": 1})));
        assert!(!validator.is_valid(&json!({"a": 1})));
    }

    // Missing names are errors of the keyword's own unit; subschemas get a unit each.
    #[test_case(
        &json!({"dependentRequired": {"a": ["b", "c"], "x": ["y"]}}),
        &json!({"a": 1}),
        &[" @ FAIL", "  /dependentRequired @ FAIL err=required"] ; "dependentRequired, names missing"
    )]
    #[test_case(
        &json!({"dependentRequired": {"a": ["b"]}}),
        &json!({"a": 1, "b": 2}),
        &[" @ ok", "  /dependentRequired @ ok"] ; "dependentRequired, names present"
    )]
    #[test_case(
        &json!({"$schema": "http://json-schema.org/draft-07/schema#", "dependencies": {"a": ["b"], "c": {"required": ["d"]}}}),
        &json!({"a": 1, "c": 2}),
        &[
            " @ FAIL",
            "  /dependencies @ FAIL err=required",
            "    /dependencies/c @ FAIL",
            "      /dependencies/c/required @ FAIL err=required",
        ] ; "dependencies, names and a subschema failing"
    )]
    #[test_case(
        &json!({"$schema": "http://json-schema.org/draft-07/schema#", "dependencies": {"a": ["b"], "c": {"required": ["d"]}}}),
        &json!({"a": 1, "b": 1, "c": 2, "d": 3}),
        &[
            " @ ok",
            "  /dependencies @ ok",
            "    /dependencies/c @ ok",
            "      /dependencies/c/required @ ok",
        ] ; "dependencies satisfied"
    )]
    #[test_case(
        &json!({"dependentSchemas": {"a": {"required": ["b"]}}}),
        &json!({"a": 1}),
        &[
            " @ FAIL",
            "  /dependentSchemas @ FAIL",
            "    /dependentSchemas/a @ FAIL",
            "      /dependentSchemas/a/required @ FAIL err=required",
        ] ; "dependentSchemas"
    )]
    fn evaluate_units(schema: &Value, instance: &Value, expected: &[&str]) {
        assert_eq!(tests_util::evaluation_outline(schema, instance), expected);
    }

    #[test_case(&json!({"dependencies": {"bar": ["foo"]}}), &json!({"bar": 1}), "/dependencies")]
    #[test_case(&json!({"dependencies": {"bar": {"type": "string"}}}), &json!({"bar": 1}), "/dependencies/bar/type")]
    #[test_case(&json!({"dependentRequired": {"bar": ["foo"]}}), &json!({"bar": 1}), "/dependentRequired")]
    fn location(schema: &Value, instance: &Value, expected: &str) {
        tests_util::assert_schema_location(schema, instance, expected);
    }

    #[test_case(&json!({"a": 1, "b": 2, "c": 3}), &[]; "dependencies present")]
    #[test_case(&json!({"b": 2}), &[]; "trigger absent")]
    #[test_case(&json!([1]), &[]; "not an object")]
    #[test_case(&json!({"a": 1}), &["\"b\" is a required property", "\"c\" is a required property"]; "dependencies missing")]
    fn dependent_required(instance: &Value, expected: &[&str]) {
        let schema = json!({"dependentRequired": {"a": ["b", "c"]}});
        if expected.is_empty() {
            tests_util::is_valid(&schema, instance);
        } else {
            tests_util::is_not_valid(&schema, instance);
        }
        tests_util::expect_errors(&schema, instance, expected);
    }

    #[test_case(&json!({"dependentRequired": 5}), "5 is not of type \"object\"", "/dependentRequired"; "dependent required not object")]
    #[test_case(&json!({"dependentRequired": {"a": 5}}), "5 is not of type \"array\"", "/dependentRequired/a"; "dependent required entry not array")]
    #[test_case(&json!({"dependentRequired": {"a": ["b", "b"]}}), "[\"b\",\"b\"] has non-unique elements", "/dependentRequired/a"; "dependent required entry not unique")]
    #[test_case(&json!({"dependentSchemas": 5}), "5 is not of type \"object\"", "/dependentSchemas"; "dependent schemas not object")]
    fn malformed(schema: &Value, message: &str, location: &str) {
        tests_util::assert_compile_error(schema, message, location);
    }

    #[test_case(&json!({"dependencies": 5}), "5 is not of type \"object\""; "not object")]
    #[test_case(&json!({"dependencies": {"a": [1]}}), "1 is not of type \"string\""; "entry not string")]
    fn malformed_dependencies(schema: &Value, message: &str) {
        tests_util::assert_compile_error_with(
            &crate::options().with_draft(crate::Draft::Draft7),
            schema,
            message,
            "/dependencies",
        );
    }

    #[test_case(&json!({"a": 1, "b": 2, "c": 3}), &[]; "present")]
    #[test_case(&json!({"a": 1}), &["\"b\" is a required property", "\"c\" is a required property"]; "missing")]
    fn dependencies_with_a_repeated_name(instance: &Value, expected: &[&str]) {
        let validator = crate::validator_for(&json!({
            "$ref": "#/x/target",
            "x": {"target": {"dependencies": {"a": ["b", "c", "b"]}}}
        }))
        .expect("schema compiles");
        let errors: Vec<String> = validator
            .iter_errors(instance)
            .map(|error| error.to_string())
            .collect();
        assert_eq!(errors, expected);
        assert_eq!(validator.is_valid(instance), expected.is_empty());
    }
}
