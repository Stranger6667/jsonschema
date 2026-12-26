use std::collections::BTreeMap;

use jsonschema::{
    canonical::{
        AlwaysValid as CoreAlwaysValid, CanonicalKind, CanonicalSchema, CanonicalView,
        CanonicalizationError, Cause as CoreCause, Containment, ContainsView as CoreContainsView,
        Distinctness, EncodedContentView as CoreEncodedContentView,
        ObjectViolationView as CoreObjectViolationView, PreparedDocument, RawReason,
        Satisfiability, UnknownContainmentReason, UnknownSatisfiabilityReason,
        UnsatisfiableReason as CoreUnsatisfiableReason,
    },
    JsonType,
};
use strum::VariantArray;

use magnus::{
    function, method,
    prelude::*,
    scan_args::{get_kwargs, scan_args},
    typed_data,
    value::Lazy,
    DataTypeFunctions, Error, ExceptionClass, RClass, RHash, RModule, Ruby, TryConvert, Value,
};

use crate::{
    catch_callback_exit,
    options::{
        extract_pattern_options, parse_draft_symbol, NumberFormat, RbPatternOptions, KW_BASE_URI,
        KW_FORMATS, KW_REGISTRY, KW_RETRIEVER,
    },
    registry::Registry,
    retriever::make_retriever,
    ser::{to_schema_value, value_to_ruby},
    static_id::define_rb_intern,
};

define_rb_intern!(static CANONICAL_KW_DRAFT: "draft");
define_rb_intern!(static CANONICAL_KW_VALIDATE_FORMATS: "validate_formats");
define_rb_intern!(static CANONICAL_KW_IGNORE_UNKNOWN_FORMATS: "ignore_unknown_formats");
define_rb_intern!(static CANONICAL_KW_PATTERN_OPTIONS: "pattern_options");

type CanonicalKwArgs = magnus::scan_args::KwArgs<
    (),
    (
        Option<Value>,
        Option<RHash>,
        Option<bool>,
        Option<bool>,
        Option<Value>,
        Option<Value>,
        Option<Value>,
        Option<String>,
    ),
    (),
>;

macro_rules! canonical_error_class {
    ($static_name:ident, $class_name:literal) => {
        static $static_name: Lazy<ExceptionClass> = Lazy::new(|ruby| {
            let json_schema: RModule = ruby
                .class_object()
                .const_get("JSONSchema")
                .expect("JSONSchema");
            let canonical: RModule = json_schema.const_get("Canonical").expect("Canonical");
            let error_class: RClass = canonical.const_get($class_name).expect($class_name);
            let exception_class =
                ExceptionClass::from_value(error_class.as_value()).expect("ExceptionClass");
            // The cached handle is invisible to Ruby's GC; registration pins it across compaction.
            ruby.gc_register_mark_object(exception_class);
            exception_class
        });
    };
}

canonical_error_class!(CANONICALIZATION_ERROR_CLASS, "CanonicalizationError");
canonical_error_class!(INVALID_SCHEMA_TYPE_CLASS, "InvalidSchemaType");
canonical_error_class!(INVALID_PATTERN_CLASS, "InvalidPattern");
canonical_error_class!(INCOMPATIBLE_OPERANDS_CLASS, "IncompatibleOperands");
canonical_error_class!(UNSUPPORTED_OPERAND_CLASS, "UnsupportedOperand");
canonical_error_class!(UNSUPPORTED_RESULT_CLASS, "UnsupportedResult");

fn canonicalization_error(ruby: &Ruby, error: CanonicalizationError) -> Error {
    if let CanonicalizationError::ValidationError(validation_error) = error {
        return crate::raise_validation_error(ruby, validation_error, None, None);
    }
    let message = error.to_string();
    match error {
        CanonicalizationError::InvalidSchemaType(_) => {
            Error::new(ruby.get_inner(&INVALID_SCHEMA_TYPE_CLASS), message)
        }
        CanonicalizationError::InvalidPattern { .. } => {
            Error::new(ruby.get_inner(&INVALID_PATTERN_CLASS), message)
        }
        CanonicalizationError::IncompatibleOperands(_) => {
            Error::new(ruby.get_inner(&INCOMPATIBLE_OPERANDS_CLASS), message)
        }
        CanonicalizationError::UnsupportedOperand => {
            Error::new(ruby.get_inner(&UNSUPPORTED_OPERAND_CLASS), message)
        }
        CanonicalizationError::UnsupportedResult => {
            Error::new(ruby.get_inner(&UNSUPPORTED_RESULT_CLASS), message)
        }
        // `ValidationError` returns above; future variants fall back to the base canonical error.
        _ => Error::new(ruby.get_inner(&CANONICALIZATION_ERROR_CLASS), message),
    }
}

#[derive(magnus::TypedData, PartialEq, Eq, Hash)]
#[magnus(
    class = "JSONSchema::Canonical::CanonicalSchema",
    free_immediately,
    size
)]
pub struct RbCanonicalSchema {
    inner: CanonicalSchema,
}

impl DataTypeFunctions for RbCanonicalSchema {}

impl RbCanonicalSchema {
    fn to_json_schema(ruby: &Ruby, rb_self: &Self) -> Result<Value, Error> {
        value_to_ruby(ruby, &rb_self.inner.to_json_schema())
    }

    fn draft(ruby: &Ruby, rb_self: &Self) -> Value {
        let name = match rb_self.inner.draft() {
            jsonschema::Draft::Draft4 => "draft4",
            jsonschema::Draft::Draft6 => "draft6",
            jsonschema::Draft::Draft7 => "draft7",
            jsonschema::Draft::Draft201909 => "draft201909",
            _ => "draft202012",
        };
        ruby.sym_new(name).as_value()
    }

    fn excludes_integer_valued_floats(&self) -> bool {
        self.inner.excludes_integer_valued_floats()
    }

    fn kind(ruby: &Ruby, rb_self: &Self) -> Value {
        ruby.sym_new(rb_self.inner.kind().as_str()).as_value()
    }

    fn satisfiability(ruby: &Ruby, rb_self: &Self) -> Value {
        let result = rb_self.inner.satisfiability();
        let label = match result {
            Satisfiability::Yes | Satisfiability::No => result.as_str(),
            Satisfiability::Unknown(reason) => reason.as_str(),
        };
        ruby.sym_new(label).as_value()
    }

    fn inspect(ruby: &Ruby, rb_self: &Self) -> String {
        // Bounded: `inspect` runs implicitly (IRB, error messages) and a full
        // `to_json_schema` re-emits the whole document.
        format!(
            "#<JSONSchema::Canonical::CanonicalSchema kind={} draft={}>",
            Self::kind(ruby, rb_self).inspect(),
            Self::draft(ruby, rb_self).inspect()
        )
    }

    fn eq(rb_self: &Self, other: Value) -> bool {
        let Ok(other_ref) = <&RbCanonicalSchema>::try_convert(other) else {
            return false;
        };
        rb_self.inner == other_ref.inner
    }

    fn view(ruby: &Ruby, rb_self: &Self) -> Value {
        match rb_self.inner.view() {
            CanonicalView::MultiType(set) => ruby
                .obj_wrap(MultiTypeView {
                    types: set.iter().map(JsonType::as_str).collect(),
                })
                .as_value(),
            CanonicalView::TypedGroup(group) => ruby
                .obj_wrap(TypedGroupView {
                    type_name: group.ty.as_str(),
                    body: group.body,
                })
                .as_value(),
            CanonicalView::Const(value) => ruby.obj_wrap(ConstView { value }).as_value(),
            CanonicalView::Enum(values) => ruby.obj_wrap(EnumView { values }).as_value(),
            CanonicalView::True => ruby.obj_wrap(TrueView).as_value(),
            CanonicalView::False => ruby.obj_wrap(FalseView).as_value(),
            CanonicalView::String(view) => ruby
                .obj_wrap(StringView {
                    min_length: view.min_length,
                    max_length: view.max_length,
                    patterns: view.patterns,
                    excluded_patterns: view.excluded_patterns,
                    formats: view.formats,
                    excluded_formats: view.excluded_formats,
                    content_media_types: view.content_media_types,
                    content_encodings: view.content_encodings,
                    excluded: view.excluded,
                    encoded_contents: view.encoded_contents,
                })
                .as_value(),
            CanonicalView::Number(view) => ruby
                .obj_wrap(NumberView {
                    minimum: view.minimum,
                    exclusive_minimum: view.exclusive_minimum,
                    maximum: view.maximum,
                    exclusive_maximum: view.exclusive_maximum,
                    multiple_of: view.multiple_of,
                    not_multiple_of: view.not_multiple_of,
                    excludes_integers: view.excludes_integers,
                })
                .as_value(),
            CanonicalView::Integer(view) => ruby
                .obj_wrap(IntegerView {
                    minimum: view.minimum,
                    maximum: view.maximum,
                    multiple_of: view.multiple_of,
                    not_multiple_of: view.not_multiple_of,
                })
                .as_value(),
            CanonicalView::Array(view) => ruby
                .obj_wrap(ArrayView {
                    min_items: view.min_items,
                    max_items: view.max_items,
                    distinctness: view.distinctness.as_str(),
                    prefix_items: view.prefix_items,
                    items: view.items,
                    contains: view.contains,
                })
                .as_value(),
            CanonicalView::Object(view) => ruby
                .obj_wrap(ObjectView {
                    min_properties: view.min_properties,
                    max_properties: view.max_properties,
                    required: view.required,
                    property_names: view.property_names,
                    properties: view.properties,
                    pattern_properties: view.pattern_properties,
                    additional_properties: view.additional_properties,
                    violations: view.violations,
                })
                .as_value(),
            CanonicalView::Not(schema) => ruby.obj_wrap(NotView { schema: *schema }).as_value(),
            CanonicalView::AllOf(branches) => ruby.obj_wrap(AllOfView { branches }).as_value(),
            CanonicalView::AnyOf(branches) => ruby.obj_wrap(AnyOfView { branches }).as_value(),
            CanonicalView::OneOf(branches) => ruby.obj_wrap(OneOfView { branches }).as_value(),
            CanonicalView::Reference(uri) => ruby.obj_wrap(ReferenceView { uri }).as_value(),
            CanonicalView::Raw(raw) => ruby
                .obj_wrap(RawView {
                    schema: raw.schema,
                    reason: raw.reason,
                    pointer: raw.pointer,
                })
                .as_value(),
        }
    }

    fn intersect(ruby: &Ruby, rb_self: &Self, other: &Self) -> Result<Value, Error> {
        rb_self
            .inner
            .intersect(&other.inner)
            .map(|inner| ruby.obj_wrap(RbCanonicalSchema { inner }).as_value())
            .map_err(|error| canonicalization_error(ruby, error))
    }

