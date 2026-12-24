//! Retriever callback wrapper for Ruby.
use jsonschema::{AsyncHttpRetriever, AsyncRetrieve, HttpOptions, Retrieve, Uri};
use magnus::{block::Proc, prelude::*, rb_sys::protect, value::Opaque, Error, Ruby, Value};
use serde_json::Value as JsonValue;
use std::{
    ffi::c_void,
    future::{poll_fn, Future},
    panic::{catch_unwind, resume_unwind, AssertUnwindSafe},
    pin::pin,
    task::Poll,
    time::Duration,
};
use tokio::{
    runtime::{Builder, Runtime},
    sync::Notify,
};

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
/// Runs it again when it returns `None`, as it may once `interrupted` is notified, unless the
/// interrupt is an exception or `Thread#kill`. That is the error, for the caller to pass on: Ruby
/// would raise it over the Rust frames, whose destructors then never run.
///
/// `operation` must not touch Ruby objects.
#[allow(unsafe_code)]
pub fn without_gvl<F: FnMut() -> Option<T>, T>(
    operation: F,
    interrupted: Option<&Notify>,
) -> Result<T, Error> {
    struct Call<F, T> {
        operation: F,
        result: std::thread::Result<Option<T>>,
    }

    unsafe extern "C" fn call<F: FnMut() -> Option<T>, T>(data: *mut c_void) -> *mut c_void {
        // SAFETY: `data` is the `Call` below, alive until `rb_thread_call_without_gvl2` returns
        let call = unsafe { &mut *data.cast::<Call<F, T>>() };
        call.result = catch_unwind(AssertUnwindSafe(&mut call.operation));
        std::ptr::null_mut()
    }

    unsafe extern "C" fn unblock(interrupted: *mut c_void) {
        // SAFETY: Ruby stops calling this before `rb_thread_call_without_gvl2` returns
        unsafe { &*interrupted.cast::<Notify>() }.notify_one();
    }

    let mut data = Call {
        operation,
        result: Ok(None),
    };
    loop {
        // SAFETY: `operation` and `unblock` touch no Ruby objects, so they may run without the GVL
        unsafe {
            rb_sys::rb_thread_call_without_gvl2(
                Some(call::<F, T>),
                (&raw mut data).cast(),
                interrupted.map(|_| unblock as unsafe extern "C" fn(*mut c_void)),
                interrupted.map_or(std::ptr::null_mut(), |interrupted| {
                    std::ptr::from_ref(interrupted).cast_mut().cast()
                }),
            );
        }
        protect(|| {
            // SAFETY: the GVL is held again, and `protect` stops what this raises
            unsafe { rb_sys::rb_thread_check_ints() };
            rb_sys::Qnil.into()
        })?;
        // Also `None` when Ruby returned without calling `operation`, as an interrupt was pending
        match std::mem::replace(&mut data.result, Ok(None)) {
            Ok(Some(result)) => return Ok(result),
            Ok(None) => {}
            Err(panic) => resume_unwind(panic),
        }
    }
}

/// The options of the built-in HTTP client, before those a caller sets.
pub fn default_http_options() -> HttpOptions {
    // The client has no timeout of its own
    HttpOptions::new().timeout(Duration::from_secs(30))
}

/// Runs requests that end when Ruby interrupts the thread waiting for them.
pub struct RequestRuntime(Option<Runtime>);

impl RequestRuntime {
    fn new(builder: &mut Builder) -> std::io::Result<Self> {
        Ok(Self(Some(builder.enable_all().build()?)))
    }

    /// Wait for `request` with the GVL released.
    fn run<T>(&self, request: impl Future<Output = T>) -> Result<T, Error> {
        let runtime = self.0.as_ref().expect("Taken on drop");
        let interrupted = Notify::new();
        let mut request = pin!(request);
        without_gvl(
            || {
                let mut interrupted = pin!(interrupted.notified());
                runtime.block_on(poll_fn(|context| match request.as_mut().poll(context) {
                    Poll::Ready(result) => Poll::Ready(Some(result)),
                    Poll::Pending => interrupted.as_mut().poll(context).map(|()| None),
                }))
            },
            Some(&interrupted),
        )
    }
}

impl Drop for RequestRuntime {
    fn drop(&mut self) {
        if let Some(runtime) = self.0.take() {
            // A plain drop waits for a host name lookup or a file read that is still running
            runtime.shutdown_background();
        }
    }
}

/// An HTTP client and the runtime its open connections belong to.
pub struct HttpClient {
    retriever: AsyncHttpRetriever,
    runtime: RequestRuntime,
}

impl HttpClient {
    pub fn new(options: &HttpOptions) -> Result<Self, Box<dyn std::error::Error + Send + Sync>> {
        Ok(Self {
            retriever: AsyncHttpRetriever::new(options)?,
            // Its thread notices connections the server closes between two requests
            runtime: RequestRuntime::new(Builder::new_multi_thread().worker_threads(1))?,
        })
    }
}

/// The built-in HTTP and file retriever, run with the GVL released.
pub struct DetachedRetriever(pub Option<HttpClient>);

impl Retrieve for DetachedRetriever {
    fn retrieve(
        &self,
        uri: &Uri<String>,
    ) -> Result<JsonValue, Box<dyn std::error::Error + Send + Sync>> {
        match &self.0 {
            Some(client) => client.runtime.run(client.retriever.retrieve(uri)),
            // A client per retrieval, as the core default retriever does; building one up front would cost every validator build
            None => RequestRuntime::new(&mut Builder::new_current_thread())?.run(async {
                AsyncHttpRetriever::new(&default_http_options())?
                    .retrieve(uri)
                    .await
            }),
        }
        .unwrap_or_else(|error| exit_callback(error))
    }
}
