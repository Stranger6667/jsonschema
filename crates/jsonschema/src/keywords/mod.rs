pub(crate) mod additional_items;
pub(crate) mod additional_properties;
pub(crate) mod all_of;
pub(crate) mod any_of;
pub(crate) mod boolean;
pub(crate) mod const_;
pub(crate) mod contains;
pub(crate) mod content;
pub(crate) mod custom;
pub(crate) mod dependencies;
pub(crate) mod discriminator;
pub(crate) mod enum_;
pub(crate) mod format;
pub(crate) mod helpers;
pub(crate) mod if_;
pub(crate) mod items;
pub(crate) mod legacy;
pub(crate) mod max_items;
pub(crate) mod max_length;
pub(crate) mod max_properties;
pub(crate) mod min_items;
pub(crate) mod min_length;
pub(crate) mod min_properties;
pub(crate) mod minmax;
pub(crate) mod multiple_of;
pub(crate) mod not;
pub(crate) mod one_of;
pub(crate) mod pattern;
pub(crate) mod pattern_properties;
pub(crate) mod prefix_items;
pub(crate) mod properties;
pub(crate) mod property_names;
pub(crate) mod ref_;
pub(crate) mod required;
pub(crate) mod rfc3986;
pub(crate) mod type_;
pub(crate) mod unevaluated;
pub(crate) mod unevaluated_items;
pub(crate) mod unevaluated_properties;
pub(crate) mod unique_items;
use core::fmt;

use referencing::{Draft, Vocabulary};
use serde_json::{Map, Value};

use crate::{
    compiler, error, keywords::helpers::AcceptingKeyword, validator::Validate, Json, SerdeJson,
};

/// Whether a validator specialized for one type also accepts `null`
pub(crate) trait Nullability: Send + Sync + fmt::Debug + 'static {
    const ACCEPTS_NULL: bool;
}

#[derive(Debug)]
pub(crate) struct Nullable;

#[derive(Debug)]
pub(crate) struct NotNullable;

impl Nullability for Nullable {
    const ACCEPTS_NULL: bool = true;
}

impl Nullability for NotNullable {
    const ACCEPTS_NULL: bool = false;
}

pub(crate) type CompilationResult<'a, F = SerdeJson> =
    Result<BoxedValidator<F>, error::ValidationError<'a>>;
pub(crate) type BoxedValidator<F = SerdeJson> = Box<dyn Validate<F>>;

type CompileFunc<'a, F> =
    fn(&'a compiler::Context<F>, &'a Map<String, Value>, &'a Value) -> KeywordResult<'a, F>;

pub(crate) type KeywordResult<'a, F = SerdeJson> =
    Result<CompiledKeyword<F>, error::ValidationError<'a>>;

/// What a built-in keyword compiles to in its schema.
pub(crate) enum CompiledKeyword<F: Json = SerdeJson> {
    /// Every method runs the validator.
    Check(BoxedValidator<F>),
    /// Like `Check`, for a validator that also checks sibling keywords and reports a unit for each.
    Combined(BoxedValidator<F>),
    /// Accepts every instance, so only `evaluate` runs it.
    EvaluateOnly(AcceptingKeyword<F>),
    None(NoValidator),
}

impl<F: Json> CompiledKeyword<F> {
    /// For a keyword that applies the subschema `value` and accepts every instance when it is `true`.
    pub(crate) fn with_subschema(value: &Value, validator: BoxedValidator<F>) -> Self {
        if *value == Value::Bool(true) {
            CompiledKeyword::EvaluateOnly(AcceptingKeyword::Subschema(validator))
        } else {
            CompiledKeyword::Check(validator)
        }
    }
}

/// Why a keyword of a schema has no validator of its own.
#[derive(Debug, Clone, Copy)]
pub(crate) enum NoValidator {
    /// The validator of a sibling checks it and reports its unit.
    CheckedBySibling,
    /// The draft does not define it, so the schema keeps its value as an annotation.
    Annotation,
    /// Nothing is reported for it: it does nothing in this schema, or a sibling reads it.
    Ignored,
}

impl<F: Json> From<NoValidator> for CompiledKeyword<F> {
    fn from(reason: NoValidator) -> Self {
        CompiledKeyword::None(reason)
    }
}

#[derive(Debug, Clone)]
pub(crate) enum Keyword {
    Builtin(BuiltinKeyword),
    Custom(Box<str>),
}

#[derive(Debug, Clone, Copy)]
pub(crate) enum BuiltinKeyword {
    Ref,
    AdditionalItems,
    AdditionalProperties,
    AllOf,
    AnyOf,
    Dependencies,
    Enum,
    Format,
    Items,
    MaxItems,
    MaxLength,
    MaxProperties,
    MinItems,
    MinLength,
    MinProperties,
    MultipleOf,
    Not,
    OneOf,
    Pattern,
    PatternProperties,
    Properties,
    Required,
    UniqueItems,
    Maximum,
    Minimum,
    Type,
    Const,
    Contains,
    ExclusiveMaximum,
    ExclusiveMinimum,
    PropertyNames,
    ContentMediaType,
    ContentEncoding,
    ContentSchema,
    If,
    RecursiveRef,
    DependentRequired,
    DependentSchemas,
    PrefixItems,
    UnevaluatedItems,
    UnevaluatedProperties,
    DynamicRef,
}

impl BuiltinKeyword {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Ref => "$ref",
            Self::AdditionalItems => "additionalItems",
            Self::AdditionalProperties => "additionalProperties",
            Self::AllOf => "allOf",
            Self::AnyOf => "anyOf",
            Self::Dependencies => "dependencies",
            Self::Enum => "enum",
            Self::Format => "format",
            Self::Items => "items",
            Self::MaxItems => "maxItems",
            Self::MaxLength => "maxLength",
            Self::MaxProperties => "maxProperties",
            Self::MinItems => "minItems",
            Self::MinLength => "minLength",
            Self::MinProperties => "minProperties",
            Self::MultipleOf => "multipleOf",
            Self::Not => "not",
            Self::OneOf => "oneOf",
            Self::Pattern => "pattern",
            Self::PatternProperties => "patternProperties",
            Self::Properties => "properties",
            Self::Required => "required",
            Self::UniqueItems => "uniqueItems",
            Self::Maximum => "maximum",
            Self::Minimum => "minimum",
            Self::Type => "type",
            Self::Const => "const",
            Self::Contains => "contains",
            Self::ExclusiveMaximum => "exclusiveMaximum",
            Self::ExclusiveMinimum => "exclusiveMinimum",
            Self::PropertyNames => "propertyNames",
            Self::ContentMediaType => "contentMediaType",
            Self::ContentEncoding => "contentEncoding",
            Self::ContentSchema => "contentSchema",
            Self::If => "if",
            Self::RecursiveRef => "$recursiveRef",
            Self::DependentRequired => "dependentRequired",
            Self::DependentSchemas => "dependentSchemas",
            Self::PrefixItems => "prefixItems",
            Self::UnevaluatedItems => "unevaluatedItems",
            Self::UnevaluatedProperties => "unevaluatedProperties",
            Self::DynamicRef => "$dynamicRef",
        }
    }
}