    fn union(ruby: &Ruby, rb_self: &Self, other: &Self) -> Result<Value, Error> {
        rb_self
            .inner
            .union(&other.inner)
            .map(|inner| ruby.obj_wrap(RbCanonicalSchema { inner }).as_value())
            .map_err(|error| canonicalization_error(ruby, error))
    }

    fn subtract(ruby: &Ruby, rb_self: &Self, other: &Self) -> Result<Value, Error> {
        rb_self
            .inner
            .subtract(&other.inner)
            .map(|inner| ruby.obj_wrap(RbCanonicalSchema { inner }).as_value())
            .map_err(|error| canonicalization_error(ruby, error))
    }

    fn covers(ruby: &Ruby, rb_self: &Self, other: &Self) -> Result<Value, Error> {
        rb_self
            .inner
            .covers(&other.inner)
            .map(|containment| {
                let label = match containment {
                    Containment::Yes | Containment::No => containment.as_str(),
                    Containment::Unknown(reason) => reason.as_str(),
                };
                ruby.sym_new(label).as_value()
            })
            .map_err(|error| canonicalization_error(ruby, error))
    }

    fn negate(ruby: &Ruby, rb_self: &Self) -> Result<Value, Error> {
        rb_self
            .inner
            .negate()
            .map(|inner| ruby.obj_wrap(RbCanonicalSchema { inner }).as_value())
            .map_err(|error| canonicalization_error(ruby, error))
    }

    #[allow(clippy::needless_pass_by_value)]
    fn definition(ruby: &Ruby, rb_self: &Self, uri: String) -> Option<Value> {
        rb_self
            .inner
            .definition(&uri)
            .map(|inner| ruby.obj_wrap(RbCanonicalSchema { inner }).as_value())
    }

    fn definitions(ruby: &Ruby, rb_self: &Self) -> Result<RHash, Error> {
        let hash = ruby.hash_new();
        for (uri, target) in rb_self.inner.definitions() {
            let wrapped = ruby.obj_wrap(RbCanonicalSchema { inner: target });
            hash.aset(uri, wrapped)?;
        }
        Ok(hash)
    }
}

/// A schema the canonical form does not support structurally, kept verbatim.
#[derive(magnus::TypedData)]
#[magnus(class = "JSONSchema::Canonical::RawView", free_immediately)]
pub struct RawView {
    schema: serde_json::Value,
    reason: RawReason,
    pointer: Option<String>,
}

impl DataTypeFunctions for RawView {}

impl RawView {
    fn schema(ruby: &Ruby, rb_self: &Self) -> Result<Value, Error> {
        value_to_ruby(ruby, &rb_self.schema)
    }

    fn reason(ruby: &Ruby, rb_self: &Self) -> Value {
        ruby.sym_new(rb_self.reason.as_str()).as_value()
    }

    fn pointer(ruby: &Ruby, rb_self: &Self) -> Value {
        rb_self.pointer.as_ref().map_or_else(
            || ruby.qnil().as_value(),
            |pointer| ruby.str_new(pointer).as_value(),
        )
    }

    fn inspect(ruby: &Ruby, rb_self: &Self) -> Result<String, Error> {
        Ok(format!(
            "#<JSONSchema::Canonical::RawView schema={} reason={} pointer={}>",
            Self::schema(ruby, rb_self)?.inspect(),
            Self::reason(ruby, rb_self).inspect(),
            Self::pointer(ruby, rb_self).inspect()
        ))
    }

    fn deconstruct_keys(ruby: &Ruby, rb_self: &Self, _keys: Value) -> Result<RHash, Error> {
        let hash = ruby.hash_new();
        hash.aset(
            ruby.sym_new("schema"),
            value_to_ruby(ruby, &rb_self.schema)?,
        )?;
        hash.aset(ruby.sym_new("reason"), Self::reason(ruby, rb_self))?;
        hash.aset(ruby.sym_new("pointer"), Self::pointer(ruby, rb_self))?;
        Ok(hash)
    }
}

/// Accepts every value.
#[derive(magnus::TypedData)]
#[magnus(class = "JSONSchema::Canonical::TrueView", free_immediately)]
pub struct TrueView;

impl TrueView {
    fn inspect(_rb_self: &Self) -> String {
        "#<JSONSchema::Canonical::TrueView>".to_string()
    }
}

impl DataTypeFunctions for TrueView {}

/// Rejects every value.
#[derive(magnus::TypedData)]
#[magnus(class = "JSONSchema::Canonical::FalseView", free_immediately)]
pub struct FalseView;

impl FalseView {
    fn inspect(_rb_self: &Self) -> String {
        "#<JSONSchema::Canonical::FalseView>".to_string()
    }
}

impl DataTypeFunctions for FalseView {}

/// Accepts a value whose JSON type is in `types`.
#[derive(magnus::TypedData)]
#[magnus(class = "JSONSchema::Canonical::MultiTypeView", free_immediately)]
pub struct MultiTypeView {
    types: Vec<&'static str>,
}

impl DataTypeFunctions for MultiTypeView {}

impl MultiTypeView {
    fn types(ruby: &Ruby, rb_self: &Self) -> Result<Value, Error> {
        let array = ruby.ary_new_capa(rb_self.types.len());
        for type_name in &rb_self.types {
            array.push(ruby.sym_new(*type_name).as_value())?;
        }
        Ok(array.as_value())
    }

    fn inspect(ruby: &Ruby, rb_self: &Self) -> Result<String, Error> {
        Ok(format!(
            "#<JSONSchema::Canonical::MultiTypeView types={}>",
            Self::types(ruby, rb_self)?.inspect()
        ))
    }

    fn deconstruct_keys(ruby: &Ruby, rb_self: &Self, _keys: Value) -> Result<RHash, Error> {
        let hash = ruby.hash_new();
        hash.aset(ruby.sym_new("types"), Self::types(ruby, rb_self)?)?;
        Ok(hash)
    }
}

/// Accepts a value of JSON type `type_name` that `body` accepts.
#[derive(magnus::TypedData)]
#[magnus(class = "JSONSchema::Canonical::TypedGroupView", free_immediately)]
pub struct TypedGroupView {
    type_name: &'static str,
    body: CanonicalSchema,
}

impl DataTypeFunctions for TypedGroupView {}

impl TypedGroupView {
    fn type_name(ruby: &Ruby, rb_self: &Self) -> Value {
        ruby.sym_new(rb_self.type_name).as_value()
    }

    fn body(ruby: &Ruby, rb_self: &Self) -> Value {
        ruby.obj_wrap(RbCanonicalSchema {
            inner: rb_self.body.clone(),
        })
        .as_value()
    }

    fn inspect(ruby: &Ruby, rb_self: &Self) -> String {
        format!(
            "#<JSONSchema::Canonical::TypedGroupView type_name={}>",
            Self::type_name(ruby, rb_self).inspect()
        )
    }

    fn deconstruct_keys(ruby: &Ruby, rb_self: &Self, _keys: Value) -> Result<RHash, Error> {
        let hash = ruby.hash_new();
        hash.aset(ruby.sym_new("type_name"), Self::type_name(ruby, rb_self))?;
        hash.aset(ruby.sym_new("body"), Self::body(ruby, rb_self))?;
        Ok(hash)
    }
}

/// An absent bound is `nil`; a present one keeps its exact value.
fn bound_to_ruby(ruby: &Ruby, bound: Option<&serde_json::Number>) -> Result<Value, Error> {
    match bound {
        Some(number) => value_to_ruby(ruby, &serde_json::Value::Number(number.clone())),
        None => Ok(ruby.qnil().as_value()),
    }
}

fn divisors_to_ruby(ruby: &Ruby, divisors: &[serde_json::Number]) -> Result<Value, Error> {
    let array = ruby.ary_new_capa(divisors.len());
    for divisor in divisors {
        array.push(value_to_ruby(
            ruby,
            &serde_json::Value::Number(divisor.clone()),
        )?)?;
    }
    Ok(array.as_value())
}

fn strings_to_ruby<'a>(
    ruby: &Ruby,
    values: impl IntoIterator<Item = &'a String, IntoIter: ExactSizeIterator>,
) -> Result<Value, Error> {
    let values = values.into_iter();
    let array = ruby.ary_new_capa(values.len());
    for value in values {
        array.push(ruby.str_new(value).as_value())?;
    }
    Ok(array.as_value())
}

/// A string within `min_length`..`max_length`, matching every listed constraint and none of the
/// excluded ones.
#[derive(magnus::TypedData)]
#[magnus(class = "JSONSchema::Canonical::StringView", free_immediately)]
pub struct StringView {
    min_length: Option<serde_json::Number>,
    max_length: Option<serde_json::Number>,
    patterns: Vec<String>,
    excluded_patterns: Vec<String>,
    formats: Vec<String>,
    excluded_formats: Vec<String>,
    content_media_types: Vec<String>,
    content_encodings: Vec<String>,
    excluded: Vec<String>,
    encoded_contents: Vec<CoreEncodedContentView>,
}

impl DataTypeFunctions for StringView {}

impl StringView {
    fn min_length(ruby: &Ruby, rb_self: &Self) -> Result<Value, Error> {
        bound_to_ruby(ruby, rb_self.min_length.as_ref())
    }

    fn max_length(ruby: &Ruby, rb_self: &Self) -> Result<Value, Error> {
        bound_to_ruby(ruby, rb_self.max_length.as_ref())
    }

    fn patterns(ruby: &Ruby, rb_self: &Self) -> Result<Value, Error> {
        strings_to_ruby(ruby, &rb_self.patterns)
    }

    fn excluded_patterns(ruby: &Ruby, rb_self: &Self) -> Result<Value, Error> {
        strings_to_ruby(ruby, &rb_self.excluded_patterns)
    }

    fn formats(ruby: &Ruby, rb_self: &Self) -> Result<Value, Error> {
        strings_to_ruby(ruby, &rb_self.formats)
    }

    fn excluded_formats(ruby: &Ruby, rb_self: &Self) -> Result<Value, Error> {
        strings_to_ruby(ruby, &rb_self.excluded_formats)
    }

    fn content_media_types(ruby: &Ruby, rb_self: &Self) -> Result<Value, Error> {
        strings_to_ruby(ruby, &rb_self.content_media_types)
    }

    fn content_encodings(ruby: &Ruby, rb_self: &Self) -> Result<Value, Error> {
        strings_to_ruby(ruby, &rb_self.content_encodings)
    }

    fn excluded(ruby: &Ruby, rb_self: &Self) -> Result<Value, Error> {
        strings_to_ruby(ruby, &rb_self.excluded)
    }

    fn encoded_contents(ruby: &Ruby, rb_self: &Self) -> Result<Value, Error> {
        let array = ruby.ary_new_capa(rb_self.encoded_contents.len());
        for content in &rb_self.encoded_contents {
            array.push(
                ruby.obj_wrap(EncodedContentView::from_core(content))
                    .as_value(),
            )?;
        }
        Ok(array.as_value())
    }

