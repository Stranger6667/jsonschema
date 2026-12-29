//! `additionalProperties` fused with `properties` and `patternProperties`: one validator per
//! combination.
use super::{pattern_properties::invalid_regex, required, unevaluated_properties::Patterns};
use crate::{
    compiler,
    error::ValidationError,
    evaluation::{Annotations, ChildList, EvaluationNode, InstancePosition},
    hash::AHashMap,
    keywords::{
        helpers::{false_schema_unit, unit_over, SchemaSite},
        BuiltinKeyword, CompilationResult,
    },
    node::SchemaNode,
    options::PatternEngineOptions,
    paths::{LazyLocation, Location, RefTracker},
    properties::{
        are_properties_valid, compile_big_map, compile_property_patterns, compile_small_map,
        BigValidatorsMap, NameSet, PropertiesValidatorsMap, PropertyName, PropertyPattern,
        SmallValidatorsMap, HASHMAP_THRESHOLD,
    },
    regex::RegexEngine,
    types::JsonType,
    unfinished_matches::MatchSite,
    validator::{EvaluationResult, Validate, ValidationContext},
    Json, LazyInstance, Node, Object,
};
use referencing::Vocabulary;
use serde_json::{Map, Value};
use std::{borrow::Cow, sync::Arc};

/// Where a fused validator's `properties`, `patternProperties` and `additionalProperties` units
/// sit; the first two only when the schema has them.
pub(crate) struct ObjectSites {
    properties: Option<SchemaSite>,
    patterns: Option<SchemaSite>,
    additional: SchemaSite,
}

impl ObjectSites {
    fn new<F: Json>(ctx: &compiler::Context<F>, properties: bool, patterns: bool) -> Self {
        let site = |keyword| SchemaSite::new(ctx, ctx.keyword_location(keyword));
        ObjectSites {
            properties: properties.then(|| site(BuiltinKeyword::Properties)),
            patterns: patterns.then(|| site(BuiltinKeyword::PatternProperties)),
            additional: site(BuiltinKeyword::AdditionalProperties),
        }
    }

    /// The units for an instance that is not an object, which every keyword accepts.
    fn report_non_object(
        &self,
        instance_location: InstancePosition,
        tracker: Option<&RefTracker>,
        ctx: &mut ValidationContext,
        children: &mut ChildList,
    ) -> bool {
        for site in [&self.properties, &self.patterns]
            .into_iter()
            .flatten()
            .chain([&self.additional])
        {
            let node = unit_over(
                site,
                Vec::new(),
                None,
                ChildList::default(),
                instance_location,
                tracker,
                ctx,
            );
            children.push(ctx.arena(), node);
        }
        false
    }
}

/// The children of each unit, collected in one pass over an object, reported as each keyword
/// alone reports its own.
struct ObjectUnits {
    properties: ChildList,
    property_names: Vec<Arc<str>>,
    /// One list per pattern, joined in pattern order as `patternProperties` reports them.
    patterns: Vec<(ChildList, Vec<Value>)>,
    additional: ChildList,
    additional_names: Vec<Value>,
}

impl ObjectUnits {
    /// `members` bounds how many names each unit can collect.
    fn new(members: usize) -> Self {
        ObjectUnits {
            properties: ChildList::default(),
            property_names: Vec::with_capacity(members),
            patterns: Vec::new(),
            additional: ChildList::default(),
            additional_names: Vec::new(),
        }
    }

    fn push_property(
        &mut self,
        ctx: &mut ValidationContext,
        name: &PropertyName,
        child: EvaluationNode,
    ) {
        self.properties.push(ctx.arena(), child);
        self.property_names.push(name.shared());
    }

    fn push_pattern(
        &mut self,
        ctx: &mut ValidationContext,
        index: usize,
        name: &str,
        child: EvaluationNode,
    ) {
        // Grown on the first match, so objects no pattern matches allocate nothing for them.
        if self.patterns.len() <= index {
            self.patterns
                .resize_with(index + 1, || (ChildList::default(), Vec::new()));
        }
        // Members come one at a time, so a name that another pattern matched is the last one there.
        let is_annotated = self
            .patterns
            .iter()
            .any(|(_, names)| names.last().is_some_and(|last| last.as_str() == Some(name)));
        let (children, names) = &mut self.patterns[index];
        children.push(ctx.arena(), child);
        if !is_annotated {
            names.push(Value::String(name.to_owned()));
        }
    }

    fn push_additional(&mut self, ctx: &mut ValidationContext, name: &str, child: EvaluationNode) {
        self.additional.push(ctx.arena(), child);
        self.additional_names.push(Value::String(name.to_owned()));
    }

    /// A member `additionalProperties: false` rejects: its false schema fails at that member.
    fn push_rejected<F: Json>(
        &mut self,
        ctx: &mut ValidationContext,
        site: &SchemaSite,
        value: &F::Node<'_>,
        path: &LazyLocation,
        tracker: Option<&RefTracker>,
    ) {
        let node = false_schema_unit::<F>(ctx, site, value, path, tracker);
        self.additional.push(ctx.arena(), node);
    }

    /// Pushes the units onto `children`; returns whether any fails. With `additionalProperties:
    /// false` the extra members are its failing children; with a schema they are also its
    /// annotation.
    fn report(
        self,
        sites: &ObjectSites,
        closed: bool,
        instance_location: InstancePosition,
        tracker: Option<&RefTracker>,
        ctx: &mut ValidationContext,
        children: &mut ChildList,
    ) -> bool {
        let mut invalid = false;
        if let Some(site) = &sites.properties {
            invalid |= !self.properties.all_valid();
            let annotations = Annotations::declared(self.property_names);
            let node = unit_over(
                site,
                Vec::new(),
                Some(annotations),
                self.properties,
                instance_location,
                tracker,
                ctx,
            );
            children.push(ctx.arena(), node);
        }
        if let Some(site) = &sites.patterns {
            let mut joined = ChildList::default();
            let mut names = Vec::new();
            for (list, list_names) in self.patterns {
                joined.append(ctx.arena(), list);
                names.extend(list_names);
            }
            invalid |= !joined.all_valid();
            let node = unit_over(
                site,
                Vec::new(),
                Some(Annotations::new(Value::Array(names))),
                joined,
                instance_location,
                tracker,
                ctx,
            );
            children.push(ctx.arena(), node);
        }
        let annotations = (!closed).then(|| Annotations::new(Value::Array(self.additional_names)));
        invalid |= !self.additional.all_valid();
        let node = unit_over(
            &sites.additional,
            Vec::new(),
            annotations,
            self.additional,
            instance_location,
            tracker,
            ctx,
        );
        children.push(ctx.arena(), node);
        invalid
    }
}

/// The members that `properties` and `patternProperties` beside `additionalProperties` apply to.
trait Declared: Send + Sync + 'static {
    fn has(&self, name: &str, ctx: &mut ValidationContext) -> bool;
}

/// Without `properties` or `patternProperties`.
struct NoneDeclared;

impl Declared for NoneDeclared {
    #[inline]
    fn has(&self, _: &str, _: &mut ValidationContext) -> bool {
        false
    }
}

struct DeclaredBeside {
    names: NameSet,
    patterns: Patterns,
}

impl DeclaredBeside {
    fn new<F: Json>(
        ctx: &compiler::Context<F>,
        parent: &Map<String, Value>,
    ) -> Result<Self, ValidationError<'static>> {
        let names = match parent.get("properties") {
            Some(Value::Object(properties)) => NameSet::new(properties.keys().map(String::as_str)),
            _ => NameSet::default(),
        };
        let mut patterns = Patterns::default();
        if let Some(Value::Object(subschemas)) = parent.get("patternProperties") {
            let ctx = ctx.new_at_location("patternProperties");
            for pattern in subschemas.keys() {
                let ctx = ctx.new_at_location(pattern.as_str());
                patterns
                    .push(&ctx, pattern)
                    .map_err(|()| invalid_regex(&ctx, pattern).to_owned())?;
            }
        }
        Ok(DeclaredBeside { names, patterns })
    }
}

