//! The checks behind the built-in `format` names.
//!
//! Register one with [`ValidationOptions::with_format`](crate::ValidationOptions::with_format) to
//! check a format in a draft that does not define it:
//!
//! ```rust
//! use jsonschema::formats;
//! use serde_json::json;
//!
//! # fn main() -> Result<(), Box<dyn std::error::Error>> {
//! let validator = jsonschema::draft7::options()
//!     .with_format("duration", formats::is_valid_duration)
//!     .build(&json!({"format": "duration"}))?;
//!
//! assert!(validator.is_valid(&json!("P1D")));
//! assert!(!validator.is_valid(&json!("one day")));
//! # Ok(())
//! # }
//! ```
use crate::keywords::format;

#[cfg(feature = "idna")]
pub use crate::keywords::format::is_valid_idn_hostname;
pub use crate::keywords::format::{
    is_valid_date, is_valid_datetime, is_valid_duration, is_valid_hostname,
    is_valid_hostname_rfc1034, is_valid_ipv4, is_valid_ipv6, is_valid_iri, is_valid_iri_reference,
    is_valid_json_pointer, is_valid_regex, is_valid_relative_json_pointer, is_valid_time,
    is_valid_uri, is_valid_uri_reference, is_valid_uri_template, is_valid_uuid,
};

/// Whether `email` is a valid `email`, by the default [`EmailOptions`](crate::EmailOptions).
#[must_use]
pub fn is_valid_email(email: &str) -> bool {
    format::is_valid_email(email, None)
}

/// Whether `email` is a valid `idn-email`, by the default [`EmailOptions`](crate::EmailOptions).
#[cfg(feature = "idna")]
#[must_use]
pub fn is_valid_idn_email(email: &str) -> bool {
    format::is_valid_idn_email(email, None)
}