    fn inspect(ruby: &Ruby, rb_self: &Self) -> Result<String, Error> {
        Ok(format!(
            "#<JSONSchema::Canonical::StringView min_length={} max_length={} patterns={} excluded_patterns={} formats={} excluded_formats={} content_media_types={} content_encodings={} excluded={} encoded_contents={}>",
            Self::min_length(ruby, rb_self)?.inspect(),
            Self::max_length(ruby, rb_self)?.inspect(),
            Self::patterns(ruby, rb_self)?.inspect(),
            Self::excluded_patterns(ruby, rb_self)?.inspect(),
            Self::formats(ruby, rb_self)?.inspect(),
            Self::excluded_formats(ruby, rb_self)?.inspect(),
            Self::content_media_types(ruby, rb_self)?.inspect(),
            Self::content_encodings(ruby, rb_self)?.inspect(),
            Self::excluded(ruby, rb_self)?.inspect(),
            Self::encoded_contents(ruby, rb_self)?.inspect()
        ))
    }

    fn deconstruct_keys(ruby: &Ruby, rb_self: &Self, _keys: Value) -> Result<RHash, Error> {
        let hash = ruby.hash_new();
        hash.aset(ruby.sym_new("min_length"), Self::min_length(ruby, rb_self)?)?;
        hash.aset(ruby.sym_new("max_length"), Self::max_length(ruby, rb_self)?)?;
        hash.aset(ruby.sym_new("patterns"), Self::patterns(ruby, rb_self)?)?;
        hash.aset(
            ruby.sym_new("excluded_patterns"),
            Self::excluded_patterns(ruby, rb_self)?,
        )?;
        hash.aset(ruby.sym_new("formats"), Self::formats(ruby, rb_self)?)?;
        hash.aset(
            ruby.sym_new("excluded_formats"),
            Self::excluded_formats(ruby, rb_self)?,
        )?;
        hash.aset(
            ruby.sym_new("content_media_types"),
            Self::content_media_types(ruby, rb_self)?,
        )?;
        hash.aset(
            ruby.sym_new("content_encodings"),
            Self::content_encodings(ruby, rb_self)?,
        )?;
        hash.aset(ruby.sym_new("excluded"), Self::excluded(ruby, rb_self)?)?;
        hash.aset(
            ruby.sym_new("encoded_contents"),
            Self::encoded_contents(ruby, rb_self)?,
        )?;
        Ok(hash)
    }
}

/// The string decodes from `encoding` to a string of `media_type`.
#[derive(magnus::TypedData)]
#[magnus(class = "JSONSchema::Canonical::EncodedContentView", free_immediately)]
pub struct EncodedContentView {
    encoding: String,
    media_type: String,
}

impl DataTypeFunctions for EncodedContentView {}

impl EncodedContentView {
    fn from_core(content: &CoreEncodedContentView) -> Self {
        Self {
            encoding: content.encoding.clone(),
            media_type: content.media_type.clone(),
        }
    }

    fn encoding(&self) -> &str {
        &self.encoding
    }

    fn media_type(&self) -> &str {
        &self.media_type
    }

    fn inspect(ruby: &Ruby, rb_self: &Self) -> String {
        format!(
            "#<JSONSchema::Canonical::EncodedContentView encoding={} media_type={}>",
            ruby.str_new(&rb_self.encoding).as_value().inspect(),
            ruby.str_new(&rb_self.media_type).as_value().inspect()
        )
    }

    fn deconstruct_keys(ruby: &Ruby, rb_self: &Self, _keys: Value) -> Result<RHash, Error> {
        let hash = ruby.hash_new();
        hash.aset(ruby.sym_new("encoding"), rb_self.encoding())?;
        hash.aset(ruby.sym_new("media_type"), rb_self.media_type())?;
        Ok(hash)
    }
}

/// A number value within a real interval.
#[derive(magnus::TypedData)]
#[magnus(class = "JSONSchema::Canonical::NumberView", free_immediately)]
pub struct NumberView {
    minimum: Option<serde_json::Number>,
    exclusive_minimum: bool,
    maximum: Option<serde_json::Number>,
    exclusive_maximum: bool,
    multiple_of: Vec<serde_json::Number>,
    not_multiple_of: Vec<serde_json::Number>,
    excludes_integers: bool,
}

impl DataTypeFunctions for NumberView {}

impl NumberView {
    fn minimum(ruby: &Ruby, rb_self: &Self) -> Result<Value, Error> {
        bound_to_ruby(ruby, rb_self.minimum.as_ref())
    }

    fn exclusive_minimum(ruby: &Ruby, rb_self: &Self) -> Value {
        ruby.into_value(rb_self.exclusive_minimum)
    }

    fn maximum(ruby: &Ruby, rb_self: &Self) -> Result<Value, Error> {
        bound_to_ruby(ruby, rb_self.maximum.as_ref())
    }

    fn exclusive_maximum(ruby: &Ruby, rb_self: &Self) -> Value {
        ruby.into_value(rb_self.exclusive_maximum)
    }

    fn multiple_of(ruby: &Ruby, rb_self: &Self) -> Result<Value, Error> {
        divisors_to_ruby(ruby, &rb_self.multiple_of)
    }

    fn not_multiple_of(ruby: &Ruby, rb_self: &Self) -> Result<Value, Error> {
        divisors_to_ruby(ruby, &rb_self.not_multiple_of)
    }

    fn excludes_integers(ruby: &Ruby, rb_self: &Self) -> Value {
        ruby.into_value(rb_self.excludes_integers)
    }

    fn inspect(ruby: &Ruby, rb_self: &Self) -> Result<String, Error> {
        Ok(format!(
            "#<JSONSchema::Canonical::NumberView minimum={} exclusive_minimum={} maximum={} exclusive_maximum={} multiple_of={} not_multiple_of={} excludes_integers={}>",
            Self::minimum(ruby, rb_self)?.inspect(),
            Self::exclusive_minimum(ruby, rb_self).inspect(),
            Self::maximum(ruby, rb_self)?.inspect(),
            Self::exclusive_maximum(ruby, rb_self).inspect(),
            Self::multiple_of(ruby, rb_self)?.inspect(),
            Self::not_multiple_of(ruby, rb_self)?.inspect(),
            Self::excludes_integers(ruby, rb_self).inspect()
        ))
    }

    fn deconstruct_keys(ruby: &Ruby, rb_self: &Self, _keys: Value) -> Result<RHash, Error> {
        let hash = ruby.hash_new();
        hash.aset(ruby.sym_new("minimum"), Self::minimum(ruby, rb_self)?)?;
        hash.aset(
            ruby.sym_new("exclusive_minimum"),
            Self::exclusive_minimum(ruby, rb_self),
        )?;
        hash.aset(ruby.sym_new("maximum"), Self::maximum(ruby, rb_self)?)?;
        hash.aset(
            ruby.sym_new("exclusive_maximum"),
            Self::exclusive_maximum(ruby, rb_self),
        )?;
        hash.aset(
            ruby.sym_new("multiple_of"),
            Self::multiple_of(ruby, rb_self)?,
        )?;
        hash.aset(
            ruby.sym_new("not_multiple_of"),
            Self::not_multiple_of(ruby, rb_self)?,
        )?;
        hash.aset(
            ruby.sym_new("excludes_integers"),
            Self::excludes_integers(ruby, rb_self),
        )?;
        Ok(hash)
    }
}

/// An integer within `minimum`..`maximum`, a multiple of every `multiple_of` and of no
/// `not_multiple_of` divisor.
#[derive(magnus::TypedData)]
#[magnus(class = "JSONSchema::Canonical::IntegerView", free_immediately)]
pub struct IntegerView {
    minimum: Option<serde_json::Number>,
    maximum: Option<serde_json::Number>,
    multiple_of: Vec<serde_json::Number>,
    not_multiple_of: Vec<serde_json::Number>,
}

impl DataTypeFunctions for IntegerView {}

impl IntegerView {
    fn minimum(ruby: &Ruby, rb_self: &Self) -> Result<Value, Error> {
        bound_to_ruby(ruby, rb_self.minimum.as_ref())
    }

    fn maximum(ruby: &Ruby, rb_self: &Self) -> Result<Value, Error> {
        bound_to_ruby(ruby, rb_self.maximum.as_ref())
    }

    fn multiple_of(ruby: &Ruby, rb_self: &Self) -> Result<Value, Error> {
        divisors_to_ruby(ruby, &rb_self.multiple_of)
    }

    fn not_multiple_of(ruby: &Ruby, rb_self: &Self) -> Result<Value, Error> {
        divisors_to_ruby(ruby, &rb_self.not_multiple_of)
    }

    fn inspect(ruby: &Ruby, rb_self: &Self) -> Result<String, Error> {
        Ok(format!(
            "#<JSONSchema::Canonical::IntegerView minimum={} maximum={} multiple_of={} not_multiple_of={}>",
            Self::minimum(ruby, rb_self)?.inspect(),
            Self::maximum(ruby, rb_self)?.inspect(),
            Self::multiple_of(ruby, rb_self)?.inspect(),
            Self::not_multiple_of(ruby, rb_self)?.inspect()
        ))
    }

    fn deconstruct_keys(ruby: &Ruby, rb_self: &Self, _keys: Value) -> Result<RHash, Error> {
        let hash = ruby.hash_new();
        hash.aset(ruby.sym_new("minimum"), Self::minimum(ruby, rb_self)?)?;
        hash.aset(ruby.sym_new("maximum"), Self::maximum(ruby, rb_self)?)?;
        hash.aset(
            ruby.sym_new("multiple_of"),
            Self::multiple_of(ruby, rb_self)?,
        )?;
        hash.aset(
            ruby.sym_new("not_multiple_of"),
            Self::not_multiple_of(ruby, rb_self)?,
        )?;
        Ok(hash)
    }
}

/// An array value's constraints.
#[derive(magnus::TypedData)]
#[magnus(class = "JSONSchema::Canonical::ArrayView", free_immediately)]
#[allow(clippy::struct_field_names)]
pub struct ArrayView {
    min_items: Option<serde_json::Number>,
    max_items: Option<serde_json::Number>,
    distinctness: &'static str,
    prefix_items: Vec<CanonicalSchema>,
    items: Option<CanonicalSchema>,
    contains: Vec<CoreContainsView>,
}

impl DataTypeFunctions for ArrayView {}

impl ArrayView {
    fn min_items(ruby: &Ruby, rb_self: &Self) -> Result<Value, Error> {
        bound_to_ruby(ruby, rb_self.min_items.as_ref())
    }

    fn max_items(ruby: &Ruby, rb_self: &Self) -> Result<Value, Error> {
        bound_to_ruby(ruby, rb_self.max_items.as_ref())
    }

    fn distinctness(ruby: &Ruby, rb_self: &Self) -> Value {
        ruby.sym_new(rb_self.distinctness).as_value()
    }

