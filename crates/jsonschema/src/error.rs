//! # Error Handling
//!
//! ## Masking Sensitive Data
//!
//! [`ValidationError::masked`] and [`ValidationError::masked_with`] hide instance values in error
//! messages:
//!
//! ```rust
//! # fn main() -> Result<(), Box<dyn std::error::Error>> {
//! use serde_json::json;
//!
//! let schema = json!({"maxLength": 5});
//! let instance = json!("sensitive data");
//! let validator = jsonschema::validator_for(&schema)?;
//!
//! if let Err(error) = validator.validate(&instance) {
//!     // Use default masking (replaces values with "value")
//!     println!("Masked error: {}", error.masked());
//!     // Or provide custom placeholder
//!     println!("Custom masked: {}", error.masked_with("[REDACTED]"));
//! }
//! # Ok(())
//! # }
//! ```
//!
//! Masked messages replace instance values, and names that `propertyNames` rejects, with the
//! placeholder. They keep limits, types and other property names, including the instance's own
//! names in `additionalProperties` and `unevaluatedProperties` errors.
//!
//! Original error:
//! ```text
//! "sensitive data" is longer than 5 characters
//! ```
//!
//! Masked error:
//! ```text
//! value is longer than 5 characters
//! ```
use crate::{
    paths::{LazyLocation, Location},
    types::{JsonType, JsonTypeSet},
    validator::LazyEvaluationPath,
    LazyInstance,
};
use referencing::Uri;
use serde_json::Value;
use std::{
    borrow::Cow,
    error,
    fmt::{self, Formatter, Write},
    slice,
    string::FromUtf8Error,
    sync::{Arc, OnceLock},
    vec,
};

/// An error from validating an instance or from building a validator.
pub struct ValidationError<'a> {
    repr: Box<ValidationErrorRepr<'a>>,
}

impl fmt::Debug for ValidationError<'_> {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        self.complete_holder();
        f.debug_struct("ValidationError")
            .field("repr", &self.repr)
            .finish()
    }
}

#[cfg(all(target_arch = "x86_64", target_pointer_width = "64"))]
const _: () = assert!(std::mem::size_of::<ValidationError<'static>>() == 8);

struct ValidationErrorRepr<'a> {
    instance: ErrorInstance<'a>,
    kind: ValidationErrorKind,
    /// What the errors in `kind` whose instances are parts of this one point into.
    holder: Option<Arc<Holder>>,
    instance_path: Location,
    /// Canonical schema location without `$ref` traversals (`schemaLocation` in evaluation output)
    schema_path: Location,
    /// Evaluation path, including `$ref` traversals.
    tracker: LazyEvaluationPath,
    absolute_keyword_location: AbsoluteKeywordLocation,
    source: Option<ErrorSource>,
    array: ArrayDetails,
}

// Keep the public fields of ValidationErrorKind available to exhaustive matches.
enum ArrayDetails {
    None,
    Matched(u64),
    Unexpected(Vec<usize>),
}

type ErrorSource = Box<dyn error::Error + Send + Sync>;

/// The instance of an error that holds other errors, which report parts of it without a copy each.
struct Holder {
    /// Length of the instance path of the error.
    path_len: usize,
    /// Set before the held errors are visible to callers.
    instance: OnceLock<HolderInstance>,
}

enum HolderInstance {
    Copy(Cow<'static, Value>),
    /// A part of the instance of the next error out.
    Within(Arc<Holder>),
}

impl Holder {
    /// The copy the outermost holder keeps, and the length of the instance path to it.
    fn outermost(&self) -> (&Cow<'static, Value>, usize) {
        let mut holder = self;
        loop {
            match holder.instance.get().expect("set before it is visible") {
                HolderInstance::Copy(instance) => return (instance, holder.path_len),
                HolderInstance::Within(outer) => holder = outer,
            }
        }
    }
}

impl fmt::Debug for Holder {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        f.debug_struct("Holder").finish_non_exhaustive()
    }
}

/// The instance an error reports.
enum ErrorInstance<'a> {
    Own(LazyInstance<'a>),
    /// The copy this error keeps for the errors it holds.
    Shared(Arc<Holder>),
    /// The part at `path` of the instance of the error that holds this one.
    Held {
        holder: Arc<Holder>,
        path: Location,
        /// For callers that ask for a `Cow`.
        copy: OnceLock<Cow<'static, Value>>,
    },
}

impl<'a> ErrorInstance<'a> {
    fn value(&self) -> &Value {
        match self {
            ErrorInstance::Own(instance) => instance.get(),
            ErrorInstance::Shared(holder) => holder.outermost().0,
            ErrorInstance::Held { holder, path, .. } => {
                let (instance, path_len) = holder.outermost();
                instance
                    .pointer(&path.as_str()[path_len..])
                    .expect("a held error is inside the instance")
            }
        }
    }

    fn get(&self) -> &Cow<'a, Value> {
        match self {
            ErrorInstance::Own(instance) => instance.get(),
            ErrorInstance::Shared(holder) => holder.outermost().0,
            ErrorInstance::Held { holder, path, copy } => {
                let (instance, path_len) = holder.outermost();
                if path.as_str().len() == path_len {
                    instance
                } else {
                    copy.get_or_init(|| Cow::Owned(self.value().clone()))
                }
            }
        }
    }

    fn into_cow(self) -> Cow<'a, Value> {
        match self {
            ErrorInstance::Own(instance) => instance.into_cow(),
            ErrorInstance::Shared(_) | ErrorInstance::Held { .. } => {
                Cow::Owned(self.value().clone())
            }
        }
    }

    /// Whether owning this instance copies more than a scalar, or parses it.
    fn is_costly_to_own(&self) -> bool {
        match self {
            ErrorInstance::Own(LazyInstance::Ready(Cow::Borrowed(value))) => {
                matches!(value, Value::String(_) | Value::Array(_) | Value::Object(_))
            }
            ErrorInstance::Own(LazyInstance::Deferred { .. }) => true,
            ErrorInstance::Own(LazyInstance::Ready(Cow::Owned(_)))
            | ErrorInstance::Shared(_)
            | ErrorInstance::Held { .. } => false,
        }
    }
}

impl fmt::Debug for ErrorInstance<'_> {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        fmt::Debug::fmt(self.value(), f)
    }
}

/// Where the schema node that ran the failing keyword located it.
#[derive(Clone)]
enum AbsoluteKeywordLocation {
    /// No schema node did yet.
    Unlocated,
    /// In a resource under the internal `json-schema:///` default base, which has no absolute
    /// location.
    DefaultBase,
    /// Full URI including JSON Pointer fragment, e.g.
    /// `https://example.com/schema.json#/properties/name/type`, for a resource with a real base
    /// URI (via `$id` or `with_base_uri()`).
    Uri(Arc<Uri<String>>),
}

impl AbsoluteKeywordLocation {
    fn uri(&self) -> Option<&Arc<Uri<String>>> {
        match self {
            AbsoluteKeywordLocation::Uri(uri) => Some(uri),
            AbsoluteKeywordLocation::Unlocated | AbsoluteKeywordLocation::DefaultBase => None,
        }
    }

    fn into_uri(self) -> Option<Arc<Uri<String>>> {
        match self {
            AbsoluteKeywordLocation::Uri(uri) => Some(uri),
            AbsoluteKeywordLocation::Unlocated | AbsoluteKeywordLocation::DefaultBase => None,
        }
    }
}

impl fmt::Debug for ValidationErrorRepr<'_> {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        f.debug_struct("ValidationErrorRepr")
            .field("instance", &self.instance)
            .field("kind", &self.kind)
            .field("instance_path", &self.instance_path)
            .field("schema_path", &self.schema_path)
            .field(
                "absolute_keyword_location",
                &self.absolute_keyword_location.uri(),
            )
            .finish_non_exhaustive()
    }
}

#[doc(hidden)]
pub trait ValidationErrorIterator<'a>: Iterator<Item = ValidationError<'a>> + Send + Sync {}

impl<'a, T> ValidationErrorIterator<'a> for T where
    T: Iterator<Item = ValidationError<'a>> + Send + Sync
{
}

/// A lazily-evaluated iterator over validation errors.
///
/// Use [`into_errors()`](Self::into_errors) to convert into [`ValidationErrors`],
/// which implements [`std::error::Error`] for integration with error handling libraries.
pub struct ErrorIterator<'a> {
    iter: Box<dyn ValidationErrorIterator<'a> + 'a>,
}

impl<'a> ErrorIterator<'a> {
    #[inline]
    pub(crate) fn from_iterator<T>(iterator: T) -> Self
    where
        T: ValidationErrorIterator<'a> + 'a,
    {
        Self {
            iter: Box::new(iterator),
        }
    }

    /// Collects all errors into [`ValidationErrors`], which implements [`std::error::Error`].
    #[inline]
    #[must_use]
    pub fn into_errors(self) -> ValidationErrors<'a> {
        ValidationErrors {
            errors: self.collect(),
        }
    }
}

/// An owned collection of validation errors that implements [`std::error::Error`].
///
/// Obtain this by calling [`ErrorIterator::into_errors()`].
pub struct ValidationErrors<'a> {
    errors: Vec<ValidationError<'a>>,
}

impl<'a> ValidationErrors<'a> {
    #[inline]
    #[must_use]
    pub fn len(&self) -> usize {
        self.errors.len()
    }

    #[inline]
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.errors.is_empty()
    }

    /// Returns the errors as a slice.
    #[inline]
    #[must_use]
    pub fn as_slice(&self) -> &[ValidationError<'a>] {
        &self.errors
    }

    #[inline]
    pub fn iter(&self) -> slice::Iter<'_, ValidationError<'a>> {
        self.errors.iter()
    }

    #[inline]
    pub fn iter_mut(&mut self) -> slice::IterMut<'_, ValidationError<'a>> {
        self.errors.iter_mut()
    }
}

impl fmt::Display for ValidationErrors<'_> {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        if self.errors.is_empty() {
            f.write_str("Validation succeeded")
        } else {
            writeln!(f, "Validation errors:")?;
            for (idx, error) in self.errors.iter().enumerate() {
                if error.instance_path().is_empty() {
                    writeln!(f, "{:02}: {error}", idx + 1)?;
                } else {
                    writeln!(f, "{:02}: {}: {error}", idx + 1, error.instance_path())?;
                }
            }
            Ok(())
        }
    }
}

impl fmt::Debug for ValidationErrors<'_> {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        f.debug_struct("ValidationErrors")
            .field("errors", &self.errors)
            .finish()
    }
}

impl error::Error for ValidationErrors<'_> {}

impl<'a> Iterator for ErrorIterator<'a> {
    type Item = ValidationError<'a>;

    #[inline]
    fn next(&mut self) -> Option<Self::Item> {
        self.iter.as_mut().next()
    }

    #[inline]
    fn size_hint(&self) -> (usize, Option<usize>) {
        self.iter.size_hint()
    }
}

impl<'a> IntoIterator for ValidationErrors<'a> {
    type Item = ValidationError<'a>;
    type IntoIter = vec::IntoIter<ValidationError<'a>>;

    fn into_iter(self) -> Self::IntoIter {
        self.errors.into_iter()
    }
}

impl<'a, 'b> IntoIterator for &'b ValidationErrors<'a> {
    type Item = &'b ValidationError<'a>;
    type IntoIter = slice::Iter<'b, ValidationError<'a>>;

    fn into_iter(self) -> Self::IntoIter {
        self.errors.iter()
    }
}

impl<'a, 'b> IntoIterator for &'b mut ValidationErrors<'a> {
    type Item = &'b mut ValidationError<'a>;
    type IntoIter = slice::IterMut<'b, ValidationError<'a>>;

    fn into_iter(self) -> Self::IntoIter {
        self.errors.iter_mut()
    }
}

