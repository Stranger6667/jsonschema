//! Compile-time meta-schema validators for the bundled drafts, dispatched from
//! `meta::validator_for_draft` under the `macros` feature. Meta-schema `evaluate` runs on the
//! runtime validators, so these generate none.

use crate::{Draft, ErrorIterator, ValidationError};
use serde_json::Value;

pub(crate) type ValidateFn = for<'i> fn(&'i Value) -> Result<(), ValidationError<'i>>;
pub(crate) type IterErrorsFn = for<'i> fn(&'i Value) -> ErrorIterator<'i>;

#[jsonschema_macros::validator(path = "metaschemas/draft4.json", draft = Draft4, methods = { evaluate = false })]
struct MetaDraft4;

#[jsonschema_macros::validator(path = "metaschemas/draft6.json", draft = Draft6, methods = { evaluate = false })]
struct MetaDraft6;

#[jsonschema_macros::validator(path = "metaschemas/draft7.json", draft = Draft7, methods = { evaluate = false })]
struct MetaDraft7;

// Draft 4, 6 and 7 assert `format` by default, and their meta-schemas name formats. These leave
// them unchecked, for a build that does not validate formats.
#[jsonschema_macros::validator(path = "metaschemas/draft4.json", draft = Draft4, validate_formats = false, methods = { evaluate = false })]
struct MetaDraft4WithoutFormats;

#[jsonschema_macros::validator(path = "metaschemas/draft6.json", draft = Draft6, validate_formats = false, methods = { evaluate = false })]
struct MetaDraft6WithoutFormats;

#[jsonschema_macros::validator(path = "metaschemas/draft7.json", draft = Draft7, validate_formats = false, methods = { evaluate = false })]
struct MetaDraft7WithoutFormats;

#[jsonschema_macros::validator(
    path = "metaschemas/draft2019-09/schema.json",
    draft = Draft201909,
    resources = {
        "https://json-schema.org/draft/2019-09/meta/core" => { path = "metaschemas/draft2019-09/meta/core.json" },
        "https://json-schema.org/draft/2019-09/meta/applicator" => { path = "metaschemas/draft2019-09/meta/applicator.json" },
        "https://json-schema.org/draft/2019-09/meta/validation" => { path = "metaschemas/draft2019-09/meta/validation.json" },
        "https://json-schema.org/draft/2019-09/meta/meta-data" => { path = "metaschemas/draft2019-09/meta/meta-data.json" },
        "https://json-schema.org/draft/2019-09/meta/format" => { path = "metaschemas/draft2019-09/meta/format.json" },
        "https://json-schema.org/draft/2019-09/meta/content" => { path = "metaschemas/draft2019-09/meta/content.json" },
    },
    methods = { evaluate = false }
)]
struct MetaDraft201909;

#[jsonschema_macros::validator(
    path = "metaschemas/draft2020-12/schema.json",
    draft = Draft202012,
    resources = {
        "https://json-schema.org/draft/2020-12/meta/core" => { path = "metaschemas/draft2020-12/meta/core.json" },
        "https://json-schema.org/draft/2020-12/meta/applicator" => { path = "metaschemas/draft2020-12/meta/applicator.json" },
        "https://json-schema.org/draft/2020-12/meta/unevaluated" => { path = "metaschemas/draft2020-12/meta/unevaluated.json" },
        "https://json-schema.org/draft/2020-12/meta/validation" => { path = "metaschemas/draft2020-12/meta/validation.json" },
        "https://json-schema.org/draft/2020-12/meta/meta-data" => { path = "metaschemas/draft2020-12/meta/meta-data.json" },
        "https://json-schema.org/draft/2020-12/meta/format-annotation" => { path = "metaschemas/draft2020-12/meta/format-annotation.json" },
        "https://json-schema.org/draft/2020-12/meta/content" => { path = "metaschemas/draft2020-12/meta/content.json" },
    },
    methods = { evaluate = false }
)]
struct MetaDraft202012;

// The bundled meta-schemas with their vocabularies merged into one object: they accept the same
// schemas and check them faster, so they answer `is_valid` while errors point into the official ones.
#[jsonschema_macros::validator(path = "metaschemas/draft2019-09/merged.json", draft = Draft201909, methods = { validate = false, iter_errors = false, evaluate = false })]
struct MergedMetaDraft201909;

