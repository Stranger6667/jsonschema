use crate::LazyInstance;
use std::borrow::Cow;

use crate::{
    compiler,
    error::ValidationError,
    evaluation::{Annotations, ChildList, ErrorDescription, InstancePosition},
    keywords::{
        helpers::{unit, unit_over, SchemaSite},
        required::CheckedBySiblingValidator,
        BoxedValidator, BuiltinKeyword, CompilationResult,
    },
    node::SchemaNode,
    paths::{LazyLocation, Location, RefTracker},
    properties::{
        compile_big_map, scan_members, BigValidatorsMap, KeyHead, NameLengths,
        PropertiesValidatorsMap as _, PropertyName, HASHMAP_THRESHOLD,
    },
    types::JsonType,
    validator::{EvaluationResult, Validate, ValidationContext},
    Json, Node, Object, SerdeJson,
};
use referencing::{Draft, Vocabulary};
use serde_json::{Map, Value};

use super::all_of::ObjectPart;

pub(crate) struct SmallPropertiesValidator<F: Json = SerdeJson> {
    pub(crate) properties: Vec<(PropertyName, F::PreparedKey, SchemaNode<F>)>,
    lengths: NameLengths,
}

pub(crate) struct BigPropertiesValidator<F: Json = SerdeJson> {
    pub(crate) properties: BigValidatorsMap<F>,
}

/// `properties` fused with a two-name `required`, checked in one pass over the object.
pub(crate) struct SmallPropertiesWithRequired2Validator<F: Json = SerdeJson> {
    pub(crate) properties: Vec<(PropertyName, F::PreparedKey, SchemaNode<F>)>,
    first: PropertyName,
    first_key: F::PreparedKey,
    second: PropertyName,
    second_key: F::PreparedKey,
    required: SchemaSite,
    properties_site: SchemaSite,
}

impl SmallPropertiesValidator {
    #[inline]
    pub(crate) fn compile<'a, F: Json>(
        ctx: &compiler::Context<F>,
        map: &'a Map<String, Value>,
    ) -> CompilationResult<'a, F> {
        Ok(Box::new(SmallPropertiesValidator::new(ctx, map)?))
    }
}

impl<F: Json> SmallPropertiesValidator<F> {
    pub(crate) fn new<'a>(
        ctx: &compiler::Context<F>,
        map: &'a Map<String, Value>,
    ) -> Result<Self, ValidationError<'a>> {
        let ctx = ctx.new_at_location("properties");
        let mut properties = Vec::with_capacity(map.len());
        for (key, subschema) in map {
            let ctx = ctx.new_at_location(key.as_str());
            properties.push((
                PropertyName::new(key),
                F::prepare_key(key),
                compiler::compile(&ctx, ctx.as_resource_ref(subschema))?,
            ));
        }
        Ok(SmallPropertiesValidator {
            properties,
            lengths: NameLengths::of(map.keys().map(String::as_str)),
        })
    }

    /// The subschema declared for `name`, if any.
    #[inline]
    pub(crate) fn find(&self, name: &str) -> Option<&SchemaNode<F>> {
        if !self.lengths.may_contain(name.len()) {
            return None;
        }
        let head = KeyHead::of(name);
        self.properties
            .iter()
            .find(|(prop_name, _, _)| prop_name.matches(head, name))
            .map(|(_, _, node)| node)
    }
}

/// The `properties` that a sibling `unevaluatedProperties` checks in its own walk: a few names
/// compiled the plain way, next to an `unevaluatedProperties` that compiles to a validator. Both
/// keywords compile from this, so `properties` skips a name only where `unevaluatedProperties`
/// checks it.
pub(crate) fn checked_by_unevaluated<'a, F: Json>(
    ctx: &compiler::Context<F>,
    parent: &'a Map<String, Value>,
) -> Option<&'a Map<String, Value>> {
    let Some(Value::Object(properties)) = parent.get("properties") else {
        return None;
    };
    let unevaluated_compiles = match ctx.draft() {
        Draft::Draft201909 => true,
        Draft::Draft202012 | Draft::Unknown => ctx.has_vocabulary(&Vocabulary::Unevaluated),
        _ => false,
    };
    (unevaluated_compiles
        && ctx.has_vocabulary(&Vocabulary::Applicator)
        && matches!(
            parent.get("unevaluatedProperties"),
            Some(Value::Bool(false) | Value::Object(_))
        )
        && !parent.contains_key("additionalProperties")
        && properties.len() < HASHMAP_THRESHOLD
        && extract_required2(ctx, parent).is_none()
        && !ctx.is_keyword_overridden("properties")
        && !ctx.is_keyword_overridden("unevaluatedProperties"))
    .then_some(properties)
}