/// Kinds of errors that may happen during validation
#[derive(Debug)]
#[allow(missing_docs)]
pub enum ValidationErrorKind {
    /// The input array contain more items than expected.
    AdditionalItems { limit: usize },
    /// Unexpected properties.
    AdditionalProperties { unexpected: Vec<String> },
    /// The input value is not valid under any of the schemas listed in the 'anyOf' keyword.
    AnyOf {
        context: Vec<Vec<ValidationError<'static>>>,
    },
    /// A regex match exceeded the backtrack limit
    /// ([`fancy_regex::RuntimeError::BacktrackLimitExceeded`]).
    BacktrackLimitExceeded { error: fancy_regex::Error },
    /// The input value doesn't match expected constant.
    Constant { expected_value: Arc<Value> },
    /// The input array doesn't contain items conforming to the specified schema.
    Contains,
    /// The input value does not respect the defined contentEncoding
    ContentEncoding { content_encoding: String },
    /// The input value does not respect the defined contentMediaType
    ContentMediaType { content_media_type: String },
    /// Custom error message for user-defined validation.
    Custom { keyword: String, message: String },
    /// The input value doesn't match any of specified options.
    Enum { options: Arc<Value> },
    /// Value is too large.
    ExclusiveMaximum { limit: Value },
    /// Value is too small.
    ExclusiveMinimum { limit: Value },
    /// Everything is invalid for `false` schema.
    FalseSchema,
    /// When the input doesn't match to the specified format.
    Format { format: String },
    /// `contentEncoding` decoded the string to bytes that are not UTF-8.
    FromUtf8 { error: FromUtf8Error },
    /// More items than `maxContains` are valid under the `contains` subschema.
    MaxContains { limit: u64 },
    /// Too many items in an array.
    MaxItems { limit: u64 },
    /// Value is too large.
    Maximum { limit: Value },
    /// String is too long.
    MaxLength { limit: u64 },
    /// Too many properties in an object.
    MaxProperties { limit: u64 },
    /// Fewer items than `minContains` are valid under the `contains` subschema.
    MinContains { limit: u64 },
    /// Too few items in an array.
    MinItems { limit: u64 },
    /// Value is too small.
    Minimum { limit: Value },
    /// String is too short.
    MinLength { limit: u64 },
    /// Not enough properties in an object.
    MinProperties { limit: u64 },
    /// When some number is not a multiple of another number.
    MultipleOf {
        #[cfg(feature = "arbitrary-precision")]
        multiple_of: Value,
        #[cfg(not(feature = "arbitrary-precision"))]
        multiple_of: f64,
    },
    /// The instance is valid under the `not` subschema.
    Not { schema: Arc<Value> },
    /// The instance is valid under more than one `oneOf` branch.
    OneOfMultipleValid {
        context: Vec<Vec<ValidationError<'static>>>,
    },
    /// The instance is valid under no `oneOf` branch.
    OneOfNotValid {
        context: Vec<Vec<ValidationError<'static>>>,
    },
    /// When the input doesn't match to a pattern.
    Pattern { pattern: String },
    /// Object property names are invalid.
    PropertyNames {
        error: Box<ValidationError<'static>>,
    },
    /// When a required property is missing.
    Required { property: Value },
    /// When the input value doesn't match one or multiple required types.
    Type { kind: TypeKind },
    /// Unexpected items.
    UnevaluatedItems { unexpected: Vec<String> },
    /// Unexpected properties.
    UnevaluatedProperties { unexpected: Vec<String> },
    /// When the input array has non-unique elements.
    UniqueItems,
    /// Error during schema ref resolution.
    Referencing(referencing::Error),
}

impl ValidationErrorKind {
    #[must_use]
    pub fn keyword(&self) -> &str {
        self.keyword_name().unwrap_or_else(|custom| custom)
    }

    /// The keyword: `Ok` for a built-in kind, whose keyword is `'static`, and `Err` with the
    /// keyword a `Custom` kind owns.
    pub(crate) fn keyword_name(&self) -> Result<&'static str, &str> {
        Ok(match self {
            ValidationErrorKind::AdditionalItems { .. } => "additionalItems",
            ValidationErrorKind::AdditionalProperties { .. } => "additionalProperties",
            ValidationErrorKind::AnyOf { .. } => "anyOf",
            ValidationErrorKind::BacktrackLimitExceeded { .. }
            | ValidationErrorKind::Pattern { .. } => "pattern",
            ValidationErrorKind::Constant { .. } => "const",
            ValidationErrorKind::Contains => "contains",
            ValidationErrorKind::ContentEncoding { .. } | ValidationErrorKind::FromUtf8 { .. } => {
                "contentEncoding"
            }
            ValidationErrorKind::ContentMediaType { .. } => "contentMediaType",
            ValidationErrorKind::Custom { keyword, .. } => return Err(keyword),
            ValidationErrorKind::Enum { .. } => "enum",
            ValidationErrorKind::ExclusiveMaximum { .. } => "exclusiveMaximum",
            ValidationErrorKind::ExclusiveMinimum { .. } => "exclusiveMinimum",
            ValidationErrorKind::FalseSchema => "falseSchema",
            ValidationErrorKind::Format { .. } => "format",
            ValidationErrorKind::MaxContains { .. } => "maxContains",
            ValidationErrorKind::MaxItems { .. } => "maxItems",
            ValidationErrorKind::Maximum { .. } => "maximum",
            ValidationErrorKind::MaxLength { .. } => "maxLength",
            ValidationErrorKind::MaxProperties { .. } => "maxProperties",
            ValidationErrorKind::MinContains { .. } => "minContains",
            ValidationErrorKind::MinItems { .. } => "minItems",
            ValidationErrorKind::Minimum { .. } => "minimum",
            ValidationErrorKind::MinLength { .. } => "minLength",
            ValidationErrorKind::MinProperties { .. } => "minProperties",
            ValidationErrorKind::MultipleOf { .. } => "multipleOf",
            ValidationErrorKind::Not { .. } => "not",
            ValidationErrorKind::OneOfMultipleValid { .. }
            | ValidationErrorKind::OneOfNotValid { .. } => "oneOf",
            ValidationErrorKind::PropertyNames { .. } => "propertyNames",
            ValidationErrorKind::Required { .. } => "required",
            ValidationErrorKind::Type { .. } => "type",
            ValidationErrorKind::UnevaluatedItems { .. } => "unevaluatedItems",
            ValidationErrorKind::UnevaluatedProperties { .. } => "unevaluatedProperties",
            ValidationErrorKind::UniqueItems => "uniqueItems",
            ValidationErrorKind::Referencing(_) => "$ref",
        })
    }
}

#[derive(Debug)]
#[allow(missing_docs)]
pub enum TypeKind {
    Single(JsonType),
    Multiple(JsonTypeSet),
}

/// Owned parts returned by [`ValidationError::into_parts`].
#[derive(Debug)]
#[non_exhaustive]
pub struct ValidationErrorParts<'a> {
    pub instance: Cow<'a, Value>,
    pub kind: ValidationErrorKind,
    pub instance_path: Location,
    pub schema_path: Location,
    pub evaluation_path: Location,
    pub absolute_keyword_location: Option<Arc<Uri<String>>>,
    /// See [`ValidationError::with_source`].
    pub source: Option<Box<dyn error::Error + Send + Sync>>,
    /// See [`ValidationError::matched_count`].
    pub matched_count: Option<u64>,
    /// See [`ValidationError::unexpected_indices`].
    pub unexpected_indices: Option<Vec<usize>>,
}

impl<'a> ValidationError<'a> {
    /// Creates a new validation error from parts.
    #[inline]
    #[must_use]
    pub(crate) fn new(
        instance: LazyInstance<'a>,
        kind: ValidationErrorKind,
        instance_path: Location,
        schema_path: Location,
        tracker: impl Into<LazyEvaluationPath>,
    ) -> Self {
        Self {
            repr: Box::new(ValidationErrorRepr {
                instance: ErrorInstance::Own(instance),
                kind,
                holder: None,
                instance_path,
                schema_path,
                tracker: tracker.into(),
                absolute_keyword_location: AbsoluteKeywordLocation::Unlocated,
                source: None,
                array: ArrayDetails::None,
            }),
        }
    }