impl Keyword {
    pub(crate) fn custom(name: impl Into<String>) -> Self {
        Keyword::Custom(name.into().into_boxed_str())
    }
    pub(crate) fn as_str(&self) -> &str {
        match self {
            Self::Builtin(d) => d.as_str(),
            Self::Custom(s) => s,
        }
    }
}

impl From<BuiltinKeyword> for Keyword {
    fn from(value: BuiltinKeyword) -> Self {
        Keyword::Builtin(value)
    }
}

/// Returns the execution priority for a keyword (lower = execute first).
/// This enables "fail fast" by running cheap validators before expensive ones.
///
/// `keyword_is_leaf` treats built-ins below 40 as leaves, so a keyword that applies subschemas
/// sorts at 40 or above.
pub(crate) fn keyword_priority(keyword: &Keyword) -> u8 {
    match keyword {
        // `type` compares one discriminant
        Keyword::Builtin(BuiltinKeyword::Type) => 1,

        // Const/enum are cheap (direct value comparison)
        Keyword::Builtin(BuiltinKeyword::Const) => 5,
        Keyword::Builtin(BuiltinKeyword::Enum) => 6,

        // Simple numeric assertions
        Keyword::Builtin(BuiltinKeyword::Minimum) => 10,
        Keyword::Builtin(BuiltinKeyword::Maximum) => 11,
        Keyword::Builtin(BuiltinKeyword::ExclusiveMinimum) => 12,
        Keyword::Builtin(BuiltinKeyword::ExclusiveMaximum) => 13,
        Keyword::Builtin(BuiltinKeyword::MultipleOf) => 14,

        // Size constraints (also cheap)
        Keyword::Builtin(BuiltinKeyword::MinLength) => 20,
        Keyword::Builtin(BuiltinKeyword::MaxLength) => 21,
        Keyword::Builtin(BuiltinKeyword::MinItems) => 22,
        Keyword::Builtin(BuiltinKeyword::MaxItems) => 23,
        Keyword::Builtin(BuiltinKeyword::MinProperties) => 24,
        Keyword::Builtin(BuiltinKeyword::MaxProperties) => 25,

        // `required` only looks up keys
        Keyword::Builtin(BuiltinKeyword::Required) => 26,
        Keyword::Builtin(BuiltinKeyword::DependentRequired) => 27,

        // Pattern/format validation (moderate - involves string processing)
        Keyword::Builtin(BuiltinKeyword::Pattern) => 30,
        Keyword::Builtin(BuiltinKeyword::Format) => 31,
        Keyword::Builtin(BuiltinKeyword::ContentEncoding) => 32,
        Keyword::Builtin(BuiltinKeyword::ContentMediaType) => 33,
        Keyword::Builtin(BuiltinKeyword::ContentSchema) => 34,

        // Unique items (potentially O(n²) for arrays)
        Keyword::Builtin(BuiltinKeyword::UniqueItems) => 35,

        // Property/item validators (iterate over children)
        Keyword::Builtin(BuiltinKeyword::Properties) => 40,
        Keyword::Builtin(BuiltinKeyword::PatternProperties) => 41,
        Keyword::Builtin(BuiltinKeyword::AdditionalProperties) => 42,
        Keyword::Builtin(BuiltinKeyword::PropertyNames) => 43,
        Keyword::Builtin(BuiltinKeyword::Items) => 44,
        Keyword::Builtin(BuiltinKeyword::PrefixItems) => 45,
        Keyword::Builtin(BuiltinKeyword::AdditionalItems) => 46,
        Keyword::Builtin(BuiltinKeyword::Contains) => 47,
        Keyword::Builtin(BuiltinKeyword::Dependencies) => 48,
        Keyword::Builtin(BuiltinKeyword::DependentSchemas) => 49,

        // Composition validators (validate against multiple subschemas)
        Keyword::Builtin(BuiltinKeyword::AllOf) => 50,
        Keyword::Builtin(BuiltinKeyword::AnyOf) => 51,
        Keyword::Builtin(BuiltinKeyword::OneOf) => 52,
        Keyword::Builtin(BuiltinKeyword::Not) => 53,
        Keyword::Builtin(BuiltinKeyword::If) => 54,

        // Unevaluated validators (depend on other validators' results)
        Keyword::Builtin(BuiltinKeyword::UnevaluatedProperties) => 60,
        Keyword::Builtin(BuiltinKeyword::UnevaluatedItems) => 61,

        // Reference validators (most expensive - involve indirection)
        Keyword::Builtin(BuiltinKeyword::Ref) => 70,
        Keyword::Builtin(BuiltinKeyword::RecursiveRef) => 71,
        Keyword::Builtin(BuiltinKeyword::DynamicRef) => 72,

        Keyword::Custom(_) => 80,
    }
}

/// Whether the keyword asserts on the instance itself rather than applying subschemas.
///
/// Only such a keyword may be checked with `is_valid` before `validate`: re-running it on
/// failure repeats one cheap check, while re-running an applicator would walk its subtree twice.
pub(crate) fn keyword_is_leaf(keyword: &Keyword) -> bool {
    match keyword {
        Keyword::Builtin(BuiltinKeyword::ContentSchema) | Keyword::Custom(_) => false,
        Keyword::Builtin(_) => keyword_priority(keyword) < 40,
    }
}