impl BigPropertiesValidator {
    #[inline]
    pub(crate) fn compile<'a, F: Json>(
        ctx: &compiler::Context<F>,
        map: &'a Map<String, Value>,
    ) -> CompilationResult<'a, F> {
        Ok(Box::new(BigPropertiesValidator {
            properties: compile_big_map(ctx, map)?,
        }))
    }
}

impl SmallPropertiesWithRequired2Validator {
    #[inline]
    pub(crate) fn compile<'a, F: Json>(
        ctx: &compiler::Context<F>,
        map: &'a Map<String, Value>,
        first: &str,
        second: &str,
    ) -> CompilationResult<'a, F> {
        let pctx = ctx.new_at_location("properties");
        let mut properties = Vec::with_capacity(map.len());
        for (key, subschema) in map {
            let kctx = pctx.new_at_location(key.as_str());
            properties.push((
                PropertyName::new(key),
                F::prepare_key(key),
                compiler::compile(&kctx, kctx.as_resource_ref(subschema))?,
            ));
        }
        Ok(Box::new(SmallPropertiesWithRequired2Validator {
            properties,
            first_key: F::prepare_key(first),
            second_key: F::prepare_key(second),
            first: PropertyName::new(first),
            second: PropertyName::new(second),
            required: SchemaSite::new(ctx, ctx.keyword_location(BuiltinKeyword::Required)),
            properties_site: SchemaSite::new(ctx, ctx.keyword_location(BuiltinKeyword::Properties)),
        }))
    }
}