    /// Attach the error that led to this one, for [`source`](std::error::Error::source) to return.
    ///
    /// # Example
    ///
    /// ```rust
    /// use jsonschema::ValidationError;
    ///
    /// fn validate_port(value: &str) -> Result<(), ValidationError<'static>> {
    ///     match value.parse::<u16>() {
    ///         Ok(_) => Ok(()),
    ///         Err(error) => Err(ValidationError::custom("not a port number").with_source(error)),
    ///     }
    /// }
    /// ```
    #[must_use]
    pub fn with_source(
        mut self,
        source: impl Into<Box<dyn error::Error + Send + Sync>>,
    ) -> ValidationError<'a> {
        self.repr.source = Some(source.into());
        self
    }

    /// Returns a reference to the instance that failed validation.
    #[inline]
    #[must_use]
    pub fn instance(&self) -> &Cow<'a, Value> {
        self.repr.instance.get()
    }

    /// Returns the kind of validation error.
    #[inline]
    #[must_use]
    pub fn kind(&self) -> &ValidationErrorKind {
        self.complete_holder();
        &self.repr.kind
    }

    /// How many items matched `contains` for a `minContains` error.
    #[must_use]
    pub fn matched_count(&self) -> Option<u64> {
        match self.repr.array {
            ArrayDetails::Matched(count) => Some(count),
            _ => None,
        }
    }

    /// The zero-based indices of the items rejected by `unevaluatedItems`, in array order.
    #[must_use]
    pub fn unexpected_indices(&self) -> Option<&[usize]> {
        match &self.repr.array {
            ArrayDetails::Unexpected(indices) => Some(indices),
            _ => None,
        }
    }

    /// Returns the JSON Pointer to the instance location that failed validation.
    #[inline]
    #[must_use]
    pub fn instance_path(&self) -> &Location {
        &self.repr.instance_path
    }

    /// Returns the canonical schema location without `$ref` traversals.
    ///
    /// Evaluation output reports it as `schemaLocation` when the keyword has no absolute URI.
    #[inline]
    #[must_use]
    pub fn schema_path(&self) -> &Location {
        &self.repr.schema_path
    }

    /// Returns the dynamic evaluation path including `$ref` traversals.
    ///
    /// Evaluation output reports it as `evaluationPath`; JSON Schema 2020-12 Core calls it
    /// `keywordLocation`.
    #[inline]
    #[must_use]
    pub fn evaluation_path(&self) -> &Location {
        self.repr.tracker.resolve(&self.repr.schema_path)
    }

    /// Returns the absolute keyword location as a full URI including JSON Pointer fragment.
    ///
    /// This corresponds to JSON Schema's "absoluteKeywordLocation" (e.g.
    /// `https://example.com/schema.json#/properties/name/type`).
    ///
    /// Present when the resource the keyword sits in has a real base URI set via `$id` or [`crate::options::ValidationOptions::with_base_uri`].
    /// `None` for keywords of a resource without an explicit base URI, such as one registered
    /// under a `json-schema:///` URI.
    #[inline]
    #[must_use]
    pub fn absolute_keyword_location(&self) -> Option<&Uri<String>> {
        self.repr.absolute_keyword_location.uri().map(Arc::as_ref)
    }

    /// [`Self::absolute_keyword_location`], shared.
    pub(crate) fn absolute_keyword_location_uri(&self) -> Option<&Arc<Uri<String>>> {
        self.repr.absolute_keyword_location.uri()
    }

    /// Locates the error at `uri`, or under the default base for `None`, unless a node closer to
    /// the failing keyword located it already: an enclosing node's keyword is another one.
    #[inline]
    pub(crate) fn with_absolute_keyword_location(mut self, uri: Option<Arc<Uri<String>>>) -> Self {
        if matches!(
            self.repr.absolute_keyword_location,
            AbsoluteKeywordLocation::Unlocated
        ) {
            self.repr.absolute_keyword_location = uri.map_or(
                AbsoluteKeywordLocation::DefaultBase,
                AbsoluteKeywordLocation::Uri,
            );
        }
        self
    }

    /// Applies `edit` to this error and to each error it holds.
    #[cfg(feature = "macros")]
    pub(crate) fn edit_all(&mut self, edit: &mut impl FnMut(&mut ValidationError<'_>)) {
        edit(self);
        match &mut self.repr.kind {
            ValidationErrorKind::AnyOf { context }
            | ValidationErrorKind::OneOfNotValid { context }
            | ValidationErrorKind::OneOfMultipleValid { context } => {
                for error in context.iter_mut().flatten() {
                    error.edit_all(edit);
                }
            }
            ValidationErrorKind::PropertyNames { error } => error.edit_all(edit),
            _ => {}
        }
    }

    /// Replaces the evaluation path: `prefix`, then the path past `strip`.
    #[cfg(feature = "macros")]
    pub(crate) fn move_evaluation_path(&mut self, strip: &str, prefix: &str) {
        let path = self.evaluation_path();
        let rest = path.as_str().strip_prefix(strip).unwrap_or(path.as_str());
        let moved = Location::below_generated(prefix, path, rest);
        self.repr.tracker = LazyEvaluationPath::Computed(moved);
    }

    /// Places the error below `site`. Its schema path moves too unless a reference moved its
    /// evaluation path: the schema path of an error reached through a reference starts at the
    /// target.
    #[cfg(feature = "macros")]
    pub(crate) fn nest_under(&mut self, site: &str) {
        if matches!(self.repr.tracker, LazyEvaluationPath::SameAsSchemaPath) {
            let path = &self.repr.schema_path;
            self.repr.schema_path = Location::below_generated(site, path, path.as_str());
        } else {
            self.move_evaluation_path("", site);
        }
    }

    /// No `$ref` moved its evaluation path and no resource located it yet.
    #[cfg(feature = "macros")]
    pub(crate) fn is_unlocated(&self) -> bool {
        matches!(self.repr.tracker, LazyEvaluationPath::SameAsSchemaPath)
            && matches!(
                self.repr.absolute_keyword_location,
                AbsoluteKeywordLocation::Unlocated
            )
    }

    /// Locates the keyword in the resource at `base`, which starts `start` bytes into its schema
    /// path, or under the default base for `None`.
    #[cfg(feature = "macros")]
    pub(crate) fn locate_in(
        &mut self,
        base: Option<&Uri<String>>,
        start: usize,
        buffer: &mut referencing::uri::EncodedBuffer,
    ) {
        self.repr.absolute_keyword_location = match base {
            Some(base) => {
                let pointer = &self.repr.schema_path.as_str()[start..];
                AbsoluteKeywordLocation::Uri(Arc::new(crate::compiler::resolve_absolute_location(
                    base, pointer, buffer,
                )))
            }
            None => AbsoluteKeywordLocation::DefaultBase,
        };
    }

    /// Place the instance location under `prefix`, for an error raised on a part of a document.
    pub(crate) fn with_instance_path_prefix(mut self, prefix: &Location) -> Self {
        self.repr.instance_path = prefix.join_location(&self.repr.instance_path);
        self
    }

    /// [`Self::with_absolute_keyword_location`] in place.
    pub(crate) fn set_absolute_keyword_location(&mut self, uri: Option<&Arc<Uri<String>>>) {
        if matches!(
            self.repr.absolute_keyword_location,
            AbsoluteKeywordLocation::Unlocated
        ) {
            self.repr.absolute_keyword_location = uri
                .map_or(AbsoluteKeywordLocation::DefaultBase, |uri| {
                    AbsoluteKeywordLocation::Uri(Arc::clone(uri))
                });
        }
    }

    /// This error of the whole instance at the keyword and the instance path of `site`.
    pub(crate) fn moved_to(mut self, site: ValidationError<'static>) -> Self {
        let site = *site.repr;
        let path = site.instance_path.as_str();
        self.complete_holder();
        self.repr.instance =
            ErrorInstance::Own(LazyInstance::Ready(match self.repr.instance.into_cow() {
                Cow::Borrowed(root) => root
                    .pointer(path)
                    .map_or(Cow::Borrowed(root), Cow::Borrowed),
                Cow::Owned(mut root) => {
                    Cow::Owned(root.pointer_mut(path).map(Value::take).unwrap_or(root))
                }
            }));
        self.repr.instance_path = site.instance_path;
        self.repr.schema_path = site.schema_path;
        self.repr.tracker = site.tracker;
        self.repr.absolute_keyword_location = site.absolute_keyword_location;
        self
    }

    /// Reports that the regex engine stopped with `error` instead, at the same places.
    pub(crate) fn into_unfinished_match(mut self, error: fancy_regex::Error) -> Self {
        self.repr.kind = ValidationErrorKind::BacktrackLimitExceeded { error };
        self.repr.array = ArrayDetails::None;
        self.repr.source = None;
        self
    }

    /// Decomposes the error into its owned parts.
    #[inline]
    #[must_use]
    pub fn into_parts(self) -> ValidationErrorParts<'a> {
        self.complete_holder();
        let repr = *self.repr;
        let evaluation_path = repr.tracker.into_owned(repr.schema_path.clone());
        let (matched_count, unexpected_indices) = match repr.array {
            ArrayDetails::None => (None, None),
            ArrayDetails::Matched(count) => (Some(count), None),
            ArrayDetails::Unexpected(indices) => (None, Some(indices)),
        };
        ValidationErrorParts {
            matched_count,
            unexpected_indices,
            instance: repr.instance.into_cow(),
            kind: repr.kind,
            instance_path: repr.instance_path,
            schema_path: repr.schema_path,
            evaluation_path,
            absolute_keyword_location: repr.absolute_keyword_location.into_uri(),
            source: repr.source,
        }
    }

    /// An error for `instance` that holds `context`, the errors of each branch.
    fn holding(
        instance: LazyInstance<'a>,
        context: Vec<Vec<ValidationError<'a>>>,
        kind: impl FnOnce(Vec<Vec<ValidationError<'static>>>) -> ValidationErrorKind,
        instance_path: Location,
        schema_path: Location,
        tracker: impl Into<LazyEvaluationPath>,
    ) -> Self {
        let path_len = instance_path.as_str().len();
        let mut holder = None;
        let mut hold = |mut error: ValidationError<'a>| {
            if error.repr.instance.is_costly_to_own() {
                let path = &error.repr.instance_path;
                debug_assert_eq!(
                    path.as_str()
                        .strip_prefix(instance_path.as_str())
                        .and_then(|pointer| instance.get().pointer(pointer)),
                    Some(error.repr.instance.value()),
                    "a held error reports the part of the instance at its path"
                );
                let holder = holder.get_or_insert_with(|| {
                    Arc::new(Holder {
                        path_len,
                        instance: OnceLock::new(),
                    })
                });
                if let Some(inner) = &error.repr.holder {
                    // An error that was read already keeps its copy.
                    let _ = inner
                        .instance
                        .set(HolderInstance::Within(Arc::clone(holder)));
                }
                error.repr.instance = ErrorInstance::Held {
                    holder: Arc::clone(holder),
                    path: path.clone(),
                    copy: OnceLock::new(),
                };
            }
            error.to_owned()
        };
        let context = context
            .into_iter()
            .map(|errors| errors.into_iter().map(&mut hold).collect())
            .collect();
        let mut error =
            Self::borrowed(instance, kind(context), instance_path, schema_path, tracker);
        error.repr.holder = holder;
        error
    }

    /// Copies the instance for the held errors that report parts of it, unless they have a copy.
    fn complete_holder(&self) {
        if let Some(holder) = &self.repr.holder {
            holder.instance.get_or_init(|| {
                HolderInstance::Copy(Cow::Owned(self.repr.instance.value().clone()))
            });
        }
    }

    #[inline]
    fn borrowed(
        instance: LazyInstance<'a>,
        kind: ValidationErrorKind,
        instance_path: Location,
        schema_path: Location,
        tracker: impl Into<LazyEvaluationPath>,
    ) -> Self {
        Self::new(instance, kind, instance_path, schema_path, tracker)
    }

    /// Returns a wrapper that masks instance values in error messages.
    /// Uses "value" as a default placeholder.
    #[must_use]
    pub fn masked<'b>(&'b self) -> MaskedValidationError<'a, 'b, 'static> {
        self.masked_with(DEFAULT_PLACEHOLDER)
    }

    /// Returns a wrapper that masks instance values in error messages with a custom placeholder.
    pub fn masked_with<'b, 'c>(
        &'b self,
        placeholder: impl Into<Cow<'c, str>>,
    ) -> MaskedValidationError<'a, 'b, 'c> {
        MaskedValidationError {
            error: self,
            placeholder: placeholder.into(),
        }
    }
    /// Converts the `ValidationError` into an owned version with `'static` lifetime.
    #[must_use]
    pub fn to_owned(self) -> ValidationError<'static> {
        let repr = *self.repr;
        let instance = match repr.instance {
            ErrorInstance::Own(instance) => {
                let instance = Cow::Owned(instance.into_cow().into_owned());
                match &repr.holder {
                    Some(holder) if holder.instance.get().is_none() => {
                        holder
                            .instance
                            .get_or_init(|| HolderInstance::Copy(instance));
                        ErrorInstance::Shared(Arc::clone(holder))
                    }
                    _ => ErrorInstance::Own(LazyInstance::Ready(instance)),
                }
            }
            ErrorInstance::Shared(holder) => ErrorInstance::Shared(holder),
            ErrorInstance::Held { holder, path, copy } => {
                ErrorInstance::Held { holder, path, copy }
            }
        };
        ValidationError {
            repr: Box::new(ValidationErrorRepr {
                instance,
                kind: repr.kind,
                holder: repr.holder,
                instance_path: repr.instance_path,
                schema_path: repr.schema_path,
                // Copied as is: `is_unlocated` reads it, since generated validators locate only
                // errors whose evaluation path no `$ref` moved.
                tracker: repr.tracker,
                absolute_keyword_location: repr.absolute_keyword_location,
                source: repr.source,
                array: repr.array,
            }),
        }
    }

    /// Restates a compile-time failure as a judgement on the schema: the location that failed
    /// to compile is where the problem sits in it.
    pub(crate) fn into_build_error(self) -> ValidationError<'static> {
        let mut error = self.to_owned();
        error.repr.instance_path = error.repr.schema_path.clone();
        error
    }

    pub(crate) fn additional_items(
        schema_path: Location,
        tracker: impl Into<LazyEvaluationPath>,
        instance_path: Location,
        instance: LazyInstance<'a>,
        limit: usize,
    ) -> ValidationError<'a> {
        Self::borrowed(
            instance,
            ValidationErrorKind::AdditionalItems { limit },
            instance_path,
            schema_path,
            tracker,
        )
    }
    pub(crate) fn additional_properties(
        schema_path: Location,
        tracker: impl Into<LazyEvaluationPath>,
        instance_path: Location,
        instance: LazyInstance<'a>,
        unexpected: Vec<String>,
    ) -> ValidationError<'a> {
        Self::borrowed(
            instance,
            ValidationErrorKind::AdditionalProperties { unexpected },
            instance_path,
            schema_path,
            tracker,
        )
    }
    pub(crate) fn any_of(
        schema_path: Location,
        tracker: impl Into<LazyEvaluationPath>,
        instance_path: Location,
        instance: LazyInstance<'a>,
        context: Vec<Vec<ValidationError<'a>>>,
    ) -> ValidationError<'a> {
        Self::holding(
            instance,
            context,
            |context| ValidationErrorKind::AnyOf { context },
            instance_path,
            schema_path,
            tracker,
        )
    }
    pub(crate) fn constant(
        schema_path: Location,
        tracker: impl Into<LazyEvaluationPath>,
        instance_path: Location,
        instance: LazyInstance<'a>,
        expected_value: &Arc<Value>,
    ) -> ValidationError<'a> {
        Self::borrowed(
            instance,
            ValidationErrorKind::Constant {
                expected_value: Arc::clone(expected_value),
            },
            instance_path,
            schema_path,
            tracker,
        )
    }
    pub(crate) fn contains(
        schema_path: Location,
        tracker: impl Into<LazyEvaluationPath>,
        instance_path: Location,
        instance: LazyInstance<'a>,
    ) -> ValidationError<'a> {
        Self::borrowed(
            instance,
            ValidationErrorKind::Contains,
            instance_path,
            schema_path,
            tracker,
        )
    }
    pub(crate) fn content_encoding(
        schema_path: Location,
        tracker: impl Into<LazyEvaluationPath>,
        instance_path: Location,
        instance: LazyInstance<'a>,
        encoding: &str,
    ) -> ValidationError<'a> {
        Self::borrowed(
            instance,
            ValidationErrorKind::ContentEncoding {
                content_encoding: encoding.to_string(),
            },
            instance_path,
            schema_path,
            tracker,
        )
    }
    pub(crate) fn content_media_type(
        schema_path: Location,
        tracker: impl Into<LazyEvaluationPath>,
        instance_path: Location,
        instance: LazyInstance<'a>,
        media_type: &str,
    ) -> ValidationError<'a> {
        Self::borrowed(
            instance,
            ValidationErrorKind::ContentMediaType {
                content_media_type: media_type.to_string(),
            },
            instance_path,
            schema_path,
            tracker,
        )
    }
    pub(crate) fn enumeration(
        schema_path: Location,
        tracker: impl Into<LazyEvaluationPath>,
        instance_path: Location,
        instance: LazyInstance<'a>,
        options: &Arc<Value>,
    ) -> ValidationError<'a> {
        Self::borrowed(
            instance,
            ValidationErrorKind::Enum {
                options: Arc::clone(options),
            },
            instance_path,
            schema_path,
            tracker,
        )
    }
    pub(crate) fn exclusive_maximum(
        schema_path: Location,
        tracker: impl Into<LazyEvaluationPath>,
        instance_path: Location,
        instance: LazyInstance<'a>,
        limit: Value,
    ) -> ValidationError<'a> {
        Self::borrowed(
            instance,
            ValidationErrorKind::ExclusiveMaximum { limit },
            instance_path,
            schema_path,
            tracker,
        )
    }
    pub(crate) fn exclusive_minimum(
        schema_path: Location,
        tracker: impl Into<LazyEvaluationPath>,
        instance_path: Location,
        instance: LazyInstance<'a>,
        limit: Value,
    ) -> ValidationError<'a> {
        Self::borrowed(
            instance,
            ValidationErrorKind::ExclusiveMinimum { limit },
            instance_path,
            schema_path,
            tracker,
        )
    }
    pub(crate) fn false_schema(
        schema_path: Location,
        tracker: impl Into<LazyEvaluationPath>,
        instance_path: Location,
        instance: LazyInstance<'a>,
    ) -> ValidationError<'a> {
        Self::borrowed(
            instance,
            ValidationErrorKind::FalseSchema,
            instance_path,
            schema_path,
            tracker,
        )
    }
    pub(crate) fn format(
        schema_path: Location,
        tracker: impl Into<LazyEvaluationPath>,
        instance_path: Location,
        instance: LazyInstance<'a>,
        format: impl Into<String>,
    ) -> ValidationError<'a> {
        Self::borrowed(
            instance,
            ValidationErrorKind::Format {
                format: format.into(),
            },
            instance_path,
            schema_path,
            tracker,
        )
    }
    pub(crate) fn from_utf8(error: FromUtf8Error) -> ValidationError<'a> {
        ValidationError::new(
            LazyInstance::Ready(Cow::Owned(Value::Null)),
            ValidationErrorKind::FromUtf8 { error },
            Location::new(),
            Location::new(),
            Location::new(),
        )
    }
    pub(crate) fn max_items(
        schema_path: Location,
        tracker: impl Into<LazyEvaluationPath>,
        instance_path: Location,
        instance: LazyInstance<'a>,
        limit: u64,
    ) -> ValidationError<'a> {
        Self::borrowed(
            instance,
            ValidationErrorKind::MaxItems { limit },
            instance_path,
            schema_path,
            tracker,
        )
    }
    pub(crate) fn maximum(
        schema_path: Location,
        tracker: impl Into<LazyEvaluationPath>,
        instance_path: Location,
        instance: LazyInstance<'a>,
        limit: Value,
    ) -> ValidationError<'a> {
        Self::borrowed(
            instance,
            ValidationErrorKind::Maximum { limit },
            instance_path,
            schema_path,
            tracker,
        )
    }
    pub(crate) fn max_length(
        schema_path: Location,
        tracker: impl Into<LazyEvaluationPath>,
        instance_path: Location,
        instance: LazyInstance<'a>,
        limit: u64,
    ) -> ValidationError<'a> {
        Self::borrowed(
            instance,
            ValidationErrorKind::MaxLength { limit },
            instance_path,
            schema_path,
            tracker,
        )
    }
    pub(crate) fn max_properties(
        schema_path: Location,
        tracker: impl Into<LazyEvaluationPath>,
        instance_path: Location,
        instance: LazyInstance<'a>,
        limit: u64,
    ) -> ValidationError<'a> {
        Self::borrowed(
            instance,
            ValidationErrorKind::MaxProperties { limit },
            instance_path,
            schema_path,
            tracker,
        )
    }
    pub(crate) fn with_matched_count(mut self, count: u64) -> Self {
        self.repr.array = ArrayDetails::Matched(count);
        self
    }

    pub(crate) fn min_contains(
        schema_path: Location,
        tracker: impl Into<LazyEvaluationPath>,
        instance_path: Location,
        instance: LazyInstance<'a>,
        limit: u64,
    ) -> ValidationError<'a> {
        Self::borrowed(
            instance,
            ValidationErrorKind::MinContains { limit },
            instance_path,
            schema_path,
            tracker,
        )
    }
    pub(crate) fn max_contains(
        schema_path: Location,
        tracker: impl Into<LazyEvaluationPath>,
        instance_path: Location,
        instance: LazyInstance<'a>,
        limit: u64,
    ) -> ValidationError<'a> {
        Self::borrowed(
            instance,
            ValidationErrorKind::MaxContains { limit },
            instance_path,
            schema_path,
            tracker,
        )
    }
    pub(crate) fn min_items(
        schema_path: Location,
        tracker: impl Into<LazyEvaluationPath>,
        instance_path: Location,
        instance: LazyInstance<'a>,
        limit: u64,
    ) -> ValidationError<'a> {
        Self::borrowed(
            instance,
            ValidationErrorKind::MinItems { limit },
            instance_path,
            schema_path,
            tracker,
        )
    }
    pub(crate) fn minimum(
        schema_path: Location,
        tracker: impl Into<LazyEvaluationPath>,
        instance_path: Location,
        instance: LazyInstance<'a>,
        limit: Value,
    ) -> ValidationError<'a> {
        Self::borrowed(
            instance,
            ValidationErrorKind::Minimum { limit },
            instance_path,
            schema_path,
            tracker,
        )
    }
    pub(crate) fn min_length(
        schema_path: Location,
        tracker: impl Into<LazyEvaluationPath>,
        instance_path: Location,
        instance: LazyInstance<'a>,
        limit: u64,
    ) -> ValidationError<'a> {
        Self::borrowed(
            instance,
            ValidationErrorKind::MinLength { limit },
            instance_path,
            schema_path,
            tracker,
        )
    }
    pub(crate) fn min_properties(
        schema_path: Location,
        tracker: impl Into<LazyEvaluationPath>,
        instance_path: Location,
        instance: LazyInstance<'a>,
        limit: u64,
    ) -> ValidationError<'a> {
        Self::borrowed(
            instance,
            ValidationErrorKind::MinProperties { limit },
            instance_path,
            schema_path,
            tracker,
        )
    }
    #[cfg(feature = "arbitrary-precision")]
    pub(crate) fn multiple_of(
        schema_path: Location,
        tracker: impl Into<LazyEvaluationPath>,
        instance_path: Location,
        instance: LazyInstance<'a>,
        multiple_of: Value,
    ) -> ValidationError<'a> {
        Self::borrowed(
            instance,
            ValidationErrorKind::MultipleOf { multiple_of },
            instance_path,
            schema_path,
            tracker,
        )
    }

    #[cfg(not(feature = "arbitrary-precision"))]
    pub(crate) fn multiple_of(
        schema_path: Location,
        tracker: impl Into<LazyEvaluationPath>,
        instance_path: Location,
        instance: LazyInstance<'a>,
        multiple_of: f64,
    ) -> ValidationError<'a> {
        Self::borrowed(
            instance,
            ValidationErrorKind::MultipleOf { multiple_of },
            instance_path,
            schema_path,
            tracker,
        )
    }
    pub(crate) fn not(
        schema_path: Location,
        tracker: impl Into<LazyEvaluationPath>,
        instance_path: Location,
        instance: LazyInstance<'a>,
        schema: Arc<Value>,
    ) -> ValidationError<'a> {
        Self::borrowed(
            instance,
            ValidationErrorKind::Not { schema },
            instance_path,
            schema_path,
            tracker,
        )
    }
    pub(crate) fn one_of_multiple_valid(
        schema_path: Location,
        tracker: impl Into<LazyEvaluationPath>,
        instance_path: Location,
        instance: LazyInstance<'a>,
        context: Vec<Vec<ValidationError<'a>>>,
    ) -> ValidationError<'a> {
        Self::holding(
            instance,
            context,
            |context| ValidationErrorKind::OneOfMultipleValid { context },
            instance_path,
            schema_path,
            tracker,
        )
    }
    pub(crate) fn one_of_not_valid(
        schema_path: Location,
        tracker: impl Into<LazyEvaluationPath>,
        instance_path: Location,
        instance: LazyInstance<'a>,
        context: Vec<Vec<ValidationError<'a>>>,
    ) -> ValidationError<'a> {
        Self::holding(
            instance,
            context,
            |context| ValidationErrorKind::OneOfNotValid { context },
            instance_path,
            schema_path,
            tracker,
        )
    }
    pub(crate) fn pattern(
        schema_path: Location,
        tracker: impl Into<LazyEvaluationPath>,
        instance_path: Location,
        instance: LazyInstance<'a>,
        pattern: String,
    ) -> ValidationError<'a> {
        Self::borrowed(
            instance,
            ValidationErrorKind::Pattern { pattern },
            instance_path,
            schema_path,
            tracker,
        )
    }
    /// The object's error for a name that `error` rejects, located where `error` is.
    pub(crate) fn property_names(
        instance_path: Location,
        instance: LazyInstance<'a>,
        error: ValidationError<'static>,
    ) -> ValidationError<'a> {
        let schema_path = error.repr.schema_path.clone();
        let tracker = error.repr.tracker.clone();
        let absolute_keyword_location = error.repr.absolute_keyword_location.clone();
        let mut wrapper = Self::borrowed(
            instance,
            ValidationErrorKind::PropertyNames {
                error: Box::new(error),
            },
            instance_path,
            schema_path,
            tracker,
        );
        wrapper.repr.absolute_keyword_location = absolute_keyword_location;
        wrapper
    }
    pub(crate) fn required(
        schema_path: Location,
        tracker: impl Into<LazyEvaluationPath>,
        instance_path: Location,
        instance: LazyInstance<'a>,
        property: Value,
    ) -> ValidationError<'a> {
        Self::borrowed(
            instance,
            ValidationErrorKind::Required { property },
            instance_path,
            schema_path,
            tracker,
        )
    }

    pub(crate) fn single_type_error(
        schema_path: Location,
        tracker: impl Into<LazyEvaluationPath>,
        instance_path: Location,
        instance: LazyInstance<'a>,
        type_name: JsonType,
    ) -> ValidationError<'a> {
        Self::borrowed(
            instance,
            ValidationErrorKind::Type {
                kind: TypeKind::Single(type_name),
            },
            instance_path,
            schema_path,
            tracker,
        )
    }
    pub(crate) fn multiple_type_error(
        schema_path: Location,
        tracker: impl Into<LazyEvaluationPath>,
        instance_path: Location,
        instance: LazyInstance<'a>,
        types: JsonTypeSet,
    ) -> ValidationError<'a> {
        Self::borrowed(
            instance,
            ValidationErrorKind::Type {
                kind: TypeKind::Multiple(types),
            },
            instance_path,
            schema_path,
            tracker,
        )
    }
    pub(crate) fn with_unexpected_indices(mut self, indices: Vec<usize>) -> Self {
        self.repr.array = ArrayDetails::Unexpected(indices);
        self
    }

    pub(crate) fn unevaluated_items(
        schema_path: Location,
        tracker: impl Into<LazyEvaluationPath>,
        instance_path: Location,
        instance: LazyInstance<'a>,
        unexpected: Vec<String>,
    ) -> ValidationError<'a> {
        Self::borrowed(
            instance,
            ValidationErrorKind::UnevaluatedItems { unexpected },
            instance_path,
            schema_path,
            tracker,
        )
    }
    pub(crate) fn unevaluated_properties(
        schema_path: Location,
        tracker: impl Into<LazyEvaluationPath>,
        instance_path: Location,
        instance: LazyInstance<'a>,
        unexpected: Vec<String>,
    ) -> ValidationError<'a> {
        Self::borrowed(
            instance,
            ValidationErrorKind::UnevaluatedProperties { unexpected },
            instance_path,
            schema_path,
            tracker,
        )
    }
    pub(crate) fn unique_items(
        schema_path: Location,
        tracker: impl Into<LazyEvaluationPath>,
        instance_path: Location,
        instance: LazyInstance<'a>,
    ) -> ValidationError<'a> {
        Self::borrowed(
            instance,
            ValidationErrorKind::UniqueItems,
            instance_path,
            schema_path,
            tracker,
        )
    }
    /// Create a custom validation error with just a message.
    ///
    /// Use this in [`Keyword::validate`](crate::Keyword::validate) implementations.
    /// The actual instance, instance path, and schema path are filled in automatically.
    ///
    /// # Example
    ///
    /// ```rust
    /// use jsonschema::ValidationError;
    ///
    /// fn validate_even(n: u64) -> Result<(), ValidationError<'static>> {
    ///     if n % 2 != 0 {
    ///         return Err(ValidationError::custom("number must be even"));
    ///     }
    ///     Ok(())
    /// }
    /// ```
    pub fn custom(message: impl Into<String>) -> ValidationError<'static> {
        ValidationError::new(
            LazyInstance::Ready(Cow::Owned(Value::Null)),
            ValidationErrorKind::Custom {
                keyword: String::new(),
                message: message.into(),
            },
            Location::new(),
            Location::new(),
            Location::new(),
        )
    }

    /// Create an error for invalid schema values in keyword factories.
    ///
    /// Use this in custom keyword factory functions when the schema value
    /// is invalid for your custom keyword.
    pub fn schema(message: impl Into<String>) -> ValidationError<'static> {
        ValidationError::new(
            LazyInstance::Ready(Cow::Owned(Value::Null)),
            ValidationErrorKind::Custom {
                keyword: String::new(),
                message: message.into(),
            },
            Location::new(),
            Location::new(),
            Location::new(),
        )
    }

    /// The kind and the source of an error that `keyword` returned.
    fn into_keyword_error(self, keyword: &str) -> (ValidationErrorKind, Option<ErrorSource>) {
        let repr = *self.repr;
        let kind = match repr.kind {
            ValidationErrorKind::Custom { message, .. } => ValidationErrorKind::Custom {
                keyword: keyword.to_string(),
                message,
            },
            other => other,
        };
        (kind, repr.source)
    }

    /// Fill in context for a placeholder validation error from a custom keyword.
    pub(crate) fn with_context<'i>(
        self,
        instance: &'i Value,
        instance_path: &LazyLocation,
        schema_path: &Location,
        evaluation_path: LazyEvaluationPath,
        keyword: &str,
    ) -> ValidationError<'i> {
        let (kind, source) = self.into_keyword_error(keyword);
        let mut error = ValidationError::new(
            LazyInstance::Ready(Cow::Borrowed(instance)),
            kind,
            instance_path.into(),
            schema_path.clone(),
            evaluation_path,
        );
        error.repr.source = source;
        error
    }

    /// [`Self::with_context`] variant for macro-generated code, which tracks the instance path as an owned [`Location`].
    /// The evaluation path starts as the schema path; the generated code moves it for every
    /// `$ref` the error was reached through.
    #[cfg(feature = "macros")]
    pub(crate) fn with_generated_context<'i>(
        self,
        instance: Cow<'i, Value>,
        instance_path: Location,
        schema_path: Location,
        keyword: &str,
    ) -> ValidationError<'i> {
        let (kind, source) = self.into_keyword_error(keyword);
        let mut error = ValidationError::new(
            LazyInstance::Ready(instance),
            kind,
            instance_path,
            schema_path,
            LazyEvaluationPath::SameAsSchemaPath,
        );
        error.repr.source = source;
        error
    }

    /// Fill in context for a placeholder schema error (used in keyword factories).
    pub(crate) fn with_schema_context<'s>(
        self,
        schema_value: &'s Value,
        schema_path: Location,
        keyword: &str,
    ) -> ValidationError<'s> {
        let (kind, source) = self.into_keyword_error(keyword);
        let mut error = ValidationError::new(
            LazyInstance::Ready(Cow::Borrowed(schema_value)),
            kind,
            Location::new(),
            schema_path.clone(),
            schema_path,
        );
        error.repr.source = source;
        error
    }

    pub(crate) fn compile_error(
        schema_path: Location,
        tracker: impl Into<LazyEvaluationPath>,
        instance_path: Location,
        instance: LazyInstance<'a>,
        message: impl Into<String>,
    ) -> ValidationError<'a> {
        Self::borrowed(
            instance,
            ValidationErrorKind::Custom {
                keyword: String::new(),
                message: message.into(),
            },
            instance_path,
            schema_path,
            tracker,
        )
    }
}

