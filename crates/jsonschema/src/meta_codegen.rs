//! Compile-time meta-schema validators for the bundled drafts, dispatched from
//! `meta::validator_for_draft` under the `macros` feature. Meta-schema `evaluate` runs on the
//! runtime validators, so these generate none.

use crate::{Draft, ErrorIterator, ValidationError};
use serde_json::Value;

pub(crate) type ValidateFn = for<'i> fn(&'i Value) -> Result<(), ValidationError<'i>>;
pub(crate) type IterErrorsFn = for<'i> fn(&'i Value) -> ErrorIterator<'i>;

#[jsonschema_macros::validator(path = "metaschemas/draft4.json", draft = Draft4, methods = { is_valid = false, evaluate = false })]
struct MetaDraft4;

#[jsonschema_macros::validator(path = "metaschemas/draft6.json", draft = Draft6, methods = { is_valid = false, evaluate = false })]
struct MetaDraft6;

#[jsonschema_macros::validator(path = "metaschemas/draft7.json", draft = Draft7, methods = { is_valid = false, evaluate = false })]
struct MetaDraft7;

// Draft 4, 6 and 7 assert `format` by default, and their meta-schemas name formats. These leave
// them unchecked, for a build that does not validate formats.
#[jsonschema_macros::validator(path = "metaschemas/draft4.json", draft = Draft4, validate_formats = false, methods = { is_valid = false, evaluate = false })]
struct MetaDraft4WithoutFormats;

#[jsonschema_macros::validator(path = "metaschemas/draft6.json", draft = Draft6, validate_formats = false, methods = { is_valid = false, evaluate = false })]
struct MetaDraft6WithoutFormats;

#[jsonschema_macros::validator(path = "metaschemas/draft7.json", draft = Draft7, validate_formats = false, methods = { is_valid = false, evaluate = false })]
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
    methods = { is_valid = false, evaluate = false }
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
    methods = { is_valid = false, evaluate = false }
)]
struct MetaDraft202012;

// Accept what the official meta-schemas accept if no subschema names another draft in `$schema`,
// which spares a search for such subschemas. They only decide `is_valid`: errors point into the
// official meta-schemas.
#[jsonschema_macros::validator(path = "metaschemas/single-draft/draft4.json", draft = Draft4, methods = { validate = false, iter_errors = false, evaluate = false })]
struct SingleDraft4;

#[jsonschema_macros::validator(path = "metaschemas/single-draft/draft6.json", draft = Draft6, methods = { validate = false, iter_errors = false, evaluate = false })]
struct SingleDraft6;

#[jsonschema_macros::validator(path = "metaschemas/single-draft/draft7.json", draft = Draft7, methods = { validate = false, iter_errors = false, evaluate = false })]
struct SingleDraft7;

#[jsonschema_macros::validator(path = "metaschemas/single-draft/draft4.json", draft = Draft4, validate_formats = false, methods = { validate = false, iter_errors = false, evaluate = false })]
struct SingleDraft4WithoutFormats;

#[jsonschema_macros::validator(path = "metaschemas/single-draft/draft6.json", draft = Draft6, validate_formats = false, methods = { validate = false, iter_errors = false, evaluate = false })]
struct SingleDraft6WithoutFormats;

#[jsonschema_macros::validator(path = "metaschemas/single-draft/draft7.json", draft = Draft7, validate_formats = false, methods = { validate = false, iter_errors = false, evaluate = false })]
struct SingleDraft7WithoutFormats;

#[jsonschema_macros::validator(path = "metaschemas/single-draft/draft2019-09.json", draft = Draft201909, methods = { validate = false, iter_errors = false, evaluate = false })]
struct SingleDraft201909;

#[jsonschema_macros::validator(path = "metaschemas/single-draft/draft2020-12.json", draft = Draft202012, methods = { validate = false, iter_errors = false, evaluate = false })]
struct SingleDraft202012;

