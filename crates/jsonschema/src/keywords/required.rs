use super::all_of::ObjectPart;
use crate::{evaluation::InstancePosition, LazyInstance};
use ahash::AHashSet;
use std::borrow::Cow;

use crate::{
    compiler,
    error::ValidationError,
    keywords::{BoxedValidator, BuiltinKeyword, CompilationResult},
    paths::{lazy_evaluation_path, KeywordLocation, LazyLocation, Location, RefTracker},
    properties::{KeyHead, NameBuckets, PropertyName, HASHMAP_THRESHOLD},
    types::JsonType,
    unique,
    validator::{EvaluationResult, Validate, ValidationContext},
    Json, Node, Object, SerdeJson,
};
use referencing::Vocabulary;
use serde_json::{Map, Value};

/// Longest `required` array scanned in one pass; beyond it the comparisons outgrow the lookups.
const MAX_SCANNED_REQUIRED: usize = 16;

/// `required` naming every property of an object closed by `additionalProperties: false`. That
/// keyword rejects undeclared members, so as many members as declared names means all are present;
/// anything else the schema rejects regardless of `required`.
struct EveryDeclaredRequiredValidator<F: Json> {
    inner: BoxedValidator<F>,
    declared: usize,
}

impl<F: Json> Validate<F> for EveryDeclaredRequiredValidator<F> {
    fn is_valid(&self, instance: &F::Node<'_>, _ctx: &mut ValidationContext) -> bool {
        instance
            .as_object()
            .is_none_or(|object| object.len() == self.declared)
    }

    fn validate<'i>(
        &self,
        instance: &F::Node<'i>,
        location: &LazyLocation,
        tracker: Option<&RefTracker>,
        ctx: &mut ValidationContext,
    ) -> Result<(), ValidationError<'i>> {
        self.inner.validate(instance, location, tracker, ctx)
    }

    fn collect_errors<'i>(
        &self,
        instance: &F::Node<'i>,
        location: &LazyLocation,
        tracker: Option<&RefTracker>,
        ctx: &mut ValidationContext,
        errors: &mut Vec<ValidationError<'i>>,
    ) {
        self.inner
            .collect_errors(instance, location, tracker, ctx, errors);
    }

    fn evaluate_with_location(
        &self,
        instance: &F::Node<'_>,
        location: &LazyLocation,
        instance_location: InstancePosition,
        tracker: Option<&RefTracker>,
        ctx: &mut ValidationContext,
    ) -> EvaluationResult {
        self.inner
            .evaluate_with_location(instance, location, instance_location, tracker, ctx)
    }

    fn is_valid_alone(&self) -> bool {
        false
    }
}

/// A keyword checked by the walk of a sibling that visits every member anyway: `required` under a
/// closed object's `additionalProperties: false`, `properties` under `unevaluatedProperties`. Only
/// `is_valid` leans on that walk.
pub(crate) struct CheckedBySiblingValidator<F: Json> {
    pub(crate) inner: BoxedValidator<F>,
}

impl<F: Json> Validate<F> for CheckedBySiblingValidator<F> {
    fn is_valid(&self, _instance: &F::Node<'_>, _ctx: &mut ValidationContext) -> bool {
        true
    }

    fn validate<'i>(
        &self,
        instance: &F::Node<'i>,
        location: &LazyLocation,
        tracker: Option<&RefTracker>,
        ctx: &mut ValidationContext,
    ) -> Result<(), ValidationError<'i>> {
        self.inner.validate(instance, location, tracker, ctx)
    }

    fn collect_errors<'i>(
        &self,
        instance: &F::Node<'i>,
        location: &LazyLocation,
        tracker: Option<&RefTracker>,
        ctx: &mut ValidationContext,
        errors: &mut Vec<ValidationError<'i>>,
    ) {
        self.inner
            .collect_errors(instance, location, tracker, ctx, errors);
    }

    fn evaluate_with_location(
        &self,
        instance: &F::Node<'_>,
        location: &LazyLocation,
        instance_location: InstancePosition,
        tracker: Option<&RefTracker>,
        ctx: &mut ValidationContext,
    ) -> EvaluationResult {
        self.inner
            .evaluate_with_location(instance, location, instance_location, tracker, ctx)
    }

    fn is_valid_alone(&self) -> bool {
        false
    }
}

/// The `required` names that the walk of a closed object checks in its own pass: all declared, at
/// least two and no more than bits in a word. `additionalProperties` and `required` both compile
/// from this, so `required` skips a name only where `additionalProperties` checks it.
pub(crate) fn checked_by_closed_object<'a, F: Json>(
    ctx: &compiler::Context<F>,
    parent: &'a Map<String, Value>,
) -> Option<&'a [Value]> {
    let Some(Value::Array(required)) = parent.get("required") else {
        return None;
    };
    let Some(Value::Object(properties)) = parent.get("properties") else {
        return None;
    };
    (required.len() >= 2
        && required.len() <= u64::BITS as usize
        && matches!(parent.get("additionalProperties"), Some(Value::Bool(false)))
        && !parent.contains_key("patternProperties")
        && ctx.has_vocabulary(&Vocabulary::Applicator)
        && ctx.has_vocabulary(&Vocabulary::Validation)
        && !ctx.is_keyword_overridden("additionalProperties")
        && !ctx.is_keyword_overridden("properties")
        && !ctx.is_keyword_overridden("required")
        && required.iter().all(|item| {
            item.as_str()
                .is_some_and(|name| properties.contains_key(name))
        })
        && !names_every_declared(required, properties))
    .then_some(required.as_slice())
}

/// Whether `required` lists exactly the declared property names.
fn names_every_declared(required: &[Value], properties: &Map<String, Value>) -> bool {
    required.len() == properties.len()
        && required.iter().all(|item| {
            item.as_str()
                .is_some_and(|name| properties.contains_key(name))
        })
        && properties
            .keys()
            .all(|name| required.iter().any(|item| item.as_str() == Some(name)))
}

/// Object members one ordered pass may visit per required name, before lookups cost less.
const MEMBERS_PER_ORDERED_NAME: usize = 4;

/// Keys a scan visits for the cost of one probe into `NameBuckets`, which reads the key's head,
/// picks a bucket and compares.
const KEYS_PER_PROBE: usize = 4;