impl error::Error for ValidationError<'_> {
    fn source(&self) -> Option<&(dyn error::Error + 'static)> {
        match &self.repr.source {
            Some(source) => Some(&**source),
            None => None,
        }
    }
}
impl From<referencing::Error> for ValidationError<'_> {
    #[inline]
    fn from(err: referencing::Error) -> Self {
        ValidationError::new(
            LazyInstance::Ready(Cow::Owned(Value::Null)),
            ValidationErrorKind::Referencing(err),
            Location::new(),
            Location::new(),
            Location::new(),
        )
    }
}
impl From<FromUtf8Error> for ValidationError<'_> {
    #[inline]
    fn from(err: FromUtf8Error) -> Self {
        ValidationError::from_utf8(err)
    }
}

fn write_quoted_list(f: &mut Formatter<'_>, items: &[impl fmt::Display]) -> fmt::Result {
    let mut iter = items.iter();
    if let Some(item) = iter.next() {
        f.write_char('\'')?;
        write!(f, "{item}")?;
        f.write_char('\'')?;
    }
    for item in iter {
        f.write_str(", ")?;
        f.write_char('\'')?;
        write!(f, "{item}")?;
        f.write_char('\'')?;
    }
    Ok(())
}

fn write_unexpected_suffix(f: &mut Formatter<'_>, len: usize) -> fmt::Result {
    f.write_str(if len == 1 {
        " was unexpected)"
    } else {
        " were unexpected)"
    })
}

