//! URI handling utilities for JSON Schema references.
use fluent_uri::{
    pct_enc::{encoder::Fragment, EStr, EString},
    Uri, UriRef,
};
use std::sync::LazyLock;

use crate::Error;
pub use fluent_uri::pct_enc::encoder::Path;

/// Resolves the URI reference against the given base URI and returns the target URI.
///
/// # Errors
///
/// Returns an error if `uri` is not a valid URI reference or cannot be resolved against `base`.
pub fn resolve_against(base: &Uri<&str>, uri: &str) -> Result<Uri<String>, Error> {
    if uri.starts_with('#') && base.as_str().ends_with(uri) {
        return Ok(base.to_owned());
    }
    // RFC 3986, 5.2.1: the base URI's fragment is undefined and takes no part in resolution.
    // Drafts 4-7 allow `$id` to carry one, so drop it rather than reject the base.
    let without_fragment;
    let base = if base.has_fragment() {
        without_fragment = base.strip_fragment();
        &without_fragment
    } else {
        base
    };
    Ok(UriRef::parse(uri)
        .map_err(|error| Error::uri_reference_parsing_error(uri, error))?
        .resolve_against(base)
        .map_err(|error| Error::uri_resolving_error(uri, *base, error))?
        .normalize())
}

/// Parses a URI reference, resolving a relative one against `json-schema:///`.
///
/// # Errors
///
/// Returns an error if the input string does not conform to URI-reference from RFC 3986.
pub fn from_str(uri: &str) -> Result<Uri<String>, Error> {
    // Every schema without an absolute `$id` or a base URI is registered under the default root,
    // which is already normalized.
    if uri == DEFAULT_ROOT_URI_STR {
        return Ok(DEFAULT_ROOT_URI.clone());
    }
    let uriref = UriRef::parse(uri)
        .map_err(|error| Error::uri_reference_parsing_error(uri, error))?
        .normalize();
    // Only a reference with no scheme is not a URI already.
    Uri::try_from(uriref).or_else(|(_, relative)| {
        relative
            .resolve_against(&DEFAULT_ROOT_URI.borrow())
            .map_err(|error| Error::uri_resolving_error(uri, DEFAULT_ROOT_URI.borrow(), error))
    })
}

/// Whether `uri` is a valid URI reference without a scheme that is more than a fragment.
#[doc(hidden)]
#[must_use]
pub fn is_relative(uri: &str) -> bool {
    !uri.starts_with('#') && UriRef::parse(uri).is_ok_and(|uri| !uri.has_scheme())
}

const DEFAULT_ROOT_URI_STR: &str = "json-schema:///";

pub(crate) static DEFAULT_ROOT_URI: LazyLock<Uri<String>> =
    LazyLock::new(|| Uri::parse(DEFAULT_ROOT_URI_STR.to_string()).expect("Invalid URI"));

pub type EncodedString = EStr<Fragment>;
/// Reusable buffer for building a percent-encoded fragment.
pub type EncodedBuffer = EString<Fragment>;

/// The reference that names the escaped JSON Pointer `pointer` in the same document.
#[doc(hidden)]
#[must_use]
pub fn pointer_reference(pointer: &str) -> String {
    let mut fragment = EncodedBuffer::new();
    fragment.encode_str::<Path>(pointer);
    format!("#{}", fragment.as_str())
}

/// Whether `fragment`, as written in a URI, is a JSON Pointer rather than an anchor.
#[doc(hidden)]
#[must_use]
pub fn is_pointer_fragment(fragment: &str) -> bool {
    fragment.starts_with('/')
        || fragment
            .get(..3)
            .is_some_and(|head| head.eq_ignore_ascii_case("%2F"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_root_is_parsed_like_any_uri() {
        let parsed = UriRef::parse(DEFAULT_ROOT_URI_STR)
            .expect("valid")
            .normalize();
        let parsed = Uri::try_from(parsed).expect("absolute");
        assert_eq!(from_str(DEFAULT_ROOT_URI_STR).expect("valid"), parsed);
    }
}