impl<F: Json> Validate<F> for SmallPropertiesValidator<F> {
    fn collect_object_part<'a>(&'a self, part: &mut ObjectPart<'a, F>) -> bool {
        part.properties.extend(
            self.properties
                .iter()
                .map(|(name, _, node)| (name.as_str(), node)),
        );
        true
    }

    fn is_valid(&self, instance: &F::Node<'_>, ctx: &mut ValidationContext) -> bool {
        let Some(object) = instance.as_object() else {
            return true;
        };
        // Short instance in one pass, wide instance via targeted lookups.
        if scan_members::<F>(object.len(), self.properties.len()) {
            for (name, value) in object.members() {
                let name = name.as_ref();
                if !self.lengths.may_contain(name.len()) {
                    continue;
                }
                let head = KeyHead::of(name);
                for (prop_name, _, node) in &self.properties {
                    if prop_name.matches(head, name) {
                        if !node.is_valid_child(&value, ctx) {
                            return false;
                        }
                        break;
                    }
                }
            }
        } else {
            for (_, key, node) in &self.properties {
                if let Some(prop) = object.get(key) {
                    if !node.is_valid_child(&prop, ctx) {
                        return false;
                    }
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
        let Some(object) = instance.as_object() else {
            return Ok(());
        };
        if scan_members::<F>(object.len(), self.properties.len()) {
            for (name, value) in object.members() {
                let name = name.as_ref();
                let head = KeyHead::of(name);
                for (prop_name, _, node) in &self.properties {
                    if prop_name.matches(head, name) {
                        node.validate(&value, &location.push(name), tracker, ctx)?;
                        break;
                    }
                }
            }
        } else {
            for (name, key, node) in &self.properties {
                if let Some(prop) = object.get(key) {
                    node.validate(&prop, &location.push(name.as_str()), tracker, ctx)?;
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
        if scan_members::<F>(object.len(), self.properties.len()) {
            for (name, value) in object.members() {
                let name = name.as_ref();
                let head = KeyHead::of(name);
                for (prop_name, _, node) in &self.properties {
                    if prop_name.matches(head, name) {
                        let instance_path = location.push(name);
                        node.collect_errors(&value, &instance_path, tracker, ctx, errors);
                        break;
                    }
                }
            }
        } else {
            for (name, key, node) in &self.properties {
                if let Some(prop) = object.get(key) {
                    let instance_path = location.push(name.as_str());
                    node.collect_errors(&prop, &instance_path, tracker, ctx, errors);
                }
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
        let mut matched_props = Vec::with_capacity(object.len().min(self.properties.len()));
        let mut children = ChildList::default();
        if scan_members::<F>(object.len(), self.properties.len()) {
            for (name, value) in object.members() {
                let name = name.as_ref();
                let head = KeyHead::of(name);
                for (prop_name, _, node) in &self.properties {
                    if prop_name.matches(head, name) {
                        let path = location.push(name);
                        matched_props.push(prop_name.shared());
                        let child = node.evaluate_instance_below(&value, &path, tracker, ctx);
                        children.push(ctx.arena(), child);
                        break;
                    }
                }
            }
        } else {
            for (prop_name, key, node) in &self.properties {
                if let Some(prop) = object.get(key) {
                    let path = location.push(prop_name.as_str());
                    matched_props.push(prop_name.shared());
                    let child = node.evaluate_instance_below(&prop, &path, tracker, ctx);
                    children.push(ctx.arena(), child);
                }
            }
        }
        let mut application = EvaluationResult::from_children(children);
        application.annotate(Annotations::declared(matched_props));
        application
    }
}

impl<F: Json> SmallPropertiesWithRequired2Validator<F> {
    #[cold]
    #[inline(never)]
    fn missing_property_error<'i>(
        &self,
        key: &PropertyName,
        instance: &F::Node<'i>,
        location: &LazyLocation,
        tracker: Option<&RefTracker>,
    ) -> ValidationError<'i> {
        ValidationError::required(
            self.required.location.clone(),
            crate::paths::capture_evaluation_path(tracker, &self.required.location),
            location.into(),
            instance.lazy_value(),
            Value::String(key.as_str().to_owned()),
        )
        .with_absolute_keyword_location(self.required.absolute_location().cloned())
    }

    fn check_required<'i, O: Object<'i, F>>(
        &self,
        instance: &F::Node<'i>,
        object: &O,
        location: &LazyLocation,
        tracker: Option<&RefTracker>,
    ) -> Result<(), ValidationError<'i>> {
        if object.get(&self.first_key).is_none() {
            return Err(self.missing_property_error(&self.first, instance, location, tracker));
        }
        if object.get(&self.second_key).is_none() {
            return Err(self.missing_property_error(&self.second, instance, location, tracker));
        }
        Ok(())
    }
}

impl<F: Json> Validate<F> for SmallPropertiesWithRequired2Validator<F> {
    fn collect_object_part<'a>(&'a self, part: &mut ObjectPart<'a, F>) -> bool {
        part.properties.extend(
            self.properties
                .iter()
                .map(|(name, _, node)| (name.as_str(), node)),
        );
        part.required.push(self.first.as_str());
        part.required.push(self.second.as_str());
        true
    }

    fn is_valid(&self, instance: &F::Node<'_>, ctx: &mut ValidationContext) -> bool {
        let Some(object) = instance.as_object() else {
            return true;
        };
        if object.len() < 2 {
            return false;
        }
        if scan_members::<F>(object.len(), self.properties.len()) {
            // One pass validates matching properties and confirms both required keys.
            let mut seen_first = false;
            let mut seen_second = false;
            for (name, value) in object.members() {
                let name = name.as_ref();
                let head = KeyHead::of(name);
                if self.first.matches(head, name) {
                    seen_first = true;
                } else if self.second.matches(head, name) {
                    seen_second = true;
                }
                for (prop_name, _, node) in &self.properties {
                    if prop_name.matches(head, name) {
                        if !node.is_valid_child(&value, ctx) {
                            return false;
                        }
                        break;
                    }
                }
            }
            seen_first && seen_second
        } else {
            if object.get(&self.first_key).is_none() || object.get(&self.second_key).is_none() {
                return false;
            }
            for (_, key, node) in &self.properties {
                if let Some(prop) = object.get(key) {
                    if !node.is_valid_child(&prop, ctx) {
                        return false;
                    }
                }
            }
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
        let Some(object) = instance.as_object() else {
            return Ok(());
        };
        if scan_members::<F>(object.len(), self.properties.len()) {
            // One pass validates matching properties and confirms both required keys.
            let mut seen_first = false;
            let mut seen_second = false;
            for (name, value) in object.members() {
                let name = name.as_ref();
                let head = KeyHead::of(name);
                if self.first.matches(head, name) {
                    seen_first = true;
                } else if self.second.matches(head, name) {
                    seen_second = true;
                }
                for (prop_name, _, node) in &self.properties {
                    if prop_name.matches(head, name) {
                        if let Err(error) =
                            node.validate(&value, &location.push(name), tracker, ctx)
                        {
                            // A missing required name is reported before a property error.
                            self.check_required(instance, &object, location, tracker)?;
                            return Err(error);
                        }
                        break;
                    }
                }
            }
            if !seen_first {
                return Err(self.missing_property_error(&self.first, instance, location, tracker));
            }
            if !seen_second {
                return Err(self.missing_property_error(&self.second, instance, location, tracker));
            }
        } else {
            self.check_required(instance, &object, location, tracker)?;
            for (name, key, node) in &self.properties {
                if let Some(prop) = object.get(key) {
                    node.validate(&prop, &location.push(name.as_str()), tracker, ctx)?;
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
        if scan_members::<F>(object.len(), self.properties.len()) {
            // One pass collects property errors and confirms both required keys.
            let start = errors.len();
            let mut seen_first = false;
            let mut seen_second = false;
            for (name, value) in object.members() {
                let name = name.as_ref();
                let head = KeyHead::of(name);
                if self.first.matches(head, name) {
                    seen_first = true;
                } else if self.second.matches(head, name) {
                    seen_second = true;
                }
                for (prop_name, _, node) in &self.properties {
                    if prop_name.matches(head, name) {
                        let instance_path = location.push(name);
                        node.collect_errors(&value, &instance_path, tracker, ctx, errors);
                        break;
                    }
                }
            }
            // Missing required names are reported before property errors.
            if !seen_second {
                errors.insert(
                    start,
                    self.missing_property_error(&self.second, instance, location, tracker),
                );
            }
            if !seen_first {
                errors.insert(
                    start,
                    self.missing_property_error(&self.first, instance, location, tracker),
                );
            }
        } else {
            if object.get(&self.first_key).is_none() {
                errors.push(self.missing_property_error(&self.first, instance, location, tracker));
            }
            if object.get(&self.second_key).is_none() {
                errors.push(self.missing_property_error(&self.second, instance, location, tracker));
            }
            for (name, key, node) in &self.properties {
                if let Some(prop) = object.get(key) {
                    let instance_path = location.push(name.as_str());
                    node.collect_errors(&prop, &instance_path, tracker, ctx, errors);
                }
            }
        }
    }

    fn reports_units(&self) -> bool {
        true
    }

    // `required` reports its unit before `properties`, as when they are not fused.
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
            for site in [&self.required, &self.properties_site] {
                let node = unit(site, None, instance_location, tracker, ctx);
                children.push(ctx.arena(), node);
            }
            return false;
        };
        let mut errors = Vec::new();
        for (name, key) in [
            (&self.first, &self.first_key),
            (&self.second, &self.second_key),
        ] {
            if object.get(key).is_none() {
                errors.push(ErrorDescription::from_validation_error(
                    &self.missing_property_error(name, instance, location, tracker),
                ));
            }
        }
        let mut invalid = !errors.is_empty();
        let node = unit_over(
            &self.required,
            errors,
            None,
            ChildList::default(),
            instance_location,
            tracker,
            ctx,
        );
        children.push(ctx.arena(), node);
        let mut matched_props = Vec::with_capacity(object.len().min(self.properties.len()));
        let mut members = ChildList::default();
        if scan_members::<F>(object.len(), self.properties.len()) {
            for (name, value) in object.members() {
                let name = name.as_ref();
                let head = KeyHead::of(name);
                for (prop_name, _, node) in &self.properties {
                    if prop_name.matches(head, name) {
                        let path = location.push(name);
                        matched_props.push(prop_name.shared());
                        let child = node.evaluate_instance_below(&value, &path, tracker, ctx);
                        members.push(ctx.arena(), child);
                        break;
                    }
                }
            }
        } else {
            for (prop_name, key, node) in &self.properties {
                if let Some(prop) = object.get(key) {
                    let path = location.push(prop_name.as_str());
                    matched_props.push(prop_name.shared());
                    let child = node.evaluate_instance_below(&prop, &path, tracker, ctx);
                    members.push(ctx.arena(), child);
                }
            }
        }
        invalid |= !members.all_valid();
        let node = unit_over(
            &self.properties_site,
            Vec::new(),
            Some(Annotations::declared(matched_props)),
            members,
            instance_location,
            tracker,
            ctx,
        );
        children.push(ctx.arena(), node);
        invalid
    }
}

impl<F: Json> Validate<F> for BigPropertiesValidator<F> {
    fn collect_object_part<'a>(&'a self, part: &mut ObjectPart<'a, F>) -> bool {
        part.properties.extend(
            self.properties
                .entries
                .iter()
                .map(|(name, node)| (name.as_str(), node)),
        );
        true
    }

    fn is_valid(&self, instance: &F::Node<'_>, ctx: &mut ValidationContext) -> bool {
        if let Some(object) = instance.as_object() {
            for (name, prop) in object.members() {
                if let Some(node) = self.properties.get_validator(name.as_ref()) {
                    if !node.is_valid_child(&prop, ctx) {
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
            for (name, value) in object.members() {
                if let Some(node) = self.properties.get_validator(name.as_ref()) {
                    node.validate(&value, &location.push(name.as_ref()), tracker, ctx)?;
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
        for (name, prop) in object.members() {
            if let Some(node) = self.properties.get_validator(name.as_ref()) {
                let instance_path = location.push(name.as_ref());
                node.collect_errors(&prop, &instance_path, tracker, ctx, errors);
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
        if let Some(object) = instance.as_object() {
            let mut matched_props =
                Vec::with_capacity(object.len().min(self.properties.entries.len()));
            let mut children = ChildList::default();
            for (name, prop) in object.members() {
                if let Some((prop_name, node)) = self.properties.find(name.as_ref()) {
                    let path = location.push(name.as_ref());
                    matched_props.push(prop_name.shared());
                    let child = node.evaluate_instance_below(&prop, &path, tracker, ctx);
                    children.push(ctx.arena(), child);
                }
            }
            let mut application = EvaluationResult::from_children(children);
            application.annotate(Annotations::declared(matched_props));
            application
        } else {
            EvaluationResult::valid_empty()
        }
    }
}

/// Whether `parent` has a keyword ordered between `required` and `properties`, whose unit a
/// validator reporting both would put after `required`.
pub(crate) fn has_keyword_between_required_and_properties(parent: &Map<String, Value>) -> bool {
    [
        "dependentRequired",
        "pattern",
        "format",
        "contentEncoding",
        "contentMediaType",
        "contentSchema",
        "uniqueItems",
    ]
    .iter()
    .any(|keyword| parent.contains_key(*keyword))
}

/// The two `required` names, when `properties` can fuse with them.
fn extract_required2<'a, F: Json>(
    ctx: &compiler::Context<F>,
    parent: &'a Map<String, Value>,
) -> Option<(&'a str, &'a str)> {
    // `required` compiles under the validation vocabulary only
    if !ctx.has_vocabulary(&Vocabulary::Validation) {
        return None;
    }
    if has_keyword_between_required_and_properties(parent) {
        return None;
    }
    // No patternProperties (uses separate validator paths)
    if parent.contains_key("patternProperties") {
        return None;
    }
    if ctx.is_keyword_overridden("required") {
        return None;
    }
    // `required::compile` keeps its own validator once `additionalProperties` takes this shape
    if matches!(
        parent.get("additionalProperties"),
        Some(Value::Bool(false) | Value::Object(_))
    ) {
        return None;
    }
    if let Some(Value::Array(items)) = parent.get("required") {
        if items.len() == 2 {
            if let (Some(Value::String(first)), Some(Value::String(second))) =
                (items.first(), items.get(1))
            {
                return Some((first, second));
            }
        }
    }
    None
}

#[inline]
pub(crate) fn compile<'a, F: Json>(
    ctx: &compiler::Context<F>,
    parent: &'a Map<String, Value>,
    schema: &'a Value,
) -> Option<CompilationResult<'a, F>> {
    match parent.get("additionalProperties") {
        // `additionalProperties: false` or a schema checks `properties` itself
        Some(Value::Bool(false) | Value::Object(_))
            if !ctx.is_keyword_overridden("additionalProperties") =>
        {
            None
        }
        _ => {
            if let Value::Object(map) = schema {
                if checked_by_unevaluated(ctx, parent).is_some() {
                    return Some(SmallPropertiesValidator::compile(ctx, map).map(|inner| {
                        Box::new(CheckedBySiblingValidator { inner }) as BoxedValidator<F>
                    }));
                }
                if map.len() < HASHMAP_THRESHOLD {
                    if let Some((first, second)) = extract_required2(ctx, parent) {
                        Some(SmallPropertiesWithRequired2Validator::compile(
                            ctx, map, first, second,
                        ))
                    } else {
                        Some(SmallPropertiesValidator::compile(ctx, map))
                    }
                } else {
                    Some(BigPropertiesValidator::compile(ctx, map))
                }
            } else {
                let location = ctx.location().join("properties");
                Some(Err(ValidationError::single_type_error(
                    location.clone(),
                    location,
                    Location::new(),
                    LazyInstance::Ready(Cow::Borrowed(schema)),
                    JsonType::Object,
                )))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use crate::tests_util;
    use serde_json::{json, Map, Value};
    use test_case::test_case;

    fn outcome(schema: &Value, instance: &Value) -> (bool, bool, Vec<(String, String, String)>) {
        let validator = crate::validator_for(schema).expect("schema compiles");
        let errors = validator
            .iter_errors(instance)
            .map(|error| {
                (
                    error.to_string(),
                    error.instance_path().to_string(),
                    error.schema_path().to_string(),
                )
            })
            .collect();
        (
            validator.is_valid(instance),
            validator.validate(instance).is_ok(),
            errors,
        )
    }

    // Many undeclared members switch validation from one pass over the object to a lookup per
    // declared property; the verdict and the errors stay the same.
    #[test_case(&json!({"properties": {"a": {"type": "integer"}}}); "properties alone")]
    #[test_case(&json!({"properties": {"a": {"type": "integer"}}, "required": ["a", "b"]}); "two required names")]
    #[test_case(&json!({"properties": {"a": {"type": "integer"}}, "required": ["a", "b", "c"]}); "three required names")]
    fn undeclared_members_do_not_change_the_outcome(schema: &Value) {
        for narrow in [
            json!({}),
            json!({"a": 1}),
            json!({"a": "x"}),
            json!({"b": 2}),
            json!({"a": 1, "b": 2}),
            json!({"a": "x", "b": 2, "c": 3}),
        ] {
            let mut wide = narrow.clone();
            for index in 0..64 {
                wide[format!("undeclared{index}")] = json!(index);
            }
            let (valid, validated, errors) = outcome(schema, &narrow);
            assert_eq!(valid, validated);
            assert_eq!(valid, errors.is_empty());
            assert_eq!(
                outcome(schema, &wide),
                (valid, validated, errors),
                "{narrow}"
            );
        }
    }

    // `required` reports its own unit before `properties`, as it would without the validators fused.
    #[test_case(&json!(1), &[" @ ok", "  /required @ ok", "  /properties @ ok"] ; "not an object")]
    fn two_required_names_evaluate(instance: &Value, expected: &[&str]) {
        let schema =
            json!({"properties": {"a": {"type": "integer"}, "b": {}}, "required": ["a", "b"]});
        assert_eq!(tests_util::evaluation_outline(&schema, instance), expected);
    }

    // A keyword ordered between `required` and `properties` keeps its place between their units.
    #[test_case(&json!({"dependentRequired": {"a": ["b"]}}), &["/required", "/dependentRequired", "/properties"]; "dependentRequired")]
    #[test_case(&json!({"pattern": "x"}), &["/required", "/pattern", "/properties"]; "pattern")]
    #[test_case(&json!({"format": "email"}), &["/required", "/format", "/properties"]; "format")]
    #[test_case(&json!({"contentEncoding": "base64"}), &["/required", "/contentEncoding", "/properties"]; "contentEncoding")]
    #[test_case(&json!({"uniqueItems": true}), &["/required", "/uniqueItems", "/properties"]; "uniqueItems")]
    fn two_required_names_beside_a_keyword_between(keyword: &Value, expected: &[&str]) {
        let mut schema = json!({"properties": {"a": {}, "b": {}}, "required": ["a", "b"]});
        schema
            .as_object_mut()
            .expect("an object")
            .extend(keyword.as_object().expect("an object").clone());
        let units: Vec<_> = tests_util::evaluation_outline(&schema, &json!({"a": 1, "b": 2}))
            .into_iter()
            .filter_map(|line| {
                let line = line.strip_prefix("  ")?;
                (!line.starts_with(' ')).then(|| line.split(' ').next().expect("a path").to_owned())
            })
            .collect();
        assert_eq!(units, expected);
    }

    // `same-head*` names share a slot: they differ only in the middle.
    fn many_properties() -> Value {
        let mut properties = Map::new();
        for index in 0..20 {
            properties.insert(format!("p{index}"), json!({"const": index}));
        }
        for middle in ["A", "B", "C"] {
            let name = format!("same-head{middle}same-tail");
            properties.insert(name.clone(), json!({"const": name}));
        }
        json!({ "properties": properties })
    }

    // 70 bytes, and 6 bytes: lengths 64 apart share a bit in the length filter.
    const LONG: &str = "property-name-that-is-seventy-bytes-long-so-that-it-wraps-past-sixty-4";

    #[test_case(&json!({LONG: "x"}), false; "long name with a wrong value")]
    #[test_case(&json!({"property-name-that-is-seventy-bytes-long-so-that-it-wraps-past-sixty-5": "x"}), true; "undeclared long name")]
    fn names_by_length(instance: &Value, expected: bool) {
        let schema = json!({
            "properties": {
                LONG: {"type": "integer"},
                "abcdef": {"type": "integer"},
                "a": {"type": "integer"}
            }
        });
        let validator = crate::validator_for(&schema).unwrap();
        assert_eq!(validator.is_valid(instance), expected);
        assert_eq!(validator.validate(instance).is_ok(), expected);
    }

    // SmallPropertiesWithRequired2Validator tests
    fn fused_schema() -> Value {
        // No additionalProperties: false, so uses SmallPropertiesWithRequired2Validator
        json!({
            "properties": {
                "a": {"type": "integer"},
                "b": {"type": "string"}
            },
            "required": ["a", "b"]
        })
    }

    #[test_case(&fused_schema(); "two required names")]
    #[test_case(&many_properties(); "many properties")]
    fn non_objects_are_accepted(schema: &Value) {
        tests_util::is_valid(schema, &json!(["a"]));
    }

    // Required names outside `properties`
    #[test_case(&json!({"a": 1, "z": 2}), true)]
    #[test_case(&json!({"z": 2, "y": 3}), false)]
    fn fused_required_outside_properties(instance: &Value, expected: bool) {
        let schema = json!({
            "properties": {"a": {"type": "integer"}, "b": {}},
            "required": ["a", "z"],
        });
        assert_eq!(crate::is_valid(&schema, instance), expected);
        assert_eq!(
            crate::validator_for(&schema)
                .unwrap()
                .validate(instance)
                .is_ok(),
            expected
        );
    }

    fn two_props_schema() -> Value {
        json!({"properties": {"a": {"type": "integer"}, "b": {"type": "string"}}})
    }

    fn with_extra_keys(base: Value, count: usize) -> Value {
        let Value::Object(mut map) = base else {
            unreachable!()
        };
        for i in 0..count {
            map.insert(format!("extra{i}"), json!(i));
        }
        Value::Object(map)
    }

    // Up to four members per declared property take the members pass
    #[test_case(&json!({"a": 1}), true)] // subset of declared props
    #[test_case(&json!({"a": "not-int", "b": "x"}), false)]
    fn small_properties_iterate_branch(instance: &Value, expected: bool) {
        let validator = crate::validator_for(&two_props_schema()).unwrap();
        assert_eq!(validator.is_valid(instance), expected);
    }

    // Fused variant: a missing required key fails on both crossover branches.
    #[test]
    fn fused_required_missing_both_branches() {
        let validator = crate::validator_for(&fused_schema()).unwrap();
        // len == declared props, required "b" absent -> iterate branch (seen_second == false)
        assert!(!validator.is_valid(&json!({"a": 1, "c": 3})));
        // wide instance, required "a" absent -> get branch early fast-fail
        let wide = with_extra_keys(json!({"b": "x"}), 300);
        assert!(!validator.is_valid(&wide));
    }

    // `required` is inert, while `properties` still applies.
    #[test_case(&json!({"properties": {"a": false}, "required": ["b", "c"]}); "two names")]
    #[test_case(&json!({"properties": {"a": false}, "required": ["b", "c", "d"]}); "three names")]
    fn properties_without_validation_vocabulary(schema: &Value) {
        let instances = [json!({}), json!({"a": 1})];
        assert_eq!(
            tests_util::outcomes_with_only_vocabulary("applicator", schema, &instances),
            [
                (true, Vec::new()),
                (
                    false,
                    vec![(
                        "/properties/a".to_string(),
                        "False schema does not allow 1".to_string()
                    )]
                ),
            ]
        );
    }

    #[test]
    fn malformed() {
        tests_util::assert_compile_error(
            &json!({"properties": 5}),
            "5 is not of type \"object\"",
            "/properties",
        );
    }
}