pub(crate) struct RequiredValidator<F: Json = SerdeJson> {
    required: Vec<(PropertyName, F::PreparedKey)>,
    /// The distinct names in ascending byte order, when members come in that order and the names
    /// are too many for the bit scan.
    ordered: Box<[PropertyName]>,
    /// The distinct names, when they are too many for the bit scan, for one members pass that
    /// replaces a lookup per name.
    distinct: Option<NameBuckets<()>>,
    location: KeywordLocation,
}

impl RequiredValidator {
    #[inline]
    pub(crate) fn compile<F: Json>(
        items: &[Value],
        location: KeywordLocation,
    ) -> CompilationResult<'_, F> {
        let mut required = Vec::with_capacity(items.len());
        for item in items {
            match item {
                Value::String(string) => {
                    required.push((PropertyName::new(string), F::prepare_key(string)));
                }
                _ => {
                    return Err(ValidationError::single_type_error(
                        location.clone(),
                        location.clone(),
                        Location::new(),
                        LazyInstance::Ready(Cow::Borrowed(item)),
                        JsonType::String,
                    ))
                }
            }
        }
        let ordered = if F::SORTED_MEMBERS && required.len() > MAX_SCANNED_REQUIRED {
            let mut names: Vec<&str> = required.iter().map(|(name, _)| name.as_str()).collect();
            names.sort_unstable();
            names.into_iter().map(PropertyName::new).collect()
        } else {
            Box::default()
        };
        let distinct = (required.len() > MAX_SCANNED_REQUIRED
            && F::KEYS_PER_LOOKUP >= KEYS_PER_PROBE)
            .then(|| {
                let mut names: Vec<&str> = required.iter().map(|(name, _)| name.as_str()).collect();
                names.sort_unstable();
                NameBuckets::new(
                    names
                        .into_iter()
                        .map(|name| (PropertyName::new(name), ()))
                        .collect(),
                )
            });
        Ok(Box::new(RequiredValidator {
            required,
            ordered,
            distinct,
            location,
        }))
    }
}

impl<F: Json> RequiredValidator<F> {
    #[inline]
    fn target(&self) -> u32 {
        (1_u32 << self.required.len()) - 1
    }

    /// Whether every required name is a member, decided by one pass over members in ascending
    /// order; `None` to use lookups instead.
    #[inline]
    fn has_all_ordered<'a, O: Object<'a, F>>(&self, object: &O) -> Option<bool> {
        if self.ordered.is_empty() || object.len() > MEMBERS_PER_ORDERED_NAME * self.ordered.len() {
            return None;
        }
        let mut pending = self.ordered.iter();
        let mut next = pending.next()?;
        for (name, _) in object.members() {
            let name: &str = name.as_ref();
            if next.matches(KeyHead::of(name), name) {
                match pending.next() {
                    Some(following) => next = following,
                    None => return Some(true),
                }
            }
        }
        Some(false)
    }

    /// The distinct names when one pass over the members of `object` costs less than a lookup
    /// per name.
    #[inline]
    fn distinct_for<'a, O: Object<'a, F>>(&self, object: &O) -> Option<&NameBuckets<()>> {
        self.distinct
            .as_ref()
            .filter(|_| object.len() <= F::KEYS_PER_LOOKUP / KEYS_PER_PROBE * self.required.len())
    }

    /// Whether every distinct name is a member, decided by one pass. Member names are unique, so
    /// as many members among the names as there are names means all are present.
    #[inline]
    fn has_all_distinct<'a, O: Object<'a, F>>(distinct: &NameBuckets<()>, object: &O) -> bool {
        let mut missing = distinct.entries.len();
        let mut remaining = object.len();
        for (name, _) in object.members() {
            if missing > remaining {
                return false;
            }
            remaining -= 1;
            if distinct.find_index(name.as_ref()).is_some() {
                missing -= 1;
                if missing == 0 {
                    return true;
                }
            }
        }
        false
    }

    /// One members pass marking each distinct name found, by its index in `distinct`.
    fn found_distinct_names<'a, O: Object<'a, F>>(
        distinct: &NameBuckets<()>,
        object: &O,
    ) -> Vec<bool> {
        let mut found = vec![false; distinct.entries.len()];
        let mut missing = found.len();
        for (name, _) in object.members() {
            if let Some(index) = distinct.find_index(name.as_ref()) {
                if !found[index] {
                    found[index] = true;
                    missing -= 1;
                    if missing == 0 {
                        break;
                    }
                }
            }
        }
        found
    }

    /// One members pass marking each required name found, or `None` to use lookups instead.
    #[inline]
    fn found_required_names<'a, O: Object<'a, F>>(&self, object: &O) -> Option<u32> {
        let count = self.required.len();
        if count > MAX_SCANNED_REQUIRED || object.len() > F::KEYS_PER_LOOKUP * count {
            return None;
        }
        let target = self.target();
        let mut found = 0_u32;
        for (name, _) in object.members() {
            let name: &str = name.as_ref();
            let head = KeyHead::of(name);
            for (index, (required, _)) in self.required.iter().enumerate() {
                if required.matches(head, name) {
                    found |= 1 << index;
                    break;
                }
            }
            if found == target {
                break;
            }
        }
        Some(found)
    }
}