pub(crate) fn get_for_draft<'a, F: Json>(
    ctx: &compiler::Context<'_, F>,
    parent: &Map<String, Value>,
    keyword: &'a str,
) -> Option<(Keyword, CompileFunc<'a, F>)> {
    let is_exclusive = |flag: &str| ctx.built_in_keyword(parent, flag) == Some(&Value::Bool(true));
    match (ctx.draft(), keyword) {
        // Keywords common to all drafts
        (_, "$ref") => Some((BuiltinKeyword::Ref.into(), ref_::compile_ref)),
        (_, "additionalItems") if ctx.has_vocabulary(&Vocabulary::Applicator) => Some((
            BuiltinKeyword::AdditionalItems.into(),
            additional_items::compile,
        )),
        (_, "additionalProperties") if ctx.has_vocabulary(&Vocabulary::Applicator) => Some((
            BuiltinKeyword::AdditionalProperties.into(),
            additional_properties::compile,
        )),
        (_, "allOf") if ctx.has_vocabulary(&Vocabulary::Applicator) => {
            Some((BuiltinKeyword::AllOf.into(), all_of::compile))
        }
        (_, "anyOf") if ctx.has_vocabulary(&Vocabulary::Applicator) => {
            Some((BuiltinKeyword::AnyOf.into(), any_of::compile))
        }
        (_, "dependencies") if ctx.has_vocabulary(&Vocabulary::Applicator) => {
            Some((BuiltinKeyword::Dependencies.into(), dependencies::compile))
        }
        (_, "enum") if ctx.has_vocabulary(&Vocabulary::Validation) => {
            Some((BuiltinKeyword::Enum.into(), enum_::compile))
        }
        (Draft::Draft201909, "format") if ctx.has_vocabulary(&Vocabulary::Format) => {
            Some((BuiltinKeyword::Format.into(), format::compile))
        }
        (Draft::Draft202012 | Draft::Unknown, "format")
            if ctx.has_vocabulary(&Vocabulary::FormatAnnotation) =>
        {
            Some((BuiltinKeyword::Format.into(), format::compile))
        }
        (_, "format") => Some((BuiltinKeyword::Format.into(), format::compile)),
        (_, "items") if ctx.has_vocabulary(&Vocabulary::Applicator) => {
            Some((BuiltinKeyword::Items.into(), items::compile))
        }
        (_, "maxItems") if ctx.has_vocabulary(&Vocabulary::Validation) => {
            Some((BuiltinKeyword::MaxItems.into(), max_items::compile))
        }
        (_, "maxLength") if ctx.has_vocabulary(&Vocabulary::Validation) => {
            Some((BuiltinKeyword::MaxLength.into(), max_length::compile))
        }
        (_, "maxProperties") if ctx.has_vocabulary(&Vocabulary::Validation) => Some((
            BuiltinKeyword::MaxProperties.into(),
            max_properties::compile,
        )),
        (_, "minItems") if ctx.has_vocabulary(&Vocabulary::Validation) => {
            Some((BuiltinKeyword::MinItems.into(), min_items::compile))
        }
        (_, "minLength") if ctx.has_vocabulary(&Vocabulary::Validation) => {
            Some((BuiltinKeyword::MinLength.into(), min_length::compile))
        }
        (_, "minProperties") if ctx.has_vocabulary(&Vocabulary::Validation) => Some((
            BuiltinKeyword::MinProperties.into(),
            min_properties::compile,
        )),
        (_, "multipleOf") if ctx.has_vocabulary(&Vocabulary::Validation) => {
            Some((BuiltinKeyword::MultipleOf.into(), multiple_of::compile))
        }
        (_, "not") if ctx.has_vocabulary(&Vocabulary::Applicator) => {
            Some((BuiltinKeyword::Not.into(), not::compile))
        }
        (_, "oneOf") if ctx.has_vocabulary(&Vocabulary::Applicator) => {
            Some((BuiltinKeyword::OneOf.into(), one_of::compile))
        }
        (_, "pattern") if ctx.has_vocabulary(&Vocabulary::Validation) => {
            Some((BuiltinKeyword::Pattern.into(), pattern::compile))
        }
        (_, "patternProperties") if ctx.has_vocabulary(&Vocabulary::Applicator) => Some((
            BuiltinKeyword::PatternProperties.into(),
            pattern_properties::compile,
        )),
        (_, "properties") if ctx.has_vocabulary(&Vocabulary::Applicator) => {
            Some((BuiltinKeyword::Properties.into(), properties::compile))
        }
        (_, "required") if ctx.has_vocabulary(&Vocabulary::Validation) => {
            Some((BuiltinKeyword::Required.into(), required::compile))
        }
        (_, "uniqueItems") if ctx.has_vocabulary(&Vocabulary::Validation) => {
            Some((BuiltinKeyword::UniqueItems.into(), unique_items::compile))
        }
        // Draft 4 specific; a limit's errors name the flag that makes it exclusive
        (Draft::Draft4, "maximum") => Some((
            if is_exclusive("exclusiveMaximum") {
                BuiltinKeyword::ExclusiveMaximum.into()
            } else {
                BuiltinKeyword::Maximum.into()
            },
            legacy::maximum_draft_4::compile,
        )),
        (Draft::Draft4, "minimum") => Some((
            if is_exclusive("exclusiveMinimum") {
                BuiltinKeyword::ExclusiveMinimum.into()
            } else {
                BuiltinKeyword::Minimum.into()
            },
            legacy::minimum_draft_4::compile,
        )),
        (Draft::Draft4, "type") => {
            Some((BuiltinKeyword::Type.into(), legacy::type_draft_4::compile))
        }
        // Draft 6 and later
        (
            Draft::Draft6
            | Draft::Draft7
            | Draft::Draft201909
            | Draft::Draft202012
            | Draft::Unknown,
            "const",
        ) if ctx.has_vocabulary(&Vocabulary::Validation) => {
            Some((BuiltinKeyword::Const.into(), const_::compile))
        }
        (
            Draft::Draft6
            | Draft::Draft7
            | Draft::Draft201909
            | Draft::Draft202012
            | Draft::Unknown,
            "contains",
        ) if ctx.has_vocabulary(&Vocabulary::Applicator) => {
            Some((BuiltinKeyword::Contains.into(), contains::compile))
        }
        (
            Draft::Draft6
            | Draft::Draft7
            | Draft::Draft201909
            | Draft::Draft202012
            | Draft::Unknown,
            "exclusiveMaximum",
        ) if ctx.has_vocabulary(&Vocabulary::Validation) => Some((
            BuiltinKeyword::ExclusiveMaximum.into(),
            minmax::compile_exclusive_maximum,
        )),
        (
            Draft::Draft6
            | Draft::Draft7
            | Draft::Draft201909
            | Draft::Draft202012
            | Draft::Unknown,
            "exclusiveMinimum",
        ) if ctx.has_vocabulary(&Vocabulary::Validation) => Some((
            BuiltinKeyword::ExclusiveMinimum.into(),
            minmax::compile_exclusive_minimum,
        )),
        (
            Draft::Draft6
            | Draft::Draft7
            | Draft::Draft201909
            | Draft::Draft202012
            | Draft::Unknown,
            "maximum",
        ) if ctx.has_vocabulary(&Vocabulary::Validation) => {
            Some((BuiltinKeyword::Maximum.into(), minmax::compile_maximum))
        }
        (
            Draft::Draft6
            | Draft::Draft7
            | Draft::Draft201909
            | Draft::Draft202012
            | Draft::Unknown,
            "minimum",
        ) if ctx.has_vocabulary(&Vocabulary::Validation) => {
            Some((BuiltinKeyword::Minimum.into(), minmax::compile_minimum))
        }
        (
            Draft::Draft6
            | Draft::Draft7
            | Draft::Draft201909
            | Draft::Draft202012
            | Draft::Unknown,
            "propertyNames",
        ) if ctx.has_vocabulary(&Vocabulary::Applicator) => Some((
            BuiltinKeyword::PropertyNames.into(),
            property_names::compile,
        )),
        (
            Draft::Draft6
            | Draft::Draft7
            | Draft::Draft201909
            | Draft::Draft202012
            | Draft::Unknown,
            "type",
        ) if ctx.has_vocabulary(&Vocabulary::Validation) => {
            Some((BuiltinKeyword::Type.into(), type_::compile))
        }
        (Draft::Draft7, "contentMediaType") => Some((
            BuiltinKeyword::ContentMediaType.into(),
            content::compile_media_type,
        )),
        (Draft::Draft7, "contentEncoding") => Some((
            BuiltinKeyword::ContentEncoding.into(),
            content::compile_content_encoding,
        )),
        (Draft::Draft201909 | Draft::Draft202012 | Draft::Unknown, "contentMediaType")
            if ctx.has_vocabulary(&Vocabulary::Content) =>
        {
            Some((
                BuiltinKeyword::ContentMediaType.into(),
                content::compile_media_type_annotation,
            ))
        }
        (Draft::Draft201909 | Draft::Draft202012 | Draft::Unknown, "contentEncoding")
            if ctx.has_vocabulary(&Vocabulary::Content) =>
        {
            Some((
                BuiltinKeyword::ContentEncoding.into(),
                content::compile_content_encoding_annotation,
            ))
        }
        (Draft::Draft201909 | Draft::Draft202012 | Draft::Unknown, "contentSchema")
            if ctx.has_vocabulary(&Vocabulary::Content) =>
        {
            Some((
                BuiltinKeyword::ContentSchema.into(),
                content::compile_content_schema_annotation,
            ))
        }
        (Draft::Draft7 | Draft::Draft201909 | Draft::Draft202012 | Draft::Unknown, "if")
            if ctx.has_vocabulary(&Vocabulary::Applicator) =>
        {
            Some((BuiltinKeyword::If.into(), if_::compile))
        }
        // Draft 2019-09 and later
        (Draft::Draft201909, "$recursiveRef") => Some((
            BuiltinKeyword::RecursiveRef.into(),
            ref_::compile_recursive_ref,
        )),
        (Draft::Draft201909 | Draft::Draft202012 | Draft::Unknown, "dependentRequired")
            if ctx.has_vocabulary(&Vocabulary::Validation) =>
        {
            Some((
                BuiltinKeyword::DependentRequired.into(),
                dependencies::compile_dependent_required,
            ))
        }
        (Draft::Draft201909 | Draft::Draft202012 | Draft::Unknown, "dependentSchemas")
            if ctx.has_vocabulary(&Vocabulary::Applicator) =>
        {
            Some((
                BuiltinKeyword::DependentSchemas.into(),
                dependencies::compile_dependent_schemas,
            ))
        }
        (Draft::Draft201909, "unevaluatedItems") if ctx.has_vocabulary(&Vocabulary::Applicator) => {
            Some((
                BuiltinKeyword::UnevaluatedItems.into(),
                unevaluated_items::compile,
            ))
        }
        (Draft::Draft202012 | Draft::Unknown, "unevaluatedItems")
            if ctx.has_vocabulary(&Vocabulary::Unevaluated) =>
        {
            Some((
                BuiltinKeyword::UnevaluatedItems.into(),
                unevaluated_items::compile,
            ))
        }
        (Draft::Draft201909, "unevaluatedProperties")
            if ctx.has_vocabulary(&Vocabulary::Applicator) =>
        {
            Some((
                BuiltinKeyword::UnevaluatedProperties.into(),
                unevaluated_properties::compile,
            ))
        }
        (Draft::Draft202012 | Draft::Unknown, "unevaluatedProperties")
            if ctx.has_vocabulary(&Vocabulary::Unevaluated) =>
        {
            Some((
                BuiltinKeyword::UnevaluatedProperties.into(),
                unevaluated_properties::compile,
            ))
        }
        // Draft 2020-12 specific
        (Draft::Draft202012 | Draft::Unknown, "prefixItems")
            if ctx.has_vocabulary(&Vocabulary::Applicator) =>
        {
            Some((BuiltinKeyword::PrefixItems.into(), prefix_items::compile))
        }
        (Draft::Draft202012 | Draft::Unknown, "$dynamicRef") => {
            Some((BuiltinKeyword::DynamicRef.into(), ref_::compile_dynamic_ref))
        }
        // Unknown keyword, or one this draft does not define
        _ => None,
    }
}