#[jsonschema_macros::validator(path = "metaschemas/draft2020-12/merged.json", draft = Draft202012, methods = { validate = false, iter_errors = false, evaluate = false })]
struct MergedMetaDraft202012;

// `Draft::Unknown` and future drafts fall through to Draft 2020-12, matching `validator_for_draft`.
pub(crate) fn is_valid_fn(draft: Draft) -> fn(&Value) -> bool {
    match draft {
        Draft::Draft4 => MetaDraft4::is_valid,
        Draft::Draft6 => MetaDraft6::is_valid,
        Draft::Draft7 => MetaDraft7::is_valid,
        Draft::Draft201909 => MergedMetaDraft201909::is_valid,
        _ => MergedMetaDraft202012::is_valid,
    }
}

pub(crate) fn validate_fn(draft: Draft) -> ValidateFn {
    match draft {
        Draft::Draft4 => MetaDraft4::validate,
        Draft::Draft6 => MetaDraft6::validate,
        Draft::Draft7 => MetaDraft7::validate,
        Draft::Draft201909 => MetaDraft201909::validate,
        _ => MetaDraft202012::validate,
    }
}

pub(crate) fn iter_errors_fn(draft: Draft) -> IterErrorsFn {
    match draft {
        Draft::Draft4 => MetaDraft4::iter_errors,
        Draft::Draft6 => MetaDraft6::iter_errors,
        Draft::Draft7 => MetaDraft7::iter_errors,
        Draft::Draft201909 => MetaDraft201909::iter_errors,
        _ => MetaDraft202012::iter_errors,
    }
}

pub(crate) fn is_valid_fn_without_formats(draft: Draft) -> fn(&Value) -> bool {
    match draft {
        Draft::Draft4 => MetaDraft4WithoutFormats::is_valid,
        Draft::Draft6 => MetaDraft6WithoutFormats::is_valid,
        Draft::Draft7 => MetaDraft7WithoutFormats::is_valid,
        _ => is_valid_fn(draft),
    }
}

pub(crate) fn validate_fn_without_formats(draft: Draft) -> ValidateFn {
    match draft {
        Draft::Draft4 => MetaDraft4WithoutFormats::validate,
        Draft::Draft6 => MetaDraft6WithoutFormats::validate,
        Draft::Draft7 => MetaDraft7WithoutFormats::validate,
        _ => validate_fn(draft),
    }
}

pub(crate) fn iter_errors_fn_without_formats(draft: Draft) -> IterErrorsFn {
    match draft {
        Draft::Draft4 => MetaDraft4WithoutFormats::iter_errors,
        Draft::Draft6 => MetaDraft6WithoutFormats::iter_errors,
        Draft::Draft7 => MetaDraft7WithoutFormats::iter_errors,
        _ => iter_errors_fn(draft),
    }
}

#[cfg(feature = "pyo3")]
pub(crate) mod pyo3 {
    use crate::{Draft, ValidationError};
    use ::pyo3::{types::PyAny, Bound, PyResult};

