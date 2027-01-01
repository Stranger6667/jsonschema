use jsonschema::json::Pyo3;
use pyo3::prelude::*;

/// Convert a Python value to `serde_json::Value`
#[inline]
pub(crate) fn to_value(object: &Bound<'_, PyAny>) -> PyResult<serde_json::Value> {
    Pyo3::read_document(object.as_borrowed())
}