/// Why `keyword`, for which `get_for_draft` has no compile function, has no validator.
pub(crate) fn without_compile_function<F: Json>(
    ctx: &compiler::Context<'_, F>,
    keyword: &str,
) -> NoValidator {
    let draft = ctx.draft();
    match keyword {
        // The specification rules out collecting a comment
        "$comment" if draft >= Draft::Draft7 => NoValidator::Ignored,
        // Describes a meta-schema, not instances
        "$vocabulary" if draft >= Draft::Draft201909 => NoValidator::Ignored,
        _ if !ctx.is_known_keyword(keyword) => NoValidator::Annotation,
        "$schema" | "$id" | "id" | "$anchor" | "$dynamicAnchor" | "$defs" | "definitions" => {
            NoValidator::Ignored
        }
        "$recursiveAnchor" if draft == Draft::Draft201909 => NoValidator::Ignored,
        // `if` checks them
        "then" | "else" if ctx.has_vocabulary(&Vocabulary::Applicator) => NoValidator::Ignored,
        // `contains` reads them
        "minContains" | "maxContains" if ctx.has_vocabulary(&Vocabulary::Validation) => {
            NoValidator::Ignored
        }
        // `minimum` and `maximum` read them
        "exclusiveMinimum" | "exclusiveMaximum" if draft == Draft::Draft4 => NoValidator::Ignored,
        // A keyword of an earlier draft, or of a vocabulary that is not in use
        _ => NoValidator::Annotation,
    }
}

