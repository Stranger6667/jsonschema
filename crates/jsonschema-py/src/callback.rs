//! Exceptions raised by the Python code that a call into the core runs: formats, keywords and
//! retrievers.

use std::{
    any::Any,
    panic::{self, AssertUnwindSafe},
};

use jsonschema::json::{inspect, Pyo3};
use pyo3::{exceptions::PyRuntimeError, prelude::*};

// The panic payload that carries an exception out of the core
struct Raised(PyErr);

/// End the call into the core with `error`, which `catch_raised` returns.
pub(crate) fn raise(error: PyErr) -> ! {
    // Unlike `panic!`, does not run the process-wide panic hook
    panic::resume_unwind(Box::new(Raised(error)))
}

/// `error` when it is an `Exception`, which the core reports. Any other exception, such as
/// `KeyboardInterrupt`, ends the call.
pub(crate) fn reported(error: PyErr) -> PyErr {
    if Pyo3::is_interruption(&error) {
        raise(error);
    }
    error
}

/// Run `run`, which calls into the core, and return the exception that ended it, if any.
pub(crate) fn catch_raised<T>(run: impl FnOnce() -> T) -> PyResult<T> {
    panic::catch_unwind(AssertUnwindSafe(run)).map_err(into_error)
}

/// `catch_raised` for a call that reads `instance`. An error the `Pyo3` representation recorded
/// while reading it outranks whatever `run` produced: building a validation error can itself hit an
/// unreadable part of the instance, and that error is the accurate one.
pub(crate) fn read_instance<T>(
    instance: &Bound<'_, PyAny>,
    holding: bool,
    mut run: impl FnMut() -> T,
) -> PyResult<T> {
    let mut raised = None;
    let result = inspect(instance.as_borrowed(), holding, || {
        panic::catch_unwind(AssertUnwindSafe(&mut run))
            .map_err(|payload| raised = Some(payload))
            .ok()
    });
    match (result, raised) {
        (Ok(Some(value)), _) => Ok(value),
        (Err(recorded), None) => Err(recorded),
        (Err(recorded), Some(payload)) => {
            let error = into_error(payload);
            Err(if Pyo3::is_interruption(&error) {
                error
            } else {
                recorded
            })
        }
        (Ok(None), payload) => Err(into_error(payload.expect("`run` was unwound"))),
    }
}

fn into_error(payload: Box<dyn Any + Send>) -> PyErr {
    let payload = match payload.downcast::<Raised>() {
        Ok(raised) => return raised.0,
        Err(payload) => payload,
    };
    let message = payload
        .downcast_ref::<String>()
        .map(String::as_str)
        .or_else(|| payload.downcast_ref::<&str>().copied())
        .unwrap_or("unknown reason");
    PyRuntimeError::new_err(format!("Validation panicked: {message}"))
}