impl Declared for DeclaredBeside {
    fn has(&self, name: &str, ctx: &mut ValidationContext) -> bool {
        self.names.contains(name) || self.patterns.is_match(name, ctx)
    }
}

/// `additionalProperties` as a schema that does not check `properties` or `patternProperties`.
/// Beside them the schema is `true`, so only `evaluate` tells their members apart.
struct AdditionalPropertiesValidator<F: Json, D = NoneDeclared> {
    node: SchemaNode<F>,
    declared: D,
}
impl<F: Json, D: Declared> AdditionalPropertiesValidator<F, D> {
    #[inline]
    fn compile<'a>(
        schema: &'a Value,
        ctx: &compiler::Context<F>,
        declared: D,
    ) -> CompilationResult<'a, F> {
        let ctx = ctx.new_at_location("additionalProperties");
        Ok(Box::new(AdditionalPropertiesValidator {
            node: compiler::compile(&ctx, ctx.as_resource_ref(schema))?,
            declared,
        }))
    }
}
impl<F: Json, D: Declared> Validate<F> for AdditionalPropertiesValidator<F, D> {
    fn is_valid(&self, instance: &F::Node<'_>, ctx: &mut ValidationContext) -> bool {
        if let Some(object) = instance.as_object() {
            let mut values = object.members();
            if let Some(types) = self.node.shortcut_types() {
                values.all(|(_, value)| types.contains(value.json_type()))
            } else if let Some(validator) = self.node.single_validator() {
                values.all(|(_, value)| validator.is_valid(&value, ctx))
            } else {
                values.all(|(_, value)| self.node.is_valid_child(&value, ctx))
            }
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
            for (name, value) in object.members() {
                self.node
                    .validate(&value, &location.push(name.as_ref()), tracker, ctx)?;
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
        for (name, value) in object.members() {
            self.node
                .collect_errors(&value, &location.push(name.as_ref()), tracker, ctx, errors);
        }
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
            let mut names = Vec::new();
            for (name, value) in object.members() {
                let name = name.as_ref();
                if self.declared.has(name, ctx) {
                    continue;
                }
                let child =
                    self.node
                        .evaluate_instance_below(&value, &location.push(name), tracker, ctx);
                children.push(ctx.arena(), child);
                names.push(Value::String(name.to_owned()));
            }
            let mut result = EvaluationResult::from_children(children);
            result.annotate(Annotations::new(Value::Array(names)));
            result
        } else {
            EvaluationResult::valid_empty()
        }
    }
}

/// `additionalProperties: false` without `properties` or `patternProperties`.
pub(crate) struct AdditionalPropertiesFalseValidator {
    site: SchemaSite,
}
impl AdditionalPropertiesFalseValidator {
    #[inline]
    pub(crate) fn compile<'a, F: Json>(
        ctx: &compiler::Context<F>,
        location: Location,
    ) -> CompilationResult<'a, F> {
        Ok(Box::new(AdditionalPropertiesFalseValidator {
            site: SchemaSite::new(ctx, location),
        }))
    }
}
impl<F: Json> Validate<F> for AdditionalPropertiesFalseValidator {
    fn is_valid(&self, instance: &F::Node<'_>, _ctx: &mut ValidationContext) -> bool {
        if let Some(object) = instance.as_object() {
            object.members().next().is_none()
        } else {
            true
        }
    }