impl<F: Json> Validate<F> for RequiredValidator<F> {
    fn collect_object_part<'a>(&'a self, part: &mut ObjectPart<'a, F>) -> bool {
        part.required
            .extend(self.required.iter().map(|(name, _)| name.as_str()));
        true
    }

    fn is_valid(&self, instance: &F::Node<'_>, _ctx: &mut ValidationContext) -> bool {
        if let Some(object) = instance.as_object() {
            if object.len() < self.required.len() {
                return false;
            }
            let count = self.required.len();
            if count <= MAX_SCANNED_REQUIRED && object.len() <= F::KEYS_PER_LOOKUP * count {
                let target = (1_u32 << count) - 1;
                let mut found = 0_u32;
                for (name, _) in object.members() {
                    let name: &str = name.as_ref();
                    let head = KeyHead::of(name);
                    for (index, (required, _)) in self.required.iter().enumerate() {
                        if required.matches(head, name) {
                            found |= 1 << index;
                            break;
                        }
                    }
                    if found == target {
                        break;
                    }
                }
                return found == target;
            }
            if let Some(present) = self.has_all_ordered(&object) {
                return present;
            }
            if let Some(distinct) = self.distinct_for(&object) {
                return Self::has_all_distinct(distinct, &object);
            }
            self.required
                .iter()
                .all(|(_, key)| object.get(key).is_some())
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
            let missing = match self.found_required_names(&object) {
                Some(found) if found == self.target() => None,
                Some(found) => Some(&self.required[found.trailing_ones() as usize].0),
                None if self.has_all_ordered(&object) == Some(true) => None,
                None => match self.distinct_for(&object) {
                    Some(distinct) if Self::has_all_distinct(distinct, &object) => None,
                    Some(distinct) => {
                        let found = Self::found_distinct_names(distinct, &object);
                        self.required
                            .iter()
                            .map(|(property_name, _)| property_name)
                            .find(|name| {
                                distinct
                                    .find_index(name.as_str())
                                    .is_some_and(|index| !found[index])
                            })
                    }
                    None => self
                        .required
                        .iter()
                        .find(|(_, key)| object.get(key).is_none())
                        .map(|(property_name, _)| property_name),
                },
            };
            if let Some(property_name) = missing {
                return Err(ValidationError::required(
                    self.location.clone(),
                    crate::paths::capture_evaluation_path(tracker, &self.location),
                    location.into(),
                    instance.lazy_value(),
                    Value::String(property_name.as_str().to_owned()),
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
        if let Some(object) = instance.as_object() {
            let mut eval_path = lazy_evaluation_path(tracker, &self.location);
            let found = self.found_required_names(&object);
            if found.is_none() && self.has_all_ordered(&object) == Some(true) {
                return;
            }
            let distinct = found
                .is_none()
                .then(|| self.distinct_for(&object))
                .flatten()
                .map(|distinct| (distinct, Self::found_distinct_names(distinct, &object)));
            for (index, (property_name, key)) in self.required.iter().enumerate() {
                let present = match (found, &distinct) {
                    (Some(found), _) => found & (1 << index) != 0,
                    (None, Some((distinct, marks))) => distinct
                        .find_index(property_name.as_str())
                        .is_some_and(|index| marks[index]),
                    (None, None) => object.get(key).is_some(),
                };
                if !present {
                    errors.push(ValidationError::required(
                        self.location.clone(),
                        eval_path(),
                        location.into(),
                        instance.lazy_value(),
                        Value::String(property_name.as_str().to_owned()),
                    ));
                }
            }
        }
    }
}

pub(crate) struct SingleItemRequiredValidator<F: Json = SerdeJson> {
    value: String,
    key: F::PreparedKey,
    location: KeywordLocation,
}

impl SingleItemRequiredValidator {
    #[inline]
    pub(crate) fn compile<F: Json>(
        value: &str,
        location: KeywordLocation,
    ) -> CompilationResult<'_, F> {
        Ok(Box::new(SingleItemRequiredValidator {
            value: value.to_string(),
            key: F::prepare_key(value),
            location,
        }))
    }
}

impl<F: Json> Validate<F> for SingleItemRequiredValidator<F> {
    fn collect_object_part<'a>(&'a self, part: &mut ObjectPart<'a, F>) -> bool {
        part.required.push(&self.value);
        true
    }

    fn validate<'i>(
        &self,
        instance: &F::Node<'i>,
        location: &LazyLocation,
        tracker: Option<&RefTracker>,
        ctx: &mut ValidationContext,
    ) -> Result<(), ValidationError<'i>> {
        if !self.is_valid(instance, ctx) {
            return Err(ValidationError::required(
                self.location.clone(),
                crate::paths::capture_evaluation_path(tracker, &self.location),
                location.into(),
                instance.lazy_value(),
                Value::String(self.value.clone()),
            ));
        }
        Ok(())
    }

    fn is_valid(&self, instance: &F::Node<'_>, _ctx: &mut ValidationContext) -> bool {
        if let Some(object) = instance.as_object() {
            if object.is_empty() {
                return false;
            }
            object.get(&self.key).is_some()
        } else {
            true
        }
    }
}

/// Specialized validator for exactly 2 required properties.
/// Two fields and unrolled checks, no `Vec`.
pub(crate) struct Required2Validator<F: Json = SerdeJson> {
    first: String,
    first_key: F::PreparedKey,
    second: String,
    second_key: F::PreparedKey,
    location: KeywordLocation,
}

impl Required2Validator {
    #[inline]
    pub(crate) fn compile<F: Json>(
        first: String,
        second: String,
        location: KeywordLocation,
    ) -> CompilationResult<'static, F> {
        Ok(Box::new(Required2Validator {
            first_key: F::prepare_key(&first),
            second_key: F::prepare_key(&second),
            first,
            second,
            location,
        }))
    }
}