#[cfg(test)]
mod tests {
    use crate::{tests_util, Draft};
    use serde_json::{json, Value};
    use test_case::test_case;

    // The meta-schema does not cover the referenced location, so the keyword itself has to reject its value.
    #[test_case(Draft::Draft4, &json!({"uniqueItems": "yes"}), r#""yes" is not of type "boolean""#, "/uniqueItems"; "uniqueItems in draft 4")]
    #[test_case(Draft::Draft202012, &json!({"uniqueItems": 1}), r#"1 is not of type "boolean""#, "/uniqueItems"; "uniqueItems in 2020-12")]
    #[test_case(Draft::Draft7, &json!({"propertyNames": []}), r#"[] is not of types "boolean", "object""#, "/propertyNames"; "propertyNames in draft 7")]
    #[test_case(Draft::Draft202012, &json!({"propertyNames": 5}), r#"5 is not of types "boolean", "object""#, "/propertyNames"; "propertyNames in 2020-12")]
    #[test_case(Draft::Draft4, &json!({"items": 5}), r#"5 is not of types "boolean", "object""#, "/items"; "items in draft 4")]
    #[test_case(Draft::Draft202012, &json!({"items": null}), r#"null is not of types "boolean", "object""#, "/items"; "items in 2020-12")]
    #[test_case(Draft::Draft202012, &json!({"prefixItems": [{}], "items": "x"}), r#""x" is not of types "boolean", "object""#, "/items"; "items beside prefixItems")]
    #[test_case(Draft::Draft201909, &json!({"contentMediaType": 5}), r#"5 is not of type "string""#, "/contentMediaType"; "contentMediaType in 2019-09")]
    #[test_case(Draft::Draft202012, &json!({"contentEncoding": true}), r#"true is not of type "string""#, "/contentEncoding"; "contentEncoding in 2020-12")]
    #[test_case(Draft::Draft4, &json!({"maximum": 10, "exclusiveMaximum": 5}), r#"5 is not of type "boolean""#, "/exclusiveMaximum"; "exclusiveMaximum in draft 4")]
    #[test_case(Draft::Draft4, &json!({"minimum": 1, "exclusiveMinimum": 5}), r#"5 is not of type "boolean""#, "/exclusiveMinimum"; "exclusiveMinimum in draft 4")]
    #[test_case(Draft::Draft7, &json!({"properties": {}, "required": [1, "a"]}), r#"1 is not of type "string""#, "/required"; "first of two required names")]
    #[test_case(Draft::Draft202012, &json!({"properties": {}, "required": ["a", 1]}), r#"1 is not of type "string""#, "/required"; "second of two required names")]
    #[test_case(Draft::Draft4, &json!({"allOf": []}), "[] has less than 1 item", "/allOf"; "empty allOf in draft 4")]
    #[test_case(Draft::Draft202012, &json!({"anyOf": []}), "[] has less than 1 item", "/anyOf"; "empty anyOf in 2020-12")]
    #[test_case(Draft::Draft202012, &json!({"oneOf": []}), "[] has less than 1 item", "/oneOf"; "empty oneOf in 2020-12")]
    #[test_case(Draft::Draft4, &json!({"type": []}), "[] has less than 1 item", "/type"; "empty type in draft 4")]
    #[test_case(Draft::Draft202012, &json!({"type": []}), "[] has less than 1 item", "/type"; "empty type in 2020-12")]
    #[test_case(Draft::Draft4, &json!({"multipleOf": 0}), "0 is less than or equal to the minimum of 0", "/multipleOf"; "zero multipleOf in draft 4")]
    #[test_case(Draft::Draft202012, &json!({"multipleOf": -0.5}), "-0.5 is less than or equal to the minimum of 0", "/multipleOf"; "negative multipleOf in 2020-12")]
    #[test_case(Draft::Draft7, &json!({"minItems": -1.0}), "-1.0 is less than the minimum of 0", "/minItems"; "negative minItems with a fraction")]
    fn a_value_the_keyword_does_not_take_behind_a_reference_fails_the_build(
        draft: Draft,
        subschema: &Value,
        message: &str,
        location: &str,
    ) {
        tests_util::assert_compile_error_with(
            &crate::options().with_draft(draft),
            subschema,
            message,
            location,
        );
    }

    const ALL_DRAFTS: &[Draft] = &[
        Draft::Draft4,
        Draft::Draft6,
        Draft::Draft7,
        Draft::Draft201909,
        Draft::Draft202012,
    ];

    #[test_case(ALL_DRAFTS, "additionalProperties", &json!({}), &json!({"a": 1}); "additionalProperties")]
    #[test_case(ALL_DRAFTS, "additionalProperties", &json!({"properties": {"a": {}}, "patternProperties": {"^b": {}}}), &json!({"a": 1, "b": 2, "c": 3}); "additionalProperties beside properties and patternProperties")]
    #[test_case(&ALL_DRAFTS[1..], "propertyNames", &json!({}), &json!({"a": 1}); "propertyNames")]
    #[test_case(ALL_DRAFTS, "items", &json!({}), &json!([1, 2]); "items")]
    #[test_case(&[Draft::Draft202012], "items", &json!({"prefixItems": [{}]}), &json!([1, 2]); "items beside prefixItems")]
    #[test_case(&ALL_DRAFTS[..4], "additionalItems", &json!({"items": [{}]}), &json!([1, 2]); "additionalItems")]
    #[test_case(&ALL_DRAFTS[..4], "additionalItems", &json!({"items": {}}), &json!([1, 2]); "additionalItems beside a schema in items")]
    #[test_case(&ALL_DRAFTS[1..], "contains", &json!({}), &json!([1, 2]); "contains")]
    fn true_evaluates_as_the_empty_schema(
        drafts: &[Draft],
        keyword: &str,
        beside: &Value,
        instance: &Value,
    ) {
        for draft in drafts {
            let [actual, expected] = [json!(true), json!({})].map(|subschema| {
                let mut schema = beside.clone();
                schema[keyword] = subschema;
                // The Draft 4 meta-schema rejects `items: true`
                let evaluation = crate::options()
                    .with_draft(*draft)
                    .without_schema_validation()
                    .build(&schema)
                    .expect("schema compiles")
                    .evaluate(instance);
                serde_json::to_value(evaluation.hierarchical()).expect("hierarchical output")
            });
            assert_eq!(actual, expected, "{draft:?}");
        }
    }

