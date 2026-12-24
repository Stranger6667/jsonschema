//! Retriever callback wrapper for Ruby.
use jsonschema::{Retrieve, Uri};
use magnus::{block::Proc, prelude::*, rb_sys::protect, value::Opaque, Error, Ruby, Value};
use serde_json::Value as JsonValue;
use std::{ffi::c_void, panic::AssertUnwindSafe};

use crate::{exit_callback, rescue_standard_error, ser::to_value};

#[derive(Debug)]
pub enum RubyRetrieverError {
    ReturnedNil { uri: String },
    ConversionFailed { message: String },
    CallbackFailed { uri: String, message: String },
}

impl std::fmt::Display for RubyRetrieverError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::ReturnedNil { uri } => write!(f, "Retriever returned nil for URI: {uri}"),
            Self::ConversionFailed { message } => {
                write!(f, "Failed to convert retriever result: {message}")
            }
            Self::CallbackFailed { uri, message } => {
                write!(f, "Retriever failed for {uri}: {message}")
            }
        }
    }
}

impl std::error::Error for RubyRetrieverError {}

pub fn retriever_error_message(error: &(dyn std::error::Error + 'static)) -> Option<String> {
    let mut current: Option<&(dyn std::error::Error + 'static)> = Some(error);
    while let Some(err) = current {
        if let Some(retriever_error) = err.downcast_ref::<RubyRetrieverError>() {
            return Some(retriever_error.to_string());
        }
        current = err.source();
    }
    None
}

pub struct RubyRetriever {
    proc: Opaque<Proc>,
}

impl RubyRetriever {
    pub fn new(proc: Proc) -> Self {
        RubyRetriever {
            proc: Opaque::from(proc),
        }
    }
}

impl Retrieve for RubyRetriever {
    fn retrieve(
        &self,
        uri: &Uri<String>,
    ) -> Result<JsonValue, Box<dyn std::error::Error + Send + Sync>> {
        let ruby = Ruby::get().expect("Ruby VM should be initialized");
        let uri_str = uri.as_str();
        let proc = ruby.get_inner(self.proc);

        let result: Result<Value, Error> = proc.call((uri_str,));

        match result {
            Ok(value) => {
                if value.is_nil() {
                    return Err(Box::new(RubyRetrieverError::ReturnedNil {
                        uri: uri_str.to_owned(),
                    }));
                }
                to_value(&ruby, value).map_err(|error| {
                    Box::new(RubyRetrieverError::ConversionFailed {
                        message: rescue_standard_error(error).to_string(),
                    }) as Box<dyn std::error::Error + Send + Sync>
                })
            }
            Err(error) => Err(Box::new(RubyRetrieverError::CallbackFailed {
                uri: uri_str.to_owned(),
                message: rescue_standard_error(error).to_string(),
            })),
        }
    }
}

/// Convert a Ruby value (should be a Proc) to a retriever, if present
pub fn make_retriever(ruby: &Ruby, value: Value) -> Result<Option<RubyRetriever>, Error> {
    if value.is_nil() {
        return Ok(None);
    }

    let proc = Proc::from_value(value).ok_or_else(|| {
        Error::new(
            ruby.exception_type_error(),
            "Retriever must be a callable (Proc or Lambda)",
        )
    })?;

    Ok(Some(RubyRetriever::new(proc)))
}

/// Run `operation` with the GVL released, so other Ruby threads keep running while it waits.
///
/// An exception or `Thread#kill` that reaches this thread meanwhile is the error, for the caller to
/// pass on: Ruby would raise it over the Rust frames, whose destructors then never run.
///
/// `operation` must not touch Ruby objects.
#[allow(unsafe_code)]
pub fn without_gvl<F: FnOnce() -> T, T>(operation: F) -> Result<T, Error> {
    struct Call<F, T> {
        operation: Option<F>,
        result: Option<std::thread::Result<T>>,
    }

    unsafe extern "C" fn call<F: FnOnce() -> T, T>(data: *mut c_void) -> *mut c_void {
        // SAFETY: `data` is the `Call` below, alive until `rb_thread_call_without_gvl2` returns
        let call = unsafe { &mut *data.cast::<Call<F, T>>() };
        let operation = call.operation.take().expect("Called once");
        call.result = Some(std::panic::catch_unwind(AssertUnwindSafe(operation)));
        std::ptr::null_mut()
    }

    let mut data = Call {
        operation: Some(operation),
        result: None,
    };
    loop {
        // SAFETY: `operation` touches no Ruby objects, so it may run without the GVL
        unsafe {
            rb_sys::rb_thread_call_without_gvl2(
                Some(call::<F, T>),
                (&raw mut data).cast(),
                None,
                std::ptr::null_mut(),
            );
        }
        protect(|| {
            // SAFETY: the GVL is held again, and `protect` stops what this raises
            unsafe { rb_sys::rb_thread_check_ints() };
            rb_sys::Qnil.into()
        })?;
        match data.result.take() {
            Some(Ok(result)) => return Ok(result),
            Some(Err(panic)) => std::panic::resume_unwind(panic),
            // Ruby returns without calling `operation` when an interrupt is already pending
            None => {}
        }
    }
}

/// The built-in HTTP and file retriever, run with the GVL released.
pub struct DetachedRetriever(pub Option<jsonschema::HttpRetriever>);

impl Retrieve for DetachedRetriever {
    fn retrieve(
        &self,
        uri: &Uri<String>,
    ) -> Result<JsonValue, Box<dyn std::error::Error + Send + Sync>> {
        without_gvl(|| match &self.0 {
            Some(retriever) => retriever.retrieve(uri),
            // A client per retrieval, as the core default retriever does; building one up front would cost every validator build
            None => jsonschema::HttpRetriever::new(&jsonschema::HttpOptions::new())?.retrieve(uri),
        })
        .unwrap_or_else(|error| exit_callback(error))
    }
}