    pub type IsValidFn = fn(&Bound<'_, PyAny>) -> PyResult<bool>;
    pub type ValidateFn =
        for<'i> fn(&'i Bound<'i, PyAny>) -> PyResult<Result<(), ValidationError<'i>>>;

    #[jsonschema_macros::validator(path = "metaschemas/draft4.json", draft = Draft4, backend = Pyo3, methods = { evaluate = false })]
    struct MetaDraft4;

    #[jsonschema_macros::validator(path = "metaschemas/draft6.json", draft = Draft6, backend = Pyo3, methods = { evaluate = false })]
    struct MetaDraft6;

    #[jsonschema_macros::validator(path = "metaschemas/draft7.json", draft = Draft7, backend = Pyo3, methods = { evaluate = false })]
    struct MetaDraft7;

    #[jsonschema_macros::validator(
        path = "metaschemas/draft2019-09/schema.json",
        draft = Draft201909,
        backend = Pyo3,
        resources = {
            "https://json-schema.org/draft/2019-09/meta/core" => { path = "metaschemas/draft2019-09/meta/core.json" },
            "https://json-schema.org/draft/2019-09/meta/applicator" => { path = "metaschemas/draft2019-09/meta/applicator.json" },
            "https://json-schema.org/draft/2019-09/meta/validation" => { path = "metaschemas/draft2019-09/meta/validation.json" },
            "https://json-schema.org/draft/2019-09/meta/meta-data" => { path = "metaschemas/draft2019-09/meta/meta-data.json" },
            "https://json-schema.org/draft/2019-09/meta/format" => { path = "metaschemas/draft2019-09/meta/format.json" },
            "https://json-schema.org/draft/2019-09/meta/content" => { path = "metaschemas/draft2019-09/meta/content.json" },
        },
        methods = { evaluate = false }
    )]
    struct MetaDraft201909;

    #[jsonschema_macros::validator(
        path = "metaschemas/draft2020-12/schema.json",
        draft = Draft202012,
        backend = Pyo3,
        resources = {
            "https://json-schema.org/draft/2020-12/meta/core" => { path = "metaschemas/draft2020-12/meta/core.json" },
            "https://json-schema.org/draft/2020-12/meta/applicator" => { path = "metaschemas/draft2020-12/meta/applicator.json" },
            "https://json-schema.org/draft/2020-12/meta/unevaluated" => { path = "metaschemas/draft2020-12/meta/unevaluated.json" },
            "https://json-schema.org/draft/2020-12/meta/validation" => { path = "metaschemas/draft2020-12/meta/validation.json" },
            "https://json-schema.org/draft/2020-12/meta/meta-data" => { path = "metaschemas/draft2020-12/meta/meta-data.json" },
            "https://json-schema.org/draft/2020-12/meta/format-annotation" => { path = "metaschemas/draft2020-12/meta/format-annotation.json" },
            "https://json-schema.org/draft/2020-12/meta/content" => { path = "metaschemas/draft2020-12/meta/content.json" },
        },
        methods = { evaluate = false }
    )]
    struct MetaDraft202012;

    // The bundled meta-schemas with their vocabularies merged into one object: they accept the same
    // schemas and check them faster, so they answer `is_valid` while errors point into the official ones.
    #[jsonschema_macros::validator(path = "metaschemas/draft2019-09/merged.json", draft = Draft201909, backend = Pyo3, methods = { validate = false, iter_errors = false, evaluate = false })]
    struct MergedMetaDraft201909;

    #[jsonschema_macros::validator(path = "metaschemas/draft2020-12/merged.json", draft = Draft202012, backend = Pyo3, methods = { validate = false, iter_errors = false, evaluate = false })]
    struct MergedMetaDraft202012;

    /// An `is_valid` check against the meta-schema of `draft`, reading the schema as a Python
    /// object.
    ///
    /// `Draft::Unknown` and future drafts fall through to Draft 2020-12, matching the
    /// serde-backed dispatch above.
    #[must_use]
    pub fn is_valid_fn(draft: Draft) -> IsValidFn {
        match draft {
            Draft::Draft4 => MetaDraft4::is_valid,
            Draft::Draft6 => MetaDraft6::is_valid,
            Draft::Draft7 => MetaDraft7::is_valid,
            Draft::Draft201909 => MergedMetaDraft201909::is_valid,
            _ => MergedMetaDraft202012::is_valid,
        }
    }

    /// The first meta-schema error, reading the schema as a Python object.
    #[must_use]
    pub fn validate_fn(draft: Draft) -> ValidateFn {
        match draft {
            Draft::Draft4 => MetaDraft4::validate,
            Draft::Draft6 => MetaDraft6::validate,
            Draft::Draft7 => MetaDraft7::validate,
            Draft::Draft201909 => MetaDraft201909::validate,
            _ => MetaDraft202012::validate,
        }
    }
}

#[cfg(feature = "magnus")]
pub(crate) mod magnus {
    use crate::{Draft, ValidationError};
    use ::magnus::{Error, Value};