    #[test_case(&json!({"prefixItems": [{}], "items": {"type": "integer"}}), &json!([ null, 2, 3, "foo" ]), r#""foo" is not of type "integer""#)]
    #[test_case(&json!({"prefixItems": [{}, {}, {}], "items": false}), &json!([ 1, 2, 3, 4 ]), r"False schema does not allow 4")]
    #[test_case(&json!({"prefixItems": [{}, {}, {}], "items": false}), &json!([ 1, 2, 3, 4, 5 ]), r"False schema does not allow 4")]
    #[test_case(&json!({"properties": {"foo": {}, "bar": {}}, "patternProperties": { "^v": {} }, "additionalProperties": false}), &json!({"foo" : 1, "bar" : 2, "quux" : "boom"}), r"Additional properties are not allowed ('quux' was unexpected)")]
    #[test_case(&json!({"anyOf": [{"type": "integer"}, {"minimum": 2}]}), &json!(1.5), r"1.5 is not valid under any of the schemas listed in the 'anyOf' keyword")]
    #[test_case(&json!({"const": 2}), &json!(5), r"2 was expected")]
    #[test_case(&json!({"contains": {"minimum": 5}}), &json!([2, 3, 4]), r"None of [2,3,4] are valid under the given schema")]
    #[test_case(&json!({"enum": []}), &json!(4), r#"Empty "enum" does not allow 4"#)]
    #[test_case(&json!({"enum": [[]]}), &json!(4), r"4 is not one of []")]
    #[test_case(&json!({"enum": [1]}), &json!(4), r"4 is not one of 1")]
    #[test_case(&json!({"enum": [1, 2]}), &json!(4), r"4 is not one of 1 or 2")]
    #[test_case(&json!({"enum": [1, 2, 3]}), &json!(4), r"4 is not one of 1, 2 or 3")]
    #[test_case(&json!({"enum": [1, 2, 3, 4]}), &json!(5), r"5 is not one of 1, 2 or 2 other candidates")]
    #[test_case(&json!({"enum": [1, 2, 3, 4, 5]}), &json!(6), r"6 is not one of 1, 2 or 3 other candidates")]
    #[test_case(&json!({"exclusiveMaximum": 3}), &json!(3.0), r"3.0 is greater than or equal to the maximum of 3")]
    #[test_case(&json!({"exclusiveMaximum": 3.0}), &json!(3.0), r"3.0 is greater than or equal to the maximum of 3.0")]
    #[test_case(&json!({"exclusiveMinimum": 1}), &json!(1.0), r"1.0 is less than or equal to the minimum of 1")]
    #[test_case(&json!({"exclusiveMinimum": 1.0}), &json!(1), r"1 is less than or equal to the minimum of 1.0")]
    #[test_case(&json!({"format": "ipv4"}), &json!("2001:0db8:85a3:0000:0000:8a2e:0370:7334"), r#""2001:0db8:85a3:0000:0000:8a2e:0370:7334" is not a "ipv4""#)]
    #[test_case(&json!({"maximum": 3}), &json!(3.5), r"3.5 is greater than the maximum of 3")]
    #[test_case(&json!({"maximum": 3.0}), &json!(3.5), r"3.5 is greater than the maximum of 3.0")]
    #[test_case(&json!({"minimum": 3}), &json!(2.5), r"2.5 is less than the minimum of 3")]
    #[test_case(&json!({"minimum": 3.0}), &json!(2.5), r"2.5 is less than the minimum of 3.0")]
    #[test_case(&json!({"maxItems": 2}), &json!([1, 2, 3]), r"[1,2,3] has more than 2 items")]
    #[test_case(&json!({"maxLength": 2}), &json!("foo"), r#""foo" is longer than 2 characters"#)]
    #[test_case(&json!({"maxProperties": 2}), &json!({"bar": 2, "baz": 3, "foo": 1}), r#"{"bar":2,"baz":3,"foo":1} has more than 2 properties"#)]
    #[test_case(&json!({"minimum": 1.1}), &json!(0.6), r"0.6 is less than the minimum of 1.1")]
    #[test_case(&json!({"minItems": 1}), &json!([]), r"[] has less than 1 item")]
    #[test_case(&json!({"minLength": 2}), &json!("f"), r#""f" is shorter than 2 characters"#)]
    #[test_case(&json!({"minProperties": 1}), &json!({}), r"{} has less than 1 property")]
    #[test_case(&json!({"multipleOf": 2}), &json!(7), r"7 is not a multiple of 2")]
    #[test_case(&json!({"not": {"type": "integer"}}), &json!(1), r#"{"type":"integer"} is not allowed for 1"#)]
    #[test_case(&json!({"oneOf": [{"type": "integer"}, {"minimum": 2}]}), &json!(1.1), r"1.1 is not valid under any of the schemas listed in the 'oneOf' keyword")]
    #[test_case(&json!({"oneOf": [{"type": "integer"}, {"minimum": 2}]}), &json!(3), r"3 is valid under more than one of the schemas listed in the 'oneOf' keyword")]
    #[test_case(&json!({"pattern": "^a*$"}), &json!("abc"), r#""abc" does not match "^a*$""#)]
    #[test_case(&json!({"properties": {"foo": {}, "bar": {}}, "required": ["foo"]}), &json!({"bar": 1}), r#""foo" is a required property"#)]
    #[test_case(&json!({"type": "integer"}), &json!(1.1), r#"1.1 is not of type "integer""#)]
    #[test_case(&json!({"type": ["integer", "string"]}), &json!(null), r#"null is not of types "integer", "string""#)]
    #[test_case(&json!({"uniqueItems": true}), &json!([1, 1]), r"[1,1] has non-unique elements")]
    fn error_message(schema: &Value, instance: &Value, expected: &str) {
        let validator = crate::options()
            .should_validate_formats(true)
            .build(schema)
            .expect("Invalid schema");
        let errors: Vec<_> = validator.iter_errors(instance).collect();
        assert_eq!(errors[0].to_string(), expected);
    }

