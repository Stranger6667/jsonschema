use referencing::Draft;

use crate::ValidationError;

/// Why two operands of a set operation cannot be combined.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum OperandMismatch {
    /// The operands were canonicalized under different drafts.
    Drafts {
        /// Draft of `a` in `a.intersect(&b)` or `a.union(&b)`.
        left: Draft,
        /// Draft of `b` in `a.intersect(&b)` or `a.union(&b)`.
        right: Draft,
    },
    /// One operand asserts `format`, the other annotates it.
    FormatAssertions,
    /// One operand ignores formats without a checker, the other does not.
    UnknownFormats,
    /// The operands name different custom formats.
    CustomFormats,
    /// The operands were canonicalized with different pattern engines.
    PatternEngine,
    /// The operands resolve one external resource to different schemas. A `$defs` key is private
    /// to its document and is renamed on a clash instead; a resource is named by its URI, so
    /// two documents disagreeing about one disagree about the resource itself.
    Definitions,
    /// Both operands read `#`, which names a different document on each side.
    DocumentRoots,
}

impl std::fmt::Display for OperandMismatch {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Drafts { left, right } => {
                write!(f, "operands canonicalized under {left:?} and {right:?}")
            }
            Self::FormatAssertions => f.write_str("operands disagree on whether `format` asserts"),
            Self::UnknownFormats => {
                f.write_str("operands disagree on whether to ignore unknown formats")
            }
            Self::CustomFormats => f.write_str("operands have different custom formats"),
            Self::PatternEngine => {
                f.write_str("operands canonicalized with different pattern engines")
            }
            Self::Definitions => {
                f.write_str("operands resolve one external resource to different schemas")
            }
            Self::DocumentRoots => f.write_str("operands read `#` in different documents"),
        }
    }
}

/// Why a schema document could not be canonicalized.
#[derive(Debug)]
#[non_exhaustive]
pub enum CanonicalizationError {
    /// Schema root is neither a boolean nor an object.
    InvalidSchemaType(String),
    /// No value lives at the JSON Pointer a subschema was selected by.
    PointerNotFound(String),
    /// The JSON Pointer a subschema was selected by leads outside the Schema Objects of an Open API
    /// document.
    OutsideSchemaObjects(String),
    /// A schema reference could not be resolved.
    ReferenceResolution(referencing::Error),
    /// Meta-schema validation failed.
    ValidationError(ValidationError<'static>),
    /// A `pattern` value or `patternProperties` key is not a valid regular expression.
    InvalidPattern {
        /// The offending pattern.
        pattern: String,
    },
    /// Operands of a set operation cannot be combined.
    IncompatibleOperands(OperandMismatch),
    /// A set operation reached an operand the canonical form does not support, kept verbatim as
    /// [`CanonicalKind::Raw`](crate::canonical::CanonicalKind).
    UnsupportedOperand,
    /// The canonical form does not model a set operation's result.
    UnsupportedResult,
}

impl std::fmt::Display for CanonicalizationError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::InvalidSchemaType(value) => {
                write!(f, "schema must be a boolean or object, got: {value}")
            }
            Self::PointerNotFound(pointer) => {
                write!(f, "no value at pointer: {pointer}")
            }
            Self::OutsideSchemaObjects(pointer) => {
                write!(f, "no Schema Object at pointer: {pointer}")
            }
            Self::ReferenceResolution(error) => error.fmt(f),
            Self::ValidationError(error) => write!(f, "schema validation failed: {error}"),
            Self::InvalidPattern { pattern } => {
                write!(f, "invalid regular expression: {pattern:?}")
            }
            Self::IncompatibleOperands(mismatch) => mismatch.fmt(f),
            Self::UnsupportedOperand => f.write_str("operand is not supported in canonical form"),
            Self::UnsupportedResult => f.write_str("result is not supported in canonical form"),
        }
    }
}

impl std::error::Error for CanonicalizationError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::ReferenceResolution(error) => Some(error),
            Self::ValidationError(error) => Some(error),
            Self::InvalidSchemaType(_)
            | Self::PointerNotFound(_)
            | Self::OutsideSchemaObjects(_)
            | Self::InvalidPattern { .. }
            | Self::IncompatibleOperands(_)
            | Self::UnsupportedOperand
            | Self::UnsupportedResult => None,
        }
    }
}

impl From<ValidationError<'static>> for CanonicalizationError {
    fn from(error: ValidationError<'static>) -> Self {
        Self::ValidationError(error)
    }
}

impl From<referencing::Error> for CanonicalizationError {
    fn from(error: referencing::Error) -> Self {
        Self::ReferenceResolution(error)
    }
}