    fn prefix_items(ruby: &Ruby, rb_self: &Self) -> Result<Value, Error> {
        let array = ruby.ary_new_capa(rb_self.prefix_items.len());
        for schema in &rb_self.prefix_items {
            array.push(
                ruby.obj_wrap(RbCanonicalSchema {
                    inner: schema.clone(),
                })
                .as_value(),
            )?;
        }
        Ok(array.as_value())
    }

    fn items(ruby: &Ruby, rb_self: &Self) -> Value {
        match &rb_self.items {
            Some(items) => ruby
                .obj_wrap(RbCanonicalSchema {
                    inner: items.clone(),
                })
                .as_value(),
            None => ruby.qnil().as_value(),
        }
    }

    fn contains(ruby: &Ruby, rb_self: &Self) -> Result<Value, Error> {
        let array = ruby.ary_new_capa(rb_self.contains.len());
        for entry in &rb_self.contains {
            array.push(ruby.obj_wrap(ContainsView::from_core(entry)).as_value())?;
        }
        Ok(array.as_value())
    }

    fn inspect(ruby: &Ruby, rb_self: &Self) -> Result<String, Error> {
        Ok(format!(
            "#<JSONSchema::Canonical::ArrayView min_items={} max_items={} distinctness={} prefix_items={} items={} contains={}>",
            Self::min_items(ruby, rb_self)?.inspect(),
            Self::max_items(ruby, rb_self)?.inspect(),
            Self::distinctness(ruby, rb_self).inspect(),
            Self::prefix_items(ruby, rb_self)?.inspect(),
            Self::items(ruby, rb_self).inspect(),
            Self::contains(ruby, rb_self)?.inspect()
        ))
    }

    fn deconstruct_keys(ruby: &Ruby, rb_self: &Self, _keys: Value) -> Result<RHash, Error> {
        let hash = ruby.hash_new();
        hash.aset(ruby.sym_new("min_items"), Self::min_items(ruby, rb_self)?)?;
        hash.aset(ruby.sym_new("max_items"), Self::max_items(ruby, rb_self)?)?;
        hash.aset(
            ruby.sym_new("distinctness"),
            Self::distinctness(ruby, rb_self),
        )?;
        hash.aset(
            ruby.sym_new("prefix_items"),
            Self::prefix_items(ruby, rb_self)?,
        )?;
        hash.aset(ruby.sym_new("items"), Self::items(ruby, rb_self))?;
        hash.aset(ruby.sym_new("contains"), Self::contains(ruby, rb_self)?)?;
        Ok(hash)
    }
}

/// One `contains` requirement of an array. An absent minimum means the default of one.
#[derive(magnus::TypedData)]
#[magnus(class = "JSONSchema::Canonical::ContainsView", free_immediately)]
pub struct ContainsView {
    schema: CanonicalSchema,
    min_contains: Option<serde_json::Number>,
    max_contains: Option<serde_json::Number>,
}

impl DataTypeFunctions for ContainsView {}

impl ContainsView {
    fn from_core(entry: &CoreContainsView) -> Self {
        Self {
            schema: entry.schema.clone(),
            min_contains: entry.min_contains.clone(),
            max_contains: entry.max_contains.clone(),
        }
    }

    fn schema(ruby: &Ruby, rb_self: &Self) -> Value {
        ruby.obj_wrap(RbCanonicalSchema {
            inner: rb_self.schema.clone(),
        })
        .as_value()
    }

    fn min_contains(ruby: &Ruby, rb_self: &Self) -> Result<Value, Error> {
        bound_to_ruby(ruby, rb_self.min_contains.as_ref())
    }

    fn max_contains(ruby: &Ruby, rb_self: &Self) -> Result<Value, Error> {
        bound_to_ruby(ruby, rb_self.max_contains.as_ref())
    }

    fn inspect(ruby: &Ruby, rb_self: &Self) -> Result<String, Error> {
        Ok(format!(
            "#<JSONSchema::Canonical::ContainsView schema={} min_contains={} max_contains={}>",
            Self::schema(ruby, rb_self).inspect(),
            Self::min_contains(ruby, rb_self)?.inspect(),
            Self::max_contains(ruby, rb_self)?.inspect()
        ))
    }

    fn deconstruct_keys(ruby: &Ruby, rb_self: &Self, _keys: Value) -> Result<RHash, Error> {
        let hash = ruby.hash_new();
        hash.aset(ruby.sym_new("schema"), Self::schema(ruby, rb_self))?;
        hash.aset(
            ruby.sym_new("min_contains"),
            Self::min_contains(ruby, rb_self)?,
        )?;
        hash.aset(
            ruby.sym_new("max_contains"),
            Self::max_contains(ruby, rb_self)?,
        )?;
        Ok(hash)
    }
}

fn object_violation_to_ruby(ruby: &Ruby, violation: &CoreObjectViolationView) -> Value {
    match violation {
        CoreObjectViolationView::NameFails(schema) => ruby
            .obj_wrap(NameFailsView {
                schema: schema.clone(),
            })
            .as_value(),
        CoreObjectViolationView::UndeclaredValueFails {
            names,
            patterns,
            additional,
        } => ruby
            .obj_wrap(UndeclaredValueFailsView {
                names: names.clone(),
                patterns: patterns.clone(),
                additional: additional.clone(),
            })
            .as_value(),
        CoreObjectViolationView::PatternValueFails { pattern, schema } => ruby
            .obj_wrap(PatternValueFailsView {
                pattern: pattern.clone(),
                schema: schema.clone(),
            })
            .as_value(),
    }
}

/// Some key's name fails the schema.
#[derive(magnus::TypedData)]
#[magnus(class = "JSONSchema::Canonical::NameFailsView", free_immediately)]
pub struct NameFailsView {
    schema: CanonicalSchema,
}

impl DataTypeFunctions for NameFailsView {}

impl NameFailsView {
    fn schema(ruby: &Ruby, rb_self: &Self) -> Value {
        ruby.obj_wrap(RbCanonicalSchema {
            inner: rb_self.schema.clone(),
        })
        .as_value()
    }

    fn inspect(ruby: &Ruby, rb_self: &Self) -> String {
        format!(
            "#<JSONSchema::Canonical::NameFailsView schema={}>",
            Self::schema(ruby, rb_self).inspect()
        )
    }

    fn deconstruct_keys(ruby: &Ruby, rb_self: &Self, _keys: Value) -> Result<RHash, Error> {
        let hash = ruby.hash_new();
        hash.aset(ruby.sym_new("schema"), Self::schema(ruby, rb_self))?;
        Ok(hash)
    }
}

/// Some key outside `names` and matching none of `patterns` has a value failing `additional`.
#[derive(magnus::TypedData)]
#[magnus(
    class = "JSONSchema::Canonical::UndeclaredValueFailsView",
    free_immediately
)]
pub struct UndeclaredValueFailsView {
    names: Vec<String>,
    patterns: Vec<String>,
    additional: CanonicalSchema,
}

impl DataTypeFunctions for UndeclaredValueFailsView {}

impl UndeclaredValueFailsView {
    fn names(ruby: &Ruby, rb_self: &Self) -> Result<Value, Error> {
        let array = ruby.ary_new_capa(rb_self.names.len());
        for name in &rb_self.names {
            array.push(ruby.str_new(name))?;
        }
        Ok(array.as_value())
    }

    fn patterns(ruby: &Ruby, rb_self: &Self) -> Result<Value, Error> {
        let array = ruby.ary_new_capa(rb_self.patterns.len());
        for pattern in &rb_self.patterns {
            array.push(ruby.str_new(pattern))?;
        }
        Ok(array.as_value())
    }

    fn additional(ruby: &Ruby, rb_self: &Self) -> Value {
        ruby.obj_wrap(RbCanonicalSchema {
            inner: rb_self.additional.clone(),
        })
        .as_value()
    }

    fn inspect(ruby: &Ruby, rb_self: &Self) -> Result<String, Error> {
        Ok(format!(
            "#<JSONSchema::Canonical::UndeclaredValueFailsView names={} patterns={} additional={}>",
            Self::names(ruby, rb_self)?.inspect(),
            Self::patterns(ruby, rb_self)?.inspect(),
            Self::additional(ruby, rb_self).inspect()
        ))
    }

    fn deconstruct_keys(ruby: &Ruby, rb_self: &Self, _keys: Value) -> Result<RHash, Error> {
        let hash = ruby.hash_new();
        hash.aset(ruby.sym_new("names"), Self::names(ruby, rb_self)?)?;
        hash.aset(ruby.sym_new("patterns"), Self::patterns(ruby, rb_self)?)?;
        hash.aset(ruby.sym_new("additional"), Self::additional(ruby, rb_self))?;
        Ok(hash)
    }
}

/// Some key matching `pattern` has a value failing `schema`.
#[derive(magnus::TypedData)]
#[magnus(
    class = "JSONSchema::Canonical::PatternValueFailsView",
    free_immediately
)]
pub struct PatternValueFailsView {
    pattern: String,
    schema: CanonicalSchema,
}

impl DataTypeFunctions for PatternValueFailsView {}

impl PatternValueFailsView {
    fn pattern(ruby: &Ruby, rb_self: &Self) -> Value {
        ruby.str_new(&rb_self.pattern).as_value()
    }

    fn schema(ruby: &Ruby, rb_self: &Self) -> Value {
        ruby.obj_wrap(RbCanonicalSchema {
            inner: rb_self.schema.clone(),
        })
        .as_value()
    }

    fn inspect(ruby: &Ruby, rb_self: &Self) -> String {
        format!(
            "#<JSONSchema::Canonical::PatternValueFailsView pattern={} schema={}>",
            Self::pattern(ruby, rb_self).inspect(),
            Self::schema(ruby, rb_self).inspect()
        )
    }

    fn deconstruct_keys(ruby: &Ruby, rb_self: &Self, _keys: Value) -> Result<RHash, Error> {
        let hash = ruby.hash_new();
        hash.aset(ruby.sym_new("pattern"), Self::pattern(ruby, rb_self))?;
        hash.aset(ruby.sym_new("schema"), Self::schema(ruby, rb_self))?;
        Ok(hash)
    }
}

/// An object value's constraints.
#[derive(magnus::TypedData)]
#[magnus(class = "JSONSchema::Canonical::ObjectView", free_immediately)]
pub struct ObjectView {
    min_properties: Option<serde_json::Number>,
    max_properties: Option<serde_json::Number>,
    required: Vec<String>,
    property_names: Option<CanonicalSchema>,
    properties: std::collections::BTreeMap<String, CanonicalSchema>,
    pattern_properties: std::collections::BTreeMap<String, CanonicalSchema>,
    additional_properties: Option<CanonicalSchema>,
    violations: Vec<CoreObjectViolationView>,
}

impl DataTypeFunctions for ObjectView {}

impl ObjectView {
    fn min_properties(ruby: &Ruby, rb_self: &Self) -> Result<Value, Error> {
        bound_to_ruby(ruby, rb_self.min_properties.as_ref())
    }

