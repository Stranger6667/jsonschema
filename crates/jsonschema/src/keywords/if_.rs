use crate::{
    compiler,
    evaluation::{ChildList, InstancePosition},
    keywords::{
        helpers::{unit_over, SchemaSite},
        BuiltinKeyword, CompilationResult, Keyword,
    },
    node::SchemaNode,
    paths::{LazyLocation, RefTracker},
    unfinished_matches::{MatchAssumptions, MatchSite},
    validator::{EvaluationResult, Validate, ValidationContext},
    Json, SerdeJson, ValidationError,
};
use serde_json::{Map, Value};

/// The `if` subschema and the branches it chooses between, each with where its unit sits.
struct Conditional<'a, F: Json> {
    condition: (&'a SchemaNode<F>, &'a SchemaSite),
    then: Option<(&'a SchemaNode<F>, &'a SchemaSite)>,
    otherwise: Option<(&'a SchemaNode<F>, &'a SchemaSite)>,
}

/// The unit of the `if` subschema when it accepts `instance`. The output leaves a rejecting one
/// out, so it is not evaluated.
fn evaluate_condition<F: Json>(
    condition: &SchemaNode<F>,
    instance: &F::Node<'_>,
    location: &LazyLocation,
    instance_location: InstancePosition,
    tracker: Option<&RefTracker>,
    ctx: &mut ValidationContext,
) -> Option<ChildList> {
    if !condition.is_valid(instance, ctx) {
        return None;
    }
    let node = condition.evaluate_instance_at(instance, location, instance_location, tracker, ctx);
    node.valid.then(|| ChildList::of(ctx.arena(), node))
}

/// `if` reports its own unit, holding its subschema only when it passes; the branch taken
/// reports a unit of its own beside it. Returns whether that branch fails.
fn evaluate_conditional<F: Json>(
    conditional: &Conditional<'_, F>,
    instance: &F::Node<'_>,
    location: &LazyLocation,
    instance_location: InstancePosition,
    tracker: Option<&RefTracker>,
    ctx: &mut ValidationContext,
    children: &mut ChildList,
) -> bool {
    let (condition, condition_site) = conditional.condition;
    let held = evaluate_condition(
        condition,
        instance,
        location,
        instance_location,
        tracker,
        ctx,
    );
    let passed = held.is_some();
    let unit = unit_over(
        condition_site,
        Vec::new(),
        None,
        held.unwrap_or_default(),
        instance_location,
        tracker,
        ctx,
    );
    children.push(ctx.arena(), unit);
    let branch = if passed {
        conditional.then
    } else {
        conditional.otherwise
    };
    let Some((schema, site)) = branch else {
        return false;
    };
    let node = schema.evaluate_instance_at(instance, location, instance_location, tracker, ctx);
    let failed = !node.valid;
    let held = ChildList::of(ctx.arena(), node);
    let unit = unit_over(
        site,
        Vec::new(),
        None,
        held,
        instance_location,
        tracker,
        ctx,
    );
    children.push(ctx.arena(), unit);
    failed
}

/// Whether the `if` subschema accepts `instance`. An unfinished match in it is reported at `if`, as
/// the errors that depend on it are of `then` and `else`.
#[inline]
fn condition_holds<F: Json>(
    (schema, site): (&SchemaNode<F>, &SchemaSite),
    instance: &F::Node<'_>,
    location: &LazyLocation,
    tracker: Option<&RefTracker>,
    ctx: &mut ValidationContext,
) -> bool {
    if let Some(matches) = ctx.matches() {
        enter_condition(matches, site, location, tracker);
    }
    let holds = schema.is_valid(instance, ctx);
    if let Some(matches) = ctx.matches() {
        matches.leave_condition();
    }
    holds
}

#[cold]
fn enter_condition(
    matches: &mut MatchAssumptions,
    site: &SchemaSite,
    location: &LazyLocation,
    tracker: Option<&RefTracker>,
) {
    let condition = MatchSite::located(&site.location, site.base(), tracker, location);
    matches.enter_condition(condition);
}

pub(crate) struct IfThenValidator<F: Json> {
    schema: SchemaNode<F>,
    then_schema: SchemaNode<F>,
    if_site: SchemaSite,
    then_site: SchemaSite,
}