impl<F: Json> Validate<F> for Required2Validator<F> {
    #[inline]
    fn is_valid(&self, instance: &F::Node<'_>, _ctx: &mut ValidationContext) -> bool {
        if let Some(object) = instance.as_object() {
            object.len() >= 2
                && object.get(&self.first_key).is_some()
                && object.get(&self.second_key).is_some()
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
            if object.get(&self.first_key).is_none() {
                return Err(ValidationError::required(
                    self.location.clone(),
                    crate::paths::capture_evaluation_path(tracker, &self.location),
                    location.into(),
                    instance.lazy_value(),
                    Value::String(self.first.as_str().to_owned()),
                ));
            }
            if object.get(&self.second_key).is_none() {
                return Err(ValidationError::required(
                    self.location.clone(),
                    crate::paths::capture_evaluation_path(tracker, &self.location),
                    location.into(),
                    instance.lazy_value(),
                    Value::String(self.second.as_str().to_owned()),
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
        if let Some(object) = instance.as_object() {
            let mut eval_path = lazy_evaluation_path(tracker, &self.location);
            if object.get(&self.first_key).is_none() {
                errors.push(ValidationError::required(
                    self.location.clone(),
                    eval_path(),
                    location.into(),
                    instance.lazy_value(),
                    Value::String(self.first.as_str().to_owned()),
                ));
            }
            if object.get(&self.second_key).is_none() {
                errors.push(ValidationError::required(
                    self.location.clone(),
                    eval_path(),
                    location.into(),
                    instance.lazy_value(),
                    Value::String(self.second.as_str().to_owned()),
                ));
            }
        }
    }
}

/// Specialized validator for exactly 3 required properties.
/// Uses fixed-size fields and unrolled checks to avoid Vec/iterator overhead.
pub(crate) struct Required3Validator<F: Json = SerdeJson> {
    first: PropertyName,
    first_key: F::PreparedKey,
    second: PropertyName,
    second_key: F::PreparedKey,
    third: PropertyName,
    third_key: F::PreparedKey,
    location: KeywordLocation,
}

impl Required3Validator {
    #[inline]
    pub(crate) fn compile<F: Json>(
        first: &str,
        second: &str,
        third: &str,
        location: KeywordLocation,
    ) -> CompilationResult<'static, F> {
        Ok(Box::new(Required3Validator {
            first_key: F::prepare_key(first),
            second_key: F::prepare_key(second),
            third_key: F::prepare_key(third),
            first: PropertyName::new(first),
            second: PropertyName::new(second),
            third: PropertyName::new(third),
            location,
        }))
    }
}

impl<F: Json> Required3Validator<F> {
    // `str` equality rejects on length; an ordered lookup must `memcmp` every probe.
    #[inline]
    fn found<'a, O: Object<'a, F>>(&self, object: &O) -> u8 {
        if object.len() > F::KEYS_PER_LOOKUP * 3 {
            return u8::from(object.get(&self.first_key).is_some())
                | (u8::from(object.get(&self.second_key).is_some()) << 1)
                | (u8::from(object.get(&self.third_key).is_some()) << 2);
        }
        let mut found = 0_u8;
        for (name, _) in object.members() {
            let name: &str = name.as_ref();
            let head = KeyHead::of(name);
            if self.first.matches(head, name) {
                found |= 0b001;
            } else if self.second.matches(head, name) {
                found |= 0b010;
            } else if self.third.matches(head, name) {
                found |= 0b100;
            }
            if found == 0b111 {
                break;
            }
        }
        found
    }
}

impl<F: Json> Validate<F> for Required3Validator<F> {
    #[inline]
    fn is_valid(&self, instance: &F::Node<'_>, _ctx: &mut ValidationContext) -> bool {
        if let Some(object) = instance.as_object() {
            if object.len() < 3 {
                return false;
            }
            if object.len() > F::KEYS_PER_LOOKUP * 3 {
                return object.get(&self.first_key).is_some()
                    && object.get(&self.second_key).is_some()
                    && object.get(&self.third_key).is_some();
            }
            self.found(&object) == 0b111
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
            let found = self.found(&object);
            if found != 0b111 {
                let missing = if found & 0b001 == 0 {
                    &self.first
                } else if found & 0b010 == 0 {
                    &self.second
                } else {
                    &self.third
                };
                return Err(ValidationError::required(
                    self.location.clone(),
                    crate::paths::capture_evaluation_path(tracker, &self.location),
                    location.into(),
                    instance.lazy_value(),
                    Value::String(missing.as_str().to_owned()),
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
        if let Some(object) = instance.as_object() {
            let mut eval_path = lazy_evaluation_path(tracker, &self.location);
            let found = self.found(&object);
            if found & 0b001 == 0 {
                errors.push(ValidationError::required(
                    self.location.clone(),
                    eval_path(),
                    location.into(),
                    instance.lazy_value(),
                    Value::String(self.first.as_str().to_owned()),
                ));
            }
            if found & 0b010 == 0 {
                errors.push(ValidationError::required(
                    self.location.clone(),
                    eval_path(),
                    location.into(),
                    instance.lazy_value(),
                    Value::String(self.second.as_str().to_owned()),
                ));
            }
            if found & 0b100 == 0 {
                errors.push(ValidationError::required(
                    self.location.clone(),
                    eval_path(),
                    location.into(),
                    instance.lazy_value(),
                    Value::String(self.third.as_str().to_owned()),
                ));
            }
        }
    }
}

#[inline]
pub(crate) fn compile<'a, F: Json>(
    ctx: &compiler::Context<F>,
    parent: &'a Map<String, Value>,
    schema: &'a Value,
) -> Option<CompilationResult<'a, F>> {
    // Fused validators compile under the applicator vocabulary only
    if let Some(items) = schema
        .as_array()
        .filter(|_| ctx.has_vocabulary(&Vocabulary::Applicator))
    {
        let has_properties = parent.contains_key("properties");
        let has_pattern_properties = parent.contains_key("patternProperties");
        let additional_props_false =
            matches!(parent.get("additionalProperties"), Some(Value::Bool(false)));

        // Case 1: properties + additionalProperties: false + required: [1 item], no patternProperties.
        // `AdditionalPropertiesNotEmptyFalseWithRequired1Validator` checks it for `is_valid`.
        if items.len() == 1
            && additional_props_false
            && has_properties
            && !has_pattern_properties
            && !ctx.is_keyword_overridden("additionalProperties")
        {
            return Some(
                compile_with_path(schema, ctx.keyword_location(BuiltinKeyword::Required))?.map(
                    |inner| Box::new(CheckedBySiblingValidator { inner }) as BoxedValidator<F>,
                ),
            );
        }

        if checked_by_closed_object(ctx, parent).is_some() {
            return Some(
                compile_with_path(schema, ctx.keyword_location(BuiltinKeyword::Required))?.map(
                    |inner| Box::new(CheckedBySiblingValidator { inner }) as BoxedValidator<F>,
                ),
            );
        }

        if items.len() >= 2
            && additional_props_false
            && !has_pattern_properties
            && !ctx.is_keyword_overridden("additionalProperties")
            && !ctx.is_keyword_overridden("properties")
        {
            if let Some(Value::Object(properties)) = parent.get("properties") {
                if names_every_declared(items, properties) {
                    let declared = properties.len();
                    return Some(
                        compile_with_path(schema, ctx.keyword_location(BuiltinKeyword::Required))?
                            .map(|inner| {
                                Box::new(EveryDeclaredRequiredValidator { inner, declared })
                                    as BoxedValidator<F>
                            }),
                    );
                }
            }
        }

        // `SmallPropertiesWithRequired2Validator` checks these names; keep the conditions in step
        // with `properties::extract_required2`.
        let additional_props_is_schema =
            matches!(parent.get("additionalProperties"), Some(Value::Object(_)));
        let properties_below_threshold = parent
            .get("properties")
            .and_then(Value::as_object)
            .is_some_and(|m| m.len() < HASHMAP_THRESHOLD);
        if items.len() == 2
            && items[0] != items[1]
            && has_properties
            && !ctx.is_keyword_overridden("properties")
            && properties_below_threshold
            && !additional_props_false
            && !additional_props_is_schema
            && !has_pattern_properties
            && !super::properties::has_keyword_between_required_and_properties(parent)
        {
            return None;
        }
    }
    let location = ctx.keyword_location(BuiltinKeyword::Required);
    compile_with_path(schema, location)
}

#[inline]
pub(crate) fn compile_with_path<F: Json>(
    schema: &Value,
    location: KeywordLocation,
) -> Option<CompilationResult<'_, F>> {
    // IMPORTANT: If this function will ever return `None`, adjust `dependencies.rs` accordingly
    match schema {
        // The validators below count names, so each is there once. Of the items that are not
        // strings, the first stays to be reported.
        Value::Array(items) if !unique::is_unique(items) => {
            let mut seen = AHashSet::with_capacity(items.len());
            let distinct = items
                .iter()
                .filter(|item| seen.insert(item.as_str()))
                .cloned()
                .collect();
            compile_with_path(&Value::Array(distinct), location)
                .map(|validator| validator.map_err(ValidationError::to_owned))
        }
        Value::Array(items) => match items.len() {
            1 => {
                let item = &items[0];
                if let Value::String(item) = item {
                    Some(SingleItemRequiredValidator::compile(item, location))
                } else {
                    Some(Err(ValidationError::single_type_error(
                        location.clone(),
                        location.clone(),
                        Location::new(),
                        LazyInstance::Ready(Cow::Borrowed(item)),
                        JsonType::String,
                    )))
                }
            }
            2 => {
                let (first, second) = (&items[0], &items[1]);
                match (first, second) {
                    (Value::String(first), Value::String(second)) => Some(
                        Required2Validator::compile(first.clone(), second.clone(), location),
                    ),
                    (Value::String(_), other) | (other, _) => {
                        Some(Err(ValidationError::single_type_error(
                            location.clone(),
                            location.clone(),
                            Location::new(),
                            LazyInstance::Ready(Cow::Borrowed(other)),
                            JsonType::String,
                        )))
                    }
                }
            }
            3 => {
                let (first, second, third) = (&items[0], &items[1], &items[2]);
                match (first, second, third) {
                    (Value::String(first), Value::String(second), Value::String(third)) => {
                        Some(Required3Validator::compile(first, second, third, location))
                    }
                    (Value::String(_), Value::String(_), other)
                    | (Value::String(_), other, _)
                    | (other, _, _) => Some(Err(ValidationError::single_type_error(
                        location.clone(),
                        location.clone(),
                        Location::new(),
                        LazyInstance::Ready(Cow::Borrowed(other)),
                        JsonType::String,
                    ))),
                }
            }
            _ => Some(RequiredValidator::compile(items, location)),
        },
        _ => Some(Err(ValidationError::single_type_error(
            location.clone(),
            location.clone(),
            Location::new(),
            LazyInstance::Ready(Cow::Borrowed(schema)),
            JsonType::Array,
        ))),
    }
}

#[cfg(test)]
mod tests {
    use super::HASHMAP_THRESHOLD;
    use crate::tests_util;
    use serde_json::{json, Map, Value};
    use test_case::test_case;

    type Outcome = (
        bool,
        Option<String>,
        Vec<(String, String)>,
        Vec<(String, String)>,
    );

    // `is_valid`, the first `validate` error, `iter_errors` and `evaluate()` errors
    fn outcome(schema: &Value, instance: &Value) -> Outcome {
        let validator = crate::validator_for(schema).expect("schema compiles");
        let evaluation = validator.evaluate(instance);
        (
            validator.is_valid(instance),
            validator
                .validate(instance)
                .err()
                .map(|error| error.to_string()),
            validator
                .iter_errors(instance)
                .map(|error| (error.schema_path().to_string(), error.to_string()))
                .collect(),
            evaluation
                .iter_errors()
                .map(|entry| (entry.schema_location.to_owned(), entry.error.to_string()))
                .collect(),
        )
    }

    // `required` names every declared property of a closed object
    fn closed(required: &[&str], declared: usize, extra: &Value) -> Value {
        let mut properties = Map::new();
        for name in ["a", "b", "c"].into_iter().take(declared.min(3)) {
            properties.insert(name.to_owned(), json!({"type": "integer"}));
        }
        for index in 3..declared {
            properties.insert(format!("p{index}"), json!({}));
        }
        let mut schema =
            json!({"properties": properties, "additionalProperties": false, "required": required});
        for (keyword, value) in extra.as_object().expect("object") {
            schema[keyword] = value.clone();
        }
        schema
    }

    const MISSING_B: &str = "\"b\" is a required property";
    const MISSING_C: &str = "\"c\" is a required property";
    const UNEXPECTED_Z: &str = "Additional properties are not allowed ('z' was unexpected)";

    fn errors(entries: &[(&str, &str)]) -> Vec<(String, String)> {
        entries
            .iter()
            .map(|(path, message)| ((*path).to_owned(), (*message).to_owned()))
            .collect()
    }

    #[test]
    fn every_declared_name_present() {
        let schema = closed(&["a", "b", "c"], 3, &json!({}));
        assert_eq!(
            outcome(&schema, &json!({"a": 1, "b": 2, "c": 3})),
            (true, None, vec![], vec![])
        );
    }

    #[test]
    fn every_declared_name_one_missing() {
        let schema = closed(&["a", "b", "c"], 3, &json!({}));
        let expected = errors(&[("/required", MISSING_B)]);
        assert_eq!(
            outcome(&schema, &json!({"a": 1, "c": 3})),
            (
                false,
                Some(MISSING_B.to_owned()),
                expected.clone(),
                expected
            )
        );
    }

    // As many members as declared names, one of them undeclared
    #[test]
    fn every_declared_name_count_matches_with_undeclared_member() {
        let schema = closed(&["a", "b", "c"], 3, &json!({}));
        assert_eq!(
            outcome(&schema, &json!({"a": 1, "b": 2, "z": 3})),
            (
                false,
                Some(MISSING_C.to_owned()),
                errors(&[
                    ("/required", MISSING_C),
                    ("/additionalProperties", UNEXPECTED_Z),
                ]),
                // `evaluate` fails the false schema at each rejected member.
                errors(&[
                    ("/required", MISSING_C),
                    ("/additionalProperties", "False schema does not allow 3"),
                ])
            )
        );
    }

    #[test_case(&["a", "b"], &json!({"a": 1, "b": 2}), true; "two names present")]
    #[test_case(&["a", "b"], &json!({"a": 1, "z": 2}), false; "two names, count matches with undeclared")]
    #[test_case(&["b", "a"], &json!({"b": 2, "a": 1}), true; "names in another order")]
    #[test_case(&["a", "b"], &json!({"a": 1}), false; "two names, one missing")]
    #[test_case(&["a", "b"], &json!("a"), true; "not an object")]
    fn every_declared_name(required: &[&str], instance: &Value, expected: bool) {
        let schema = closed(required, 2, &json!({}));
        assert_eq!(outcome(&schema, instance).0, expected);
    }

    // `patternProperties` accepts undeclared members, so the count says nothing
    #[test]
    fn every_declared_name_beside_pattern_properties() {
        let schema = closed(&["a", "b"], 2, &json!({"patternProperties": {"^x-": {}}}));
        assert!(!outcome(&schema, &json!({"a": 1, "x-1": 2})).0);
        assert!(outcome(&schema, &json!({"a": 1, "b": 2, "x-1": 3})).0);
    }

    #[test]
    fn every_declared_name_in_a_big_map() {
        let schema = closed(&["a", "b", "c"], HASHMAP_THRESHOLD + 5, &json!({}));
        assert!(!outcome(&schema, &json!({"a": 1, "b": 2, "z": 3})).0);
        assert!(outcome(&schema, &json!({"a": 1, "b": 2, "c": 3})).0);
    }

    // More names than one bit scan covers: one pass over the sorted members, or lookups when the
    // object is much larger than the list
    #[test_case(&[], 0, &[]; "every name present")]
    #[test_case(&[], 40, &[]; "every name present among other members")]
    #[test_case(&["n00"], 0, &["n00"]; "first name missing")]
    #[test_case(&["n10"], 40, &["n10"]; "middle name missing among other members")]
    #[test_case(&["n19"], 0, &["n19"]; "last name missing")]
    #[test_case(&["n03", "n17"], 0, &["n03", "n17"]; "two names missing")]
    #[test_case(&["n10"], 200, &["n10"]; "name missing from an object much larger than the list")]
    fn many_names(missing: &[&str], others: usize, expected: &[&str]) {
        let names: Vec<String> = (0..20).map(|index| format!("n{index:02}")).collect();
        let mut instance = Map::new();
        for name in &names {
            if !missing.contains(&name.as_str()) {
                instance.insert(name.clone(), json!(1));
            }
        }
        // Members sorting before, between and after the required names
        for index in 0..others {
            let prefix = ["a", "n05x", "z"][index % 3];
            instance.insert(format!("{prefix}{index:03}"), json!(1));
        }
        let messages: Vec<String> = expected
            .iter()
            .map(|name| format!("\"{name}\" is a required property"))
            .collect();
        let errors: Vec<(String, String)> = messages
            .iter()
            .map(|message| ("/required".to_owned(), message.clone()))
            .collect();
        assert_eq!(
            outcome(&json!({"required": names}), &Value::Object(instance)),
            (
                expected.is_empty(),
                messages.first().cloned(),
                errors.clone(),
                errors
            )
        );
    }

    #[test_case(&json!({"required": ["a"]}), &json!({}), "/required")]
    #[test_case(&json!({"required": ["a", "b"]}), &json!({}), "/required")]
    #[test_case(&json!({"required": ["a", "b", "c"]}), &json!({}), "/required")]
    fn location(schema: &Value, instance: &Value, expected: &str) {
        tests_util::assert_schema_location(schema, instance, expected);
    }

    #[test_case(&json!({"required": 5}), "5 is not of type \"array\""; "not array")]
    #[test_case(&json!({"required": [1]}), "1 is not of type \"string\""; "one")]
    #[test_case(&json!({"required": ["a", 1]}), "1 is not of type \"string\""; "two second")]
    #[test_case(&json!({"required": [1, "a"]}), "1 is not of type \"string\""; "two first")]
    #[test_case(&json!({"required": ["a", "b", 1]}), "1 is not of type \"string\""; "three third")]
    #[test_case(&json!({"required": ["a", 1, "c"]}), "1 is not of type \"string\""; "three second")]
    #[test_case(&json!({"required": [1, "b", "c"]}), "1 is not of type \"string\""; "three first")]
    #[test_case(&json!({"required": ["a", "b", "c", 1]}), "1 is not of type \"string\""; "many")]
    #[test_case(&json!({"required": ["a", 1, "a", 1]}), "1 is not of type \"string\""; "repeated")]
    fn malformed(schema: &Value, message: &str) {
        tests_util::assert_compile_error(schema, message, "/required");
    }

    // Only the root schema is checked against the meta-schema, which rejects repeated names.
    // The list cycles through the names until it is `listed` long.
    fn repeating(distinct: usize, listed: usize, siblings: &Value) -> (Vec<String>, Value) {
        let names: Vec<String> = (0..distinct).map(|index| format!("n{index:02}")).collect();
        let mut target = siblings.clone();
        target["required"] = names.iter().cycle().take(listed).cloned().collect();
        let schema = json!({"$ref": "#/x/target", "x": {"target": target}});
        (names, schema)
    }

    #[test_case(1, 2, &json!({}); "two listed")]
    #[test_case(2, 3, &json!({}); "three listed")]
    #[test_case(11, 12, &json!({}); "twelve listed")]
    #[test_case(15, 16, &json!({}); "sixteen listed")]
    #[test_case(16, 17, &json!({}); "seventeen listed")]
    #[test_case(17, 20, &json!({}); "twenty listed")]
    #[test_case(1, 2, &json!({"properties": {"n00": {}}}); "two listed beside properties")]
    #[test_case(2, 3, &json!({"properties": {"n00": {}}}); "three listed beside properties")]
    #[test_case(2, 3, &json!({"properties": {"n00": {}, "n01": {}}, "additionalProperties": false}); "every declared name of a closed object")]
    #[test_case(2, 3, &json!({"properties": {"n00": {}, "n01": {}, "n02": {}}, "additionalProperties": false}); "as many listed as a closed object declares")]
    fn repeated_names_present(distinct: usize, listed: usize, siblings: &Value) {
        let (names, schema) = repeating(distinct, listed, siblings);
        let instance: Map<String, Value> = names.into_iter().map(|name| (name, json!(1))).collect();
        assert_eq!(
            outcome(&schema, &Value::Object(instance)),
            (true, None, vec![], vec![])
        );
    }

    // Each missing name is reported once, in the order of the list
    #[test_case(1, 2, &json!({}); "two listed")]
    #[test_case(2, 3, &json!({}); "three listed")]
    #[test_case(15, 16, &json!({}); "sixteen listed")]
    #[test_case(17, 20, &json!({}); "twenty listed")]
    #[test_case(1, 2, &json!({"properties": {"n00": {}}}); "two listed beside properties")]
    #[test_case(2, 3, &json!({"properties": {"n00": {}}}); "three listed beside properties")]
    #[test_case(1, 2, &json!({"properties": {"n00": {}}, "additionalProperties": false}); "two listed in a closed object")]
    #[test_case(2, 3, &json!({"properties": {"n00": {}, "n01": {}, "n02": {}}, "additionalProperties": false}); "as many listed as a closed object declares")]
    fn repeated_names_missing(distinct: usize, listed: usize, siblings: &Value) {
        let (names, schema) = repeating(distinct, listed, siblings);
        let messages: Vec<String> = names
            .iter()
            .map(|name| format!("\"{name}\" is a required property"))
            .collect();
        let errors: Vec<(String, String)> = messages
            .iter()
            .map(|message| ("/x/target/required".to_owned(), message.clone()))
            .collect();
        assert_eq!(
            outcome(&schema, &json!({})),
            (false, messages.first().cloned(), errors.clone(), errors)
        );
    }

    // Required names and instance keys that agree on length and on long prefixes
    #[test_case("abcdefghijklX", "abcdefghijklX", true; "thirteen bytes equal")]
    #[test_case("abcdefghijklX", "abcdefghijklY", false; "thirteen bytes differing after the head")]
    #[test_case("abcdefghijkl", "abcdefghijkL", false; "twelve bytes differing in the last byte")]
    #[test_case("abcdEFGHijkl", "abcdefghijkl", false; "twelve bytes differing in the middle")]
    #[test_case("abcd", "abce", false; "four bytes differing")]
    #[test_case("abcd", "abcde", false; "prefix of a longer key")]
    #[test_case("", "", true; "empty equal")]
    #[test_case("café-résumé-naïve", "café-rÉsumé-naïve", false; "multibyte differing after the head")]
    fn required_name_matching(required: &str, key: &str, matches: bool) {
        let instance = json!({key: 1, "p": 1, "q": 1, "r": 1});
        let three = json!({"required": [required, "p", "q"]});
        assert_eq!(crate::is_valid(&three, &instance), matches);
        let four = json!({"required": [required, "p", "q", "r"]});
        assert_eq!(crate::is_valid(&four, &instance), matches);
    }

    // Required2Validator tests
    #[test_case(&json!({"a": 1, "b": 2}), true)]
    #[test_case(&json!({"a": 1, "b": 2, "c": 3}), true)]
    #[test_case(&json!({"a": 1}), false)]
    #[test_case(&json!({"b": 2}), false)]
    #[test_case(&json!({}), false)]
    #[test_case(&json!([1, 2]), true)] // Non-object passes
    fn required_2(instance: &Value, expected: bool) {
        let schema = json!({"required": ["a", "b"]});
        let validator = crate::validator_for(&schema).unwrap();
        assert_eq!(validator.is_valid(instance), expected);
    }

    // Required3Validator tests
    #[test_case(&json!({"a": 1, "b": 2, "c": 3}), true)]
    #[test_case(&json!({"a": 1, "b": 2, "c": 3, "d": 4}), true)]
    #[test_case(&json!({"a": 1, "b": 2}), false)]
    #[test_case(&json!({"a": 1, "c": 3}), false)]
    #[test_case(&json!({"b": 2, "c": 3}), false)]
    #[test_case(&json!({}), false)]
    #[test_case(&json!("string"), true)] // Non-object passes
    fn required_3(instance: &Value, expected: bool) {
        let schema = json!({"required": ["a", "b", "c"]});
        let validator = crate::validator_for(&schema).unwrap();
        assert_eq!(validator.is_valid(instance), expected);
    }

    // Objects wider than the scan window take the lookup branch instead.
    #[test_case(&json!({"a": 1, "b": 2, "c": 3, "d": 4, "e": 5, "f": 6, "g": 7}), true)]
    #[test_case(&json!({"b": 2, "c": 3, "d": 4, "e": 5, "f": 6, "g": 7, "h": 8}), false)]
    #[test_case(&json!({"a": 1, "c": 3, "d": 4, "e": 5, "f": 6, "g": 7, "h": 8}), false)]
    #[test_case(&json!({"a": 1, "b": 2, "d": 4, "e": 5, "f": 6, "g": 7, "h": 8}), false)]
    fn required_3_wide(instance: &Value, expected: bool) {
        let schema = json!({"required": ["a", "b", "c"]});
        let validator = crate::validator_for(&schema).unwrap();
        assert_eq!(validator.is_valid(instance), expected);
    }

    #[test_case(&json!({"b": 2, "c": 3, "d": 4, "e": 5, "f": 6, "g": 7, "h": 8}), r#""a" is a required property"#)]
    #[test_case(&json!({"a": 1, "c": 3, "d": 4, "e": 5, "f": 6, "g": 7, "h": 8}), r#""b" is a required property"#)]
    #[test_case(&json!({"a": 1, "b": 2, "d": 4, "e": 5, "f": 6, "g": 7, "h": 8}), r#""c" is a required property"#)]
    fn required_3_wide_validate(instance: &Value, expected: &str) {
        let schema = json!({"required": ["a", "b", "c"]});
        let validator = crate::validator_for(&schema).unwrap();
        let error = validator.validate(instance).expect_err("Should fail");
        assert_eq!(error.to_string(), expected);
    }

    #[test]
    fn required_3_wide_iter_errors() {
        let schema = json!({"required": ["a", "b", "c"]});
        let validator = crate::validator_for(&schema).unwrap();
        let instance = json!({"a": 1, "c": 3, "d": 4, "e": 5, "f": 6, "g": 7, "h": 8});
        let errors: Vec<_> = validator.iter_errors(&instance).collect();
        assert_eq!(errors.len(), 1);
        assert_eq!(errors[0].to_string(), r#""b" is a required property"#);
    }

    #[test_case(&json!({"a": 1, "b": 2, "c": 3, "d": 4, "e": 5, "f": 6, "g": 7, "h": 8, "i": 9}), true)]
    #[test_case(&json!({"a": 1, "b": 2, "c": 3, "e": 5, "f": 6, "g": 7, "h": 8, "i": 9, "j": 10}), false)]
    fn required_many_wide(instance: &Value, expected: bool) {
        let schema = json!({"required": ["a", "b", "c", "d"]});
        let validator = crate::validator_for(&schema).unwrap();
        assert_eq!(validator.is_valid(instance), expected);
    }

    #[test]
    fn required_many_wide_errors() {
        let schema = json!({"required": ["a", "b", "c", "d"]});
        let validator = crate::validator_for(&schema).unwrap();
        let instance =
            json!({"a": 1, "c": 3, "e": 5, "f": 6, "g": 7, "h": 8, "i": 9, "j": 10, "k": 11});
        let error = validator.validate(&instance).expect_err("Should fail");
        assert_eq!(error.to_string(), r#""b" is a required property"#);
        let errors: Vec<_> = validator.iter_errors(&instance).collect();
        assert_eq!(errors.len(), 2);
        assert_eq!(errors[0].to_string(), r#""b" is a required property"#);
        assert_eq!(errors[1].to_string(), r#""d" is a required property"#);
    }

    #[test]
    fn required_2_iter_errors() {
        let schema = json!({"required": ["a", "b"]});
        let validator = crate::validator_for(&schema).unwrap();

        let instance = json!({});
        let errors: Vec<_> = validator.iter_errors(&instance).collect();
        assert_eq!(errors.len(), 2);

        let instance = json!({"a": 1});
        let errors: Vec<_> = validator.iter_errors(&instance).collect();
        assert_eq!(errors.len(), 1);

        let instance = json!({"a": 1, "b": 2});
        let errors: Vec<_> = validator.iter_errors(&instance).collect();
        assert!(errors.is_empty());
    }

    #[test]
    fn required_3_iter_errors() {
        let schema = json!({"required": ["a", "b", "c"]});
        let validator = crate::validator_for(&schema).unwrap();

        let instance = json!({});
        let errors: Vec<_> = validator.iter_errors(&instance).collect();
        assert_eq!(errors.len(), 3);

        let instance = json!({"a": 1});
        let errors: Vec<_> = validator.iter_errors(&instance).collect();
        assert_eq!(errors.len(), 2);

        let instance = json!({"a": 1, "b": 2});
        let errors: Vec<_> = validator.iter_errors(&instance).collect();
        assert_eq!(errors.len(), 1);

        let instance = json!({"a": 1, "b": 2, "c": 3});
        let errors: Vec<_> = validator.iter_errors(&instance).collect();
        assert!(errors.is_empty());
    }

    // When `additionalProperties` is a schema object, properties::compile returns None so
    // SmallPropertiesWithRequired2Validator is never created; required must still be enforced.
    #[test]
    fn required_2_enforced_with_additional_properties_schema() {
        let schema = json!({
            "properties": {
                "type": {"type": "string"},
                "linkedServiceName": {"type": "object"},
            },
            "additionalProperties": {"type": "object"},
            "required": ["type", "linkedServiceName"],
        });
        let validator = crate::validator_for(&schema).unwrap();

        assert!(!validator.is_valid(&json!({"type": "x"})));
        assert!(!validator.is_valid(&json!({"linkedServiceName": {}})));
        assert!(!validator.is_valid(&json!({})));
        assert!(validator.is_valid(&json!({"type": "x", "linkedServiceName": {}})));
    }

    // When `properties` has >= HASHMAP_THRESHOLD entries the fused SmallPropertiesWithRequired2
    // is not used; the standalone required validator must still fire.
    #[test]
    fn required_2_enforced_with_large_properties_map() {
        let mut props = serde_json::Map::new();
        for i in 0..HASHMAP_THRESHOLD {
            props.insert(format!("prop{i}"), json!({"type": "string"}));
        }
        props.insert("vmSize".to_string(), json!({"type": "string"}));
        props.insert("count".to_string(), json!({"type": "integer"}));

        let schema = json!({
            "properties": Value::Object(props),
            "required": ["vmSize", "count"]
        });
        let validator = crate::validator_for(&schema).unwrap();

        assert!(!validator.is_valid(&json!({"count": 1})));
        assert!(!validator.is_valid(&json!({"vmSize": "x"})));
        assert!(validator.is_valid(&json!({"vmSize": "x", "count": 1})));

        let instance = json!({"count": 1});
        let errors: Vec<_> = validator.iter_errors(&instance).collect();
        assert_eq!(errors.len(), 1);
    }

    // Sixteen names agreeing on length, first and last eight bytes share a head
    #[test_case(16, true)]
    #[test_case(15, false)]
    fn colliding_required_names_scanned(present: usize, expected: bool) {
        let names: Vec<String> = (0..16).map(|i| format!("prefix00{i:02}suffix00")).collect();
        let schema = json!({"required": names});
        let instance: Map<String, Value> = names
            .iter()
            .take(present)
            .map(|name| (name.clone(), json!(1)))
            .collect();
        assert_eq!(crate::is_valid(&schema, &Value::Object(instance)), expected);
    }

    fn missing(names: &[&str]) -> (bool, Vec<(String, String)>) {
        let errors = names
            .iter()
            .map(|name| {
                (
                    "/required".to_string(),
                    format!("\"{name}\" is a required property"),
                )
            })
            .collect();
        (false, errors)
    }

    // `properties` and `additionalProperties` are inert, while `required` still applies.
    #[test_case(&json!({"properties": {"a": false}, "required": ["a", "b"]}), &["a", "b"]; "properties two names")]
    #[test_case(&json!({"properties": {"a": false}, "additionalProperties": false, "required": ["b"]}), &["b"]; "properties additional false one name")]
    #[test_case(&json!({"properties": {"a": false}, "required": ["a", "b", "c"]}), &["a", "b", "c"]; "properties three names")]
    #[test_case(&json!({"required": ["a", "b"]}), &["a", "b"]; "required alone")]
    fn required_without_applicator_vocabulary(schema: &Value, expected_missing: &[&str]) {
        let instances = [json!({}), json!({"a": 1, "b": 1, "c": 1})];
        assert_eq!(
            tests_util::outcomes_with_only_vocabulary("validation", schema, &instances),
            [missing(expected_missing), (true, Vec::new())]
        );
    }
}