    fn max_properties(ruby: &Ruby, rb_self: &Self) -> Result<Value, Error> {
        bound_to_ruby(ruby, rb_self.max_properties.as_ref())
    }

    fn required(ruby: &Ruby, rb_self: &Self) -> Result<Value, Error> {
        let array = ruby.ary_new_capa(rb_self.required.len());
        for key in &rb_self.required {
            array.push(ruby.str_new(key))?;
        }
        Ok(array.as_value())
    }

    fn property_names(ruby: &Ruby, rb_self: &Self) -> Value {
        match &rb_self.property_names {
            Some(names) => ruby
                .obj_wrap(RbCanonicalSchema {
                    inner: names.clone(),
                })
                .as_value(),
            None => ruby.qnil().as_value(),
        }
    }

    fn properties(ruby: &Ruby, rb_self: &Self) -> Result<RHash, Error> {
        let hash = ruby.hash_new();
        for (key, schema) in &rb_self.properties {
            let wrapped = ruby.obj_wrap(RbCanonicalSchema {
                inner: schema.clone(),
            });
            hash.aset(key.as_str(), wrapped)?;
        }
        Ok(hash)
    }

    fn pattern_properties(ruby: &Ruby, rb_self: &Self) -> Result<RHash, Error> {
        let hash = ruby.hash_new();
        for (pattern, schema) in &rb_self.pattern_properties {
            let wrapped = ruby.obj_wrap(RbCanonicalSchema {
                inner: schema.clone(),
            });
            hash.aset(pattern.as_str(), wrapped)?;
        }
        Ok(hash)
    }

    fn additional_properties(ruby: &Ruby, rb_self: &Self) -> Value {
        match &rb_self.additional_properties {
            Some(additional) => ruby
                .obj_wrap(RbCanonicalSchema {
                    inner: additional.clone(),
                })
                .as_value(),
            None => ruby.qnil().as_value(),
        }
    }

    fn violations(ruby: &Ruby, rb_self: &Self) -> Result<Value, Error> {
        let array = ruby.ary_new_capa(rb_self.violations.len());
        for violation in &rb_self.violations {
            array.push(object_violation_to_ruby(ruby, violation))?;
        }
        Ok(array.as_value())
    }

    fn inspect(ruby: &Ruby, rb_self: &Self) -> Result<String, Error> {
        Ok(format!(
            "#<JSONSchema::Canonical::ObjectView min_properties={} max_properties={} required={} property_names={} properties={} pattern_properties={}>",
            Self::min_properties(ruby, rb_self)?.inspect(),
            Self::max_properties(ruby, rb_self)?.inspect(),
            Self::required(ruby, rb_self)?.inspect(),
            Self::property_names(ruby, rb_self).inspect(),
            Self::properties(ruby, rb_self)?.inspect(),
            Self::pattern_properties(ruby, rb_self)?.inspect()
        ))
    }

    fn deconstruct_keys(ruby: &Ruby, rb_self: &Self, _keys: Value) -> Result<RHash, Error> {
        let hash = ruby.hash_new();
        hash.aset(
            ruby.sym_new("min_properties"),
            Self::min_properties(ruby, rb_self)?,
        )?;
        hash.aset(
            ruby.sym_new("max_properties"),
            Self::max_properties(ruby, rb_self)?,
        )?;
        hash.aset(ruby.sym_new("required"), Self::required(ruby, rb_self)?)?;
        hash.aset(
            ruby.sym_new("property_names"),
            Self::property_names(ruby, rb_self),
        )?;
        hash.aset(ruby.sym_new("properties"), Self::properties(ruby, rb_self)?)?;
        hash.aset(
            ruby.sym_new("pattern_properties"),
            Self::pattern_properties(ruby, rb_self)?,
        )?;
        hash.aset(
            ruby.sym_new("additional_properties"),
            Self::additional_properties(ruby, rb_self),
        )?;
        hash.aset(ruby.sym_new("violations"), Self::violations(ruby, rb_self)?)?;
        Ok(hash)
    }
}

/// Accepts a value any branch accepts.
#[derive(magnus::TypedData)]
#[magnus(class = "JSONSchema::Canonical::AnyOfView", free_immediately)]
pub struct AnyOfView {
    branches: Vec<CanonicalSchema>,
}

impl DataTypeFunctions for AnyOfView {}

impl AnyOfView {
    fn branches(ruby: &Ruby, rb_self: &Self) -> Result<Value, Error> {
        let array = ruby.ary_new_capa(rb_self.branches.len());
        for branch in &rb_self.branches {
            array.push(
                ruby.obj_wrap(RbCanonicalSchema {
                    inner: branch.clone(),
                })
                .as_value(),
            )?;
        }
        Ok(array.as_value())
    }

    fn inspect(ruby: &Ruby, rb_self: &Self) -> Result<String, Error> {
        let kinds = ruby.ary_new_capa(rb_self.branches.len());
        for branch in &rb_self.branches {
            kinds.push(ruby.sym_new(branch.kind().as_str()).as_value())?;
        }
        Ok(format!(
            "#<JSONSchema::Canonical::AnyOfView branches={}>",
            kinds.as_value().inspect()
        ))
    }

    fn deconstruct_keys(ruby: &Ruby, rb_self: &Self, _keys: Value) -> Result<RHash, Error> {
        let hash = ruby.hash_new();
        hash.aset(ruby.sym_new("branches"), Self::branches(ruby, rb_self)?)?;
        Ok(hash)
    }
}

/// Accepts a value exactly one branch accepts.
#[derive(magnus::TypedData)]
#[magnus(class = "JSONSchema::Canonical::OneOfView", free_immediately)]
pub struct OneOfView {
    branches: Vec<CanonicalSchema>,
}

impl DataTypeFunctions for OneOfView {}

impl OneOfView {
    fn branches(ruby: &Ruby, rb_self: &Self) -> Result<Value, Error> {
        let array = ruby.ary_new_capa(rb_self.branches.len());
        for branch in &rb_self.branches {
            array.push(
                ruby.obj_wrap(RbCanonicalSchema {
                    inner: branch.clone(),
                })
                .as_value(),
            )?;
        }
        Ok(array.as_value())
    }

    fn inspect(ruby: &Ruby, rb_self: &Self) -> Result<String, Error> {
        let kinds = ruby.ary_new_capa(rb_self.branches.len());
        for branch in &rb_self.branches {
            kinds.push(ruby.sym_new(branch.kind().as_str()).as_value())?;
        }
        Ok(format!(
            "#<JSONSchema::Canonical::OneOfView branches={}>",
            kinds.as_value().inspect()
        ))
    }

    fn deconstruct_keys(ruby: &Ruby, rb_self: &Self, _keys: Value) -> Result<RHash, Error> {
        let hash = ruby.hash_new();
        hash.aset(ruby.sym_new("branches"), Self::branches(ruby, rb_self)?)?;
        Ok(hash)
    }
}

/// Accepts a value every branch accepts.
#[derive(magnus::TypedData)]
#[magnus(class = "JSONSchema::Canonical::AllOfView", free_immediately)]
pub struct AllOfView {
    branches: Vec<CanonicalSchema>,
}

impl DataTypeFunctions for AllOfView {}

impl AllOfView {
    fn branches(ruby: &Ruby, rb_self: &Self) -> Result<Value, Error> {
        let array = ruby.ary_new_capa(rb_self.branches.len());
        for branch in &rb_self.branches {
            array.push(
                ruby.obj_wrap(RbCanonicalSchema {
                    inner: branch.clone(),
                })
                .as_value(),
            )?;
        }
        Ok(array.as_value())
    }

    fn inspect(ruby: &Ruby, rb_self: &Self) -> Result<String, Error> {
        let kinds = ruby.ary_new_capa(rb_self.branches.len());
        for branch in &rb_self.branches {
            kinds.push(ruby.sym_new(branch.kind().as_str()).as_value())?;
        }
        Ok(format!(
            "#<JSONSchema::Canonical::AllOfView branches={}>",
            kinds.as_value().inspect()
        ))
    }

    fn deconstruct_keys(ruby: &Ruby, rb_self: &Self, _keys: Value) -> Result<RHash, Error> {
        let hash = ruby.hash_new();
        hash.aset(ruby.sym_new("branches"), Self::branches(ruby, rb_self)?)?;
        Ok(hash)
    }
}

/// Accepts the values `schema` rejects, keeping the references it names symbolic.
#[derive(magnus::TypedData)]
#[magnus(class = "JSONSchema::Canonical::NotView", free_immediately)]
pub struct NotView {
    schema: CanonicalSchema,
}

impl DataTypeFunctions for NotView {}

impl NotView {
    fn schema(ruby: &Ruby, rb_self: &Self) -> Value {
        ruby.obj_wrap(RbCanonicalSchema {
            inner: rb_self.schema.clone(),
        })
        .as_value()
    }

    fn inspect(rb_self: &Self) -> String {
        format!(
            "#<JSONSchema::Canonical::NotView schema={}>",
            rb_self.schema.kind().as_str()
        )
    }

    fn deconstruct_keys(ruby: &Ruby, rb_self: &Self, _keys: Value) -> Result<RHash, Error> {
        let hash = ruby.hash_new();
        hash.aset(ruby.sym_new("schema"), Self::schema(ruby, rb_self))?;
        Ok(hash)
    }
}

/// A symbolic JSON Schema reference.
#[derive(magnus::TypedData)]
#[magnus(class = "JSONSchema::Canonical::ReferenceView", free_immediately)]
pub struct ReferenceView {
    uri: String,
}

impl DataTypeFunctions for ReferenceView {}

impl ReferenceView {
    fn uri(rb_self: &Self) -> String {
        rb_self.uri.clone()
    }

    fn inspect(rb_self: &Self) -> String {
        format!(
            "#<JSONSchema::Canonical::ReferenceView uri={:?}>",
            rb_self.uri
        )
    }

    fn deconstruct_keys(ruby: &Ruby, rb_self: &Self, _keys: Value) -> Result<RHash, Error> {
        let hash = ruby.hash_new();
        hash.aset(ruby.sym_new("uri"), rb_self.uri.clone())?;
        Ok(hash)
    }
}

/// Exactly one accepted value.
#[derive(magnus::TypedData)]
#[magnus(class = "JSONSchema::Canonical::ConstView", free_immediately)]
pub struct ConstView {
    value: serde_json::Value,
}

impl DataTypeFunctions for ConstView {}

impl ConstView {
    fn value(ruby: &Ruby, rb_self: &Self) -> Result<Value, Error> {
        value_to_ruby(ruby, &rb_self.value)
    }

    fn inspect(ruby: &Ruby, rb_self: &Self) -> Result<String, Error> {
        Ok(format!(
            "#<JSONSchema::Canonical::ConstView value={}>",
            Self::value(ruby, rb_self)?.inspect()
        ))
    }