impl IfThenValidator<SerdeJson> {
    #[inline]
    pub(crate) fn compile<'a, F: Json>(
        ctx: &compiler::Context<F>,
        schema: &'a Value,
        then_schema: &'a Value,
    ) -> CompilationResult<'a, F> {
        Ok(Box::new(IfThenValidator {
            schema: {
                let ctx = ctx.new_at_location("if");
                compiler::compile(&ctx, ctx.as_resource_ref(schema))?
            },
            then_schema: {
                let ctx = ctx.new_at_location("then");
                compiler::compile(&ctx, ctx.as_resource_ref(then_schema))?
            },
            if_site: SchemaSite::new(ctx, ctx.keyword_location(BuiltinKeyword::If)),
            then_site: SchemaSite::new(ctx, ctx.location().join("then")),
        }))
    }
}

impl<F: Json> Validate<F> for IfThenValidator<F> {
    fn is_valid(&self, instance: &F::Node<'_>, ctx: &mut ValidationContext) -> bool {
        if self.schema.is_valid_child(instance, ctx) {
            self.then_schema.is_valid_child(instance, ctx)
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
        if self.schema.is_valid(instance, ctx) {
            self.then_schema.validate(instance, location, tracker, ctx)
        } else {
            Ok(())
        }
    }

    fn collect_errors<'i>(
        &self,
        instance: &F::Node<'i>,
        location: &LazyLocation,
        tracker: Option<&RefTracker>,
        ctx: &mut ValidationContext,
        errors: &mut Vec<ValidationError<'i>>,
    ) {
        if condition_holds(
            (&self.schema, &self.if_site),
            instance,
            location,
            tracker,
            ctx,
        ) {
            self.then_schema
                .collect_errors(instance, location, tracker, ctx, errors);
        }
    }

    fn reports_units(&self) -> bool {
        true
    }

    fn evaluate_units(
        &self,
        instance: &F::Node<'_>,
        location: &LazyLocation,
        instance_location: InstancePosition,
        tracker: Option<&RefTracker>,
        ctx: &mut ValidationContext,
        children: &mut ChildList,
    ) -> bool {
        evaluate_conditional(
            &Conditional {
                condition: (&self.schema, &self.if_site),
                then: Some((&self.then_schema, &self.then_site)),
                otherwise: None,
            },
            instance,
            location,
            instance_location,
            tracker,
            ctx,
            children,
        )
    }
}

pub(crate) struct IfElseValidator<F: Json> {
    schema: SchemaNode<F>,
    else_schema: SchemaNode<F>,
    if_site: SchemaSite,
    else_site: SchemaSite,
}

impl IfElseValidator<SerdeJson> {
    #[inline]
    pub(crate) fn compile<'a, F: Json>(
        ctx: &compiler::Context<F>,
        schema: &'a Value,
        else_schema: &'a Value,
    ) -> CompilationResult<'a, F> {
        Ok(Box::new(IfElseValidator {
            schema: {
                let ctx = ctx.new_at_location("if");
                compiler::compile(&ctx, ctx.as_resource_ref(schema))?
            },
            else_schema: {
                let ctx = ctx.new_at_location("else");
                compiler::compile(&ctx, ctx.as_resource_ref(else_schema))?
            },
            if_site: SchemaSite::new(ctx, ctx.keyword_location(BuiltinKeyword::If)),
            else_site: SchemaSite::new(ctx, ctx.location().join("else")),
        }))
    }
}

impl<F: Json> Validate<F> for IfElseValidator<F> {
    fn is_valid(&self, instance: &F::Node<'_>, ctx: &mut ValidationContext) -> bool {
        if self.schema.is_valid_child(instance, ctx) {
            true
        } else {
            self.else_schema.is_valid_child(instance, ctx)
        }
    }