// `Draft::Unknown` and future drafts fall through to Draft 2020-12, matching `validator_for_draft`.
pub(crate) fn single_draft_fn(draft: Draft) -> fn(&Value) -> bool {
    match draft {
        Draft::Draft4 => SingleDraft4::is_valid,
        Draft::Draft6 => SingleDraft6::is_valid,
        Draft::Draft7 => SingleDraft7::is_valid,
        Draft::Draft201909 => SingleDraft201909::is_valid,
        _ => SingleDraft202012::is_valid,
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

pub(crate) fn single_draft_fn_without_formats(draft: Draft) -> fn(&Value) -> bool {
    match draft {
        Draft::Draft4 => SingleDraft4WithoutFormats::is_valid,
        Draft::Draft6 => SingleDraft6WithoutFormats::is_valid,
        _ => SingleDraft7WithoutFormats::is_valid,
    }
}

pub(crate) fn validate_fn_without_formats(draft: Draft) -> ValidateFn {
    match draft {
        Draft::Draft4 => MetaDraft4WithoutFormats::validate,
        Draft::Draft6 => MetaDraft6WithoutFormats::validate,
        _ => MetaDraft7WithoutFormats::validate,
    }
}

pub(crate) fn iter_errors_fn_without_formats(draft: Draft) -> IterErrorsFn {
    match draft {
        Draft::Draft4 => MetaDraft4WithoutFormats::iter_errors,
        Draft::Draft6 => MetaDraft6WithoutFormats::iter_errors,
        _ => MetaDraft7WithoutFormats::iter_errors,
    }
}

#[cfg(feature = "pyo3")]
pub(crate) mod pyo3 {
    use crate::{
        json::{inspect, Node, Pyo3},
        meta::{nested_drafts, validator_for_draft},
        Draft, ValidationError,
    };
    use ::pyo3::{types::PyAny, Bound, PyResult};

    pub type IsValidFn = fn(&Bound<'_, PyAny>) -> PyResult<bool>;
    pub type ValidateFn =
        for<'i> fn(&'i Bound<'i, PyAny>) -> PyResult<Result<(), ValidationError<'i>>>;

    #[jsonschema_macros::validator(path = "metaschemas/draft4.json", draft = Draft4, backend = Pyo3, methods = { is_valid = false, evaluate = false })]
    struct MetaDraft4;

    #[jsonschema_macros::validator(path = "metaschemas/draft6.json", draft = Draft6, backend = Pyo3, methods = { is_valid = false, evaluate = false })]
    struct MetaDraft6;

    #[jsonschema_macros::validator(path = "metaschemas/draft7.json", draft = Draft7, backend = Pyo3, methods = { is_valid = false, evaluate = false })]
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
        methods = { is_valid = false, evaluate = false }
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
        methods = { is_valid = false, evaluate = false }
    )]
    struct MetaDraft202012;

    // Accept what the official meta-schemas accept if no subschema names another draft in `$schema`,
    // which spares a search for such subschemas. They only decide `is_valid`: errors point into the
    // official meta-schemas.
    #[jsonschema_macros::validator(path = "metaschemas/single-draft/draft4.json", draft = Draft4, backend = Pyo3, methods = { validate = false, iter_errors = false, evaluate = false })]
    struct SingleDraft4;

    #[jsonschema_macros::validator(path = "metaschemas/single-draft/draft6.json", draft = Draft6, backend = Pyo3, methods = { validate = false, iter_errors = false, evaluate = false })]
    struct SingleDraft6;

    #[jsonschema_macros::validator(path = "metaschemas/single-draft/draft7.json", draft = Draft7, backend = Pyo3, methods = { validate = false, iter_errors = false, evaluate = false })]
    struct SingleDraft7;

    #[jsonschema_macros::validator(path = "metaschemas/single-draft/draft2019-09.json", draft = Draft201909, backend = Pyo3, methods = { validate = false, iter_errors = false, evaluate = false })]
    struct SingleDraft201909;

    #[jsonschema_macros::validator(path = "metaschemas/single-draft/draft2020-12.json", draft = Draft202012, backend = Pyo3, methods = { validate = false, iter_errors = false, evaluate = false })]
    struct SingleDraft202012;

    /// An `is_valid` check against the meta-schema of `draft`, reading the schema as a Python
    /// object.
    ///
    /// `Draft::Unknown` and future drafts fall through to Draft 2020-12, matching the
    /// serde-backed dispatch above.
    #[must_use]
    pub fn is_valid_fn(draft: Draft) -> IsValidFn {
        match draft {
            Draft::Draft4 => |schema| DRAFT4.is_valid(schema),
            Draft::Draft6 => |schema| DRAFT6.is_valid(schema),
            Draft::Draft7 => |schema| DRAFT7.is_valid(schema),
            Draft::Draft201909 => |schema| DRAFT201909.is_valid(schema),
            _ => |schema| DRAFT202012.is_valid(schema),
        }
    }

    /// The first meta-schema error, reading the schema as a Python object.
    #[must_use]
    pub fn validate_fn(draft: Draft) -> ValidateFn {
        match draft {
            Draft::Draft4 => |schema| DRAFT4.validate(schema),
            Draft::Draft6 => |schema| DRAFT6.validate(schema),
            Draft::Draft7 => |schema| DRAFT7.validate(schema),
            Draft::Draft201909 => |schema| DRAFT201909.validate(schema),
            _ => |schema| DRAFT202012.validate(schema),
        }
    }

    struct Checks {
        draft: Draft,
        single_draft: IsValidFn,
        validate: ValidateFn,
    }

    const DRAFT4: Checks = Checks {
        draft: Draft::Draft4,
        single_draft: SingleDraft4::is_valid,
        validate: MetaDraft4::validate,
    };
    const DRAFT6: Checks = Checks {
        draft: Draft::Draft6,
        single_draft: SingleDraft6::is_valid,
        validate: MetaDraft6::validate,
    };
    const DRAFT7: Checks = Checks {
        draft: Draft::Draft7,
        single_draft: SingleDraft7::is_valid,
        validate: MetaDraft7::validate,
    };
    const DRAFT201909: Checks = Checks {
        draft: Draft::Draft201909,
        single_draft: SingleDraft201909::is_valid,
        validate: MetaDraft201909::validate,
    };
    const DRAFT202012: Checks = Checks {
        draft: Draft::Draft202012,
        single_draft: SingleDraft202012::is_valid,
        validate: MetaDraft202012::validate,
    };

    impl Checks {
        fn is_valid(&self, schema: &Bound<'_, PyAny>) -> PyResult<bool> {
            Ok((self.single_draft)(schema)? || self.check_each_draft(schema)?.is_ok())
        }

        fn validate<'i>(
            &self,
            schema: &'i Bound<'i, PyAny>,
        ) -> PyResult<Result<(), ValidationError<'i>>> {
            if (self.single_draft)(schema)? {
                return Ok(Ok(()));
            }
            self.check_each_draft(schema)
        }

        // Only a schema that holds another draft is converted.
        fn check_each_draft<'i>(
            &self,
            schema: &'i Bound<'i, PyAny>,
        ) -> PyResult<Result<(), ValidationError<'i>>> {
            let converted = inspect(schema.as_borrowed(), false, || {
                let node = schema.as_borrowed();
                nested_drafts::present::<Pyo3>(&node, self.draft).then(|| node.to_value())
            })?;
            match converted {
                None => (self.validate)(schema),
                Some(schema) => Ok(validator_for_draft(self.draft)
                    .validate(&schema)
                    .map_err(ValidationError::to_owned)),
            }
        }
    }
}