    // Each keyword accepts an instance of a type it does not apply to
    #[test_case(&json!({"additionalProperties": {"type": "string"}}))]
    #[test_case(&json!({"additionalProperties": {"type": "string"}, "properties": {"foo": {}}}))]
    #[test_case(&json!({"additionalProperties": {"type": "string"}, "patternProperties": {"f.*o": {"type": "integer"}}}))]
    #[test_case(&json!({"additionalProperties": {"type": "string"}, "properties": {"foo": {}}, "patternProperties": {"f.*o": {"type": "integer"}}}))]
    #[test_case(&json!({"additionalProperties": false}))]
    #[test_case(&json!({"additionalProperties": false, "properties": {"foo": {}}}))]
    #[test_case(&json!({"additionalProperties": false, "patternProperties": {"f.*o": {"type": "integer"}}}))]
    #[test_case(&json!({"additionalProperties": false, "properties": {"foo": {}}, "patternProperties": {"f.*o": {"type": "integer"}}}))]
    #[test_case(&json!({"additionalItems": false, "prefixItems": [{"type": "string"}]}))]
    #[test_case(&json!({"additionalItems": {"type": "integer"}, "prefixItems": [{"type": "string"}]}))]
    #[test_case(&json!({"contains": {"minimum": 5}}))]
    #[test_case(&json!({"contentMediaType": "application/json"}))]
    #[test_case(&json!({"contentEncoding": "base64"}))]
    #[test_case(&json!({"contentEncoding": "base64", "contentMediaType": "application/json"}))]
    #[test_case(&json!({"dependencies": {"bar": ["foo"]}}))]
    #[test_case(&json!({"exclusiveMaximum": 5}))]
    #[test_case(&json!({"exclusiveMinimum": 5}))]
    #[test_case(&json!({"format": "ipv4"}))]
    #[test_case(&json!({"maximum": 2}))]
    #[test_case(&json!({"maxItems": 2}))]
    #[test_case(&json!({"maxProperties": 2}))]
    #[test_case(&json!({"minProperties": 2}))]
    #[test_case(&json!({"multipleOf": 2.5}))]
    #[test_case(&json!({"multipleOf": 2}))]
    #[test_case(&json!({"required": ["a"]}))]
    #[test_case(&json!({"pattern": "^a"}))]
    #[test_case(&json!({"patternProperties": {"f.*o": {"type": "integer"}}}))]
    #[test_case(&json!({"propertyNames": {"maxLength": 3}}))]
    fn is_valid_another_type(schema: &Value) {
        let instance = json!(null);
        assert!(crate::options()
            .should_validate_formats(true)
            .build(schema)
            .expect("Invalid schema")
            .is_valid(&instance));
    }
    #[test_case(&json!({"additionalProperties": false}), &json!({}))]
    #[test_case(&json!({"additionalItems": false, "items": true}), &json!([]))]
    fn is_valid(schema: &Value, instance: &Value) {
        assert!(crate::is_valid(schema, instance));
    }

    #[test_case(&json!({"type": "number"}), &json!(42))]
    #[test_case(&json!({"type": ["number", "null"]}), &json!(42))]
    fn integer_is_valid_number_multi_type(schema: &Value, instance: &Value) {
        assert!(crate::is_valid(schema, instance));
    }
    #[test_case(&json!({"enum": [0.0]}), &json!(0))]
    #[test_case(&json!({"enum": [[1.0]]}), &json!([1]))]
    #[test_case(&json!({"enum": [{"a": 1.0}]}), &json!({"a": 1}))]
    #[test_case(&json!({"enum": [[{"b": 1.0}]]}), &json!([{"b": 1}]))]
    #[test_case(&json!({"enum": [{"c": [1.0]}]}), &json!({"c": [1]}))]
    #[test_case(&json!({"const": 0.0}), &json!(0))]
    #[test_case(&json!({"const": [1.0]}), &json!([1]))]
    #[test_case(&json!({"const": {"a": 1.0}}), &json!({"a": 1}))]
    #[test_case(&json!({"const": [{"b": 1.0}]}), &json!([{"b": 1}]))]
    #[test_case(&json!({"const": {"c": [1.0]}}), &json!({"c": [1]}))]
    fn numeric_equivalence(schema: &Value, instance: &Value) {
        assert!(crate::is_valid(schema, instance));
    }