fn write_item_count(f: &mut Formatter<'_>, count: usize) -> fmt::Result {
    write!(f, "{count} item{})", if count == 1 { "" } else { "s" })
}

const MAX_DISPLAYED_ENUM_VARIANTS: usize = 3;

fn write_enum_message(
    f: &mut Formatter<'_>,
    value: impl fmt::Display,
    options: &Value,
) -> fmt::Result {
    let array = options
        .as_array()
        .expect("Enum options must be a JSON array");

    let total_count = array.len();

    if total_count == 0 {
        return write!(f, r#"Empty "enum" does not allow {value}"#);
    }

    write!(f, "{value} is not one of ")?;

    if total_count <= MAX_DISPLAYED_ENUM_VARIANTS {
        // Show all options with proper "a, b or c" formatting
        for (i, option) in array.iter().enumerate() {
            if i == 0 {
                write!(f, "{option}")?;
            } else if i == total_count - 1 {
                write!(f, " or {option}")?;
            } else {
                write!(f, ", {option}")?;
            }
        }
    } else {
        // Show first few, then "or X other candidates"
        let show_count = MAX_DISPLAYED_ENUM_VARIANTS - 1;
        for (i, option) in array.iter().take(show_count).enumerate() {
            if i == 0 {
                write!(f, "{option}")?;
            } else {
                write!(f, ", {option}")?;
            }
        }
        let remaining = total_count - show_count;
        write!(f, " or {remaining} other candidates")?;
    }
    Ok(())
}

/// Textual representation of various validation errors.
impl fmt::Display for ValidationError<'_> {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        write_message(self, f, &InstanceValue(self), false)
    }
}

/// The instance of an error, read when written.
pub(crate) struct InstanceValue<'a, 'e>(pub(crate) &'a ValidationError<'e>);

impl fmt::Display for InstanceValue<'_, '_> {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(self.0.repr.instance.value(), f)
    }
}