    fn validate<'i>(
        &self,
        instance: &F::Node<'i>,
        location: &LazyLocation,
        tracker: Option<&RefTracker>,
        _ctx: &mut ValidationContext,
    ) -> Result<(), ValidationError<'i>> {
        if let Some(object) = instance.as_object() {
            let unexpected: Vec<_> = object
                .members()
                .map(|(property, _)| property.as_ref().to_owned())
                .collect();
            if !unexpected.is_empty() {
                return Err(ValidationError::additional_properties(
                    self.site.location.clone(),
                    crate::paths::capture_evaluation_path(tracker, &self.site.location),
                    location.into(),
                    instance.lazy_value(),
                    unexpected,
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
        _ctx: &mut ValidationContext,
        errors: &mut Vec<ValidationError<'i>>,
    ) {
        let Some(object) = instance.as_object() else {
            return;
        };
        let unexpected: Vec<_> = object
            .members()
            .map(|(property, _)| property.as_ref().to_owned())
            .collect();
        if !unexpected.is_empty() {
            errors.push(ValidationError::additional_properties(
                self.site.location.clone(),
                crate::paths::capture_evaluation_path(tracker, &self.site.location),
                location.into(),
                instance.lazy_value(),
                unexpected,
            ));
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
        let mut children = ChildList::default();
        for (name, value) in object.members() {
            let path = location.push(name.as_ref());
            let node = false_schema_unit::<F>(ctx, &self.site, &value, &path, tracker);
            children.push(ctx.arena(), node);
        }
        EvaluationResult::from_children(children)
    }
}

/// `additionalProperties` as a schema or `false`: a type parameter of the validators, so their loops
/// over members do not branch on it.
trait AdditionalSchema<F: Json>: Send + Sync {
    /// The schema, or `None` for `false`.
    fn node(&self) -> Option<&SchemaNode<F>>;
}

impl<F: Json> AdditionalSchema<F> for SchemaNode<F> {
    #[inline]
    fn node(&self) -> Option<&SchemaNode<F>> {
        Some(self)
    }
}

/// `additionalProperties: false`.
struct FalseSchema;

impl<F: Json> AdditionalSchema<F> for FalseSchema {
    #[inline]
    fn node(&self) -> Option<&SchemaNode<F>> {
        None
    }
}

fn matches_any<F: Json, R: PropertyPattern>(
    patterns: &[(R, SchemaNode<F>)],
    name: &str,
    ctx: &mut ValidationContext,
) -> bool {
    patterns
        .iter()
        .any(|(pattern, _)| pattern.is_match_in(name, ctx, || MatchSite::Unlocated))
}

/// The first unexpected name and those after it.
fn unexpected_names<K: AsRef<str>, V>(
    first: &str,
    rest: impl Iterator<Item = (K, V)>,
    mut is_expected: impl FnMut(&str) -> bool,
) -> Vec<String> {
    let mut names = vec![first.to_owned()];
    for (name, _) in rest {
        if !is_expected(name.as_ref()) {
            names.push(name.as_ref().to_owned());
        }
    }
    names
}

/// `additionalProperties` beside `properties`.
struct AdditionalPropertiesNotEmptyValidator<A, M> {
    additional: A,
    properties: M,
    sites: ObjectSites,
}

impl<A, M> AdditionalPropertiesNotEmptyValidator<A, M> {
    fn new<F: Json>(additional: A, properties: M, ctx: &compiler::Context<F>) -> Self {
        AdditionalPropertiesNotEmptyValidator {
            additional,
            properties,
            sites: ObjectSites::new(ctx, true, false),
        }
    }
}

impl<F: Json, A: AdditionalSchema<F>, M: PropertiesValidatorsMap<F>> Validate<F>
    for AdditionalPropertiesNotEmptyValidator<A, M>
{
    fn is_valid(&self, instance: &F::Node<'_>, ctx: &mut ValidationContext) -> bool {
        let Some(object) = instance.as_object() else {
            return true;
        };
        let Some(node) = self.additional.node() else {
            return are_properties_valid(&self.properties, &object, ctx, |_, _| false);
        };
        if let Some(validator) = node.single_validator() {
            are_properties_valid(&self.properties, &object, ctx, |instance, ctx| {
                validator.is_valid(instance, ctx)
            })
        } else {
            are_properties_valid(&self.properties, &object, ctx, |instance, ctx| {
                node.is_valid(instance, ctx)
            })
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
            let mut members = object.members();
            while let Some((property, value)) = members.next() {
                if let Some((name, node)) = self.properties.get_key_validator(property.as_ref()) {
                    node.validate(&value, &location.push(name.as_str()), tracker, ctx)?;
                } else if let Some(node) = self.additional.node() {
                    node.validate(&value, &location.push(property.as_ref()), tracker, ctx)?;
                } else {
                    let unexpected = unexpected_names(property.as_ref(), members, |name| {
                        self.properties.get_key_validator(name).is_some()
                    });
                    return Err(ValidationError::additional_properties(
                        self.sites.additional.location.clone(),
                        crate::paths::capture_evaluation_path(
                            tracker,
                            &self.sites.additional.location,
                        ),
                        location.into(),
                        instance.lazy_value(),
                        unexpected,
                    ));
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
        let mut unexpected = vec![];
        for (property, value) in object.members() {
            if let Some((name, node)) = self.properties.get_key_validator(property.as_ref()) {
                node.collect_errors(&value, &location.push(name.as_str()), tracker, ctx, errors);
            } else if let Some(node) = self.additional.node() {
                node.collect_errors(
                    &value,
                    &location.push(property.as_ref()),
                    tracker,
                    ctx,
                    errors,
                );
            } else {
                unexpected.push(property.as_ref().to_owned());
            }
        }
        if !unexpected.is_empty() {
            errors.push(ValidationError::additional_properties(
                self.sites.additional.location.clone(),
                crate::paths::capture_evaluation_path(tracker, &self.sites.additional.location),
                location.into(),
                instance.lazy_value(),
                unexpected,
            ));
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
        let Some(object) = instance.as_object() else {
            return self
                .sites
                .report_non_object(instance_location, tracker, ctx, children);
        };
        let mut units = ObjectUnits::new(object.len());
        for (property, value) in object.members() {
            let name = property.as_ref();
            let path = location.push(name);
            if let Some((declared, node)) = self.properties.get_key_validator(name) {
                let child = node.evaluate_instance_below(&value, &path, tracker, ctx);
                units.push_property(ctx, declared, child);
            } else if let Some(node) = self.additional.node() {
                let child = node.evaluate_instance_below(&value, &path, tracker, ctx);
                units.push_additional(ctx, name, child);
            } else {
                units.push_rejected::<F>(ctx, &self.sites.additional, &value, &path, tracker);
            }
        }
        units.report(
            &self.sites,
            self.additional.node().is_none(),
            instance_location,
            tracker,
            ctx,
            children,
        )
    }
}

/// A closed object whose walk also checks `required` names for `is_valid`; see
/// `required::checked_by_closed_object`. The other modes report as the plain closed object.
pub(crate) struct AdditionalPropertiesNotEmptyFalseWithRequiredValidator<M> {
    closed: AdditionalPropertiesNotEmptyValidator<FalseSchema, M>,
    /// A bit per `required` name, by the position of its entry in the properties map.
    by_entry: Box<[u64]>,
    all: u64,
}

/// A bit per `required` name for each declared name, in entry order.
fn required_bits<'n>(names: impl Iterator<Item = &'n str>, required: &[Value]) -> Box<[u64]> {
    names
        .map(|name| {
            required
                .iter()
                .position(|item| item.as_str() == Some(name))
                .map_or(0, |position| 1 << position)
        })
        .collect()
}

impl<M> AdditionalPropertiesNotEmptyFalseWithRequiredValidator<M> {
    fn new(
        closed: AdditionalPropertiesNotEmptyValidator<FalseSchema, M>,
        by_entry: Box<[u64]>,
    ) -> Self {
        let all = by_entry.iter().fold(0, |all, bits| all | bits);
        AdditionalPropertiesNotEmptyFalseWithRequiredValidator {
            closed,
            by_entry,
            all,
        }
    }
}

impl<F: Json> AdditionalPropertiesNotEmptyFalseWithRequiredValidator<SmallValidatorsMap<F>> {
    pub(crate) fn compile<'a>(
        map: &'a Map<String, Value>,
        ctx: &compiler::Context<F>,
        required: &[Value],
    ) -> CompilationResult<'a, F> {
        let closed = AdditionalPropertiesNotEmptyValidator::new(
            FalseSchema,
            compile_small_map(ctx, map)?,
            ctx,
        );
        let by_entry = required_bits(
            closed.properties.iter().map(|(name, _)| name.as_str()),
            required,
        );
        Ok(Box::new(Self::new(closed, by_entry)))
    }
}

impl<F: Json> AdditionalPropertiesNotEmptyFalseWithRequiredValidator<BigValidatorsMap<F>> {
    pub(crate) fn compile<'a>(
        map: &'a Map<String, Value>,
        ctx: &compiler::Context<F>,
        required: &[Value],
    ) -> CompilationResult<'a, F> {
        let closed = AdditionalPropertiesNotEmptyValidator::new(
            FalseSchema,
            compile_big_map(ctx, map)?,
            ctx,
        );
        let by_entry = required_bits(
            closed
                .properties
                .entries
                .iter()
                .map(|(name, _)| name.as_str()),
            required,
        );
        Ok(Box::new(Self::new(closed, by_entry)))
    }
}

// Container members `is_valid` holds back; past this many they are validated as they come.
const DEFERRED_MEMBERS: usize = 4;

impl<F: Json, M: PropertiesValidatorsMap<F>> Validate<F>
    for AdditionalPropertiesNotEmptyFalseWithRequiredValidator<M>
{
    fn is_valid(&self, instance: &F::Node<'_>, ctx: &mut ValidationContext) -> bool {
        let Some(object) = instance.as_object() else {
            return true;
        };
        let mut seen = 0;
        for (property, value) in object.members() {
            let Some((index, node)) = self
                .closed
                .properties
                .get_indexed_validator(property.as_ref())
            else {
                return false;
            };
            if !node.is_valid_child(&value, ctx) {
                return false;
            }
            seen |= self.by_entry[index];
        }
        seen == self.all
    }

    fn validate<'i>(
        &self,
        instance: &F::Node<'i>,
        location: &LazyLocation,
        tracker: Option<&RefTracker>,
        ctx: &mut ValidationContext,
    ) -> Result<(), ValidationError<'i>> {
        self.closed.validate(instance, location, tracker, ctx)
    }

    fn collect_errors<'i>(
        &self,
        instance: &F::Node<'i>,
        location: &LazyLocation,
        tracker: Option<&RefTracker>,
        ctx: &mut ValidationContext,
        errors: &mut Vec<ValidationError<'i>>,
    ) {
        self.closed
            .collect_errors(instance, location, tracker, ctx, errors);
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
        Validate::<F>::evaluate_units(
            &self.closed,
            instance,
            location,
            instance_location,
            tracker,
            ctx,
            children,
        )
    }
}