    fn validate<'i>(
        &self,
        instance: &F::Node<'i>,
        location: &LazyLocation,
        tracker: Option<&RefTracker>,
        ctx: &mut ValidationContext,
    ) -> Result<(), ValidationError<'i>> {
        if self.schema.is_valid(instance, ctx) {
            Ok(())
        } else {
            self.else_schema.validate(instance, location, tracker, ctx)
        }
    }

    fn collect_errors<'i>(
        &self,
        instance: &F::Node<'i>,
        location: &LazyLocation,
        tracker: Option<&RefTracker>,
        ctx: &mut ValidationContext,
        errors: &mut Vec<ValidationError<'i>>,
    ) {
        if !condition_holds(
            (&self.schema, &self.if_site),
            instance,
            location,
            tracker,
            ctx,
        ) {
            self.else_schema
                .collect_errors(instance, location, tracker, ctx, errors);
        }
    }

    fn reports_units(&self) -> bool {
        true
    }

    fn evaluate_units(
        &self,
        instance: &F::Node<'_>,
        location: &LazyLocation,
        instance_location: InstancePosition,
        tracker: Option<&RefTracker>,
        ctx: &mut ValidationContext,
        children: &mut ChildList,
    ) -> bool {
        evaluate_conditional(
            &Conditional {
                condition: (&self.schema, &self.if_site),
                then: None,
                otherwise: Some((&self.else_schema, &self.else_site)),
            },
            instance,
            location,
            instance_location,
            tracker,
            ctx,
            children,
        )
    }
}

pub(crate) struct IfThenElseValidator<F: Json> {
    schema: SchemaNode<F>,
    then_schema: SchemaNode<F>,
    else_schema: SchemaNode<F>,
    if_site: SchemaSite,
    then_site: SchemaSite,
    else_site: SchemaSite,
}

impl IfThenElseValidator<SerdeJson> {
    #[inline]
    pub(crate) fn compile<'a, F: Json>(
        ctx: &compiler::Context<F>,
        schema: &'a Value,
        then_schema: &'a Value,
        else_schema: &'a Value,
    ) -> CompilationResult<'a, F> {
        Ok(Box::new(IfThenElseValidator {
            schema: {
                let ctx = ctx.new_at_location("if");
                compiler::compile(&ctx, ctx.as_resource_ref(schema))?
            },
            then_schema: {
                let ctx = ctx.new_at_location("then");
                compiler::compile(&ctx, ctx.as_resource_ref(then_schema))?
            },
            else_schema: {
                let ctx = ctx.new_at_location("else");
                compiler::compile(&ctx, ctx.as_resource_ref(else_schema))?
            },
            if_site: SchemaSite::new(ctx, ctx.keyword_location(BuiltinKeyword::If)),
            then_site: SchemaSite::new(ctx, ctx.location().join("then")),
            else_site: SchemaSite::new(ctx, ctx.location().join("else")),
        }))
    }
}

impl<F: Json> Validate<F> for IfThenElseValidator<F> {
    fn is_valid(&self, instance: &F::Node<'_>, ctx: &mut ValidationContext) -> bool {
        if self.schema.is_valid_child(instance, ctx) {
            self.then_schema.is_valid_child(instance, ctx)
        } else {
            self.else_schema.is_valid_child(instance, ctx)
        }
    }

    fn validate<'i>(
        &self,
        instance: &F::Node<'i>,
        location: &LazyLocation,
        tracker: Option<&RefTracker>,
        ctx: &mut ValidationContext,
    ) -> Result<(), ValidationError<'i>> {
        if self.schema.is_valid(instance, ctx) {
            self.then_schema.validate(instance, location, tracker, ctx)
        } else {
            self.else_schema.validate(instance, location, tracker, ctx)
        }
    }

    fn collect_errors<'i>(
        &self,
        instance: &F::Node<'i>,
        location: &LazyLocation,
        tracker: Option<&RefTracker>,
        ctx: &mut ValidationContext,
        errors: &mut Vec<ValidationError<'i>>,
    ) {
        if condition_holds(
            (&self.schema, &self.if_site),
            instance,
            location,
            tracker,
            ctx,
        ) {
            self.then_schema
                .collect_errors(instance, location, tracker, ctx, errors);
        } else {
            self.else_schema
                .collect_errors(instance, location, tracker, ctx, errors);
        }
    }

    fn reports_units(&self) -> bool {
        true
    }

    fn evaluate_units(
        &self,
        instance: &F::Node<'_>,
        location: &LazyLocation,
        instance_location: InstancePosition,
        tracker: Option<&RefTracker>,
        ctx: &mut ValidationContext,
        children: &mut ChildList,
    ) -> bool {
        evaluate_conditional(
            &Conditional {
                condition: (&self.schema, &self.if_site),
                then: Some((&self.then_schema, &self.then_site)),
                otherwise: Some((&self.else_schema, &self.else_site)),
            },
            instance,
            location,
            instance_location,
            tracker,
            ctx,
            children,
        )
    }
}