    pub type IsValidFn = fn(&Value) -> Result<bool, Error>;
    pub type ValidateFn = for<'i> fn(&'i Value) -> Result<Result<(), ValidationError<'i>>, Error>;

    #[jsonschema_macros::validator(path = "metaschemas/draft4.json", draft = Draft4, backend = Magnus, methods = { evaluate = false })]
    struct MetaDraft4;

    #[jsonschema_macros::validator(path = "metaschemas/draft6.json", draft = Draft6, backend = Magnus, methods = { evaluate = false })]
    struct MetaDraft6;

    #[jsonschema_macros::validator(path = "metaschemas/draft7.json", draft = Draft7, backend = Magnus, methods = { evaluate = false })]
    struct MetaDraft7;

    #[jsonschema_macros::validator(
        path = "metaschemas/draft2019-09/schema.json",
        draft = Draft201909,
        backend = Magnus,
        resources = {
            "https://json-schema.org/draft/2019-09/meta/core" => { path = "metaschemas/draft2019-09/meta/core.json" },
            "https://json-schema.org/draft/2019-09/meta/applicator" => { path = "metaschemas/draft2019-09/meta/applicator.json" },
            "https://json-schema.org/draft/2019-09/meta/validation" => { path = "metaschemas/draft2019-09/meta/validation.json" },
            "https://json-schema.org/draft/2019-09/meta/meta-data" => { path = "metaschemas/draft2019-09/meta/meta-data.json" },
            "https://json-schema.org/draft/2019-09/meta/format" => { path = "metaschemas/draft2019-09/meta/format.json" },
            "https://json-schema.org/draft/2019-09/meta/content" => { path = "metaschemas/draft2019-09/meta/content.json" },
        },
        methods = { evaluate = false }
    )]
    struct MetaDraft201909;

    #[jsonschema_macros::validator(
        path = "metaschemas/draft2020-12/schema.json",
        draft = Draft202012,
        backend = Magnus,
        resources = {
            "https://json-schema.org/draft/2020-12/meta/core" => { path = "metaschemas/draft2020-12/meta/core.json" },
            "https://json-schema.org/draft/2020-12/meta/applicator" => { path = "metaschemas/draft2020-12/meta/applicator.json" },
            "https://json-schema.org/draft/2020-12/meta/unevaluated" => { path = "metaschemas/draft2020-12/meta/unevaluated.json" },
            "https://json-schema.org/draft/2020-12/meta/validation" => { path = "metaschemas/draft2020-12/meta/validation.json" },
            "https://json-schema.org/draft/2020-12/meta/meta-data" => { path = "metaschemas/draft2020-12/meta/meta-data.json" },
            "https://json-schema.org/draft/2020-12/meta/format-annotation" => { path = "metaschemas/draft2020-12/meta/format-annotation.json" },
            "https://json-schema.org/draft/2020-12/meta/content" => { path = "metaschemas/draft2020-12/meta/content.json" },
        },
        methods = { evaluate = false }
    )]
    struct MetaDraft202012;

    // The bundled meta-schemas with their vocabularies merged into one object: they accept the same
    // schemas and check them faster, so they answer `is_valid` while errors point into the official ones.
    #[jsonschema_macros::validator(path = "metaschemas/draft2019-09/merged.json", draft = Draft201909, backend = Magnus, methods = { validate = false, iter_errors = false, evaluate = false })]
    struct MergedMetaDraft201909;

    #[jsonschema_macros::validator(path = "metaschemas/draft2020-12/merged.json", draft = Draft202012, backend = Magnus, methods = { validate = false, iter_errors = false, evaluate = false })]
    struct MergedMetaDraft202012;

    /// An `is_valid` check against the meta-schema of `draft`, reading the schema as a Ruby object.
    ///
    /// `Draft::Unknown` and future drafts fall through to Draft 2020-12, matching the
    /// serde-backed dispatch above.
    #[must_use]
    pub fn is_valid_fn(draft: Draft) -> IsValidFn {
        match draft {
            Draft::Draft4 => MetaDraft4::is_valid,
            Draft::Draft6 => MetaDraft6::is_valid,
            Draft::Draft7 => MetaDraft7::is_valid,
            Draft::Draft201909 => MergedMetaDraft201909::is_valid,
            _ => MergedMetaDraft202012::is_valid,
        }
    }

    /// The first meta-schema error, reading the schema as a Ruby object.
    #[must_use]
    pub fn validate_fn(draft: Draft) -> ValidateFn {
        match draft {
            Draft::Draft4 => MetaDraft4::validate,
            Draft::Draft6 => MetaDraft6::validate,
            Draft::Draft7 => MetaDraft7::validate,
            Draft::Draft201909 => MetaDraft201909::validate,
            _ => MetaDraft202012::validate,
        }
    }
}