    fn deconstruct_keys(ruby: &Ruby, rb_self: &Self, _keys: Value) -> Result<RHash, Error> {
        let hash = ruby.hash_new();
        hash.aset(ruby.sym_new("value"), Self::value(ruby, rb_self)?)?;
        Ok(hash)
    }
}

/// A sorted, deduplicated finite set of accepted values.
#[derive(magnus::TypedData)]
#[magnus(class = "JSONSchema::Canonical::EnumView", free_immediately)]
pub struct EnumView {
    values: Vec<serde_json::Value>,
}

impl DataTypeFunctions for EnumView {}

impl EnumView {
    fn values(ruby: &Ruby, rb_self: &Self) -> Result<Value, Error> {
        let array = ruby.ary_new_capa(rb_self.values.len());
        for value in &rb_self.values {
            array.push(value_to_ruby(ruby, value)?)?;
        }
        Ok(array.as_value())
    }

    fn inspect(ruby: &Ruby, rb_self: &Self) -> Result<String, Error> {
        Ok(format!(
            "#<JSONSchema::Canonical::EnumView values={}>",
            Self::values(ruby, rb_self)?.inspect()
        ))
    }

    fn deconstruct_keys(ruby: &Ruby, rb_self: &Self, _keys: Value) -> Result<RHash, Error> {
        let hash = ruby.hash_new();
        hash.aset(ruby.sym_new("values"), Self::values(ruby, rb_self)?)?;
        Ok(hash)
    }
}

/// A schema location and the keywords there that a reason names.
#[derive(magnus::TypedData)]
#[magnus(class = "JSONSchema::Canonical::Cause", free_immediately)]
pub struct Cause {
    pointer: String,
    keywords: Vec<String>,
}

impl DataTypeFunctions for Cause {}

impl Cause {
    fn pointer(ruby: &Ruby, rb_self: &Self) -> Value {
        ruby.str_new(&rb_self.pointer).as_value()
    }

    fn keywords(ruby: &Ruby, rb_self: &Self) -> Result<Value, Error> {
        let array = ruby.ary_new_capa(rb_self.keywords.len());
        for keyword in &rb_self.keywords {
            array.push(ruby.str_new(keyword))?;
        }
        Ok(array.as_value())
    }

    fn eq(rb_self: &Self, other: Value) -> bool {
        let Ok(other_ref) = <&Cause>::try_convert(other) else {
            return false;
        };
        rb_self.pointer == other_ref.pointer && rb_self.keywords == other_ref.keywords
    }

    fn inspect(ruby: &Ruby, rb_self: &Self) -> Result<String, Error> {
        Ok(format!(
            "#<JSONSchema::Canonical::Cause pointer={} keywords={}>",
            Self::pointer(ruby, rb_self).inspect(),
            Self::keywords(ruby, rb_self)?.inspect()
        ))
    }

    fn deconstruct_keys(ruby: &Ruby, rb_self: &Self, _keys: Value) -> Result<RHash, Error> {
        let hash = ruby.hash_new();
        hash.aset(ruby.sym_new("pointer"), Self::pointer(ruby, rb_self))?;
        hash.aset(ruby.sym_new("keywords"), Self::keywords(ruby, rb_self)?)?;
        Ok(hash)
    }
}

/// The subschemas and keywords of a document that accept every value, by JSON Pointer.
#[derive(magnus::TypedData)]
#[magnus(class = "JSONSchema::Canonical::AlwaysValid", free_immediately)]
pub struct AlwaysValid {
    inner: CoreAlwaysValid,
}

impl DataTypeFunctions for AlwaysValid {}

impl AlwaysValid {
    fn subschemas(ruby: &Ruby, rb_self: &Self) -> Result<Value, Error> {
        strings_to_ruby(ruby, &rb_self.inner.subschemas)
    }

    fn keywords(ruby: &Ruby, rb_self: &Self) -> Result<Value, Error> {
        strings_to_ruby(ruby, &rb_self.inner.keywords)
    }

    fn eq(rb_self: &Self, other: Value) -> bool {
        <&AlwaysValid>::try_convert(other).is_ok_and(|other| rb_self.inner == other.inner)
    }

    fn inspect(ruby: &Ruby, rb_self: &Self) -> Result<String, Error> {
        Ok(format!(
            "#<JSONSchema::Canonical::AlwaysValid subschemas={} keywords={}>",
            Self::subschemas(ruby, rb_self)?.inspect(),
            Self::keywords(ruby, rb_self)?.inspect()
        ))
    }

    fn deconstruct_keys(ruby: &Ruby, rb_self: &Self, _keys: Value) -> Result<RHash, Error> {
        let hash = ruby.hash_new();
        hash.aset(ruby.sym_new("subschemas"), Self::subschemas(ruby, rb_self)?)?;
        hash.aset(ruby.sym_new("keywords"), Self::keywords(ruby, rb_self)?)?;
        Ok(hash)
    }
}

/// The subschema is written as `false`.
#[derive(magnus::TypedData)]
#[magnus(class = "JSONSchema::Canonical::LiteralReason", free_immediately)]
pub struct LiteralReason;

impl DataTypeFunctions for LiteralReason {}

impl LiteralReason {
    fn inspect(_rb_self: &Self) -> &'static str {
        "#<JSONSchema::Canonical::LiteralReason>"
    }

    fn deconstruct_keys(ruby: &Ruby, _rb_self: &Self, _keys: Value) -> RHash {
        ruby.hash_new()
    }
}

/// One required part accepts no value; a subschema part is also reported under its own pointer.
#[derive(magnus::TypedData)]
#[magnus(class = "JSONSchema::Canonical::EmptyReason", free_immediately)]
pub struct EmptyReason {
    cause: CoreCause,
}

impl DataTypeFunctions for EmptyReason {}

impl EmptyReason {
    fn cause(ruby: &Ruby, rb_self: &Self) -> Value {
        cause_to_ruby(ruby, rb_self.cause.clone())
    }

    fn inspect(ruby: &Ruby, rb_self: &Self) -> String {
        format!(
            "#<JSONSchema::Canonical::EmptyReason cause={}>",
            Self::cause(ruby, rb_self).inspect()
        )
    }

    fn deconstruct_keys(ruby: &Ruby, rb_self: &Self, _keys: Value) -> Result<RHash, Error> {
        let hash = ruby.hash_new();
        hash.aset(ruby.sym_new("cause"), Self::cause(ruby, rb_self))?;
        Ok(hash)
    }
}

/// Each part accepts values; no value satisfies all of them together.
#[derive(magnus::TypedData)]
#[magnus(class = "JSONSchema::Canonical::ConflictReason", free_immediately)]
pub struct ConflictReason {
    causes: Vec<CoreCause>,
}

impl DataTypeFunctions for ConflictReason {}

impl ConflictReason {
    fn causes(ruby: &Ruby, rb_self: &Self) -> Result<Value, Error> {
        let array = ruby.ary_new_capa(rb_self.causes.len());
        for cause in &rb_self.causes {
            array.push(cause_to_ruby(ruby, cause.clone()))?;
        }
        Ok(array.as_value())
    }

    fn inspect(ruby: &Ruby, rb_self: &Self) -> Result<String, Error> {
        Ok(format!(
            "#<JSONSchema::Canonical::ConflictReason causes={}>",
            Self::causes(ruby, rb_self)?.inspect()
        ))
    }

    fn deconstruct_keys(ruby: &Ruby, rb_self: &Self, _keys: Value) -> Result<RHash, Error> {
        let hash = ruby.hash_new();
        hash.aset(ruby.sym_new("causes"), Self::causes(ruby, rb_self)?)?;
        Ok(hash)
    }
}

fn cause_to_ruby(ruby: &Ruby, cause: CoreCause) -> Value {
    ruby.obj_wrap(Cause {
        pointer: cause.pointer,
        keywords: cause.keywords,
    })
    .as_value()
}

fn reason_to_ruby(ruby: &Ruby, reason: CoreUnsatisfiableReason) -> Value {
    match reason {
        CoreUnsatisfiableReason::Literal => ruby.obj_wrap(LiteralReason).as_value(),
        CoreUnsatisfiableReason::Empty(cause) => ruby.obj_wrap(EmptyReason { cause }).as_value(),
        CoreUnsatisfiableReason::Conflict(causes) => {
            ruby.obj_wrap(ConflictReason { causes }).as_value()
        }
    }
}