/// An `if` without `then` and `else`, which accepts every instance.
struct IfValidator<F: Json> {
    schema: SchemaNode<F>,
}

impl IfValidator<SerdeJson> {
    fn compile<'a, F: Json>(
        ctx: &compiler::Context<F>,
        schema: &'a Value,
    ) -> CompilationResult<'a, F> {
        let ctx = ctx.new_at_location("if");
        Ok(Box::new(IfValidator {
            schema: compiler::compile_lone_condition(&ctx, ctx.as_resource_ref(schema))?,
        }))
    }
}

impl<F: Json> Validate<F> for IfValidator<F> {
    fn is_valid(&self, _: &F::Node<'_>, _: &mut ValidationContext) -> bool {
        true
    }

    fn validate<'i>(
        &self,
        _: &F::Node<'i>,
        _: &LazyLocation,
        _: Option<&RefTracker>,
        _: &mut ValidationContext,
    ) -> Result<(), ValidationError<'i>> {
        Ok(())
    }

    fn evaluate_with_location(
        &self,
        instance: &F::Node<'_>,
        location: &LazyLocation,
        instance_location: InstancePosition,
        tracker: Option<&RefTracker>,
        ctx: &mut ValidationContext,
    ) -> EvaluationResult {
        EvaluationResult::Valid {
            annotations: None,
            children: evaluate_condition(
                &self.schema,
                instance,
                location,
                instance_location,
                tracker,
                ctx,
            )
            .unwrap_or_default(),
        }
    }
}

/// Whether `keyword` is the built-in `if` and `parent` has neither `then` nor `else`.
pub(crate) fn is_without_branches(keyword: &Keyword, parent: &Map<String, Value>) -> bool {
    matches!(keyword, Keyword::Builtin(BuiltinKeyword::If))
        && !parent.contains_key("then")
        && !parent.contains_key("else")
}

#[inline]
pub(crate) fn compile<'a, F: Json>(
    ctx: &compiler::Context<F>,
    parent: &'a Map<String, Value>,
    schema: &'a Value,
) -> Option<CompilationResult<'a, F>> {
    let then = ctx.built_in_keyword(parent, "then");
    let else_ = ctx.built_in_keyword(parent, "else");
    match (then, else_) {
        (Some(then_schema), Some(else_schema)) => Some(IfThenElseValidator::compile(
            ctx,
            schema,
            then_schema,
            else_schema,
        )),
        (None, Some(else_schema)) => Some(IfElseValidator::compile(ctx, schema, else_schema)),
        (Some(then_schema), None) => Some(IfThenValidator::compile(ctx, schema, then_schema)),
        (None, None) => Some(IfValidator::compile(ctx, schema)),
    }
}

#[cfg(test)]
mod tests {
    use crate::{tests_util, Keyword, Registry, ValidationError, Validator};
    use serde_json::{json, Value};
    use test_case::test_case;

