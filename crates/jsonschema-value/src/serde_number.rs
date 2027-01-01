//! `JsonNumber` for `serde_json`'s own number type, which every representation reports through.

use std::borrow::Cow;

use crate::{
    num_cmp::{TWO_POW_63, TWO_POW_64},
    JsonNumber,
};

/// Whether `serde_json` keeps numbers as text, which any crate in the build can turn on. Otherwise
/// a number is a plain `u64`, `i64` or `f64`, with nothing to drop.
pub(crate) const KEEPS_TEXT: bool = std::mem::needs_drop::<serde_json::Number>();

macro_rules! impl_json_number {
    ($ty:ty) => {
        impl JsonNumber for $ty {
            fn as_u64(&self) -> Option<u64> {
                serde_json::Number::as_u64(self)
            }
            fn as_i64(&self) -> Option<i64> {
                serde_json::Number::as_i64(self)
            }
            fn as_f64(&self) -> Option<f64> {
                serde_json::Number::as_f64(self)
            }
            #[cfg(feature = "arbitrary-precision")]
            fn as_str(&self) -> Cow<'_, str> {
                Cow::Borrowed(serde_json::Number::as_str(self))
            }
            #[cfg(not(feature = "arbitrary-precision"))]
            fn as_str(&self) -> Cow<'_, str> {
                Cow::Owned(self.to_string())
            }
            fn written_digits(&self) -> Option<Cow<'_, str>> {
                KEEPS_TEXT.then(|| JsonNumber::as_str(self))
            }
            fn to_number(&self) -> Cow<'_, serde_json::Number> {
                Cow::Borrowed(self)
            }

            fn is_written_as_integer(&self) -> bool {
                if serde_json::Number::as_u64(self).is_some()
                    || serde_json::Number::as_i64(self).is_some()
                {
                    true
                } else if let Some(text) = self.written_digits() {
                    !text.contains(['.', 'e', 'E'])
                } else {
                    // A float does not say how it was written. An integer is held as one only past
                    // `u64` and `i64`.
                    serde_json::Number::as_f64(self)
                        .is_some_and(|float| float >= TWO_POW_64 || float <= -TWO_POW_63)
                }
            }
        }
    };
}

impl_json_number!(serde_json::Number);
impl_json_number!(&serde_json::Number);