/// `properties` with `additionalProperties: false` and one `required` name, which `is_valid`
/// checks in its walk.
pub(crate) struct AdditionalPropertiesNotEmptyFalseWithRequired1Validator<M> {
    closed: AdditionalPropertiesNotEmptyValidator<FalseSchema, M>,
    /// Checked by `is_valid` only; the `required` validator beside this one reports it.
    required: String,
}
impl<M> AdditionalPropertiesNotEmptyFalseWithRequired1Validator<M> {
    fn new<F: Json>(properties: M, ctx: &compiler::Context<F>, required: String) -> Self {
        AdditionalPropertiesNotEmptyFalseWithRequired1Validator {
            closed: AdditionalPropertiesNotEmptyValidator::new(FalseSchema, properties, ctx),
            required,
        }
    }
}
impl<F: Json> AdditionalPropertiesNotEmptyFalseWithRequired1Validator<SmallValidatorsMap<F>> {
    #[inline]
    pub(crate) fn compile<'a>(
        map: &'a Map<String, Value>,
        ctx: &compiler::Context<F>,
        required: String,
    ) -> CompilationResult<'a, F> {
        Ok(Box::new(
            AdditionalPropertiesNotEmptyFalseWithRequired1Validator::new(
                compile_small_map(ctx, map)?,
                ctx,
                required,
            ),
        ))
    }
}
impl<F: Json> AdditionalPropertiesNotEmptyFalseWithRequired1Validator<BigValidatorsMap<F>> {
    #[inline]
    pub(crate) fn compile<'a>(
        map: &'a Map<String, Value>,
        ctx: &compiler::Context<F>,
        required: String,
    ) -> CompilationResult<'a, F> {
        Ok(Box::new(
            AdditionalPropertiesNotEmptyFalseWithRequired1Validator::new(
                compile_big_map(ctx, map)?,
                ctx,
                required,
            ),
        ))
    }
}
impl<F: Json, M: PropertiesValidatorsMap<F>> Validate<F>
    for AdditionalPropertiesNotEmptyFalseWithRequired1Validator<M>
{
    fn is_valid(&self, instance: &F::Node<'_>, ctx: &mut ValidationContext) -> bool {
        if let Some(object) = instance.as_object() {
            // Scalars are checked as they come; containers wait until every member is known to be
            // declared. An undeclared member then rejects before any deep validation, and a cheap
            // discriminator (a `const` scalar) rejects early, whatever order members arrive in.
            let mut deferred: [Option<(&SchemaNode<F>, F::Node<'_>)>; DEFERRED_MEMBERS] =
                [const { None }; DEFERRED_MEMBERS];
            let mut count = 0;
            let mut found_required = false;
            for (property, value) in object.members() {
                let Some(node) = self.closed.properties.get_validator(property.as_ref()) else {
                    return false;
                };
                found_required |= property.as_ref() == self.required.as_str();
                if count < DEFERRED_MEMBERS
                    && matches!(value.json_type(), JsonType::Array | JsonType::Object)
                {
                    deferred[count] = Some((node, value));
                    count += 1;
                } else if !node.is_valid_child(&value, ctx) {
                    return false;
                }
            }
            found_required
                && deferred[..count]
                    .iter()
                    .flatten()
                    .all(|(node, value)| node.is_valid(value, ctx))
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
        self.closed.validate(instance, location, tracker, ctx)
    }

    fn collect_errors<'i>(
        &self,
        instance: &F::Node<'i>,
        location: &LazyLocation,
        tracker: Option<&RefTracker>,
        ctx: &mut ValidationContext,
        errors: &mut Vec<ValidationError<'i>>,
    ) {
        self.closed
            .collect_errors(instance, location, tracker, ctx, errors);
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
        Validate::<F>::evaluate_units(
            &self.closed,
            instance,
            location,
            instance_location,
            tracker,
            ctx,
            children,
        )
    }
}

/// `additionalProperties` beside `patternProperties`.
struct AdditionalPropertiesWithPatternsValidator<A, R, F: Json> {
    additional: A,
    patterns: Vec<(R, SchemaNode<F>)>,
    sites: ObjectSites,
}

impl<F: Json, A: AdditionalSchema<F>, R: PropertyPattern> Validate<F>
    for AdditionalPropertiesWithPatternsValidator<A, R, F>
{
    fn is_valid(&self, instance: &F::Node<'_>, ctx: &mut ValidationContext) -> bool {
        if let Some(object) = instance.as_object() {
            for (property, value) in object.members() {
                let mut has_match = false;
                for (re, node) in &self.patterns {
                    if re.is_match_in(property.as_ref(), ctx, || MatchSite::Unlocated) {
                        has_match = true;
                        if !node.is_valid_child(&value, ctx) {
                            return false;
                        }
                    }
                }
                if !has_match
                    && !self
                        .additional
                        .node()
                        .is_some_and(|node| node.is_valid_child(&value, ctx))
                {
                    return false;
                }
            }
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
            let mut members = object.members();
            while let Some((property, value)) = members.next() {
                let property_location = location.push(property.as_ref());
                let mut has_match = false;
                for (re, node) in &self.patterns {
                    if re.is_match_in(property.as_ref(), ctx, || MatchSite::Unlocated) {
                        has_match = true;
                        node.validate(&value, &property_location, tracker, ctx)?;
                    }
                }
                if !has_match {
                    let Some(node) = self.additional.node() else {
                        let unexpected = unexpected_names(property.as_ref(), members, |name| {
                            matches_any(&self.patterns, name, ctx)
                        });
                        return Err(ValidationError::additional_properties(
                            self.sites.additional.location.clone(),
                            crate::paths::capture_evaluation_path(
                                tracker,
                                &self.sites.additional.location,
                            ),
                            location.into(),
                            instance.lazy_value(),
                            unexpected,
                        ));
                    };
                    node.validate(&value, &property_location, tracker, ctx)?;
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
        let mut unexpected = vec![];
        for (property, value) in object.members() {
            let mut has_match = false;
            for (re, node) in &self.patterns {
                if re.is_match_in(property.as_ref(), ctx, move || {
                    MatchSite::located(
                        node.location(),
                        self.sites.additional.base(),
                        tracker,
                        location,
                    )
                }) {
                    has_match = true;
                    node.collect_errors(
                        &value,
                        &location.push(property.as_ref()),
                        tracker,
                        ctx,
                        errors,
                    );
                }
            }
            if !has_match {
                if let Some(node) = self.additional.node() {
                    node.collect_errors(
                        &value,
                        &location.push(property.as_ref()),
                        tracker,
                        ctx,
                        errors,
                    );
                } else {
                    unexpected.push(property.as_ref().to_owned());
                }
            }
        }
        if !unexpected.is_empty() {
            errors.push(ValidationError::additional_properties(
                self.sites.additional.location.clone(),
                crate::paths::capture_evaluation_path(tracker, &self.sites.additional.location),
                location.into(),
                instance.lazy_value(),
                unexpected,
            ));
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
        let Some(object) = instance.as_object() else {
            return self
                .sites
                .report_non_object(instance_location, tracker, ctx, children);
        };
        let mut units = ObjectUnits::new(object.len());
        for (property, value) in object.members() {
            let name = property.as_ref();
            let path = location.push(name);
            let mut matched = false;
            for (index, (pattern, node)) in self.patterns.iter().enumerate() {
                if pattern.is_match_in(name, ctx, || MatchSite::Unlocated) {
                    matched = true;
                    let child = node.evaluate_instance_below(&value, &path, tracker, ctx);
                    units.push_pattern(ctx, index, name, child);
                }
            }
            if !matched {
                if let Some(node) = self.additional.node() {
                    let child = node.evaluate_instance_below(&value, &path, tracker, ctx);
                    units.push_additional(ctx, name, child);
                } else {
                    units.push_rejected::<F>(ctx, &self.sites.additional, &value, &path, tracker);
                }
            }
        }
        units.report(
            &self.sites,
            self.additional.node().is_none(),
            instance_location,
            tracker,
            ctx,
            children,
        )
    }
}

/// `additionalProperties` beside `properties` and `patternProperties`.
struct AdditionalPropertiesWithPatternsNotEmptyValidator<A, M, R, F: Json> {
    additional: A,
    properties: M,
    patterns: Vec<(R, SchemaNode<F>)>,
    /// Pre-computed pattern indices for properties defined in `properties`.
    /// Maps property name -> indices into `patterns` Vec for patterns that match.
    /// Matches that did not finish at compile time run again at validation.
    property_pattern_indices: AHashMap<String, Box<[PatternIndex]>>,
    sites: ObjectSites,
}

impl<F: Json, A: AdditionalSchema<F>, M: PropertiesValidatorsMap<F>, R: PropertyPattern> Validate<F>
    for AdditionalPropertiesWithPatternsNotEmptyValidator<A, M, R, F>
{
    fn is_valid(&self, instance: &F::Node<'_>, ctx: &mut ValidationContext) -> bool {
        if let Some(object) = instance.as_object() {
            for (property, value) in object.members() {
                if let Some(node) = self.properties.get_validator(property.as_ref()) {
                    if !node.is_valid_child(&value, ctx) {
                        return false;
                    }
                    // Patterns known to match this declared name; unfinished ones match again
                    if let Some(pattern_indices) =
                        self.property_pattern_indices.get(property.as_ref())
                    {
                        for &PatternIndex {
                            index: idx,
                            finished,
                        } in pattern_indices
                        {
                            if !finished
                                && !self.patterns[idx]
                                    .0
                                    .is_match_in(property.as_ref(), ctx, || MatchSite::Unlocated)
                            {
                                continue;
                            }
                            if !self.patterns[idx].1.is_valid(&value, ctx) {
                                return false;
                            }
                        }
                    }
                } else {
                    // Unknown property - need runtime regex matching
                    let mut has_match = false;
                    for (re, node) in &self.patterns {
                        if re.is_match_in(property.as_ref(), ctx, || MatchSite::Unlocated) {
                            has_match = true;
                            if !node.is_valid_child(&value, ctx) {
                                return false;
                            }
                        }
                    }
                    if !has_match
                        && !self
                            .additional
                            .node()
                            .is_some_and(|node| node.is_valid_child(&value, ctx))
                    {
                        return false;
                    }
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
            let mut members = object.members();
            while let Some((property, value)) = members.next() {
                if let Some((name, node)) = self.properties.get_key_validator(property.as_ref()) {
                    let name_location = location.push(name.as_str());
                    node.validate(&value, &name_location, tracker, ctx)?;
                    // Patterns known to match this declared name; unfinished ones match again
                    if let Some(pattern_indices) =
                        self.property_pattern_indices.get(property.as_ref())
                    {
                        for &PatternIndex {
                            index: idx,
                            finished,
                        } in pattern_indices
                        {
                            if !finished
                                && !self.patterns[idx]
                                    .0
                                    .is_match_in(property.as_ref(), ctx, || MatchSite::Unlocated)
                            {
                                continue;
                            }
                            self.patterns[idx]
                                .1
                                .validate(&value, &name_location, tracker, ctx)?;
                        }
                    }
                } else {
                    // Unknown property - need runtime regex matching
                    let property_location = location.push(property.as_ref());
                    let mut has_match = false;
                    for (re, node) in &self.patterns {
                        if re.is_match_in(property.as_ref(), ctx, || MatchSite::Unlocated) {
                            has_match = true;
                            node.validate(&value, &property_location, tracker, ctx)?;
                        }
                    }
                    if !has_match {
                        let Some(node) = self.additional.node() else {
                            let unexpected = unexpected_names(property.as_ref(), members, |name| {
                                self.properties.get_key_validator(name).is_some()
                                    || matches_any(&self.patterns, name, ctx)
                            });
                            return Err(ValidationError::additional_properties(
                                self.sites.additional.location.clone(),
                                crate::paths::capture_evaluation_path(
                                    tracker,
                                    &self.sites.additional.location,
                                ),
                                location.into(),
                                instance.lazy_value(),
                                unexpected,
                            ));
                        };
                        node.validate(&value, &property_location, tracker, ctx)?;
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
        let mut unexpected = vec![];
        for (property, value) in object.members() {
            if let Some((name, node)) = self.properties.get_key_validator(property.as_ref()) {
                let name_location = location.push(name.as_str());
                node.collect_errors(&value, &name_location, tracker, ctx, errors);
                // Patterns known to match this declared name; unfinished ones match again
                if let Some(pattern_indices) = self.property_pattern_indices.get(property.as_ref())
                {
                    for &PatternIndex {
                        index: idx,
                        finished,
                    } in pattern_indices
                    {
                        if !finished
                            && !self.patterns[idx].0.is_match_in(
                                property.as_ref(),
                                ctx,
                                move || {
                                    MatchSite::located(
                                        self.patterns[idx].1.location(),
                                        self.sites.additional.base(),
                                        tracker,
                                        location,
                                    )
                                },
                            )
                        {
                            continue;
                        }
                        self.patterns[idx].1.collect_errors(
                            &value,
                            &name_location,
                            tracker,
                            ctx,
                            errors,
                        );
                    }
                }
            } else {
                // Unknown property - need runtime regex matching
                let mut has_match = false;
                for (re, node) in &self.patterns {
                    if re.is_match_in(property.as_ref(), ctx, move || {
                        MatchSite::located(
                            node.location(),
                            self.sites.additional.base(),
                            tracker,
                            location,
                        )
                    }) {
                        has_match = true;
                        node.collect_errors(
                            &value,
                            &location.push(property.as_ref()),
                            tracker,
                            ctx,
                            errors,
                        );
                    }
                }
                if !has_match {
                    if let Some(node) = self.additional.node() {
                        node.collect_errors(
                            &value,
                            &location.push(property.as_ref()),
                            tracker,
                            ctx,
                            errors,
                        );
                    } else {
                        unexpected.push(property.as_ref().to_owned());
                    }
                }
            }
        }
        if !unexpected.is_empty() {
            errors.push(ValidationError::additional_properties(
                self.sites.additional.location.clone(),
                crate::paths::capture_evaluation_path(tracker, &self.sites.additional.location),
                location.into(),
                instance.lazy_value(),
                unexpected,
            ));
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
        let Some(object) = instance.as_object() else {
            return self
                .sites
                .report_non_object(instance_location, tracker, ctx, children);
        };
        let mut units = ObjectUnits::new(object.len());
        for (property, value) in object.members() {
            let name = property.as_ref();
            let path = location.push(name);
            if let Some((declared, node)) = self.properties.get_key_validator(name) {
                let child = node.evaluate_instance_below(&value, &path, tracker, ctx);
                units.push_property(ctx, declared, child);
                // Patterns matching declared names are known ahead; only unfinished ones need a match.
                for &PatternIndex { index, finished } in self
                    .property_pattern_indices
                    .get(name)
                    .map_or(&[][..], |indices| &indices[..])
                {
                    let (pattern, node) = &self.patterns[index];
                    if !finished && !pattern.is_match_in(name, ctx, || MatchSite::Unlocated) {
                        continue;
                    }
                    let child = node.evaluate_instance_below(&value, &path, tracker, ctx);
                    units.push_pattern(ctx, index, name, child);
                }
                continue;
            }
            let mut matched = false;
            for (index, (pattern, node)) in self.patterns.iter().enumerate() {
                if pattern.is_match_in(name, ctx, || MatchSite::Unlocated) {
                    matched = true;
                    let child = node.evaluate_instance_below(&value, &path, tracker, ctx);
                    units.push_pattern(ctx, index, name, child);
                }
            }
            if !matched {
                if let Some(node) = self.additional.node() {
                    let child = node.evaluate_instance_below(&value, &path, tracker, ctx);
                    units.push_additional(ctx, name, child);
                } else {
                    units.push_rejected::<F>(ctx, &self.sites.additional, &value, &path, tracker);
                }
            }
        }
        units.report(
            &self.sites,
            self.additional.node().is_none(),
            instance_location,
            tracker,
            ctx,
            children,
        )
    }
}

macro_rules! try_compile {
    ($expr:expr) => {
        match $expr {
            Ok(result) => result,
            Err(error) => return Some(Err(error)),
        }
    };
}

/// A `patternProperties` pattern matched against a name from `properties` at build time.
#[derive(Clone, Copy)]
struct PatternIndex {
    index: usize,
    /// `false` when the engine could not finish the match, so validation matches again.
    finished: bool,
}

/// Pre-compute which `patternProperties` patterns match each property name from `properties`.
/// A match the engine cannot finish is kept with `finished: false`.
fn precompute_property_pattern_indices<R: RegexEngine, F: Json>(
    property_names: impl Iterator<Item = impl AsRef<str> + Clone + Into<String>>,
    patterns: &[(R, SchemaNode<F>)],
) -> AHashMap<String, Box<[PatternIndex]>> {
    let mut result = AHashMap::default();
    for prop_name in property_names {
        let matching_indices: Vec<PatternIndex> = patterns
            .iter()
            .enumerate()
            .filter_map(|(index, (re, _))| match re.is_match(prop_name.as_ref()) {
                Ok(true) => Some(PatternIndex {
                    index,
                    finished: true,
                }),
                Ok(false) => None,
                Err(_) => Some(PatternIndex {
                    index,
                    finished: false,
                }),
            })
            .collect();
        if !matching_indices.is_empty() {
            result.insert(prop_name.into(), matching_indices.into_boxed_slice());
        }
    }
    result
}

fn properties_not_an_object<'a, F: Json>(
    ctx: &compiler::Context<F>,
    properties: &'a Value,
) -> ValidationError<'a> {
    let location = ctx.location().join("properties");
    ValidationError::single_type_error(
        location.clone(),
        location,
        Location::new(),
        LazyInstance::Ready(Cow::Borrowed(properties)),
        JsonType::Object,
    )
}

/// Compiles `additionalProperties` beside `properties` alone.
fn compile_with_properties<'a, F: Json>(
    ctx: &compiler::Context<F>,
    properties: &'a Value,
    schema: &'a Value,
) -> CompilationResult<'a, F> {
    let Value::Object(map) = properties else {
        return Err(properties_not_an_object(ctx, properties));
    };
    if map.len() < HASHMAP_THRESHOLD {
        build_with_properties(ctx, compile_small_map(ctx, map)?, schema)
    } else {
        build_with_properties(ctx, compile_big_map(ctx, map)?, schema)
    }
}

fn build_with_properties<'a, M, F: Json>(
    ctx: &compiler::Context<F>,
    properties: M,
    schema: &'a Value,
) -> CompilationResult<'a, F>
where
    M: PropertiesValidatorsMap<F> + 'static,
{
    if let Value::Bool(false) = schema {
        return Ok(Box::new(AdditionalPropertiesNotEmptyValidator::new(
            FalseSchema,
            properties,
            ctx,
        )));
    }
    let kctx = ctx.new_at_location("additionalProperties");
    let node = compiler::compile(&kctx, kctx.as_resource_ref(schema))?;
    Ok(Box::new(AdditionalPropertiesNotEmptyValidator::new(
        node, properties, ctx,
    )))
}

/// The validator for the keywords the schema has beside `patternProperties`.
fn build_with_patterns<'a, A, R, F: Json>(
    ctx: &compiler::Context<F>,
    properties: Option<&'a Map<String, Value>>,
    patterns: Vec<(R, SchemaNode<F>)>,
    additional: A,
) -> CompilationResult<'a, F>
where
    A: AdditionalSchema<F> + 'static,
    R: PropertyPattern + 'static,
{
    let Some(map) = properties else {
        return Ok(Box::new(AdditionalPropertiesWithPatternsValidator {
            additional,
            patterns,
            sites: ObjectSites::new(ctx, false, true),
        }));
    };
    let property_pattern_indices = precompute_property_pattern_indices(map.keys(), &patterns);
    let sites = ObjectSites::new(ctx, true, true);
    if map.len() < HASHMAP_THRESHOLD {
        Ok(Box::new(
            AdditionalPropertiesWithPatternsNotEmptyValidator {
                additional,
                properties: compile_small_map(ctx, map)?,
                patterns,
                property_pattern_indices,
                sites,
            },
        ))
    } else {
        Ok(Box::new(
            AdditionalPropertiesWithPatternsNotEmptyValidator {
                additional,
                properties: compile_big_map(ctx, map)?,
                patterns,
                property_pattern_indices,
                sites,
            },
        ))
    }
}

/// Compiles `additionalProperties` beside `patternProperties`, whose patterns are compiled already.
fn compile_with_patterns<'a, R, F: Json>(
    ctx: &compiler::Context<F>,
    properties: Option<&'a Value>,
    patterns: Vec<(R, SchemaNode<F>)>,
    schema: &'a Value,
) -> Option<CompilationResult<'a, F>>
where
    R: PropertyPattern + 'static,
{
    let properties = match properties {
        Some(Value::Object(map)) => Some(map),
        Some(properties) => return Some(Err(properties_not_an_object(ctx, properties))),
        None => None,
    };
    if let Value::Bool(false) = schema {
        Some(build_with_patterns(ctx, properties, patterns, FalseSchema))
    } else {
        let kctx = ctx.new_at_location("additionalProperties");
        let node = try_compile!(compiler::compile(&kctx, kctx.as_resource_ref(schema)));
        Some(build_with_patterns(ctx, properties, patterns, node))
    }
}

#[inline]
pub(crate) fn compile<'a, F: Json>(
    ctx: &compiler::Context<F>,
    parent: &'a Map<String, Value>,
    schema: &'a Value,
) -> Option<CompilationResult<'a, F>> {
    if *schema == Value::Bool(true) {
        let declared = try_compile!(DeclaredBeside::new(ctx, parent));
        return Some(AdditionalPropertiesValidator::compile(
            schema, ctx, declared,
        ));
    }
    let properties = parent.get("properties");
    if let Some(patterns) = parent.get("patternProperties") {
        if let Value::Object(obj) = patterns {
            // `patternProperties` steps aside here, so this validator compiles its patterns
            match ctx.config().pattern_options() {
                PatternEngineOptions::FancyRegex { .. } => {
                    let patterns = compile_property_patterns(ctx, obj, |pattern| {
                        ctx.get_or_compile_regex(pattern)
                    });
                    compile_with_patterns(ctx, properties, try_compile!(patterns), schema)
                }
                PatternEngineOptions::Regex { .. } => {
                    let patterns = compile_property_patterns(ctx, obj, |pattern| {
                        ctx.get_or_compile_standard_regex(pattern)
                    });
                    compile_with_patterns(ctx, properties, try_compile!(patterns), schema)
                }
            }
        } else {
            let location = ctx.location().join("patternProperties");
            Some(Err(ValidationError::single_type_error(
                location.clone(),
                location,
                Location::new(),
                LazyInstance::Ready(Cow::Borrowed(patterns)),
                JsonType::Object,
            )))
        }
    } else {
        match schema {
            Value::Bool(false) => {
                if let Some(properties) = properties {
                    // Fuse `required`, which compiles under the validation vocabulary only
                    if let Some(Value::Array(required)) = parent.get("required").filter(|_| {
                        ctx.has_vocabulary(&Vocabulary::Validation)
                            && !ctx.is_keyword_overridden("required")
                    }) {
                        if required.len() == 1 {
                            if let Some(Value::String(req)) = required.first() {
                                if let Value::Object(map) = properties {
                                    return if map.len() < HASHMAP_THRESHOLD {
                                        Some(
                                            AdditionalPropertiesNotEmptyFalseWithRequired1Validator::<
                                                SmallValidatorsMap<F>,
                                            >::compile(
                                                map, ctx, req.clone()
                                            ),
                                        )
                                    } else {
                                        Some(
                                            AdditionalPropertiesNotEmptyFalseWithRequired1Validator::<
                                                BigValidatorsMap<F>,
                                            >::compile(
                                                map, ctx, req.clone()
                                            ),
                                        )
                                    };
                                }
                            }
                        }
                    }
                    if let (Some(required), Value::Object(map)) =
                        (required::checked_by_closed_object(ctx, parent), properties)
                    {
                        return Some(if map.len() < HASHMAP_THRESHOLD {
                            AdditionalPropertiesNotEmptyFalseWithRequiredValidator::<
                                SmallValidatorsMap<F>,
                            >::compile(map, ctx, required)
                        } else {
                            AdditionalPropertiesNotEmptyFalseWithRequiredValidator::<
                                BigValidatorsMap<F>,
                            >::compile(map, ctx, required)
                        });
                    }
                    Some(compile_with_properties(ctx, properties, schema))
                } else {
                    let location = ctx.location().join("additionalProperties");
                    Some(AdditionalPropertiesFalseValidator::compile(ctx, location))
                }
            }
            _ => {
                if let Some(properties) = properties {
                    Some(compile_with_properties(ctx, properties, schema))
                } else {
                    Some(AdditionalPropertiesValidator::compile(
                        schema,
                        ctx,
                        NoneDeclared,
                    ))
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use crate::{
        error::ValidationErrorKind, properties::HASHMAP_THRESHOLD, tests_util, PatternOptions,
    };
    use serde_json::{json, Map, Value};
    use test_case::test_case;

    #[test_case(&json!({"ab": 1}), true ; "covered key")]
    #[test_case(&json!({"ab": "x"}), false ; "covered key with invalid value")]
    fn no_whitespace_pattern_beside_additional_properties_false(instance: &Value, expected: bool) {
        let schema = json!({
            "patternProperties": {"^\\S*$": {"type": "integer"}},
            "additionalProperties": false
        });
        assert_eq!(
            crate::validator_for(&schema)
                .expect("schema compiles")
                .is_valid(instance),
            expected
        );
    }

    // `properties` + `additionalProperties: false` + one `required` name. `a`..`e` are five
    // container members, one more than `is_valid` holds back.
    fn fused_required_schema() -> Value {
        json!({
            "additionalProperties": false,
            "required": ["id"],
            "properties": {
                "id": {"type": "integer"},
                "a": {"type": "array"},
                "b": {"type": "array"},
                "c": {"type": "array"},
                "d": {"type": "array"},
                "e": {"type": "array"},
            }
        })
    }

    #[test_case(&json!({"a": [], "b": [], "c": [], "d": [], "e": {}, "id": 1}); "invalid container past the held-back ones")]
    fn fused_required_invalid(instance: &Value) {
        tests_util::is_not_valid(&fused_required_schema(), instance);
    }

    fn schema_5() -> Value {
        // For `AdditionalPropertiesWithPatternsNotEmptyValidator`
        json!({
            "additionalProperties": {"type": "integer"},
            "properties": {
                "foo": {"type": "string"},
                "barbaz": {"type": "integer", "multipleOf": 3},
            },
            "patternProperties": {
                "^bar": {"type": "integer", "minimum": 5},
                "spam$": {"type": "integer", "maximum": 10},
            }
        })
    }

    // `properties.barbaz` - valid; `patternProperties.^bar` - invalid
    #[test_case(&json!({"barbaz": 3}), &["3 is less than the minimum of 5"], &["/patternProperties/^bar/minimum"])]
    fn schema_5_invalid(instance: &Value, expected: &[&str], locations: &[&str]) {
        let schema = schema_5();
        tests_util::is_not_valid(&schema, instance);
        tests_util::expect_errors(&schema, instance, expected);
        tests_util::assert_locations(&schema, instance, locations);
    }

    fn schema_6() -> Value {
        // For `AdditionalPropertiesWithPatternsValidator`
        json!({
            "additionalProperties": {"type": "integer"},
            "patternProperties": {
                "^bar": {"type": "integer", "minimum": 5},
                "spam$": {"type": "integer", "maximum": 10},
            }
        })
    }

    // Match `patternProperties.spam$`
    #[test_case(&json!({"spam": 7}))]
    fn schema_6_valid(instance: &Value) {
        let schema = schema_6();
        tests_util::is_valid(&schema, instance);
    }

    // `patternProperties` - `bar` is valid, `spam` is invalid
    #[test_case(&json!({"bar": 6, "spam": 11}), &["11 is greater than the maximum of 10"], &["/patternProperties/spam$/maximum"])]
    // `patternProperties.^bar` - (should be >=5), but valid for `patternProperties.spam$`
    #[test_case(&json!({"barspam": 4}), &["4 is less than the minimum of 5"], &["/patternProperties/^bar/minimum"])]
    fn schema_6_invalid(instance: &Value, expected: &[&str], locations: &[&str]) {
        let schema = schema_6();
        tests_util::is_not_valid(&schema, instance);
        tests_util::expect_errors(&schema, instance, expected);
        tests_util::assert_locations(&schema, instance, locations);
    }

    // Test fused validator with properties + additionalProperties: false + single required
    #[test]
    fn fused_additional_properties_false_with_required_1() {
        let schema = json!({
            "properties": {
                "id": {"type": "string"},
                "name": {"type": "string"}
            },
            "additionalProperties": false,
            "required": ["id"]
        });
        let validator = crate::validator_for(&schema).unwrap();

        // Valid: has required and valid additional
        assert!(validator.is_valid(&json!({"id": "123"})));
        assert!(validator.is_valid(&json!({"id": "123", "name": "test"})));

        // Invalid: missing required
        assert!(!validator.is_valid(&json!({})));
        assert!(!validator.is_valid(&json!({"name": "test"})));

        // Invalid: has additional property
        assert!(!validator.is_valid(&json!({"id": "123", "extra": "val"})));

        // Invalid: wrong type for property
        assert!(!validator.is_valid(&json!({"id": 123})));

        // Non-object passes
        assert!(validator.is_valid(&json!("string")));
        assert!(validator.is_valid(&json!([1, 2, 3])));
    }

    const NOT_STRING: &str = "1 is not of type \"string\"";
    const NOT_INTEGER: &str = "\"x\" is not of type \"integer\"";
    const EXTRA: &str = "Additional properties are not allowed ('extra' was unexpected)";

    // `required` is inert, while `properties` and `additionalProperties` still apply.
    #[test_case(&json!({"properties": {"a": {}}, "additionalProperties": false, "required": ["b"]}); "one name")]
    fn additional_properties_without_validation_vocabulary(schema: &Value) {
        let instances = [json!({}), json!({"a": 1}), json!({"x": 1})];
        assert_eq!(
            tests_util::outcomes_with_only_vocabulary("applicator", schema, &instances),
            [
                (true, Vec::new()),
                (true, Vec::new()),
                (
                    false,
                    vec![(
                        "/additionalProperties".to_string(),
                        "Additional properties are not allowed ('x' was unexpected)".to_string()
                    )]
                ),
            ]
        );
    }

    // `required` names checked in the closed object's own pass, below and past the bucket threshold.
    #[test_case(&json!({"properties": {"a": {}, "b": {}, "c": {}}, "additionalProperties": false, "required": ["a", "b"]}), &json!({"a": 1, "b": 2}), true; "small, required present")]
    #[test_case(&json!({"properties": {"a": {}, "b": {}, "c": {}}, "additionalProperties": false, "required": ["a", "b"]}), &json!({"a": 1, "b": 2, "x": 3}), false; "small, undeclared member")]
    #[test_case(&json!({"properties": {"a": {}, "b": {}, "c": {}}, "additionalProperties": false, "required": ["a", "b"]}), &json!(1), true; "small, not an object")]
    #[test_case(&with_many_properties(json!({"additionalProperties": false, "required": ["p1", "p2"]})), &json!({"p1": 1, "p2": 2}), true; "big, required present")]
    #[test_case(&with_many_properties(json!({"additionalProperties": false, "required": ["p1", "p2"]})), &json!({"p1": 1, "p3": 2}), false; "big, required missing")]
    fn closed_object_checks_required(schema: &Value, instance: &Value, valid: bool) {
        tests_util::assert_validity(schema, instance, valid);
    }

    // Past 64 `required` names the walk has no bit for each, so `required` checks them itself.
    #[test_case(65, true; "all present")]
    #[test_case(64, false; "last missing")]
    fn closed_object_with_more_required_names_than_bits(present: usize, valid: bool) {
        let properties: Map<String, Value> =
            (0..66).map(|idx| (format!("p{idx}"), json!({}))).collect();
        let required: Vec<Value> = (0..65).map(|idx| json!(format!("p{idx}"))).collect();
        let schema =
            json!({"properties": properties, "additionalProperties": false, "required": required});
        let instance = Value::Object(
            (0..present)
                .map(|idx| (format!("p{idx}"), json!(1)))
                .collect(),
        );
        tests_util::assert_validity(&schema, &instance, valid);
    }

    /// Adds enough integer `properties` for them to be looked up in buckets.
    fn with_many_properties(mut schema: Value) -> Value {
        let properties: Map<String, Value> = (0..HASHMAP_THRESHOLD)
            .map(|idx| (format!("p{idx}"), json!({"type": "integer"})))
            .collect();
        schema["properties"] = Value::Object(properties);
        schema
    }

    fn regex_engine_options() -> [crate::ValidationOptions<'static>; 2] {
        [
            crate::options().with_pattern_options(PatternOptions::fancy_regex()),
            crate::options().with_pattern_options(PatternOptions::regex()),
        ]
    }

    #[test_case(
        &with_many_properties(json!({"additionalProperties": false, "required": ["p1"]})),
        &json!({"p0": "x", "extra": 1}),
        Some("\"p1\" is a required property"),
        &[
            ("\"p1\" is a required property", "", "/required"),
            (NOT_INTEGER, "/p0", "/properties/p0/type"),
            (EXTRA, "", "/additionalProperties"),
        ];
        "many properties, false and required invalid"
    )]
    #[test_case(
        &json!({"patternProperties": {"^x": {"type": "string"}}, "additionalProperties": {"type": "string"}}),
        &json!({"x1": 1, "extra": 1}),
        Some(NOT_STRING),
        &[(NOT_STRING, "/extra", "/additionalProperties/type"), (NOT_STRING, "/x1", "/patternProperties/^x/type")];
        "patterns and schema"
    )]
    fn on_both_regex_engines(
        schema: &Value,
        instance: &Value,
        first: Option<&str>,
        expected: &[(&str, &str, &str)],
    ) {
        let expected: Vec<_> = expected
            .iter()
            .map(|(message, instance_path, schema_path)| {
                (
                    (*message).to_string(),
                    (*instance_path).to_string(),
                    (*schema_path).to_string(),
                )
            })
            .collect();
        for options in regex_engine_options() {
            let validator = options.build(schema).expect("Invalid schema");
            let errors: Vec<_> = validator
                .iter_errors(instance)
                .map(|error| {
                    (
                        error.to_string(),
                        error.instance_path().to_string(),
                        error.schema_path().to_string(),
                    )
                })
                .collect();
            assert_eq!(
                (
                    validator.is_valid(instance),
                    validator
                        .validate(instance)
                        .err()
                        .map(|error| error.to_string()),
                    errors
                ),
                (first.is_none(), first.map(str::to_string), expected.clone())
            );
        }
    }

    // With `backtrack_limit(1)` the match of `(?<=ab)c` against "abc" does not finish, so neither the
    // schema nor its negation is known to accept the instance.
    #[test_case(&json!({}); "schema")]
    fn negation_over_an_unfinished_match_of_a_declared_name(additional: &Value) {
        let schema = json!({
            "not": {
                "properties": {"abc": true},
                "patternProperties": {"(?<=ab)c": {"type": "integer"}},
                "additionalProperties": additional,
            }
        });
        let validator = crate::options()
            .with_pattern_options(PatternOptions::fancy_regex().backtrack_limit(1))
            .build(&schema)
            .expect("Invalid schema");
        assert!(!validator.is_valid(&json!({"abc": "x"})));
    }

    #[test_case(&json!({"additionalProperties": 5}), "5 is not of types \"boolean\", \"object\"", "/additionalProperties"; "not schema")]
    #[test_case(&json!({"patternProperties": 5, "additionalProperties": false}), "5 is not of type \"object\"", "/patternProperties"; "pattern properties not object")]
    #[test_case(&json!({"properties": 5, "patternProperties": {"a": {}}, "additionalProperties": {}}), "5 is not of type \"object\"", "/properties"; "properties not object with patterns and schema")]
    #[test_case(&json!({"properties": 5, "additionalProperties": false, "required": ["a"]}), "5 is not of type \"object\"", "/properties"; "properties not object with one required name")]
    fn malformed(schema: &Value, message: &str, location: &str) {
        for options in regex_engine_options() {
            tests_util::assert_compile_error_with(&options, schema, message, location);
        }
    }

    // Each keyword reports its own unit, as it would without the validators fused; `false` fails
    // each extra member.
    #[test_case(
        &json!({"patternProperties": {"^b": {}}, "additionalProperties": {"type": "string"}}),
        &json!({"bb": 1, "c": 2}),
        &[
            " @ FAIL",
            "  /patternProperties @ ok ann=[\"bb\"]",
            "    /patternProperties/^b @/bb ok",
            "  /additionalProperties @ FAIL dropped=[\"c\"]",
            "    /additionalProperties @/c FAIL",
            "      /additionalProperties/type @/c FAIL err=type",
        ] ; "patterns and schema"
    )]
    #[test_case(
        &json!({"patternProperties": {"^b": {}, "^c+$": {}}, "additionalProperties": true}),
        &json!({"a": 1, "bb": 2, "cc": 3}),
        &[
            " @ ok",
            "  /patternProperties @ ok ann=[\"bb\",\"cc\"]",
            "    /patternProperties/^b @/bb ok",
            "    /patternProperties/^c+$ @/cc ok",
            "  /additionalProperties @ ok ann=[\"a\"]",
            "    /additionalProperties @/a ok",
        ] ; "patterns and true"
    )]
    #[test_case(
        &json!({"items": true, "propertyNames": true, "required": []}),
        &json!([1]),
        &[
            " @ ok",
            "  /required @ ok",
            "  /propertyNames @ ok",
            "  /items @ ok ann=true",
            "    /items @/0 ok",
        ] ; "several keywords with true"
    )]
    fn fused_evaluate_reports_each_keyword(schema: &Value, instance: &Value, expected: &[&str]) {
        assert_eq!(tests_util::evaluation_outline(schema, instance), expected);
    }

    #[test_case(&json!({"additionalProperties": false}); "false alone")]
    #[test_case(&json!({"patternProperties": {"^a": {}}, "additionalProperties": false}); "false beside patternProperties")]
    fn non_objects_are_accepted(schema: &Value) {
        tests_util::is_valid(schema, &json!(["a"]));
    }

    #[test_case(&json!({"additionalProperties": false}), "'a', 'b', 'c'"; "false alone")]
    #[test_case(&json!({"properties": {"b": {}}, "additionalProperties": false}), "'a', 'c'"; "beside properties")]
    #[test_case(&json!({"patternProperties": {"^b": {}}, "additionalProperties": false}), "'a', 'c'"; "beside patternProperties")]
    #[test_case(&json!({"properties": {"b": {}}, "patternProperties": {"^d": {}}, "additionalProperties": false}), "'a', 'c'"; "beside a matching property and patternProperties")]
    #[test_case(&json!({"properties": {"d": {}}, "patternProperties": {"^b": {}}, "additionalProperties": false}), "'a', 'c'"; "beside properties and a matching pattern")]
    fn false_reports_every_unexpected_property(schema: &Value, names: &str) {
        let validator = crate::validator_for(schema).expect("Invalid schema");
        let instance = json!({"a": 1, "b": 2, "c": 3});
        let message = format!("Additional properties are not allowed ({names} were unexpected)");
        let first = validator.validate(&instance).expect_err("Should fail");
        assert_eq!(first.to_string(), message);
        assert!(matches!(
            first.kind(),
            ValidationErrorKind::AdditionalProperties { .. }
        ));
        assert_eq!(first.instance().as_ref(), &instance);
        let errors: Vec<_> = validator
            .iter_errors(&instance)
            .map(|error| {
                (
                    error.to_string(),
                    error.instance_path().to_string(),
                    error.schema_path().to_string(),
                )
            })
            .collect();
        assert_eq!(
            errors,
            [(message, String::new(), "/additionalProperties".to_string(),)]
        );
    }
}