    // `if` reports its own unit, holding its subschema only when it passes; `then` and `else`
    // report units of their own beside it.
    #[test_case(
        &json!({"if": {"type": "integer"}, "then": {"minimum": 2}, "else": {"type": "string"}}),
        &json!(1),
        &[
            " @ FAIL",
            "  /if @ ok",
            "    /if @ ok",
            "      /if/type @ ok",
            "  /then @ FAIL",
            "    /then @ FAIL",
            "      /then/minimum @ FAIL err=minimum",
        ] ; "then fails"
    )]
    #[test_case(
        &json!({"if": {"type": "integer"}, "then": {"minimum": 2}, "else": {"type": "string"}}),
        &json!(true),
        &[
            " @ FAIL",
            "  /if @ ok",
            "  /else @ FAIL",
            "    /else @ FAIL",
            "      /else/type @ FAIL err=type",
        ] ; "else fails"
    )]
    #[test_case(
        &json!({"if": {"type": "integer"}, "then": {"minimum": 2}, "else": {"type": "string"}}),
        &json!(3),
        &[
            " @ ok",
            "  /if @ ok",
            "    /if @ ok",
            "      /if/type @ ok",
            "  /then @ ok",
            "    /then @ ok",
            "      /then/minimum @ ok",
        ] ; "then passes"
    )]
    #[test_case(
        &json!({"if": {"type": "integer"}, "then": {"minimum": 2}}),
        &json!("x"),
        &[" @ ok", "  /if @ ok"] ; "no else"
    )]
    #[test_case(
        &json!({"if": {"type": "integer"}, "else": {"type": "string"}}),
        &json!(1),
        &[" @ ok", "  /if @ ok", "    /if @ ok", "      /if/type @ ok"] ; "no then"
    )]
    #[test_case(
        &json!({"if": {"title": "T"}}),
        &json!(1),
        &[" @ ok", "  /if @ ok", "    /if @ ok ann={\"title\":\"T\"}"] ; "alone, passes"
    )]
    #[test_case(
        &json!({"if": {"title": "T", "type": "string"}}),
        &json!(1),
        &[" @ ok", "  /if @ ok"] ; "alone, fails"
    )]
    #[test_case(&json!({"if": true}), &json!(1), &[" @ ok", "  /if @ ok", "    /if @ ok"] ; "alone, true")]
    #[test_case(&json!({"if": false}), &json!(1), &[" @ ok", "  /if @ ok"] ; "alone, false")]
    #[test_case(
        &json!({"$schema": "http://json-schema.org/draft-07/schema#", "if": {"title": "T"}}),
        &json!(1),
        &[" @ ok", "  /if @ ok", "    /if @ ok ann={\"title\":\"T\"}"] ; "alone in draft 7"
    )]
    #[test_case(
        &json!({"$schema": "https://json-schema.org/draft/2019-09/schema", "if": {"title": "T"}}),
        &json!(1),
        &[" @ ok", "  /if @ ok", "    /if @ ok ann={\"title\":\"T\"}"] ; "alone in draft 2019-09"
    )]
    #[test_case(
        &json!({"$schema": "http://json-schema.org/draft-06/schema#", "if": {"title": "T"}}),
        &json!(1),
        &[" @ ok ann={\"if\":{\"title\":\"T\"}}"] ; "unknown in draft 6"
    )]
    #[test_case(
        &json!({"$schema": "http://json-schema.org/draft-07/schema#", "$ref": "#/definitions/a", "if": {"title": "T"}, "definitions": {"a": {}}}),
        &json!(1),
        &[" @ ok", "  /$ref @ ok"] ; "alone beside a draft 7 reference"
    )]
    #[test_case(
        &json!({"then": {"title": "T"}, "else": {"title": "E"}}),
        &json!(1),
        &[" @ ok"] ; "branches without if"
    )]
    #[test_case(
        &json!({"type": "string", "if": {"title": "T"}}),
        &json!(1),
        &[
            " @ FAIL",
            "  /type @ FAIL err=type",
            "  /if @ ok",
            "    /if @ ok ann={\"title\":\"T\"}",
        ] ; "alone in a failing schema"
    )]
    #[test_case(
        &json!({"type": "array", "items": {"type": "integer"}, "minItems": 1, "not": {"maxItems": 1}, "if": {"title": "T"}, "unevaluatedItems": false, "$ref": "#/$defs/a", "$defs": {"a": {}}}),
        &json!([1, 2]),
        &[
            " @ ok",
            "  /type @ ok",
            "  /minItems @ ok",
            "  /items @ ok ann=true",
            "    /items @/0 ok",
            "      /items/type @/0 ok",
            "    /items @/1 ok",
            "      /items/type @/1 ok",
            "  /not @ ok",
            "  /if @ ok",
            "    /if @ ok ann={\"title\":\"T\"}",
            "  /unevaluatedItems @ ok",
            "  /$ref @ ok",
        ] ; "alone among other keywords"
    )]
    #[test_case(
        &json!({"title": "R", "if": {"$ref": "#"}}),
        &json!(1),
        &[
            " @ ok ann={\"title\":\"R\"}",
            "  /if @ ok",
            "    /if @ ok",
            "      /if/$ref @ ok ann={\"title\":\"R\"}",
            "        /if/$ref/if @ ok",
            "          /if/$ref/if @ ok",
            "            /if/$ref/if/$ref @ ok",
        ] ; "alone, referring to its own schema"
    )]
    fn evaluate_units(schema: &Value, instance: &Value, expected: &[&str]) {
        assert_eq!(tests_util::evaluation_outline(schema, instance), expected);
    }

    #[test_case(&json!({"if": {"minimum": 0}, "else": {"multipleOf": 2}}), &json!(-1), "/else/multipleOf")]
    #[test_case(&json!({"if": {"minimum": 0}, "then": {"multipleOf": 2}}), &json!(3), "/then/multipleOf")]
    #[test_case(&json!({"if": {"minimum": 0}, "then": {"multipleOf": 2}, "else": {"multipleOf": 2}}), &json!(-1), "/else/multipleOf")]
    #[test_case(&json!({"if": {"minimum": 0}, "then": {"multipleOf": 2}, "else": {"multipleOf": 2}}), &json!(3), "/then/multipleOf")]
    fn location(schema: &Value, instance: &Value, expected: &str) {
        tests_util::assert_schema_location(schema, instance, expected);
    }

    #[test_case(&json!({"if": 5, "then": {}}), "5 is not of types \"boolean\", \"object\"", "/if" ; "not a schema")]
    #[test_case(&json!({"if": 5}), "5 is not of types \"boolean\", \"object\"", "/if" ; "alone, not a schema")]
    #[test_case(&json!({"if": {"pattern": "["}}), "\"[\" is not a \"regex\"", "/if/pattern" ; "alone, invalid pattern")]
    fn malformed(schema: &Value, message: &str, location: &str) {
        tests_util::assert_compile_error(schema, message, location);
    }

    #[test_case(&json!({"if": {"$ref": "#/$defs/missing"}}) ; "alone")]
    #[test_case(&json!({"if": {"$ref": "#/$defs/missing"}, "then": {}}) ; "beside then")]
    fn unresolvable_reference(schema: &Value) {
        let error = crate::validator_for(schema).expect_err("Should fail to compile");
        assert_eq!(error.to_string(), "Pointer '/$defs/missing' does not exist");
    }

    #[test_case("applicator", &["/if", "/if"] ; "read")]
    #[test_case("validation", &[] ; "switched off")]
    fn alone_under_vocabulary(vocabulary: &str, expected: &[&str]) {
        let meta_uri = "json-schema:///meta/one-vocabulary";
        let meta = json!({
            "$id": meta_uri,
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "$vocabulary": {
                "https://json-schema.org/draft/2020-12/vocab/core": true,
                format!("https://json-schema.org/draft/2020-12/vocab/{vocabulary}"): true
            }
        });
        let registry = Registry::new()
            .add(meta_uri, &meta)
            .expect("meta-schema registers")
            .prepare()
            .expect("registry prepares");
        let validator = crate::options()
            .with_registry(&registry)
            .build(&json!({"$schema": meta_uri, "if": {"title": "T"}}))
            .expect("valid schema");
        assert_eq!(evaluation_paths(&validator, &json!(1)), expected);
    }

    #[test]
    fn alone_replaced_by_a_custom_keyword() {
        let validator = crate::options()
            .with_keyword("if", |_, _, _| Ok(Box::new(RejectsAll)))
            .build(&json!({"if": {"$ref": "#/$defs/missing"}}))
            .expect("valid schema");
        assert!(!validator.is_valid(&json!(1)));
        assert_eq!(evaluation_paths(&validator, &json!(1)), ["/if"]);
    }

    struct RejectsAll;

    impl<'i> Keyword<'i> for RejectsAll {
        fn validate(&self, _: &'i Value) -> Result<(), ValidationError<'i>> {
            Err(ValidationError::custom("rejected"))
        }

        fn is_valid(&self, _: &'i Value) -> bool {
            false
        }
    }

    // The evaluation path of every unit below the root.
    fn evaluation_paths(validator: &Validator, instance: &Value) -> Vec<String> {
        let evaluation = validator.evaluate(instance);
        let list = serde_json::to_value(evaluation.list()).expect("list output");
        list["details"]
            .as_array()
            .expect("units")
            .iter()
            .skip(1)
            .map(|unit| unit["evaluationPath"].as_str().expect("path").to_string())
            .collect()
    }
}