#[cfg(feature = "magnus")]
pub(crate) mod magnus {
    use crate::{
        json::{
            magnus_invalidate_members_cache, magnus_take_pending_error, Magnus,
            MagnusPendingErrorScope, Node, RbNode,
        },
        meta::{nested_drafts, validator_for_draft},
        Draft, ValidationError,
    };
    use ::magnus::{rb_sys::AsRawValue, Error, Value};

    pub type IsValidFn = fn(&Value) -> Result<bool, Error>;
    pub type ValidateFn = for<'i> fn(&'i Value) -> Result<Result<(), ValidationError<'i>>, Error>;

    #[jsonschema_macros::validator(path = "metaschemas/draft4.json", draft = Draft4, backend = Magnus, methods = { is_valid = false, evaluate = false })]
    struct MetaDraft4;

    #[jsonschema_macros::validator(path = "metaschemas/draft6.json", draft = Draft6, backend = Magnus, methods = { is_valid = false, evaluate = false })]
    struct MetaDraft6;

    #[jsonschema_macros::validator(path = "metaschemas/draft7.json", draft = Draft7, backend = Magnus, methods = { is_valid = false, evaluate = false })]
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
        methods = { is_valid = false, evaluate = false }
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
        methods = { is_valid = false, evaluate = false }
    )]
    struct MetaDraft202012;

    // Accept what the official meta-schemas accept if no subschema names another draft in `$schema`,
    // which spares a search for such subschemas. They only decide `is_valid`: errors point into the
    // official meta-schemas.
    #[jsonschema_macros::validator(path = "metaschemas/single-draft/draft4.json", draft = Draft4, backend = Magnus, methods = { validate = false, iter_errors = false, evaluate = false })]
    struct SingleDraft4;

    #[jsonschema_macros::validator(path = "metaschemas/single-draft/draft6.json", draft = Draft6, backend = Magnus, methods = { validate = false, iter_errors = false, evaluate = false })]
    struct SingleDraft6;

    #[jsonschema_macros::validator(path = "metaschemas/single-draft/draft7.json", draft = Draft7, backend = Magnus, methods = { validate = false, iter_errors = false, evaluate = false })]
    struct SingleDraft7;

    #[jsonschema_macros::validator(path = "metaschemas/single-draft/draft2019-09.json", draft = Draft201909, backend = Magnus, methods = { validate = false, iter_errors = false, evaluate = false })]
    struct SingleDraft201909;

    #[jsonschema_macros::validator(path = "metaschemas/single-draft/draft2020-12.json", draft = Draft202012, backend = Magnus, methods = { validate = false, iter_errors = false, evaluate = false })]
    struct SingleDraft202012;

    /// An `is_valid` check against the meta-schema of `draft`, reading the schema as a Ruby object.
    ///
    /// `Draft::Unknown` and future drafts fall through to Draft 2020-12, matching the
    /// serde-backed dispatch above.
    #[must_use]
    pub fn is_valid_fn(draft: Draft) -> IsValidFn {
        match draft {
            Draft::Draft4 => |schema| DRAFT4.is_valid(*schema),
            Draft::Draft6 => |schema| DRAFT6.is_valid(*schema),
            Draft::Draft7 => |schema| DRAFT7.is_valid(*schema),
            Draft::Draft201909 => |schema| DRAFT201909.is_valid(*schema),
            _ => |schema| DRAFT202012.is_valid(*schema),
        }
    }

    /// The first meta-schema error, reading the schema as a Ruby object.
    #[must_use]
    pub fn validate_fn(draft: Draft) -> ValidateFn {
        match draft {
            Draft::Draft4 => |schema| DRAFT4.validate(schema),
            Draft::Draft6 => |schema| DRAFT6.validate(schema),
            Draft::Draft7 => |schema| DRAFT7.validate(schema),
            Draft::Draft201909 => |schema| DRAFT201909.validate(schema),
            _ => |schema| DRAFT202012.validate(schema),
        }
    }

    struct Checks {
        draft: Draft,
        single_draft: IsValidFn,
        validate: ValidateFn,
    }

    const DRAFT4: Checks = Checks {
        draft: Draft::Draft4,
        single_draft: SingleDraft4::is_valid,
        validate: MetaDraft4::validate,
    };
    const DRAFT6: Checks = Checks {
        draft: Draft::Draft6,
        single_draft: SingleDraft6::is_valid,
        validate: MetaDraft6::validate,
    };
    const DRAFT7: Checks = Checks {
        draft: Draft::Draft7,
        single_draft: SingleDraft7::is_valid,
        validate: MetaDraft7::validate,
    };
    const DRAFT201909: Checks = Checks {
        draft: Draft::Draft201909,
        single_draft: SingleDraft201909::is_valid,
        validate: MetaDraft201909::validate,
    };
    const DRAFT202012: Checks = Checks {
        draft: Draft::Draft202012,
        single_draft: SingleDraft202012::is_valid,
        validate: MetaDraft202012::validate,
    };

    impl Checks {
        fn is_valid(&self, schema: Value) -> Result<bool, Error> {
            Ok((self.single_draft)(&schema)? || self.check_each_draft(&schema)?.is_ok())
        }

        fn validate<'i>(
            &self,
            schema: &'i Value,
        ) -> Result<Result<(), ValidationError<'i>>, Error> {
            if (self.single_draft)(schema)? {
                return Ok(Ok(()));
            }
            self.check_each_draft(schema)
        }

        // Only a schema that holds another draft is converted.
        fn check_each_draft<'i>(
            &self,
            schema: &'i Value,
        ) -> Result<Result<(), ValidationError<'i>>, Error> {
            let converted = {
                let _scope = MagnusPendingErrorScope::enter();
                magnus_invalidate_members_cache();
                let node = RbNode::new(schema.as_raw());
                let converted =
                    nested_drafts::present::<Magnus>(&node, self.draft).then(|| node.to_value());
                if let Some(error) = magnus_take_pending_error() {
                    return Err(error.into());
                }
                converted
            };
            match converted {
                None => (self.validate)(schema),
                Some(schema) => Ok(validator_for_draft(self.draft)
                    .validate(&schema)
                    .map_err(ValidationError::to_owned)),
            }
        }
    }
}