/// Writes the message of `error` with `value` in place of its instance: the instance itself, or a
/// placeholder when `masked`.
#[allow(clippy::too_many_lines)]
pub(crate) fn write_message(
    error: &ValidationError<'_>,
    f: &mut Formatter<'_>,
    value: &dyn fmt::Display,
    masked: bool,
) -> fmt::Result {
    match &error.repr.kind {
        ValidationErrorKind::Referencing(error) => fmt::Display::fmt(error, f),
        ValidationErrorKind::BacktrackLimitExceeded { error } => fmt::Display::fmt(error, f),
        ValidationErrorKind::Format { format } => {
            write!(f, r#"{value} is not a "{format}""#)
        }
        ValidationErrorKind::AdditionalItems { limit } if masked => {
            // `limit` is how many items the schema allows; report how many exceed it.
            let extra = error
                .repr
                .instance
                .value()
                .as_array()
                .map_or(0, |array| array.len().saturating_sub(*limit));
            f.write_str("Additional items are not allowed (")?;
            write_item_count(f, extra)
        }
        ValidationErrorKind::AdditionalItems { limit } => {
            f.write_str("Additional items are not allowed (")?;
            let array = error
                .repr
                .instance
                .value()
                .as_array()
                .expect("Always valid");
            let mut iter = array.iter().skip(*limit);

            if let Some(item) = iter.next() {
                write!(f, "{item}")?;
            }
            for item in iter {
                f.write_str(", ")?;
                write!(f, "{item}")?;
            }

            write_unexpected_suffix(f, array.len() - limit)
        }
        ValidationErrorKind::AdditionalProperties { unexpected } => {
            f.write_str("Additional properties are not allowed (")?;
            write_quoted_list(f, unexpected)?;
            write_unexpected_suffix(f, unexpected.len())
        }
        ValidationErrorKind::AnyOf { context: _ } => write!(
            f,
            "{value} is not valid under any of the schemas listed in the 'anyOf' keyword"
        ),
        ValidationErrorKind::OneOfNotValid { context: _ } => write!(
            f,
            "{value} is not valid under any of the schemas listed in the 'oneOf' keyword"
        ),
        ValidationErrorKind::Contains => {
            write!(f, "None of {value} are valid under the given schema")
        }
        ValidationErrorKind::Constant { expected_value } => {
            write!(f, "{expected_value} was expected")
        }
        ValidationErrorKind::ContentEncoding { content_encoding } => {
            write!(
                f,
                r#"{value} is not compliant with "{content_encoding}" content encoding"#
            )
        }
        ValidationErrorKind::ContentMediaType { content_media_type } => {
            write!(
                f,
                r#"{value} is not compliant with "{content_media_type}" media type"#
            )
        }
        ValidationErrorKind::FromUtf8 { error } => fmt::Display::fmt(error, f),
        ValidationErrorKind::Enum { options } => write_enum_message(f, value, options),
        ValidationErrorKind::ExclusiveMaximum { limit } => write!(
            f,
            "{value} is greater than or equal to the maximum of {limit}"
        ),
        ValidationErrorKind::ExclusiveMinimum { limit } => {
            write!(f, "{value} is less than or equal to the minimum of {limit}")
        }
        ValidationErrorKind::FalseSchema => {
            write!(f, "False schema does not allow {value}")
        }
        ValidationErrorKind::Maximum { limit } => {
            write!(f, "{value} is greater than the maximum of {limit}")
        }
        ValidationErrorKind::Minimum { limit } => {
            write!(f, "{value} is less than the minimum of {limit}")
        }
        ValidationErrorKind::MaxLength { limit } => write!(
            f,
            "{} is longer than {} character{}",
            value,
            limit,
            if *limit == 1 { "" } else { "s" }
        ),
        ValidationErrorKind::MinLength { limit } => write!(
            f,
            "{} is shorter than {} character{}",
            value,
            limit,
            if *limit == 1 { "" } else { "s" }
        ),
        ValidationErrorKind::MaxItems { limit } => write!(
            f,
            "{} has more than {} item{}",
            value,
            limit,
            if *limit == 1 { "" } else { "s" }
        ),
        ValidationErrorKind::MaxContains { limit } => write!(
            f,
            "{} has more than {} item{} valid under the given schema",
            value,
            limit,
            if *limit == 1 { "" } else { "s" }
        ),
        ValidationErrorKind::MinContains { limit } => write!(
            f,
            "{} has less than {} item{} valid under the given schema",
            value,
            limit,
            if *limit == 1 { "" } else { "s" }
        ),
        ValidationErrorKind::MinItems { limit } => write!(
            f,
            "{} has less than {} item{}",
            value,
            limit,
            if *limit == 1 { "" } else { "s" }
        ),
        ValidationErrorKind::MaxProperties { limit } => write!(
            f,
            "{} has more than {} propert{}",
            value,
            limit,
            if *limit == 1 { "y" } else { "ies" }
        ),
        ValidationErrorKind::MinProperties { limit } => write!(
            f,
            "{} has less than {} propert{}",
            value,
            limit,
            if *limit == 1 { "y" } else { "ies" }
        ),
        ValidationErrorKind::Not { schema } => {
            write!(f, "{schema} is not allowed for {value}")
        }
        ValidationErrorKind::OneOfMultipleValid { .. } => write!(
            f,
            "{value} is valid under more than one of the schemas listed in the 'oneOf' keyword"
        ),
        ValidationErrorKind::Pattern { pattern } => {
            write!(f, r#"{value} does not match "{pattern}""#)
        }
        ValidationErrorKind::PropertyNames { error } if masked => {
            write_message(error, f, value, masked)
        }
        // The nested error's instance is the name, while `value` is the object.
        ValidationErrorKind::PropertyNames { error } => fmt::Display::fmt(error, f),
        ValidationErrorKind::Required { property } => {
            write!(f, "{property} is a required property")
        }
        ValidationErrorKind::MultipleOf { multiple_of } => {
            write!(f, "{value} is not a multiple of {multiple_of}")
        }
        ValidationErrorKind::UnevaluatedItems { unexpected } if masked => {
            f.write_str("Unevaluated items are not allowed (")?;
            write_item_count(f, unexpected.len())
        }
        ValidationErrorKind::UnevaluatedItems { unexpected } => {
            f.write_str("Unevaluated items are not allowed (")?;
            write_quoted_list(f, unexpected)?;
            write_unexpected_suffix(f, unexpected.len())
        }
        ValidationErrorKind::UnevaluatedProperties { unexpected } => {
            f.write_str("Unevaluated properties are not allowed (")?;
            write_quoted_list(f, unexpected)?;
            write_unexpected_suffix(f, unexpected.len())
        }
        ValidationErrorKind::UniqueItems => {
            write!(f, "{value} has non-unique elements")
        }
        ValidationErrorKind::Type {
            kind: TypeKind::Single(type_),
        } => write!(f, r#"{value} is not of type "{type_}""#),
        ValidationErrorKind::Type {
            kind: TypeKind::Multiple(types),
        } => {
            write!(f, "{value} is not of types ")?;
            let mut iter = types.iter();
            if let Some(t) = iter.next() {
                f.write_char('"')?;
                write!(f, "{t}")?;
                f.write_char('"')?;
            }
            for t in iter {
                f.write_str(", ")?;
                f.write_char('"')?;
                write!(f, "{t}")?;
                f.write_char('"')?;
            }
            Ok(())
        }
        ValidationErrorKind::Custom { message, .. } => f.write_str(message),
    }
}

/// What `masked` writes in place of instance values.
pub(crate) const DEFAULT_PLACEHOLDER: &str = "value";

/// A wrapper that provides a masked display of validation errors.
pub struct MaskedValidationError<'a, 'b, 'c> {
    error: &'b ValidationError<'a>,
    placeholder: Cow<'c, str>,
}

impl fmt::Display for MaskedValidationError<'_, '_, '_> {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        write_message(self.error, f, &self.placeholder, true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use referencing::{Registry, Resource};
    use serde_json::json;

    use test_case::{test_case, test_matrix};

    // `ValidationErrorIterator` requires `Send + Sync` (see its definition above);
    // `LazyInstance::Deferred` caches in a `OnceLock`, not a `OnceCell`, to keep this holding.
    const _: fn() = || {
        fn assert_send_sync<T: Send + Sync>() {}
        assert_send_sync::<ValidationError<'static>>();
    };

    fn owned_error(instance: Value, kind: ValidationErrorKind) -> ValidationError<'static> {
        ValidationError::new(
            LazyInstance::Ready(Cow::Owned(instance)),
            kind,
            Location::new(),
            Location::new(),
            Location::new(),
        )
    }

    #[test]
    fn test_validation_errors_display_includes_paths() {
        let schema = json!({
            "type": "object",
            "properties": {"age": {"type": "number"}},
            "required": ["name"]
        });
        let validator = crate::validator_for(&schema).expect("valid schema");
        let instance = json!({"age": "oops"});
        let errors = validator.iter_errors(&instance).into_errors();
        assert_eq!(
            errors.to_string(),
            "Validation errors:\n\
             01: \"name\" is a required property\n\
             02: /age: \"oops\" is not of type \"number\"\n"
        );
    }

    #[test]
    fn error_iterator_into_errors_collects_all_errors() {
        let iterator = ErrorIterator::from_iterator(
            vec![
                owned_error(json!(1), ValidationErrorKind::Minimum { limit: json!(2) }),
                owned_error(json!(3), ValidationErrorKind::Maximum { limit: json!(2) }),
            ]
            .into_iter(),
        );
        let validation_errors = iterator.into_errors();
        let collected: Vec<_> = validation_errors.into_iter().collect();
        assert_eq!(collected.len(), 2);
        assert_eq!(collected[0].to_string(), "1 is less than the minimum of 2");
        assert_eq!(
            collected[1].to_string(),
            "3 is greater than the maximum of 2"
        );
    }

    fn assert_held_instances(error: &ValidationError<'_>, root: &Value) {
        let expected = root
            .pointer(error.instance_path().as_str())
            .expect("the error is inside the instance");
        assert_eq!(error.instance().as_ref(), expected);
        if let ValidationErrorKind::AnyOf { context }
        | ValidationErrorKind::OneOfNotValid { context }
        | ValidationErrorKind::OneOfMultipleValid { context } = error.kind()
        {
            for held in context.iter().flatten() {
                assert_held_instances(held, root);
            }
        }
    }

    fn read_in_place(error: ValidationError<'_>, root: &Value) {
        assert_held_instances(&error, root);
        drop(error);
    }

    fn read_owned(error: ValidationError<'_>, root: &Value) {
        assert_held_instances(&error.to_owned(), root);
    }

    fn read_owned_twice(error: ValidationError<'_>, root: &Value) {
        assert_held_instances(&error.to_owned().to_owned(), root);
    }

    fn read_then_own(error: ValidationError<'_>, root: &Value) {
        assert_held_instances(&error, root);
        assert_held_instances(&error.to_owned(), root);
    }

    fn read_after_the_outer_error(error: ValidationError<'_>, root: &Value) {
        let (ValidationErrorKind::AnyOf { context }
        | ValidationErrorKind::OneOfNotValid { context }
        | ValidationErrorKind::OneOfMultipleValid { context }) = error.into_parts().kind
        else {
            panic!("expected a union error")
        };
        for held in context.into_iter().flatten() {
            assert_held_instances(&held, root);
            let path = held.instance_path().clone();
            let expected = root.pointer(path.as_str()).expect("inside the instance");
            assert_eq!(held.into_parts().instance.as_ref(), expected);
        }
    }

    #[test_matrix(
        [
            &json!({"anyOf": [{"type": "null"}, {"items": {"$ref": "#"}, "maxItems": 1, "properties": {"a/b": {"$ref": "#"}}, "required": ["c"]}]}),
            &json!({"oneOf": [{"type": "null"}, {"items": {"$ref": "#"}, "maxItems": 1, "properties": {"a/b": {"$ref": "#"}}, "required": ["c"]}]}),
            &json!({"oneOf": [true, true, {"items": {"$ref": "#"}, "properties": {"a/b": {"$ref": "#"}}}]}),
            &json!({"anyOf": [{"anyOf": [{"items": {"oneOf": [{"type": "null"}, {"maxLength": 1, "maxItems": 1, "required": ["c"]}]}}]}]})
        ],
        [read_in_place, read_owned, read_owned_twice, read_then_own, read_after_the_outer_error]
    )]
    fn held_errors_report_their_instances(schema: &Value, read: fn(ValidationError<'_>, &Value)) {
        let instance = json!([[{"a/b": [["text"], 1]}, "text"], {"a/b": {"a/b": "text"}}]);
        let validator = crate::validator_for(schema).expect("valid schema");
        let errors: Vec<_> = validator.iter_errors(&instance).collect();
        assert!(!errors.is_empty());
        for error in errors {
            read(error, &instance);
        }
    }

    #[test]
    fn held_errors_report_property_names() {
        let validator = crate::validator_for(&json!({
            "anyOf": [{"propertyNames": {"anyOf": [{"maxLength": 1}, {"pattern": "^x"}]}}]
        }))
        .expect("valid schema");
        let instance = json!({"name": {}});
        let error = validator.validate(&instance).expect_err("a long name");
        let ValidationErrorKind::AnyOf { context } = error.kind() else {
            panic!("expected an `anyOf` error")
        };
        assert_eq!(context[0][0].instance().as_ref(), &instance);
        let ValidationErrorKind::PropertyNames { error } = context[0][0].kind() else {
            panic!("expected a `propertyNames` error")
        };
        assert_eq!(error.instance().as_ref(), &json!("name"));
        let ValidationErrorKind::AnyOf { context } = error.kind() else {
            panic!("expected an `anyOf` error")
        };
        assert_eq!(context[0][0].instance().as_ref(), &json!("name"));
        assert_eq!(context[1][0].to_string(), r#""name" does not match "^x""#);
    }

    #[test]
    fn debug_output_includes_held_errors() {
        let validator =
            crate::validator_for(&json!({"anyOf": [{"maxItems": 0}]})).expect("valid schema");
        let instance = json!(["value"]);
        let error = validator.validate(&instance).expect_err("one item");
        assert_eq!(format!("{error:?}").matches("\"value\"").count(), 2);
        let error = error.to_owned();
        assert_eq!(format!("{error:?}").matches("\"value\"").count(), 2);
    }

    #[test]
    fn validation_errors_display_reports_success() {
        let errors = ValidationErrors { errors: Vec::new() };
        assert_eq!(format!("{errors}"), "Validation succeeded");
    }

    #[test]
    fn validation_errors_display_lists_messages() {
        let errors = ValidationErrors {
            errors: vec![
                owned_error(json!(1), ValidationErrorKind::Minimum { limit: json!(2) }),
                owned_error(json!(3), ValidationErrorKind::Maximum { limit: json!(2) }),
            ],
        };
        let rendered = format!("{errors}");
        assert!(rendered.contains("Validation errors:"));
        assert!(rendered.contains("01: 1 is less than the minimum of 2"));
        assert!(rendered.contains("02: 3 is greater than the maximum of 2"));
    }

    #[test]
    fn validation_errors_len_and_is_empty() {
        let empty = ValidationErrors { errors: vec![] };
        assert_eq!(empty.len(), 0);
        assert!(empty.is_empty());

        let errors = ValidationErrors {
            errors: vec![owned_error(
                json!(1),
                ValidationErrorKind::Minimum { limit: json!(2) },
            )],
        };
        assert_eq!(errors.len(), 1);
        assert!(!errors.is_empty());
    }

    #[test]
    fn validation_errors_as_slice() {
        let errors = ValidationErrors {
            errors: vec![
                owned_error(json!(1), ValidationErrorKind::Minimum { limit: json!(2) }),
                owned_error(json!(3), ValidationErrorKind::Maximum { limit: json!(2) }),
            ],
        };

        let slice = errors.as_slice();
        assert_eq!(slice.len(), 2);
        assert_eq!(slice[0].to_string(), "1 is less than the minimum of 2");
        assert_eq!(slice[1].to_string(), "3 is greater than the maximum of 2");
    }

    #[test]
    fn validation_errors_iter() {
        let errors = ValidationErrors {
            errors: vec![
                owned_error(json!(1), ValidationErrorKind::Minimum { limit: json!(2) }),
                owned_error(json!(3), ValidationErrorKind::Maximum { limit: json!(2) }),
            ],
        };

        let collected: Vec<_> = errors.iter().map(ValidationError::to_string).collect();
        assert_eq!(collected.len(), 2);
        assert_eq!(collected[0], "1 is less than the minimum of 2");
        assert_eq!(collected[1], "3 is greater than the maximum of 2");
    }

    #[test]
    #[allow(clippy::explicit_iter_loop)]
    fn validation_errors_iter_mut() {
        let mut errors = ValidationErrors {
            errors: vec![owned_error(
                json!(1),
                ValidationErrorKind::Minimum { limit: json!(2) },
            )],
        };

        // Verify we can get mutable references via iter_mut()
        for error in errors.iter_mut() {
            let _ = error.to_string();
        }
    }

    #[test]
    fn validation_errors_into_iterator_by_ref() {
        let errors = ValidationErrors {
            errors: vec![owned_error(
                json!(1),
                ValidationErrorKind::Minimum { limit: json!(2) },
            )],
        };

        let collected: Vec<_> = (&errors).into_iter().collect();
        assert_eq!(collected.len(), 1);
        // Verify errors is still usable
        assert_eq!(errors.len(), 1);
    }

    #[test]
    fn validation_errors_into_iterator_by_mut_ref() {
        let mut errors = ValidationErrors {
            errors: vec![owned_error(
                json!(1),
                ValidationErrorKind::Minimum { limit: json!(2) },
            )],
        };

        let collected: Vec<_> = (&mut errors).into_iter().collect();
        assert_eq!(collected.len(), 1);
        // Verify errors is still usable
        assert_eq!(errors.len(), 1);
    }

    #[test]
    fn error_iterator_size_hint() {
        let vec = vec![
            owned_error(json!(1), ValidationErrorKind::Minimum { limit: json!(2) }),
            owned_error(json!(3), ValidationErrorKind::Maximum { limit: json!(2) }),
        ];
        let iterator = ErrorIterator::from_iterator(vec.into_iter());
        let (lower, upper) = iterator.size_hint();
        assert_eq!(lower, 2);
        assert_eq!(upper, Some(2));
    }

    #[test]
    fn validation_errors_debug() {
        let errors = ValidationErrors {
            errors: vec![owned_error(
                json!(1),
                ValidationErrorKind::Minimum { limit: json!(2) },
            )],
        };
        let debug_output = format!("{errors:?}");
        assert!(debug_output.contains("ValidationErrors"));
        assert!(debug_output.contains("errors"));
    }

    #[test]
    fn single_type_error() {
        let instance = json!(42);
        let err = ValidationError::single_type_error(
            Location::new(),
            Location::new(),
            Location::new(),
            LazyInstance::Ready(Cow::Borrowed(&instance)),
            JsonType::String,
        );
        assert_eq!(err.to_string(), r#"42 is not of type "string""#);
    }

    #[test]
    fn multiple_types_error() {
        let instance = json!(42);
        let types = JsonTypeSet::from(JsonType::String).insert(JsonType::Number);
        let err = ValidationError::multiple_type_error(
            Location::new(),
            Location::new(),
            Location::new(),
            LazyInstance::Ready(Cow::Borrowed(&instance)),
            types,
        );
        assert_eq!(err.to_string(), r#"42 is not of types "number", "string""#);
    }

    #[test_case(true, &json!({"foo": {"bar": 42}}), "/foo/bar")]
    #[test_case(true, &json!({"foo": "a"}), "/foo")]
    #[test_case(false, &json!({"foo": {"bar": 42}}), "/foo/bar")]
    #[test_case(false, &json!({"foo": "a"}), "/foo")]
    fn instance_path_properties(additional_properties: bool, instance: &Value, expected: &str) {
        let schema = json!(
            {
                "additionalProperties": additional_properties,
                "type":"object",
                "properties":{
                   "foo":{
                      "type":"object",
                      "properties":{
                         "bar":{
                            "type":"string"
                         }
                      }
                   }
                }
            }
        );
        let validator = crate::validator_for(&schema).unwrap();
        let mut result = validator.iter_errors(instance);
        let error = result.next().expect("validation error");

        assert!(result.next().is_none());
        assert_eq!(error.instance_path().as_str(), expected);
    }

    #[test_case(true, &json!([1, {"foo": ["42"]}]), "/0")]
    #[test_case(true, &json!(["a", {"foo": [42]}]), "/1/foo/0")]
    #[test_case(false, &json!([1, {"foo": ["42"]}]), "/0")]
    #[test_case(false, &json!(["a", {"foo": [42]}]), "/1/foo/0")]
    fn instance_path_properties_and_arrays(
        additional_items: bool,
        instance: &Value,
        expected: &str,
    ) {
        let schema = json!(
            {
                "items": additional_items,
                "type": "array",
                "prefixItems": [
                    {
                        "type": "string"
                    },
                    {
                        "type": "object",
                        "properties": {
                            "foo": {
                                "type": "array",
                                "prefixItems": [
                                    {
                                        "type": "string"
                                    }
                                ]
                            }
                        }
                    }
                ]
            }
        );
        let validator = crate::validator_for(&schema).unwrap();
        let mut result = validator.iter_errors(instance);
        let error = result.next().expect("validation error");

        assert!(result.next().is_none());
        assert_eq!(error.instance_path().as_str(), expected);
    }

    #[test_case(true, &json!([[1, 2, 3], [4, "5", 6], [7, 8, 9]]), "/1/1")]
    #[test_case(false, &json!([[1, 2, 3], [4, "5", 6], [7, 8, 9]]), "/1/1")]
    #[test_case(true, &json!([[1, 2, 3], [4, 5, 6], 42]), "/2")]
    #[test_case(false, &json!([[1, 2, 3], [4, 5, 6], 42]), "/2")]
    fn instance_path_nested_arrays(additional_items: bool, instance: &Value, expected: &str) {
        let schema = json!(
            {
                "additionalItems": additional_items,
                "type": "array",
                "items": {
                    "type": "array",
                    "items": {
                        "type": "integer"
                    }
                }
            }
        );
        let validator = crate::validator_for(&schema).unwrap();
        let mut result = validator.iter_errors(instance);
        let error = result.next().expect("validation error");

        assert!(result.next().is_none());
        assert_eq!(error.instance_path().as_str(), expected);
    }

    #[test_case(true, &json!([1, "a"]), "/1")]
    #[test_case(false, &json!([1, "a"]), "/1")]
    #[test_case(true, &json!(123), "")]
    #[test_case(false, &json!(123), "")]
    fn instance_path_arrays(additional_items: bool, instance: &Value, expected: &str) {
        let schema = json!(
            {
                "additionalItems": additional_items,
                "type": "array",
                "items": {
                    "type": "integer"
                }
            }
        );
        let validator = crate::validator_for(&schema).unwrap();
        let mut result = validator.iter_errors(instance);
        let error = result.next().expect("validation error");

        assert!(result.next().is_none());
        assert_eq!(error.instance_path().as_str(), expected);
    }

    #[test_case(&json!({"anyOf": [{"type": "string"}, {"type": "boolean"}]}), &json!(1), "anyOf", "[REDACTED] is not valid under any of the schemas listed in the 'anyOf' keyword"; "any of")]
    #[test_case(&json!({"oneOf": [{"type": "string"}, {"type": "boolean"}]}), &json!(1), "oneOf", "[REDACTED] is not valid under any of the schemas listed in the 'oneOf' keyword"; "one of none valid")]
    #[test_case(&json!({"oneOf": [{"type": "integer"}, {"minimum": 0}]}), &json!(1), "oneOf", "[REDACTED] is valid under more than one of the schemas listed in the 'oneOf' keyword"; "one of multiple valid")]
    #[test_case(&json!({"contains": {"type": "string"}}), &json!([1]), "contains", "None of [REDACTED] are valid under the given schema"; "contains")]
    #[test_case(&json!({"const": "secret"}), &json!("x"), "const", "\"secret\" was expected"; "constant")]
    #[test_case(&json!({"$schema": "http://json-schema.org/draft-07/schema#", "contentEncoding": "base64"}), &json!("not base64!"), "contentEncoding", "[REDACTED] is not compliant with \"base64\" content encoding"; "content encoding")]
    #[test_case(&json!({"$schema": "http://json-schema.org/draft-07/schema#", "contentMediaType": "application/json"}), &json!("{"), "contentMediaType", "[REDACTED] is not compliant with \"application/json\" media type"; "content media type")]
    #[test_case(&json!({"$schema": "http://json-schema.org/draft-07/schema#", "contentMediaType": "application/json", "contentEncoding": "base64"}), &json!("/w=="), "contentEncoding", "invalid utf-8 sequence of 1 bytes from index 0"; "decoded content is not utf-8")]
    #[test_case(&json!({"enum": ["a", "b"]}), &json!("c"), "enum", "[REDACTED] is not one of \"a\" or \"b\""; "enumeration")]
    #[test_case(&json!({"enum": []}), &json!("c"), "enum", "Empty \"enum\" does not allow [REDACTED]"; "empty enumeration")]
    #[test_case(&json!({"exclusiveMaximum": 1}), &json!(1), "exclusiveMaximum", "[REDACTED] is greater than or equal to the maximum of 1"; "exclusive maximum")]
    #[test_case(&json!({"exclusiveMinimum": 1}), &json!(1), "exclusiveMinimum", "[REDACTED] is less than or equal to the minimum of 1"; "exclusive minimum")]
    #[test_case(&json!(false), &json!(1), "falseSchema", "False schema does not allow [REDACTED]"; "false schema")]
    #[test_case(&json!({"maximum": 1}), &json!(2), "maximum", "[REDACTED] is greater than the maximum of 1"; "maximum")]
    #[test_case(&json!({"maxLength": 1}), &json!("ab"), "maxLength", "[REDACTED] is longer than 1 character"; "max length singular")]
    #[test_case(&json!({"minLength": 1}), &json!(""), "minLength", "[REDACTED] is shorter than 1 character"; "min length singular")]
    #[test_case(&json!({"minLength": 2}), &json!("a"), "minLength", "[REDACTED] is shorter than 2 characters"; "min length plural")]
    #[test_case(&json!({"maxItems": 1}), &json!([1, 2]), "maxItems", "[REDACTED] has more than 1 item"; "max items singular")]
    #[test_case(&json!({"maxItems": 0}), &json!([1]), "maxItems", "[REDACTED] has more than 0 items"; "max items plural")]
    #[test_case(&json!({"minItems": 1}), &json!([]), "minItems", "[REDACTED] has less than 1 item"; "min items singular")]
    #[test_case(&json!({"minItems": 2}), &json!([1]), "minItems", "[REDACTED] has less than 2 items"; "min items plural")]
    #[test_case(&json!({"maxProperties": 1}), &json!({"a": 1, "b": 2}), "maxProperties", "[REDACTED] has more than 1 property"; "max properties singular")]
    #[test_case(&json!({"maxProperties": 0}), &json!({"a": 1}), "maxProperties", "[REDACTED] has more than 0 properties"; "max properties plural")]
    #[test_case(&json!({"minProperties": 1}), &json!({}), "minProperties", "[REDACTED] has less than 1 property"; "min properties singular")]
    #[test_case(&json!({"minProperties": 2}), &json!({"a": 1}), "minProperties", "[REDACTED] has less than 2 properties"; "min properties plural")]
    #[test_case(&json!({"not": {"type": "integer"}}), &json!(1), "not", "{\"type\":\"integer\"} is not allowed for [REDACTED]"; "not")]
    #[test_case(&json!({"propertyNames": {"maxLength": 1}}), &json!({"ab": 1}), "propertyNames", "[REDACTED] is longer than 1 character"; "property names")]
    #[test_case(&json!({"propertyNames": {"anyOf": [{"maxLength": 1}, {"pattern": "^x"}]}}), &json!({"ab": 1}), "propertyNames", "[REDACTED] is not valid under any of the schemas listed in the 'anyOf' keyword"; "property names any of")]
    #[test_case(&json!({"required": ["a"]}), &json!({}), "required", "\"a\" is a required property"; "required")]
    #[test_case(&json!({"multipleOf": 2}), &json!(3), "multipleOf", "[REDACTED] is not a multiple of 2"; "multiple of")]
    #[test_case(&json!({"properties": {"a": {}}, "unevaluatedProperties": false}), &json!({"a": 1, "b": 2}), "unevaluatedProperties", "Unevaluated properties are not allowed ('b' was unexpected)"; "unevaluated properties")]
    #[test_case(&json!({"type": ["string", "null"]}), &json!(1), "type", "[REDACTED] is not of types \"null\", \"string\""; "multiple types")]
    #[test_case(&json!({"$schema": "http://json-schema.org/draft-04/schema#", "type": ["string", "null"]}), &json!(1), "type", "[REDACTED] is not of types \"null\", \"string\""; "multiple types draft 4")]
    fn masked_validation_messages(schema: &Value, instance: &Value, keyword: &str, expected: &str) {
        let validator = crate::validator_for(schema).expect("Invalid schema");
        let error = validator.validate(instance).expect_err("Should fail");
        assert_eq!(
            (
                error.kind().keyword(),
                error.masked_with("[REDACTED]").to_string()
            ),
            (keyword, expected.to_string())
        );
    }

    #[test]
    fn masked_unresolvable_reference() {
        let error = crate::validator_for(&json!({"$ref": "#/missing"})).expect_err("Should fail");
        assert_eq!(
            (error.kind().keyword(), error.masked().to_string()),
            ("$ref", "Pointer '/missing' does not exist".to_string())
        );
    }

    #[test]
    fn masked_backtrack_limit_exceeded() {
        let validator = crate::options()
            .with_pattern_options(crate::PatternOptions::fancy_regex().backtrack_limit(1))
            .build(&json!({"pattern": "(?<=ab)c"}))
            .expect("Invalid schema");
        let instance = json!("abc");
        let error = validator.validate(&instance).expect_err("Should fail");
        assert_eq!(
            (error.kind().keyword(), error.masked().to_string()),
            (
                "pattern",
                "Error executing regex: Max limit for backtracking count exceeded".to_string()
            )
        );
    }

    #[test_case(
        json!("2023-13-45"), 
        ValidationErrorKind::Format {
            format: "date".to_string(),
        },
        "value is not a \"date\""
    )]
    #[test_case(
        json!("sensitive data"),
        ValidationErrorKind::MaxLength { limit: 5 },
        "value is longer than 5 characters"
    )]
    #[test_case(
        json!({"secret": "data", "key": "value"}),
        ValidationErrorKind::AdditionalProperties {
            unexpected: vec!["secret".to_string(), "key".to_string()] 
        },
        "Additional properties are not allowed ('secret', 'key' were unexpected)"
    )]
    #[test_case(
        json!(123),
        ValidationErrorKind::Minimum { limit: json!(456) },
        "value is less than the minimum of 456"
    )]
    #[test_case(
        json!("secret_key_123"),
        ValidationErrorKind::Pattern {
            pattern: "^[A-Z0-9]{32}$".to_string(),
        },
        "value does not match \"^[A-Z0-9]{32}$\""
    )]
    #[test_case(
        json!([1, 2, 2, 3]),
        ValidationErrorKind::UniqueItems,
        "value has non-unique elements"
    )]
    #[test_case(
        json!(123),
        ValidationErrorKind::Type { kind: TypeKind::Single(JsonType::String) },
        "value is not of type \"string\""
    )]
    fn test_masked_error_messages(instance: Value, kind: ValidationErrorKind, expected: &str) {
        let error = ValidationError::new(
            LazyInstance::Ready(Cow::Owned(instance)),
            kind,
            Location::new(),
            Location::new(),
            Location::new(),
        );
        assert_eq!(error.masked().to_string(), expected);
    }

    #[test_case(
        json!("sensitive data"),
        ValidationErrorKind::MaxLength { limit: 5 },
        "[REDACTED]",
        "[REDACTED] is longer than 5 characters"
    )]
    #[test_case(
        json!({"password": "secret123"}),
        ValidationErrorKind::Type {
            kind: TypeKind::Single(JsonType::String)
        },
        "***",
        "*** is not of type \"string\""
    )]
    fn test_custom_masked_error_messages(
        instance: Value,
        kind: ValidationErrorKind,
        placeholder: &str,
        expected: &str,
    ) {
        let error = ValidationError::new(
            LazyInstance::Ready(Cow::Owned(instance)),
            kind,
            Location::new(),
            Location::new(),
            Location::new(),
        );
        assert_eq!(error.masked_with(placeholder).to_string(), expected);
    }

    fn single_error_messages(
        draft: referencing::Draft,
        schema: &Value,
        instance: &Value,
    ) -> (String, String, String) {
        let validator = crate::options()
            .with_draft(draft)
            .build(schema)
            .expect("schema compiles");
        let mut errors = validator.iter_errors(instance);
        let error = errors.next().expect("validation error");
        assert!(errors.next().is_none());
        (
            error.to_string(),
            error.masked().to_string(),
            error.masked_with("***").to_string(),
        )
    }

    #[test_case(referencing::Draft::Draft4, &json!([1, 2]), "Additional items are not allowed (2 was unexpected)", "Additional items are not allowed (1 item)"; "draft4 one extra")]
    #[test_case(referencing::Draft::Draft4, &json!([1, 2, 3]), "Additional items are not allowed (2, 3 were unexpected)", "Additional items are not allowed (2 items)"; "draft4 two extra")]
    #[test_case(referencing::Draft::Draft6, &json!([1, 2]), "Additional items are not allowed (2 was unexpected)", "Additional items are not allowed (1 item)"; "draft6 one extra")]
    #[test_case(referencing::Draft::Draft6, &json!([1, 2, 3]), "Additional items are not allowed (2, 3 were unexpected)", "Additional items are not allowed (2 items)"; "draft6 two extra")]
    #[test_case(referencing::Draft::Draft7, &json!([1, 2]), "Additional items are not allowed (2 was unexpected)", "Additional items are not allowed (1 item)"; "draft7 one extra")]
    #[test_case(referencing::Draft::Draft7, &json!([1, 2, 3]), "Additional items are not allowed (2, 3 were unexpected)", "Additional items are not allowed (2 items)"; "draft7 two extra")]
    #[test_case(referencing::Draft::Draft7, &json!([1, "a", null, 4]), "Additional items are not allowed (\"a\", null, 4 were unexpected)", "Additional items are not allowed (3 items)"; "draft7 three extra")]
    #[test_case(referencing::Draft::Draft201909, &json!([1, 2]), "Additional items are not allowed (2 was unexpected)", "Additional items are not allowed (1 item)"; "draft2019 one extra")]
    #[test_case(referencing::Draft::Draft201909, &json!([1, 2, 3]), "Additional items are not allowed (2, 3 were unexpected)", "Additional items are not allowed (2 items)"; "draft2019 two extra")]
    fn masked_additional_items_counts_extra_items(
        draft: referencing::Draft,
        instance: &Value,
        expected: &str,
        expected_masked: &str,
    ) {
        let schema = json!({"items": [{}], "additionalItems": false});
        let (message, masked, masked_with) = single_error_messages(draft, &schema, instance);
        assert_eq!(message, expected);
        assert_eq!(masked, expected_masked);
        assert_eq!(masked_with, expected_masked);
    }

    #[test_case(&json!([1, 2]), "Unevaluated items are not allowed ('2' was unexpected)", "Unevaluated items are not allowed (1 item)"; "one extra")]
    #[test_case(&json!([1, 2, 3]), "Unevaluated items are not allowed ('2', '3' were unexpected)", "Unevaluated items are not allowed (2 items)"; "two extra")]
    fn masked_unevaluated_items_pluralises_count(
        instance: &Value,
        expected: &str,
        expected_masked: &str,
    ) {
        let schema = json!({"prefixItems": [{}], "unevaluatedItems": false});
        let (message, masked, masked_with) =
            single_error_messages(referencing::Draft::Draft202012, &schema, instance);
        assert_eq!(message, expected);
        assert_eq!(masked, expected_masked);
        assert_eq!(masked_with, expected_masked);
    }

    #[test]
    fn test_absolute_keyword_location_absent_for_schema_without_base_uri() {
        let schema = serde_json::json!({"type": "string"});
        let instance = serde_json::json!(42);
        let err = crate::validate(&schema, &instance).unwrap_err();
        assert!(err.absolute_keyword_location().is_none());
    }

    #[test]
    fn test_absolute_keyword_location_present_for_schema_with_base_uri() {
        let schema = serde_json::json!({
            "$id": "https://example.com/schema.json",
            "type": "string"
        });
        let instance = serde_json::json!(42);
        let validator = crate::options()
            .build(&schema)
            .expect("schema should compile");
        let err = validator.validate(&instance).unwrap_err();
        let absolute_location = err
            .absolute_keyword_location()
            .expect("should have absolute keyword location");
        assert_eq!(
            absolute_location.as_str(),
            "https://example.com/schema.json#/type"
        );
    }

    #[test]
    fn test_absolute_keyword_location_from_iter_errors() {
        let schema = serde_json::json!({
            "$id": "https://example.com/schema.json",
            "type": "string"
        });
        let instance = serde_json::json!(42);
        let validator = crate::options()
            .build(&schema)
            .expect("schema should compile");
        let errs: Vec<_> = validator.iter_errors(&instance).collect();
        assert_eq!(errs.len(), 1);
        let absolute_location = errs[0]
            .absolute_keyword_location()
            .expect("iter_errors should set absolute keyword location");
        assert_eq!(
            absolute_location.as_str(),
            "https://example.com/schema.json#/type"
        );
    }

    #[test_case(json!({"dependentRequired": {"foo": ["bar"]}}), "dependentRequired" ; "dependentRequired")]
    #[test_case(
        json!({"$schema": "http://json-schema.org/draft-07/schema#", "dependencies": {"foo": ["bar"]}}),
        "dependencies" ; "dependencies"
    )]
    fn test_absolute_keyword_location_of_dependent_names(mut schema: Value, keyword: &str) {
        schema["$id"] = json!("https://example.com/schema.json");
        let validator = crate::validator_for(&schema).expect("schema should compile");
        let instance = json!({"foo": 1});
        let expected = format!("https://example.com/schema.json#/{keyword}");
        let err = validator.validate(&instance).unwrap_err();
        assert_eq!(
            err.absolute_keyword_location().map(Uri::as_str),
            Some(expected.as_str())
        );
        let locations: Vec<_> = validator
            .iter_errors(&instance)
            .map(|err| {
                err.absolute_keyword_location()
                    .map(|uri| uri.as_str().to_string())
            })
            .collect();
        assert_eq!(locations, [Some(expected)]);
    }

    #[test]
    fn test_absolute_keyword_location_false_schema() {
        let schema = serde_json::json!(false);
        let instance = serde_json::json!(42);
        let validator = crate::options()
            .with_base_uri("https://example.com/schema.json")
            .build(&schema)
            .expect("schema should compile");
        let err = validator.validate(&instance).unwrap_err();
        let absolute_location = err
            .absolute_keyword_location()
            .expect("false schema should have absolute keyword location");
        assert_eq!(
            absolute_location.as_str(),
            "https://example.com/schema.json#"
        );
    }

    #[test]
    fn test_absolute_keyword_location_preserved_by_to_owned() {
        let schema = serde_json::json!({
            "$id": "https://example.com/schema.json",
            "type": "string"
        });
        let instance = serde_json::json!(42);
        let validator = crate::options()
            .build(&schema)
            .expect("schema should compile");
        let err = validator.validate(&instance).unwrap_err();
        let owned = err.to_owned();
        let absolute_location = owned
            .absolute_keyword_location()
            .expect("to_owned should preserve absolute keyword location");
        assert_eq!(
            absolute_location.as_str(),
            "https://example.com/schema.json#/type"
        );
    }

    #[test]
    fn test_absolute_keyword_location_external_ref() {
        let external = serde_json::json!({
            "$id": "https://example.com/string.json",
            "type": "string"
        });
        let schema = serde_json::json!({
            "$id": "https://example.com/root.json",
            "$ref": "https://example.com/string.json"
        });
        let instance = serde_json::json!(42);
        let registry = Registry::new()
            .add(
                "https://example.com/string.json",
                Resource::from_contents(external),
            )
            .expect("external schema should be accepted")
            .prepare()
            .expect("registry should build");
        let validator = crate::options()
            .with_registry(&registry)
            .build(&schema)
            .expect("schema should compile");
        let err = validator.validate(&instance).unwrap_err();
        let absolute_location = err
            .absolute_keyword_location()
            .expect("external ref error should have absolute keyword location");
        // Error originates in the external schema, not the root
        assert_eq!(
            absolute_location.as_str(),
            "https://example.com/string.json#/type"
        );
    }
}