/// Read the keyword arguments every canonicalization entry point takes, and run `call` with them.
fn with_canonical_options<R>(
    ruby: &Ruby,
    keywords: RHash,
    call: impl FnOnce(jsonschema::canonical::CanonicalizeOptions<'_>) -> Result<R, Error>,
) -> Result<R, Error> {
    let base_kwargs: CanonicalKwArgs = get_kwargs(
        keywords,
        &[],
        &[
            *CANONICAL_KW_DRAFT,
            *KW_FORMATS,
            *CANONICAL_KW_VALIDATE_FORMATS,
            *CANONICAL_KW_IGNORE_UNKNOWN_FORMATS,
            *CANONICAL_KW_PATTERN_OPTIONS,
            *KW_RETRIEVER,
            *KW_REGISTRY,
            *KW_BASE_URI,
        ],
    )?;
    let (
        draft_val,
        formats,
        validate_formats,
        ignore_unknown_formats,
        pattern_options,
        retriever_val,
        registry_val,
        base_uri,
    ) = base_kwargs.optional;

    let mut options = jsonschema::canonical::options();
    if let Some(draft) = draft_val {
        options = options.with_draft(parse_draft_symbol(ruby, draft)?);
    }
    if let Some(formats) = formats {
        for item in formats.enumeratorize("each", ()) {
            let (name, check): (String, Value) = TryConvert::try_convert(item?)?;
            options = if <&NumberFormat>::try_convert(check).is_ok() {
                options.with_custom_number_format(name)
            } else if check.respond_to("call", false)? {
                options.with_custom_format(name)
            } else {
                return Err(Error::new(
                    ruby.exception_type_error(),
                    format!("Format checker for '{name}' must be a callable (Proc or Lambda)"),
                ));
            };
        }
    }
    if let Some(validate_formats) = validate_formats {
        options = options.should_validate_formats(validate_formats);
    }
    if let Some(ignore_unknown_formats) = ignore_unknown_formats {
        options = options.should_ignore_unknown_formats(ignore_unknown_formats);
    }
    if let Some(val) = pattern_options {
        match extract_pattern_options(ruby, val)? {
            RbPatternOptions::Fancy(inner) => options = options.with_pattern_options(inner),
            RbPatternOptions::Regex(inner) => options = options.with_pattern_options(inner),
        }
    }
    let mut has_retriever = false;
    if let Some(val) = retriever_val {
        if let Some(retriever) = make_retriever(ruby, val)? {
            options = options.with_retriever(retriever);
            has_retriever = true;
        }
    }
    if let Some(base_uri) = base_uri {
        options = options.with_base_uri(base_uri);
    }
    let Some(val) = registry_val else {
        return call(options);
    };
    if val.is_nil() {
        return call(options);
    }
    let registry: &Registry = TryConvert::try_convert(val).map_err(|_| {
        Error::new(
            ruby.exception_type_error(),
            "registry must be a JSONSchema::Registry instance",
        )
    })?;
    if !has_retriever {
        if let Some(value) = registry.retriever_value(ruby) {
            if let Some(retriever) = make_retriever(ruby, value)? {
                options = options.with_retriever(retriever);
            }
        }
    }
    call(options.with_registry(registry.inner.as_ref()))
}

/// The subschemas of `schema` that accept no value, keyed by JSON Pointer, with the reason for
/// each.
fn find_unsatisfiable(ruby: &Ruby, args: &[Value]) -> Result<Value, Error> {
    with_prepared_document(ruby, args, |prepared| {
        let reasons = prepared
            .unsatisfiable()
            .map_err(|error| canonicalization_error(ruby, error))?;
        Ok(reasons_to_ruby(ruby, reasons)?.as_value())
    })
}

/// Why the branches of an `anyOf` or `oneOf` fail, by the JSON Pointer of the branch, for each
/// subschema of `schema` that accepts no value because of one.
fn find_unsatisfiable_branches(ruby: &Ruby, args: &[Value]) -> Result<Value, Error> {
    with_prepared_document(ruby, args, |prepared| {
        let subschemas = prepared
            .unsatisfiable_branches()
            .map_err(|error| canonicalization_error(ruby, error))?;
        let hash = ruby.hash_new_capa(subschemas.len());
        for (pointer, branches) in subschemas {
            hash.aset(ruby.str_new(&pointer), reasons_to_ruby(ruby, branches)?)?;
        }
        Ok(hash.as_value())
    })
}

fn with_prepared_document(
    ruby: &Ruby,
    args: &[Value],
    read: impl FnOnce(&PreparedDocument<'_>) -> Result<Value, Error>,
) -> Result<Value, Error> {
    let parsed = scan_args::<(Value,), (), (), (), _, ()>(args)?;
    let (schema_arg,) = parsed.required;
    let schema_value = to_schema_value(ruby, schema_arg)?;
    with_canonical_options(ruby, parsed.keywords, |options| {
        let prepared = catch_callback_exit(|| options.prepare(&schema_value))?
            .map_err(|error| canonicalization_error(ruby, error))?;
        read(&prepared)
    })
}

fn reasons_to_ruby(
    ruby: &Ruby,
    reasons: BTreeMap<String, CoreUnsatisfiableReason>,
) -> Result<RHash, Error> {
    let hash = ruby.hash_new_capa(reasons.len());
    for (pointer, reason) in reasons {
        hash.aset(ruby.str_new(&pointer), reason_to_ruby(ruby, reason))?;
    }
    Ok(hash)
}

/// The subschemas and keywords of `schema` that accept every value.
fn find_always_valid(ruby: &Ruby, args: &[Value]) -> Result<Value, Error> {
    with_prepared_document(ruby, args, |prepared| {
        let inner = prepared.always_valid();
        Ok(ruby.obj_wrap(AlwaysValid { inner }).as_value())
    })
}

fn canonicalize(ruby: &Ruby, args: &[Value]) -> Result<Value, Error> {
    let parsed = scan_args::<(Value,), (), (), (), _, ()>(args)?;
    let (schema_arg,) = parsed.required;
    let schema_value = to_schema_value(ruby, schema_arg)?;
    with_canonical_options(ruby, parsed.keywords, |options| {
        catch_callback_exit(|| options.canonicalize(&schema_value))?
            .map(|inner| ruby.obj_wrap(RbCanonicalSchema { inner }).as_value())
            .map_err(|error| canonicalization_error(ruby, error))
    })
}

fn define_labels<Label: Copy + Into<&'static str>>(
    ruby: &Ruby,
    canonical_module: &RModule,
    name: &str,
    labels: &[Label],
) -> Result<(), Error> {
    let module = canonical_module.define_module(name)?;
    let all = ruby.ary_new_capa(labels.len());
    for label in labels {
        let label: &'static str = (*label).into();
        let symbol = ruby.sym_new(label).as_value();
        module.const_set(label.to_uppercase().as_str(), symbol)?;
        all.push(symbol)?;
    }
    all.freeze();
    module.const_set("ALL", all)?;
    Ok(())
}

pub(crate) fn init_canonical(ruby: &Ruby, module: &RModule) -> Result<(), Error> {
    let canonical_module = module.define_module("Canonical")?;

    let base_error =
        canonical_module.define_error("CanonicalizationError", ruby.exception_standard_error())?;
    canonical_module.define_error("InvalidSchemaType", base_error)?;
    canonical_module.define_error("InvalidPattern", base_error)?;
    canonical_module.define_error("IncompatibleOperands", base_error)?;
    canonical_module.define_error("UnsupportedOperand", base_error)?;
    canonical_module.define_error("UnsupportedResult", base_error)?;

    define_labels(
        ruby,
        &canonical_module,
        "Containment",
        &[Containment::Yes.as_str(), Containment::No.as_str()],
    )?;
    define_labels(
        ruby,
        &canonical_module,
        "UnknownContainmentReason",
        UnknownContainmentReason::VARIANTS,
    )?;
    define_labels(
        ruby,
        &canonical_module,
        "Satisfiability",
        &[Satisfiability::Yes.as_str(), Satisfiability::No.as_str()],
    )?;
    define_labels(
        ruby,
        &canonical_module,
        "UnknownSatisfiabilityReason",
        UnknownSatisfiabilityReason::VARIANTS,
    )?;
    define_labels(
        ruby,
        &canonical_module,
        "Distinctness",
        Distinctness::VARIANTS,
    )?;
    define_labels(ruby, &canonical_module, "Kind", CanonicalKind::VARIANTS)?;
    define_labels(ruby, &canonical_module, "RawReason", RawReason::VARIANTS)?;

    let canonical_schema = canonical_module.define_class("CanonicalSchema", ruby.class_object())?;
    canonical_schema.define_method(
        "to_json_schema",
        method!(RbCanonicalSchema::to_json_schema, 0),
    )?;
    canonical_schema.define_method("draft", method!(RbCanonicalSchema::draft, 0))?;
    canonical_schema.define_method(
        "excludes_integer_valued_floats?",
        method!(RbCanonicalSchema::excludes_integer_valued_floats, 0),
    )?;
    canonical_schema.define_method("kind", method!(RbCanonicalSchema::kind, 0))?;
    canonical_schema.define_method("inspect", method!(RbCanonicalSchema::inspect, 0))?;
    canonical_schema.define_method("==", method!(RbCanonicalSchema::eq, 1))?;
    canonical_schema.define_method(
        "eql?",
        method!(<RbCanonicalSchema as typed_data::IsEql>::is_eql, 1),
    )?;
    canonical_schema.define_method(
        "hash",
        method!(<RbCanonicalSchema as typed_data::Hash>::hash, 0),
    )?;
    canonical_schema.define_method("view", method!(RbCanonicalSchema::view, 0))?;
    canonical_schema.define_method("intersect", method!(RbCanonicalSchema::intersect, 1))?;
    canonical_schema.define_method("union", method!(RbCanonicalSchema::union, 1))?;
    canonical_schema.define_method("subtract", method!(RbCanonicalSchema::subtract, 1))?;
    canonical_schema.define_method("covers", method!(RbCanonicalSchema::covers, 1))?;
    canonical_schema.define_method("negate", method!(RbCanonicalSchema::negate, 0))?;
    canonical_schema.define_method("definition", method!(RbCanonicalSchema::definition, 1))?;
    canonical_schema.define_method("definitions", method!(RbCanonicalSchema::definitions, 0))?;
    canonical_schema.define_method(
        "satisfiability",
        method!(RbCanonicalSchema::satisfiability, 0),
    )?;

    let true_view = canonical_module.define_class("TrueView", ruby.class_object())?;
    true_view.define_method("inspect", method!(TrueView::inspect, 0))?;
    let false_view = canonical_module.define_class("FalseView", ruby.class_object())?;
    false_view.define_method("inspect", method!(FalseView::inspect, 0))?;

    let multi_type_view = canonical_module.define_class("MultiTypeView", ruby.class_object())?;
    multi_type_view.define_method("types", method!(MultiTypeView::types, 0))?;
    multi_type_view.define_method("inspect", method!(MultiTypeView::inspect, 0))?;
    multi_type_view.define_method(
        "deconstruct_keys",
        method!(MultiTypeView::deconstruct_keys, 1),
    )?;

    let typed_group_view = canonical_module.define_class("TypedGroupView", ruby.class_object())?;
    typed_group_view.define_method("type_name", method!(TypedGroupView::type_name, 0))?;
    typed_group_view.define_method("body", method!(TypedGroupView::body, 0))?;
    typed_group_view.define_method("inspect", method!(TypedGroupView::inspect, 0))?;
    typed_group_view.define_method(
        "deconstruct_keys",
        method!(TypedGroupView::deconstruct_keys, 1),
    )?;

    let const_view = canonical_module.define_class("ConstView", ruby.class_object())?;
    const_view.define_method("value", method!(ConstView::value, 0))?;
    const_view.define_method("inspect", method!(ConstView::inspect, 0))?;
    const_view.define_method("deconstruct_keys", method!(ConstView::deconstruct_keys, 1))?;

    let enum_view = canonical_module.define_class("EnumView", ruby.class_object())?;
    enum_view.define_method("values", method!(EnumView::values, 0))?;
    enum_view.define_method("inspect", method!(EnumView::inspect, 0))?;
    enum_view.define_method("deconstruct_keys", method!(EnumView::deconstruct_keys, 1))?;

    let string_view = canonical_module.define_class("StringView", ruby.class_object())?;
    string_view.define_method("min_length", method!(StringView::min_length, 0))?;
    string_view.define_method("max_length", method!(StringView::max_length, 0))?;
    string_view.define_method("patterns", method!(StringView::patterns, 0))?;
    string_view.define_method(
        "excluded_patterns",
        method!(StringView::excluded_patterns, 0),
    )?;
    string_view.define_method("formats", method!(StringView::formats, 0))?;
    string_view.define_method("excluded_formats", method!(StringView::excluded_formats, 0))?;
    string_view.define_method(
        "content_media_types",
        method!(StringView::content_media_types, 0),
    )?;
    string_view.define_method(
        "content_encodings",
        method!(StringView::content_encodings, 0),
    )?;
    string_view.define_method("excluded", method!(StringView::excluded, 0))?;
    string_view.define_method("encoded_contents", method!(StringView::encoded_contents, 0))?;
    string_view.define_method("inspect", method!(StringView::inspect, 0))?;
    string_view.define_method("deconstruct_keys", method!(StringView::deconstruct_keys, 1))?;

    let encoded_content_view =
        canonical_module.define_class("EncodedContentView", ruby.class_object())?;
    encoded_content_view.define_method("encoding", method!(EncodedContentView::encoding, 0))?;
    encoded_content_view.define_method("media_type", method!(EncodedContentView::media_type, 0))?;
    encoded_content_view.define_method("inspect", method!(EncodedContentView::inspect, 0))?;
    encoded_content_view.define_method(
        "deconstruct_keys",
        method!(EncodedContentView::deconstruct_keys, 1),
    )?;

    let number_view = canonical_module.define_class("NumberView", ruby.class_object())?;
    number_view.define_method("minimum", method!(NumberView::minimum, 0))?;
    number_view.define_method(
        "exclusive_minimum",
        method!(NumberView::exclusive_minimum, 0),
    )?;
    number_view.define_method("maximum", method!(NumberView::maximum, 0))?;
    number_view.define_method(
        "exclusive_maximum",
        method!(NumberView::exclusive_maximum, 0),
    )?;
    number_view.define_method("multiple_of", method!(NumberView::multiple_of, 0))?;
    number_view.define_method("not_multiple_of", method!(NumberView::not_multiple_of, 0))?;
    number_view.define_method(
        "excludes_integers",
        method!(NumberView::excludes_integers, 0),
    )?;
    number_view.define_method("inspect", method!(NumberView::inspect, 0))?;
    number_view.define_method("deconstruct_keys", method!(NumberView::deconstruct_keys, 1))?;

    let integer_view = canonical_module.define_class("IntegerView", ruby.class_object())?;
    integer_view.define_method("minimum", method!(IntegerView::minimum, 0))?;
    integer_view.define_method("maximum", method!(IntegerView::maximum, 0))?;
    integer_view.define_method("multiple_of", method!(IntegerView::multiple_of, 0))?;
    integer_view.define_method("not_multiple_of", method!(IntegerView::not_multiple_of, 0))?;
    integer_view.define_method("inspect", method!(IntegerView::inspect, 0))?;
    integer_view.define_method(
        "deconstruct_keys",
        method!(IntegerView::deconstruct_keys, 1),
    )?;

    let array_view = canonical_module.define_class("ArrayView", ruby.class_object())?;
    array_view.define_method("min_items", method!(ArrayView::min_items, 0))?;
    array_view.define_method("max_items", method!(ArrayView::max_items, 0))?;
    array_view.define_method("distinctness", method!(ArrayView::distinctness, 0))?;
    array_view.define_method("prefix_items", method!(ArrayView::prefix_items, 0))?;
    array_view.define_method("items", method!(ArrayView::items, 0))?;
    array_view.define_method("contains", method!(ArrayView::contains, 0))?;
    array_view.define_method("inspect", method!(ArrayView::inspect, 0))?;
    array_view.define_method("deconstruct_keys", method!(ArrayView::deconstruct_keys, 1))?;
    let contains_view = canonical_module.define_class("ContainsView", ruby.class_object())?;
    contains_view.define_method("schema", method!(ContainsView::schema, 0))?;
    contains_view.define_method("min_contains", method!(ContainsView::min_contains, 0))?;
    contains_view.define_method("max_contains", method!(ContainsView::max_contains, 0))?;
    contains_view.define_method("inspect", method!(ContainsView::inspect, 0))?;
    contains_view.define_method(
        "deconstruct_keys",
        method!(ContainsView::deconstruct_keys, 1),
    )?;

    let name_fails_view = canonical_module.define_class("NameFailsView", ruby.class_object())?;
    name_fails_view.define_method("schema", method!(NameFailsView::schema, 0))?;
    name_fails_view.define_method("inspect", method!(NameFailsView::inspect, 0))?;
    name_fails_view.define_method(
        "deconstruct_keys",
        method!(NameFailsView::deconstruct_keys, 1),
    )?;

    let undeclared_value_fails_view =
        canonical_module.define_class("UndeclaredValueFailsView", ruby.class_object())?;
    undeclared_value_fails_view
        .define_method("names", method!(UndeclaredValueFailsView::names, 0))?;
    undeclared_value_fails_view
        .define_method("patterns", method!(UndeclaredValueFailsView::patterns, 0))?;
    undeclared_value_fails_view.define_method(
        "additional",
        method!(UndeclaredValueFailsView::additional, 0),
    )?;
    undeclared_value_fails_view
        .define_method("inspect", method!(UndeclaredValueFailsView::inspect, 0))?;
    undeclared_value_fails_view.define_method(
        "deconstruct_keys",
        method!(UndeclaredValueFailsView::deconstruct_keys, 1),
    )?;

    let pattern_value_fails_view =
        canonical_module.define_class("PatternValueFailsView", ruby.class_object())?;
    pattern_value_fails_view
        .define_method("pattern", method!(PatternValueFailsView::pattern, 0))?;
    pattern_value_fails_view.define_method("schema", method!(PatternValueFailsView::schema, 0))?;
    pattern_value_fails_view
        .define_method("inspect", method!(PatternValueFailsView::inspect, 0))?;
    pattern_value_fails_view.define_method(
        "deconstruct_keys",
        method!(PatternValueFailsView::deconstruct_keys, 1),
    )?;

    let object_view = canonical_module.define_class("ObjectView", ruby.class_object())?;
    object_view.define_method("min_properties", method!(ObjectView::min_properties, 0))?;
    object_view.define_method("max_properties", method!(ObjectView::max_properties, 0))?;
    object_view.define_method("required", method!(ObjectView::required, 0))?;
    object_view.define_method("property_names", method!(ObjectView::property_names, 0))?;
    object_view.define_method("properties", method!(ObjectView::properties, 0))?;
    object_view.define_method(
        "pattern_properties",
        method!(ObjectView::pattern_properties, 0),
    )?;
    object_view.define_method(
        "additional_properties",
        method!(ObjectView::additional_properties, 0),
    )?;
    object_view.define_method("violations", method!(ObjectView::violations, 0))?;
    object_view.define_method("inspect", method!(ObjectView::inspect, 0))?;
    object_view.define_method("deconstruct_keys", method!(ObjectView::deconstruct_keys, 1))?;

    let any_of_view = canonical_module.define_class("AnyOfView", ruby.class_object())?;
    any_of_view.define_method("branches", method!(AnyOfView::branches, 0))?;
    any_of_view.define_method("inspect", method!(AnyOfView::inspect, 0))?;
    any_of_view.define_method("deconstruct_keys", method!(AnyOfView::deconstruct_keys, 1))?;

    let one_of_view = canonical_module.define_class("OneOfView", ruby.class_object())?;
    one_of_view.define_method("branches", method!(OneOfView::branches, 0))?;
    one_of_view.define_method("inspect", method!(OneOfView::inspect, 0))?;
    one_of_view.define_method("deconstruct_keys", method!(OneOfView::deconstruct_keys, 1))?;

    let all_of_view = canonical_module.define_class("AllOfView", ruby.class_object())?;
    all_of_view.define_method("branches", method!(AllOfView::branches, 0))?;
    all_of_view.define_method("inspect", method!(AllOfView::inspect, 0))?;
    all_of_view.define_method("deconstruct_keys", method!(AllOfView::deconstruct_keys, 1))?;

    let not_view = canonical_module.define_class("NotView", ruby.class_object())?;
    not_view.define_method("schema", method!(NotView::schema, 0))?;
    not_view.define_method("inspect", method!(NotView::inspect, 0))?;
    not_view.define_method("deconstruct_keys", method!(NotView::deconstruct_keys, 1))?;

    let reference_view = canonical_module.define_class("ReferenceView", ruby.class_object())?;
    reference_view.define_method("uri", method!(ReferenceView::uri, 0))?;
    reference_view.define_method("inspect", method!(ReferenceView::inspect, 0))?;
    reference_view.define_method(
        "deconstruct_keys",
        method!(ReferenceView::deconstruct_keys, 1),
    )?;

    let raw_view = canonical_module.define_class("RawView", ruby.class_object())?;
    raw_view.define_method("schema", method!(RawView::schema, 0))?;
    raw_view.define_method("reason", method!(RawView::reason, 0))?;
    raw_view.define_method("pointer", method!(RawView::pointer, 0))?;
    raw_view.define_method("inspect", method!(RawView::inspect, 0))?;
    raw_view.define_method("deconstruct_keys", method!(RawView::deconstruct_keys, 1))?;

    let cause = canonical_module.define_class("Cause", ruby.class_object())?;
    cause.define_method("pointer", method!(Cause::pointer, 0))?;
    cause.define_method("keywords", method!(Cause::keywords, 0))?;
    cause.define_method("==", method!(Cause::eq, 1))?;
    cause.define_method("inspect", method!(Cause::inspect, 0))?;
    cause.define_method("deconstruct_keys", method!(Cause::deconstruct_keys, 1))?;

    let always_valid = canonical_module.define_class("AlwaysValid", ruby.class_object())?;
    always_valid.define_method("subschemas", method!(AlwaysValid::subschemas, 0))?;
    always_valid.define_method("keywords", method!(AlwaysValid::keywords, 0))?;
    always_valid.define_method("==", method!(AlwaysValid::eq, 1))?;
    always_valid.define_method("inspect", method!(AlwaysValid::inspect, 0))?;
    always_valid.define_method(
        "deconstruct_keys",
        method!(AlwaysValid::deconstruct_keys, 1),
    )?;

    let literal_reason = canonical_module.define_class("LiteralReason", ruby.class_object())?;
    literal_reason.define_method("inspect", method!(LiteralReason::inspect, 0))?;
    literal_reason.define_method(
        "deconstruct_keys",
        method!(LiteralReason::deconstruct_keys, 1),
    )?;

    let empty_reason = canonical_module.define_class("EmptyReason", ruby.class_object())?;
    empty_reason.define_method("cause", method!(EmptyReason::cause, 0))?;
    empty_reason.define_method("inspect", method!(EmptyReason::inspect, 0))?;
    empty_reason.define_method(
        "deconstruct_keys",
        method!(EmptyReason::deconstruct_keys, 1),
    )?;

    let conflict_reason = canonical_module.define_class("ConflictReason", ruby.class_object())?;
    conflict_reason.define_method("causes", method!(ConflictReason::causes, 0))?;
    conflict_reason.define_method("inspect", method!(ConflictReason::inspect, 0))?;
    conflict_reason.define_method(
        "deconstruct_keys",
        method!(ConflictReason::deconstruct_keys, 1),
    )?;

    canonical_module
        .define_singleton_method("find_always_valid", function!(find_always_valid, -1))?;
    canonical_module
        .define_singleton_method("find_unsatisfiable", function!(find_unsatisfiable, -1))?;
    canonical_module.define_singleton_method(
        "find_unsatisfiable_branches",
        function!(find_unsatisfiable_branches, -1),
    )?;

    let json_module = canonical_module.define_module("JSON")?;
    json_module
        .define_singleton_method("to_string", function!(crate::canonical_json_to_string, 1))?;

    module.define_singleton_method("canonicalize", function!(canonicalize, -1))?;

    Ok(())
}