    #[test_case(crate::Draft::Draft4)]
    #[test_case(crate::Draft::Draft6)]
    #[test_case(crate::Draft::Draft7)]
    #[test_case(crate::Draft::Draft201909)]
    #[test_case(crate::Draft::Draft202012)]
    fn size_bounds_past_u64(draft: crate::Draft) {
        // No collection can reach `2^64`, so a `max*` bound there accepts every instance and a
        // `min*` bound rejects every one - but every draft must build the schema.
        const LIMIT: &str = "18446744073709551616";
        for (keyword, instance) in [
            ("maxLength", json!("ab")),
            ("minLength", json!("ab")),
            ("maxItems", json!([1, 2])),
            ("minItems", json!([1, 2])),
            ("maxProperties", json!({"a": 1})),
            ("minProperties", json!({"a": 1})),
        ] {
            let mut cases = vec![
                (
                    format!(r#"{{"{keyword}": {LIMIT}}}"#),
                    keyword.starts_with("max"),
                ),
                // The bound sits under `properties/a`, which none of these instances reach.
                (
                    format!(r#"{{"properties": {{"a": {{"{keyword}": {LIMIT}}}}}}}"#),
                    true,
                ),
            ];
            if keyword.ends_with("Items") {
                // The fused array-shape validator reads the bound on its own.
                cases.push((
                    format!(r#"{{"type": "array", "items": {{}}, "{keyword}": {LIMIT}}}"#),
                    keyword.starts_with("max"),
                ));
            }
            for (schema, expected) in cases {
                let schema: Value = serde_json::from_str(&schema).expect("Invalid JSON");
                let validator = crate::options()
                    .with_draft(draft)
                    .build(&schema)
                    .unwrap_or_else(|error| panic!("{schema} does not build: {error}"));
                assert_eq!(
                    validator.is_valid(&instance),
                    expected,
                    "{schema} against {instance}"
                );
            }
        }
    }

    #[test_case("-1")]
    #[test_case("1.5")]
    #[test_case(r#""x""#)]
    // `18446744073709551616.0` is indistinguishable from the integer without the raw JSON text.
    #[cfg_attr(feature = "arbitrary-precision", test_case("18446744073709551616.0"))]
    fn invalid_size_bounds_still_rejected(limit: &str) {
        for keyword in ["maxLength", "minItems", "maxProperties"] {
            let schema: Value = serde_json::from_str(&format!(r#"{{"{keyword}": {limit}}}"#))
                .expect("Invalid JSON");
            assert!(
                crate::options()
                    .with_draft(crate::Draft::Draft4)
                    .build(&schema)
                    .is_err(),
                "{schema} should not build"
            );
        }
    }

    // Without the raw JSON text `-0` reads as `-0.0`, a non-integer in Draft 4.
    #[cfg_attr(
        feature = "arbitrary-precision",
        test_case(Draft::Draft4, "-0"; "negative zero in draft 4")
    )]
    #[test_case(Draft::Draft6, "-0"; "negative zero in draft 6")]
    #[test_case(Draft::Draft202012, "-0"; "negative zero in 2020-12")]
    #[test_case(Draft::Draft202012, "0e5"; "zero with an exponent in 2020-12")]
    fn zero_as_a_size_bound(draft: Draft, limit: &str) {
        let schema: Value = serde_json::from_str(&format!(
            r##"{{"$ref": "#/elsewhere", "elsewhere": {{"maxItems": {limit}}}}}"##
        ))
        .expect("Invalid JSON");
        let validator = crate::options()
            .with_draft(draft)
            .build(&schema)
            .expect("Invalid schema");
        assert!(validator.is_valid(&json!([])));
        assert!(!validator.is_valid(&json!([1])));
    }

    #[test]
    fn required_all_properties() {
        let schema = json!({"required": ["foo", "bar"]});
        let instance = json!({});
        let validator = crate::validator_for(&schema).unwrap();
        let errors: Vec<_> = validator.iter_errors(&instance).collect();
        assert_eq!(errors.len(), 2);
        assert_eq!(errors[0].to_string(), r#""foo" is a required property"#);
        assert_eq!(errors[1].to_string(), r#""bar" is a required property"#);
    }

    #[cfg(feature = "arbitrary-precision")]
    mod large_numbers {
        use crate::tests_util;
        use serde_json::{json, Value};
        use test_case::test_case;

        fn number(text: &str) -> Value {
            serde_json::from_str(text).expect("valid JSON")
        }

        fn digits(count: usize) -> Value {
            number(&format!("1{}", "0".repeat(count)))
        }

        #[test_case(&json!({"type": "integer"}), &number("1e-30000"), false)]
        #[test_case(&json!({"const": 0}), &number("1e-30000"), false)]
        #[test_case(&json!({"enum": [0, 1]}), &number("1e-30000"), false)]
        #[test_case(&json!({"uniqueItems": true}), &json!([number("1e-30000"), number("2e-30000")]), true)]
        #[test_case(&json!({"multipleOf": 0.5}), &number("1e-30000"), false)]
        #[test_case(&json!({"multipleOf": 0.5}), &number("1e30000"), true)]
        #[test_case(&json!({"const": 0.5}), &digits(30000), false)]
        #[test_case(&json!({"enum": [0.5]}), &digits(30000), false)]
        #[test_case(&json!({"maximum": 0.5}), &digits(30000), false)]
        #[test_case(&json!({"exclusiveMinimum": 0.5}), &digits(30000), true)]
        #[test_case(&json!({"multipleOf": 0.5}), &digits(30000), true)]
        #[test_case(&json!({"maximum": digits(30000)}), &number("0.5"), true)]
        fn exact_answer(schema: &Value, instance: &Value, expected: bool) {
            tests_util::assert_validity(schema, instance, expected);
        }

        // Exponents too far out for exact arithmetic to materialise the number.
        #[test_case(r#"{"type": "integer"}"#, "1e-2000000", false)]
        #[test_case(r#"{"type": "integer"}"#, "1e2000000", true)]
        #[test_case(r#"{"type": "integer"}"#, "1.5e2000000", true)]
        #[test_case(r#"{"const": 0}"#, "1e-2000000", false)]
        #[test_case(r#"{"enum": [0]}"#, "1e-2000000", false)]
        #[test_case(r#"{"const": 1e2000000}"#, "10e1999999", true)]
        #[test_case(r#"{"const": 1e2000000}"#, "2e2000000", false)]
        #[test_case(r#"{"uniqueItems": true}"#, "[1e-2000000, 0.1e-1999999]", false)]
        #[test_case(r#"{"uniqueItems": true}"#, "[1e-2000000, 2e-2000000]", true)]
        #[test_case(r#"{"maximum": 0}"#, "1e-2000000", false)]
        #[test_case(r#"{"minimum": 0}"#, "-1e-2000000", false)]
        #[test_case(r#"{"exclusiveMinimum": 0}"#, "1e-2000000", true)]
        #[test_case(r#"{"exclusiveMaximum": 0}"#, "-1e-2000000", true)]
        #[test_case(r#"{"minimum": 0.1}"#, "1e-2000000", false)]
        #[test_case(r#"{"maximum": 18446744073709551616}"#, "1e2000000", false)]
        #[test_case(r#"{"maximum": 1e-2000000}"#, "0", true)]
        #[test_case(r#"{"maximum": 1e-2000000}"#, "2e-2000000", false)]
        #[test_case(r#"{"minimum": 1e-2000000}"#, "0.5e-1999999", true)]
        #[test_case(r#"{"minimum": 1e2000000}"#, "1e308", false)]
        #[test_case(r#"{"exclusiveMaximum": 1e2000000}"#, "1e2000000", false)]
        #[test_case(r#"{"multipleOf": 2}"#, "1e2000000", true)]
        #[test_case(r#"{"multipleOf": 3}"#, "1e2000000", false)]
        #[test_case(r#"{"multipleOf": 0.5}"#, "1e2000000", true)]
        #[test_case(r#"{"multipleOf": 0.5}"#, "1e-2000000", false)]
        #[test_case(r#"{"multipleOf": 18446744073709551616}"#, "1e2000000", true)]
        #[test_case(r#"{"multipleOf": 1e-2000000}"#, "3", true)]
        #[test_case(r#"{"multipleOf": 1e-2000000}"#, "1e-2000001", false)]
        #[test_case(r#"{"multipleOf": 1e2000000}"#, "3e2000000", true)]
        #[test_case(r#"{"multipleOf": 1e2000000}"#, "1e308", false)]
        fn past_exponent_cap(schema: &str, instance: &str, expected: bool) {
            exact_answer(&number(schema), &number(instance), expected);
        }

        // `1.000...0001`, with more digits than exact arithmetic takes on.
        #[test_case(r#"{"type": "integer"}"#, false)]
        #[test_case(r#"{"const": 1}"#, false)]
        #[test_case(r#"{"maximum": 1}"#, false)]
        #[test_case(r#"{"exclusiveMinimum": 1}"#, true)]
        #[test_case(r#"{"multipleOf": 0.5}"#, false)]
        fn past_digit_cap(schema: &str, expected: bool) {
            let instance = number(&format!("1.{}1", "0".repeat(2_000_000)));
            exact_answer(&number(schema), &instance, expected);
        }
    }
}
