//! Ruby bindings for the jsonschema crate.
#![allow(unreachable_pub)]
#![allow(clippy::trivially_copy_pass_by_ref)]
#![allow(clippy::doc_markdown)]
#![allow(clippy::unused_self)]
#![allow(clippy::struct_field_names)]

mod canonical;
mod error_kind;
mod evaluation;
mod json_text;
mod options;
mod registry;
mod retriever;
mod ser;
mod static_id;
mod validator_map;

use jsonschema::{
    json::{
        magnus_child, magnus_invalidate_members_cache, magnus_is_object, magnus_probe_root,
        magnus_take_pending_error, Array, Json, JsonText, JsonTextNode, Magnus,
        MagnusPendingErrorScope, Node, Object, RbNode,
    },
    paths::LocationSegment,
    ValidationOptions,
};
use magnus::{
    encoding::Coderange,
    error::ErrorType,
    function, method,
    prelude::*,
    r_hash::ForEach,
    rb_sys::AsRawValue,
    scan_args::scan_args,
    value::{BoxValue, Lazy, ReprValue},
    DataTypeFunctions, Error, Exception, ExceptionClass, RArray, RClass, RHash, RModule, RObject,
    RString, Ruby, Value,
};
use referencing::{parse_index, unescape_segment};
use std::{
    cell::RefCell,
    mem::ManuallyDrop,
    panic::{self, AssertUnwindSafe},
    sync::Arc,
};

use crate::{
    error_kind::ValidationErrorKind,
    evaluation::Evaluation,
    json_text::text_node_to_ruby,
    options::{
        extract_kwargs, extract_kwargs_no_draft, make_options_from_kwargs, parse_draft_symbol,
        CallbackRoots, CompilationRoots, CompilationRootsRef, ExtractedKwargs, ParsedOptions,
    },
    registry::Registry,
    retriever::{retriever_error_message, without_gvl, RubyRetriever},
    ser::{to_canonical_string, to_schema_value, to_value},
    static_id::define_rb_intern,
};

// Report Rust heap usage to Ruby GC so it can account for native memory pressure.
rb_sys::set_global_tracking_allocator!();

define_rb_intern!(static ID_ALLOCATE: "allocate");
define_rb_intern!(static ID_AT_MESSAGE: "@message");
define_rb_intern!(static ID_AT_VERBOSE_MESSAGE: "@verbose_message");
define_rb_intern!(static ID_AT_INSTANCE_PATH: "@instance_path");
define_rb_intern!(static ID_AT_SCHEMA_PATH: "@schema_path");
define_rb_intern!(static ID_AT_EVALUATION_PATH: "@evaluation_path");
define_rb_intern!(static ID_AT_INSTANCE_PATH_POINTER: "@instance_path_pointer");
define_rb_intern!(static ID_AT_SCHEMA_PATH_POINTER: "@schema_path_pointer");
define_rb_intern!(static ID_AT_EVALUATION_PATH_POINTER: "@evaluation_path_pointer");
define_rb_intern!(static ID_AT_KIND: "@kind");
define_rb_intern!(static ID_AT_INSTANCE: "@instance");
define_rb_intern!(static ID_AT_ABSOLUTE_KEYWORD_LOCATION: "@absolute_keyword_location");
define_rb_intern!(static ID_CAUSE: "cause");

define_rb_intern!(static ID_SYM_MESSAGE: "message");
define_rb_intern!(static ID_SYM_VERBOSE_MESSAGE: "verbose_message");
define_rb_intern!(static ID_SYM_INSTANCE_PATH: "instance_path");
define_rb_intern!(static ID_SYM_SCHEMA_PATH: "schema_path");
define_rb_intern!(static ID_SYM_EVALUATION_PATH: "evaluation_path");
define_rb_intern!(static ID_SYM_KIND: "kind");
define_rb_intern!(static ID_SYM_INSTANCE: "instance");
define_rb_intern!(static ID_SYM_INSTANCE_PATH_POINTER: "instance_path_pointer");
define_rb_intern!(static ID_SYM_SCHEMA_PATH_POINTER: "schema_path_pointer");
define_rb_intern!(static ID_SYM_EVALUATION_PATH_POINTER: "evaluation_path_pointer");
define_rb_intern!(static ID_SYM_ABSOLUTE_KEYWORD_LOCATION: "absolute_keyword_location");

struct BuiltValidator<F: Json = Magnus> {
    validator: jsonschema::Validator<F>,
    callback_roots: CallbackRoots,
    compilation_roots: CompilationRootsRef,
}

fn build_error(ruby: &Ruby, error: &jsonschema::ValidationError<'_>) -> Error {
    if let jsonschema::error::ValidationErrorKind::Referencing(err) = error.kind() {
        if let Some(message) = retriever_error_message(err) {
            Error::new(ruby.exception_arg_error(), message)
        } else {
            referencing_error(ruby, err.to_string())
        }
    } else {
        Error::new(ruby.exception_arg_error(), error.to_string())
    }
}

fn build_validator<F: Json>(
    ruby: &Ruby,
    options: ValidationOptions<'_, Arc<dyn jsonschema::Retrieve>, F>,
    registry: Option<&jsonschema::Registry<'_>>,
    retriever: Option<RubyRetriever>,
    callback_roots: CallbackRoots,
    compilation_roots: Arc<CompilationRoots>,
    schema: &serde_json::Value,
) -> Result<BuiltValidator<F>, Error> {
    let mut options = match retriever {
        Some(ret) => options.with_retriever(ret),
        None => options,
    };
    if let Some(registry) = registry {
        options = options.with_registry(registry);
    }

    let validator = catch_callback_exit(|| options.build(schema))?
        .map_err(|error| build_error(ruby, &error))?;

    Ok(BuiltValidator {
        validator,
        callback_roots,
        compilation_roots,
    })
}

fn build_parsed_options<F: Json>(
    ruby: &Ruby,
    kw: ExtractedKwargs,
    draft_override: Option<jsonschema::Draft>,
) -> Result<ParsedOptions<'_, F>, Error>
where
    options::RubyKeyword: for<'i> jsonschema::Keyword<'i, F>,
{
    let (
        draft_val,
        validate_formats,
        ignore_unknown_formats,
        mask,
        base_uri,
        retriever,
        formats,
        keywords,
        registry,
    ) = kw.base;
    let parsed_draft = match draft_val {
        Some(val) => Some(parse_draft_symbol(ruby, val)?),
        None => None,
    };
    make_options_from_kwargs(
        ruby,
        draft_override.or(parsed_draft),
        validate_formats,
        ignore_unknown_formats,
        mask,
        base_uri,
        retriever,
        formats,
        keywords,
        registry,
        kw.vocabularies,
        kw.pattern_options,
        kw.email_options,
        kw.http_options,
        kw.offline,
    )
}

thread_local! {
    static LAST_CALLBACK_ERROR: RefCell<Option<Error>> = const { RefCell::new(None) };
    // Stores the original Ruby exceptions from a custom keyword's validate()/iter_errors() calls so
    // each can be set as the `cause` on the resulting ValidationError, in FIFO order.
    // `ManuallyDrop` because a Fiber abandoned inside `each_error` never leaves its scope, and the
    // causes left here must not be released at thread exit, where the Ruby VM may be gone.
    pub(crate) static CUSTOM_KEYWORD_CAUSE: RefCell<ManuallyDrop<KeywordCauses>> =
        const { RefCell::new(ManuallyDrop::new(KeywordCauses(None))) };
    /// When `true`, the custom panic hook suppresses output (inside `catch_unwind` blocks).
    static SUPPRESS_PANIC_OUTPUT: RefCell<bool> = const { RefCell::new(false) };
}

/// Exceptions waiting to become the `cause` of the errors they produced, oldest first.
///
/// Ruby's GC does not scan the Rust heap, so they live in a Ruby `Array`, created for the first one.
/// Unregistering an address from the GC is linear in the number of registered ones, hence a single
/// address for all exceptions.
#[derive(Default)]
pub(crate) struct KeywordCauses(Option<BoxValue<RArray>>);

impl KeywordCauses {
    #[allow(clippy::needless_pass_by_value)]
    pub(crate) fn push_back(&mut self, error: Error) {
        let ruby = Ruby::get().expect("Ruby VM should be initialized");
        let cause = match error.error_type() {
            ErrorType::Exception(exception) => exception.as_value(),
            // Keeps the causes after it aligned with their errors.
            _ => ruby.qnil().as_value(),
        };
        self.0
            .get_or_insert_with(|| BoxValue::new(ruby.ary_new()))
            .push(cause)
            .expect("The array is not frozen");
    }

    fn pop_front(&mut self) -> Option<Value> {
        self.0.as_ref()?.shift().ok()?
    }
}

// RAII scope giving each validation call its own keyword-cause queue and restoring the caller's on
// exit. This discards causes a call leaves unconsumed (`evaluate`, an abandoned enumeration, a
// panic — the drop still runs) and lets a keyword re-enter validation without clobbering the outer
// call's pending causes.
pub(crate) struct KeywordCauseScope {
    saved: ManuallyDrop<KeywordCauses>,
}

impl KeywordCauseScope {
    pub(crate) fn enter() -> Self {
        Self {
            saved: CUSTOM_KEYWORD_CAUSE.with(|cell| std::mem::take(&mut *cell.borrow_mut())),
        }
    }
}

impl Drop for KeywordCauseScope {
    fn drop(&mut self) {
        let saved = std::mem::take(&mut self.saved);
        let finished = CUSTOM_KEYWORD_CAUSE.with(|cell| cell.replace(saved));
        drop(ManuallyDrop::into_inner(finished));
    }
}

static VALIDATION_ERROR_CLASS: Lazy<ExceptionClass> = Lazy::new(|ruby| {
    let module: RModule = ruby
        .class_object()
        .const_get("JSONSchema")
        .expect("JSONSchema module must be defined before native extension is used");
    let cls: RClass = module
        .const_get("ValidationError")
        .expect("JSONSchema::ValidationError must be defined before native extension is used");
    let exc_cls = ExceptionClass::from_value(cls.as_value())
        .expect("JSONSchema::ValidationError must be an exception class");
    ruby.gc_register_mark_object(exc_cls);
    exc_cls
});

static REFERENCING_ERROR_CLASS: Lazy<ExceptionClass> = Lazy::new(|ruby| {
    let module: RModule = ruby
        .class_object()
        .const_get("JSONSchema")
        .expect("JSONSchema module must be defined before native extension is used");
    let cls: RClass = module
        .const_get("ReferencingError")
        .expect("JSONSchema::ReferencingError must be defined before native extension is used");
    let exc_cls = ExceptionClass::from_value(cls.as_value())
        .expect("JSONSchema::ReferencingError must be an exception class");
    ruby.gc_register_mark_object(exc_cls);
    exc_cls
});

struct StringWriter<'a>(&'a mut String);

#[allow(unsafe_code)]
impl std::io::Write for StringWriter<'_> {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        // SAFETY: `serde_json` always produces valid UTF-8
        self.0
            .push_str(unsafe { std::str::from_utf8_unchecked(buf) });
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// Build a verbose error message with schema path, instance path, and instance value.
fn build_verbose_message(
    mut message: String,
    schema_path: &jsonschema::paths::Location,
    instance_path: &jsonschema::paths::Location,
    root_instance: Option<InstanceRoot<'_>>,
    failing_instance: &serde_json::Value,
    mask: Option<&str>,
) -> String {
    let schema_path_str = schema_path.as_str();
    let instance_path_str = instance_path.as_str();

    let estimated_addition =
        150 + schema_path_str.len() + instance_path_str.len() + mask.map_or(100, str::len); // Mask length or ~100 for JSON serialization

    message.reserve(estimated_addition);
    message.push_str("\n\nFailed validating");

    let is_index_segment =
        |segment: &str| segment.bytes().all(|b| b.is_ascii_digit()) && !segment.is_empty();
    let is_schema_property_map = |segment: Option<&str>| {
        matches!(
            segment,
            Some(
                "properties"
                    | "patternProperties"
                    | "dependentSchemas"
                    | "$defs"
                    | "definitions"
                    | "dependencies",
            )
        )
    };
    let push_segment = |m: &mut String, segment: &str, is_index: bool| {
        if is_index {
            m.push_str(segment);
        } else {
            m.push('"');
            m.push_str(segment);
            m.push('"');
        }
    };

    let mut schema_segments = Vec::new();
    let mut previous_schema_segment: Option<String> = None;
    for segment in schema_path_str.split('/').skip(1) {
        let segment = unescape_segment(segment);
        let segment = segment.as_ref();
        let is_index = is_index_segment(segment)
            && !is_schema_property_map(previous_schema_segment.as_deref());
        schema_segments.push((segment.to_owned(), is_index));
        previous_schema_segment = Some(segment.to_owned());
    }

    if let Some((last, rest)) = schema_segments.split_last() {
        message.push(' ');
        push_segment(&mut message, &last.0, last.1);
        message.push_str(" in schema");
        for (segment, is_index) in rest {
            message.push('[');
            push_segment(&mut message, segment, *is_index);
            message.push(']');
        }
    } else {
        message.push_str(" in schema");
    }

    message.push_str("\n\nOn instance");
    let mut current = root_instance;
    for segment in instance_path_str.split('/').skip(1) {
        let segment = unescape_segment(segment);
        let segment = segment.as_ref();
        let is_index = match current {
            Some(node) if node.is_object() => false,
            _ => is_index_segment(segment),
        };
        message.push('[');
        push_segment(&mut message, segment, is_index);
        message.push(']');

        current = current.and_then(|node| node.child(segment, is_index));
    }
    message.push_str(":\n    ");

    if let Some(mask) = mask {
        message.push_str(mask);
    } else {
        let mut writer = StringWriter(&mut message);
        serde_json::to_writer(&mut writer, failing_instance).expect("Failed to serialize JSON");
    }

    message
}

/// Compute the display message for a validation error, respecting the mask option.
fn error_message(error: &jsonschema::ValidationError<'_>, mask: Option<&str>) -> String {
    if let Some(mask) = mask {
        error.masked_with(mask).to_string()
    } else {
        error.to_string()
    }
}

/// Where an error reads its instance from: the Ruby object validated, or the JSON text.
#[derive(Clone, Copy)]
pub(crate) enum InstanceRoot<'a> {
    Object(RbNode<'a>),
    Text(JsonTextNode<'a>),
}

impl InstanceRoot<'_> {
    fn is_object(self) -> bool {
        match self {
            InstanceRoot::Object(node) => magnus_is_object(node),
            InstanceRoot::Text(node) => node.as_object().is_some(),
        }
    }

    fn child(self, segment: &str, is_index: bool) -> Option<Self> {
        match self {
            InstanceRoot::Object(node) => magnus_child(node, segment, is_index).map(Self::Object),
            InstanceRoot::Text(node) => if is_index {
                node.as_array()?.elements().nth(segment.parse().ok()?)
            } else {
                node.as_object()?.get(&JsonText::prepare_key(segment))
            }
            .map(Self::Text),
        }
    }

    // The instance at `location`, or `None` to convert the error's JSON copy instead. JSON text
    // builds only that value, as `JSON.parse` would, never the rest of the document.
    fn instance_at(self, ruby: &Ruby, location: &str) -> Result<Option<Value>, Error> {
        match self {
            InstanceRoot::Object(root) => Ok(plain_instance_at(ruby, root, location)),
            InstanceRoot::Text(root) => text_node_at(root, location)
                .map(|node| text_node_to_ruby(ruby, &node))
                .transpose(),
        }
    }
}

fn text_node_at<'a>(root: JsonTextNode<'a>, location: &str) -> Option<JsonTextNode<'a>> {
    let mut current = root;
    for segment in location.split('/').skip(1) {
        current = if let Some(object) = current.as_object() {
            object.get(&JsonText::prepare_key(&unescape_segment(segment)))?
        } else {
            current.as_array()?.elements().nth(parse_index(segment)?)?
        };
    }
    Some(current)
}

// The Ruby value at `location` under `root` when it holds only plain JSON types; `None` makes the
// caller convert the JSON copy.
fn plain_instance_at(ruby: &Ruby, root: RbNode<'_>, location: &str) -> Option<Value> {
    #[allow(unsafe_code)]
    let mut current: Value = unsafe { magnus::rb_sys::FromRawValue::from_raw(root.raw()) };
    for segment in location.split('/').skip(1) {
        current = if let Some(hash) = RHash::from_value(current) {
            if hash.class().as_raw() != ruby.class_hash().as_raw() {
                return None;
            }
            hash.get(unescape_segment(segment).as_ref())?
        } else {
            let array = RArray::from_value(current)?;
            let index = parse_index(segment)?;
            if index >= array.len() {
                return None;
            }
            array.entry(isize::try_from(index).ok()?).ok()?
        };
    }
    is_plain_json(ruby, current, 0).then_some(current)
}

fn is_plain_json(ruby: &Ruby, value: Value, depth: u16) -> bool {
    // Deeper values, cycles included, keep the conversion that reports the nesting limit.
    if depth >= ser::RECURSION_LIMIT {
        return false;
    }
    if value.is_nil()
        || value.is_kind_of(ruby.class_true_class())
        || value.is_kind_of(ruby.class_false_class())
    {
        return true;
    }
    let class = value.class().as_raw();
    let is = |expected: RClass| class == expected.as_raw();
    if is(ruby.class_integer()) || is(ruby.class_float()) {
        return true;
    }
    if is(ruby.class_string()) {
        let string = RString::from_value(value).expect("an instance of String");
        return string.is_utf8_compatible_encoding()
            && string.enc_coderange_scan() != Coderange::Broken;
    }
    if is(ruby.class_array()) {
        let array = RArray::from_value(value).expect("an instance of Array");
        return (0..array.len()).all(|index| {
            isize::try_from(index)
                .ok()
                .and_then(|index| array.entry::<Value>(index).ok())
                .is_some_and(|item| is_plain_json(ruby, item, depth + 1))
        });
    }
    if is(ruby.class_hash()) {
        let hash = RHash::from_value(value).expect("an instance of Hash");
        let mut plain = true;
        let _ = hash.foreach(|key: Value, item: Value| {
            plain = key.class().as_raw() == ruby.class_string().as_raw()
                && is_plain_json(ruby, key, depth + 1)
                && is_plain_json(ruby, item, depth + 1);
            Ok(if plain {
                ForEach::Continue
            } else {
                ForEach::Stop
            })
        });
        return plain;
    }
    false
}

/// Convert a jsonschema `ValidationError` to a Ruby `ValidationError`.
fn into_ruby_error(
    ruby: &Ruby,
    error: jsonschema::ValidationError<'_>,
    root_instance: Option<InstanceRoot<'_>>,
    message: &str,
    mask: Option<&str>,
) -> Result<Value, Error> {
    let is_custom = matches!(
        error.kind(),
        jsonschema::error::ValidationErrorKind::Custom { .. }
    );
    let rb_message = ruby.into_value(message);
    let verbose_message = build_verbose_message(
        message.to_owned(),
        error.schema_path(),
        error.instance_path(),
        root_instance,
        error.instance(),
        mask,
    );

    let parts = error.into_parts();

    let instance_path_ptr = ruby.into_value(parts.instance_path.as_str());
    let schema_path_ptr = ruby.into_value(parts.schema_path.as_str());
    let evaluation_path_ptr = ruby.into_value(parts.evaluation_path.as_str());

    let into_path_segment = |segment: LocationSegment<'_>| -> Value {
        match segment {
            LocationSegment::Property(property) => ruby.into_value(property.as_ref()),
            LocationSegment::Index(idx) => ruby.into_value(idx),
        }
    };

    let kind_obj = ValidationErrorKind::new(ruby, &parts.kind, mask)?;
    // Scalars convert faster than the path to them is followed.
    let original = match parts.instance.as_ref() {
        serde_json::Value::Array(_) | serde_json::Value::Object(_) => match root_instance {
            Some(root) => root.instance_at(ruby, parts.instance_path.as_str())?,
            None => None,
        },
        _ => None,
    };
    let rb_instance = match original {
        Some(instance) => instance,
        None => ser::value_to_ruby(ruby, parts.instance.as_ref())?,
    };

    let exc_class = ruby.get_inner(&VALIDATION_ERROR_CLASS);

    let exc: RObject = exc_class.funcall(*ID_ALLOCATE, ())?;

    exc.ivar_set(*ID_AT_MESSAGE, rb_message)?;
    exc.ivar_set(
        *ID_AT_VERBOSE_MESSAGE,
        ruby.into_value(verbose_message.as_str()),
    )?;
    exc.ivar_set(
        *ID_AT_INSTANCE_PATH,
        ruby.ary_from_iter(parts.instance_path.into_iter().map(&into_path_segment)),
    )?;
    exc.ivar_set(
        *ID_AT_SCHEMA_PATH,
        ruby.ary_from_iter(parts.schema_path.into_iter().map(&into_path_segment)),
    )?;
    exc.ivar_set(
        *ID_AT_EVALUATION_PATH,
        ruby.ary_from_iter(parts.evaluation_path.into_iter().map(&into_path_segment)),
    )?;
    exc.ivar_set(*ID_AT_INSTANCE_PATH_POINTER, instance_path_ptr)?;
    exc.ivar_set(*ID_AT_SCHEMA_PATH_POINTER, schema_path_ptr)?;
    exc.ivar_set(*ID_AT_EVALUATION_PATH_POINTER, evaluation_path_ptr)?;
    exc.ivar_set(*ID_AT_KIND, ruby.into_value(kind_obj))?;
    exc.ivar_set(*ID_AT_INSTANCE, rb_instance)?;
    let absolute_location = if let Some(uri) = parts.absolute_keyword_location {
        ruby.into_value(uri.as_str())
    } else {
        ruby.qnil().as_value()
    };
    exc.ivar_set(*ID_AT_ABSOLUTE_KEYWORD_LOCATION, absolute_location)?;

    if is_custom {
        if let Some(cause) = CUSTOM_KEYWORD_CAUSE.with(|cell| cell.borrow_mut().pop_front()) {
            exc.ivar_set(*ID_CAUSE, cause)?;
        }
    }

    Ok(exc.as_value())
}

/// Convert a jsonschema `ValidationError` into a Ruby `ValidationError` value.
fn to_ruby_error_value(
    ruby: &Ruby,
    error: jsonschema::ValidationError<'_>,
    root_instance: Option<InstanceRoot<'_>>,
    mask: Option<&str>,
) -> Result<Value, Error> {
    let message = error_message(&error, mask);
    into_ruby_error(ruby, error, root_instance, &message, mask)
}

pub(crate) fn referencing_error(ruby: &Ruby, message: String) -> Error {
    let exc_class = ruby.get_inner(&REFERENCING_ERROR_CLASS);
    Error::new(exc_class, message)
}

fn raise_validation_error(
    ruby: &Ruby,
    error: jsonschema::ValidationError<'_>,
    root_instance: Option<InstanceRoot<'_>>,
    mask: Option<&str>,
) -> Error {
    let message = error_message(&error, mask);
    match into_ruby_error(ruby, error, root_instance, &message, mask) {
        Ok(exc_value) => {
            if let Some(exc) = Exception::from_value(exc_value) {
                exc.into()
            } else {
                let exc_class = ruby.get_inner(&VALIDATION_ERROR_CLASS);
                Error::new(exc_class, message)
            }
        }
        Err(e) => e,
    }
}

/// RAII guard that sets `SUPPRESS_PANIC_OUTPUT` for one `catch_unwind_silent` call.
struct SuppressPanicGuard;

impl SuppressPanicGuard {
    fn new() -> Self {
        SUPPRESS_PANIC_OUTPUT.with(|flag| *flag.borrow_mut() = true);
        SuppressPanicGuard
    }
}

impl Drop for SuppressPanicGuard {
    fn drop(&mut self) {
        SUPPRESS_PANIC_OUTPUT.with(|flag| *flag.borrow_mut() = false);
    }
}

/// Run a closure with panic output suppressed, catching panics.
fn catch_unwind_silent<F, R>(f: F) -> Result<R, Box<dyn std::any::Any + Send>>
where
    F: FnOnce() -> R + panic::UnwindSafe,
{
    let _guard = SuppressPanicGuard::new();
    panic::catch_unwind(f)
}

#[allow(clippy::needless_pass_by_value)]
fn handle_callback_panic(ruby: &Ruby, err: Box<dyn std::any::Any + Send>) -> Error {
    LAST_CALLBACK_ERROR.with(|last| {
        if let Some(err) = last.borrow_mut().take() {
            err
        } else {
            let msg = if let Some(s) = err.downcast_ref::<&str>() {
                format!("Validation callback panicked: {s}")
            } else if let Some(s) = err.downcast_ref::<String>() {
                format!("Validation callback panicked: {s}")
            } else {
                "Validation callback panicked".to_string()
            };
            Error::new(ruby.exception_runtime_error(), msg)
        }
    })
}

/// Unwind to the method Ruby called, which hands `error` back to Ruby.
///
/// Returning would let the core go on and call Ruby again.
pub(crate) fn exit_callback(error: Error) -> ! {
    LAST_CALLBACK_ERROR.with(|last| *last.borrow_mut() = Some(error));
    panic::resume_unwind(Box::new("Callback exited"))
}

fn is_standard_error(error: &Error) -> bool {
    let ruby = Ruby::get().expect("Ruby VM should be initialized");
    error.is_kind_of(ruby.exception_standard_error())
}

/// Return the errors a bare `rescue` catches and pass the others through to Ruby.
///
/// A dropped `throw` stays pending in the VM, which crashes on the next exception Magnus rescues.
pub(crate) fn rescue_standard_error(error: Error) -> Error {
    if is_standard_error(&error) {
        error
    } else {
        exit_callback(error)
    }
}

/// Run `run`, returning the error a Ruby callback left it with through `exit_callback`.
pub(crate) fn catch_callback_exit<T>(run: impl FnOnce() -> T) -> Result<T, Error> {
    panic::catch_unwind(AssertUnwindSafe(run)).map_err(|payload| {
        match LAST_CALLBACK_ERROR.with(|last| last.borrow_mut().take()) {
            Some(error) => error,
            None => panic::resume_unwind(payload),
        }
    })
}

/// Run `run` on `instance` read in place, then raise any read error the Magnus accessors recorded.
///
/// Accessors cannot fail, so they stash what they cannot read for this function to raise.
fn surface_pending_errors<T>(
    instance: Value,
    run: impl FnOnce(RbNode<'_>) -> Result<T, Error>,
) -> Result<T, Error> {
    let _scope = MagnusPendingErrorScope::enter();
    // Ruby is free to mutate the instance between calls, so no snapshot from an earlier one holds.
    magnus_invalidate_members_cache();
    #[allow(unsafe_code)]
    let node = RbNode::new(instance.as_raw());
    magnus_probe_root(node);
    if let Some(error) = magnus_take_pending_error() {
        return Err(Error::from(error));
    }
    let result = run(node);
    if matches!(&result, Err(error) if !is_standard_error(error)) {
        return result;
    }
    // Checked before `run`'s own error: converting a validation error records what it cannot read.
    if let Some(error) = magnus_take_pending_error() {
        return Err(Error::from(error));
    }
    result
}

/// Wrapper around `jsonschema::Validator`.
///
/// Holds GC-protection state for Ruby callbacks (format checkers, custom keywords,
/// retrievers) that live inside the inner `jsonschema::Validator` as trait objects.
/// See the doc comment on `CallbackRoots` for the full picture.
#[derive(magnus::TypedData)]
#[magnus(class = "JSONSchema::Validator", free_immediately, size, mark)]
pub struct Validator {
    validator: jsonschema::Validator<Magnus>,
    mask: Option<String>,
    /// Marked during Ruby's GC mark phase to keep runtime callbacks alive.
    callback_roots: CallbackRoots,
    /// Protects callbacks via `gc_register_address` during schema compilation —
    /// before this wrapper exists and `mark()` can run. Held so that its `Drop`
    /// impl calls `gc_unregister_address` to balance the registrations.
    _compilation_roots: CompilationRootsRef,
}

impl DataTypeFunctions for Validator {
    fn mark(&self, marker: &magnus::gc::Marker) {
        self.mark_callback_roots(marker);
    }
}

impl Validator {
    pub(crate) fn from_jsonschema_with_roots(
        validator: jsonschema::Validator<Magnus>,
        mask: Option<String>,
        callback_roots: CallbackRoots,
        compilation_roots: CompilationRootsRef,
    ) -> Self {
        Self {
            validator,
            mask,
            callback_roots,
            _compilation_roots: compilation_roots,
        }
    }

    fn mark_callback_roots(&self, marker: &magnus::gc::Marker) {
        // Avoid panicking in Ruby GC mark paths; preserving existing roots is safer than aborting.
        let roots = match self.callback_roots.lock() {
            Ok(roots) => roots,
            Err(poisoned) => poisoned.into_inner(),
        };
        for root in roots.iter().copied() {
            marker.mark(root);
        }
    }

    fn is_valid(ruby: &Ruby, rb_self: &Self, instance: Value) -> Result<bool, Error> {
        surface_pending_errors(instance, |node| {
            let result = catch_unwind_silent(AssertUnwindSafe(|| rb_self.validator.is_valid(node)));
            result.map_err(|err| handle_callback_panic(ruby, err))
        })
    }

    fn validate(ruby: &Ruby, rb_self: &Self, instance: Value) -> Result<(), Error> {
        surface_pending_errors(instance, |node| {
            let _scope = KeywordCauseScope::enter();
            let result = catch_unwind_silent(AssertUnwindSafe(|| rb_self.validator.validate(node)));
            match result {
                Ok(Ok(())) => Ok(()),
                Ok(Err(error)) => Err(raise_validation_error(
                    ruby,
                    error,
                    Some(InstanceRoot::Object(node)),
                    rb_self.mask.as_deref(),
                )),
                Err(err) => Err(handle_callback_panic(ruby, err)),
            }
        })
    }

    fn iter_errors(ruby: &Ruby, rb_self: &Self, instance: Value) -> Result<Value, Error> {
        surface_pending_errors(instance, |node| {
            let _scope = KeywordCauseScope::enter();

            if ruby.block_given() {
                // Lazy path: yield errors one at a time to the block. Building the iterator
                // validates, which can run Ruby callbacks.
                let mut iter =
                    catch_unwind_silent(AssertUnwindSafe(|| rb_self.validator.iter_errors(node)))
                        .map_err(|err| handle_callback_panic(ruby, err))?;
                loop {
                    let result = catch_unwind_silent(AssertUnwindSafe(|| iter.next()));
                    match result {
                        Ok(Some(error)) => {
                            let ruby_error = to_ruby_error_value(
                                ruby,
                                error,
                                Some(InstanceRoot::Object(node)),
                                rb_self.mask.as_deref(),
                            )?;
                            ruby.yield_value::<Value, Value>(ruby_error)?;
                        }
                        Ok(None) => break,
                        Err(err) => return Err(handle_callback_panic(ruby, err)),
                    }
                }
                return Ok(ruby.qnil().as_value());
            }

            let result = catch_unwind_silent(AssertUnwindSafe(|| {
                rb_self.validator.iter_errors(node).collect::<Vec<_>>()
            }));
            match result {
                Ok(errors) => {
                    let arr = ruby.ary_new_capa(errors.len());
                    for error in errors {
                        arr.push(to_ruby_error_value(
                            ruby,
                            error,
                            Some(InstanceRoot::Object(node)),
                            rb_self.mask.as_deref(),
                        )?)?;
                    }
                    Ok(arr.as_value())
                }
                Err(err) => Err(handle_callback_panic(ruby, err)),
            }
        })
    }

    fn evaluate(ruby: &Ruby, rb_self: &Self, instance: Value) -> Result<Evaluation, Error> {
        surface_pending_errors(instance, |node| {
            let _scope = KeywordCauseScope::enter();
            let result = catch_unwind_silent(AssertUnwindSafe(|| rb_self.validator.evaluate(node)));
            match result {
                Ok(output) => Ok(Evaluation::new(output, rb_self.mask.clone())),
                Err(err) => Err(handle_callback_panic(ruby, err)),
            }
        })
    }

    fn inspect(&self) -> String {
        let draft = match self.validator.draft() {
            jsonschema::Draft::Draft4 => "Draft4",
            jsonschema::Draft::Draft6 => "Draft6",
            jsonschema::Draft::Draft7 => "Draft7",
            jsonschema::Draft::Draft201909 => "Draft201909",
            jsonschema::Draft::Draft202012 => "Draft202012",
            _ => "Unknown",
        };
        format!("#<JSONSchema::{draft}Validator>")
    }
}

/// validator_cls_for(schema) -> Class
///
/// Detect the JSON Schema draft for a schema and return the corresponding validator class.
/// Draft is detected automatically from the `$schema` field. Defaults to Draft202012Validator.
///
///     JSONSchema.validator_cls_for({ "type" => "string" })  # => JSONSchema::Draft202012Validator
///     JSONSchema.validator_cls_for({ "$schema" => "http://json-schema.org/draft-07/schema#" })  # => JSONSchema::Draft7Validator
///
fn validator_cls_for(ruby: &Ruby, schema: Value) -> Result<RClass, Error> {
    let draft = if let Some(hash) = RHash::from_value(schema) {
        if let Ok(uri) = hash.aref::<_, String>(ruby.str_new("$schema")) {
            jsonschema::Draft::from_schema_uri(&uri)
        } else {
            jsonschema::Draft::default()
        }
    } else if let Some(rstring) = RString::from_value(schema) {
        #[allow(unsafe_code)]
        let bytes = unsafe { rstring.as_slice() };
        let value: serde_json::Value = serde_json::from_slice(bytes).map_err(|e| {
            Error::new(
                ruby.exception_arg_error(),
                format!("Invalid JSON string: {e}"),
            )
        })?;
        if let serde_json::Value::Object(map) = &value {
            if let Some(serde_json::Value::String(s)) = map.get("$schema") {
                jsonschema::Draft::from_schema_uri(s)
            } else {
                jsonschema::Draft::default()
            }
        } else {
            jsonschema::Draft::default()
        }
    } else {
        jsonschema::Draft::default()
    };

    let module = ruby.define_module("JSONSchema")?;
    let cls_name = match draft {
        jsonschema::Draft::Draft4 => "Draft4Validator",
        jsonschema::Draft::Draft6 => "Draft6Validator",
        jsonschema::Draft::Draft7 => "Draft7Validator",
        jsonschema::Draft::Draft201909 => "Draft201909Validator",
        jsonschema::Draft::Draft202012 | jsonschema::Draft::Unknown | _ => "Draft202012Validator",
    };
    module.const_get::<&str, RClass>(cls_name)
}

fn validator_for(ruby: &Ruby, args: &[Value]) -> Result<Validator, Error> {
    let parsed_args = scan_args::<(Value,), (), (), (), _, ()>(args)?;
    let (schema,) = parsed_args.required;
    let kw = extract_kwargs_no_draft(ruby, parsed_args.keywords)?;

    let json_schema = to_schema_value(ruby, schema)?;
    let parsed = build_parsed_options::<Magnus>(ruby, kw, None)?;
    let BuiltValidator {
        validator,
        callback_roots,
        compilation_roots,
    } = build_validator(
        ruby,
        parsed.options,
        parsed.registry,
        parsed.retriever,
        parsed.callback_roots,
        parsed.compilation_roots,
        &json_schema,
    )?;
    Ok(Validator {
        validator,
        mask: parsed.mask,
        callback_roots,
        _compilation_roots: compilation_roots,
    })
}

fn validator_map_for(ruby: &Ruby, args: &[Value]) -> Result<validator_map::ValidatorMap, Error> {
    let parsed_args = scan_args::<(Value,), (), (), (), _, ()>(args)?;
    let (schema,) = parsed_args.required;
    let kw = extract_kwargs_no_draft(ruby, parsed_args.keywords)?;

    let json_schema = to_schema_value(ruby, schema)?;
    let parsed = build_parsed_options::<Magnus>(ruby, kw, None)?;
    let callback_roots = parsed.callback_roots;
    let compilation_roots = parsed.compilation_roots;
    let mask = parsed.mask;

    let mut options = match parsed.retriever {
        Some(ret) => parsed.options.with_retriever(ret),
        None => parsed.options,
    };
    if let Some(registry) = parsed.registry {
        options = options.with_registry(registry);
    }

    match catch_callback_exit(|| options.build_map(&json_schema))? {
        Ok(inner) => Ok(validator_map::ValidatorMap {
            inner,
            callback_roots,
            compilation_roots,
            mask,
        }),
        Err(error) => Err(build_error(ruby, &error)),
    }
}

fn validator_at(ruby: &Ruby, args: &[Value]) -> Result<Validator, Error> {
    let parsed_args = scan_args::<(String, String), (), (), (), _, ()>(args)?;
    let (uri, pointer) = parsed_args.required;
    let kw = extract_kwargs_no_draft(ruby, parsed_args.keywords)?;

    let parsed = build_parsed_options::<Magnus>(ruby, kw, None)?;
    let mut options = match parsed.retriever {
        Some(ret) => parsed.options.with_retriever(ret),
        None => parsed.options,
    };
    if let Some(registry) = parsed.registry {
        options = options.with_registry(registry);
    }

    let validator = catch_callback_exit(|| options.build_at(&uri, &pointer))?
        .map_err(|error| build_error(ruby, &error))?;
    Ok(Validator {
        validator,
        mask: parsed.mask,
        callback_roots: parsed.callback_roots,
        _compilation_roots: parsed.compilation_roots,
    })
}

fn bundle(ruby: &Ruby, args: &[Value]) -> Result<Value, Error> {
    let parsed_args = scan_args::<(Value,), (), (), (), _, ()>(args)?;
    let (schema,) = parsed_args.required;
    let kw = extract_kwargs(ruby, parsed_args.keywords)?;

    let json_schema = to_schema_value(ruby, schema)?;
    let parsed = build_parsed_options::<Magnus>(ruby, kw, None)?;
    let mut options = match parsed.retriever {
        Some(ret) => parsed.options.with_retriever(ret),
        None => parsed.options,
    };
    if let Some(registry) = parsed.registry {
        options = options.with_registry(registry);
    }
    match catch_callback_exit(|| options.bundle(&json_schema))? {
        Ok(bundled) => ser::value_to_ruby(ruby, &bundled),
        Err(e @ jsonschema::ReferencingError::Unretrievable { .. }) => {
            Err(referencing_error(ruby, e.to_string()))
        }
        Err(e) => Err(Error::new(ruby.exception_runtime_error(), e.to_string())),
    }
}

fn dereference(ruby: &Ruby, args: &[Value]) -> Result<Value, Error> {
    let parsed_args = scan_args::<(Value,), (), (), (), _, ()>(args)?;
    let (schema,) = parsed_args.required;
    let kw = extract_kwargs(ruby, parsed_args.keywords)?;

    let json_schema = to_schema_value(ruby, schema)?;
    let parsed = build_parsed_options::<Magnus>(ruby, kw, None)?;
    let mut options = match parsed.retriever {
        Some(ret) => parsed.options.with_retriever(ret),
        None => parsed.options,
    };
    if let Some(registry) = parsed.registry {
        options = options.with_registry(registry);
    }
    match catch_callback_exit(|| options.dereference(&json_schema))? {
        Ok(result) => ser::value_to_ruby(ruby, &result),
        Err(e @ jsonschema::ReferencingError::Unretrievable { .. }) => {
            Err(referencing_error(ruby, e.to_string()))
        }
        Err(e) => Err(Error::new(ruby.exception_runtime_error(), e.to_string())),
    }
}

/// to_string(object) -> String
///
/// Serialize a Ruby value to canonical JSON.
///
/// Main use case: deduplicating equivalent JSON Schemas using a stable string form.
fn canonical_json_to_string(ruby: &Ruby, object: Value) -> Result<String, Error> {
    to_canonical_string(ruby, object)
}

fn is_valid(ruby: &Ruby, args: &[Value]) -> Result<bool, Error> {
    let parsed_args = scan_args::<(Value, Value), (), (), (), _, ()>(args)?;
    let (schema, instance) = parsed_args.required;
    let kw = extract_kwargs(ruby, parsed_args.keywords)?;

    let json_schema = to_schema_value(ruby, schema)?;
    let parsed = build_parsed_options::<Magnus>(ruby, kw, None)?;
    let BuiltValidator {
        validator,
        compilation_roots: _compilation_roots,
        ..
    } = build_validator(
        ruby,
        parsed.options,
        parsed.registry,
        parsed.retriever,
        parsed.callback_roots,
        parsed.compilation_roots,
        &json_schema,
    )?;

    surface_pending_errors(instance, |node| {
        catch_unwind_silent(AssertUnwindSafe(|| validator.is_valid(node)))
            .map_err(|err| handle_callback_panic(ruby, err))
    })
}

fn validate(ruby: &Ruby, args: &[Value]) -> Result<(), Error> {
    let _scope = KeywordCauseScope::enter();
    let parsed_args = scan_args::<(Value, Value), (), (), (), _, ()>(args)?;
    let (schema, instance) = parsed_args.required;
    let kw = extract_kwargs(ruby, parsed_args.keywords)?;

    let json_schema = to_schema_value(ruby, schema)?;
    let parsed = build_parsed_options::<Magnus>(ruby, kw, None)?;
    let BuiltValidator {
        validator,
        compilation_roots: _compilation_roots,
        ..
    } = build_validator(
        ruby,
        parsed.options,
        parsed.registry,
        parsed.retriever,
        parsed.callback_roots,
        parsed.compilation_roots,
        &json_schema,
    )?;

    surface_pending_errors(instance, |node| {
        match catch_unwind_silent(AssertUnwindSafe(|| validator.validate(node))) {
            Ok(Ok(())) => Ok(()),
            Ok(Err(error)) => Err(raise_validation_error(
                ruby,
                error,
                Some(InstanceRoot::Object(node)),
                parsed.mask.as_deref(),
            )),
            Err(err) => Err(handle_callback_panic(ruby, err)),
        }
    })
}

fn each_error(ruby: &Ruby, args: &[Value]) -> Result<Value, Error> {
    let _scope = KeywordCauseScope::enter();
    let parsed_args = scan_args::<(Value, Value), (), (), (), _, ()>(args)?;
    let (schema, instance) = parsed_args.required;
    let kw = extract_kwargs(ruby, parsed_args.keywords)?;

    let json_schema = to_schema_value(ruby, schema)?;
    let parsed = build_parsed_options::<Magnus>(ruby, kw, None)?;
    let BuiltValidator {
        validator,
        compilation_roots: _compilation_roots,
        ..
    } = build_validator(
        ruby,
        parsed.options,
        parsed.registry,
        parsed.retriever,
        parsed.callback_roots,
        parsed.compilation_roots,
        &json_schema,
    )?;

    surface_pending_errors(instance, |node| {
        if ruby.block_given() {
            // Lazy path: yield errors one at a time to the block. Building the iterator
            // validates, which can run Ruby callbacks.
            let mut iter = catch_unwind_silent(AssertUnwindSafe(|| validator.iter_errors(node)))
                .map_err(|err| handle_callback_panic(ruby, err))?;
            loop {
                match catch_unwind_silent(AssertUnwindSafe(|| iter.next())) {
                    Ok(Some(error)) => {
                        let ruby_error = to_ruby_error_value(
                            ruby,
                            error,
                            Some(InstanceRoot::Object(node)),
                            parsed.mask.as_deref(),
                        )?;
                        ruby.yield_value::<Value, Value>(ruby_error)?;
                    }
                    Ok(None) => break,
                    Err(err) => return Err(handle_callback_panic(ruby, err)),
                }
            }
            return Ok(ruby.qnil().as_value());
        }

        match catch_unwind_silent(AssertUnwindSafe(|| {
            validator.iter_errors(node).collect::<Vec<_>>()
        })) {
            Ok(errors) => {
                let arr = ruby.ary_new_capa(errors.len());
                for error in errors {
                    arr.push(to_ruby_error_value(
                        ruby,
                        error,
                        Some(InstanceRoot::Object(node)),
                        parsed.mask.as_deref(),
                    )?)?;
                }
                Ok(arr.as_value())
            }
            Err(err) => Err(handle_callback_panic(ruby, err)),
        }
    })
}

fn evaluate(ruby: &Ruby, args: &[Value]) -> Result<Evaluation, Error> {
    let _scope = KeywordCauseScope::enter();
    let parsed_args = scan_args::<(Value, Value), (), (), (), _, ()>(args)?;
    let (schema, instance) = parsed_args.required;
    let kw = extract_kwargs(ruby, parsed_args.keywords)?;

    let json_schema = to_schema_value(ruby, schema)?;
    let parsed = build_parsed_options::<Magnus>(ruby, kw, None)?;
    let mask = parsed.mask;
    let BuiltValidator {
        validator,
        compilation_roots: _compilation_roots,
        ..
    } = build_validator(
        ruby,
        parsed.options,
        parsed.registry,
        parsed.retriever,
        parsed.callback_roots,
        parsed.compilation_roots,
        &json_schema,
    )?;

    surface_pending_errors(instance, |node| {
        match catch_unwind_silent(AssertUnwindSafe(|| validator.evaluate(node))) {
            Ok(output) => Ok(Evaluation::new(output, mask)),
            Err(err) => Err(handle_callback_panic(ruby, err)),
        }
    })
}

macro_rules! define_draft_validator {
    ($name:ident, $class_name:expr, $draft:expr) => {
        #[derive(magnus::TypedData)]
        #[magnus(class = $class_name, free_immediately, size, mark)]
        pub struct $name {
            inner: Validator,
        }

        impl DataTypeFunctions for $name {
            fn mark(&self, marker: &magnus::gc::Marker) {
                self.inner.mark_callback_roots(marker);
            }
        }

        impl $name {
            fn new_impl(ruby: &Ruby, args: &[Value]) -> Result<Self, Error> {
                let parsed_args = scan_args::<(Value,), (), (), (), _, ()>(args)?;
                let (schema,) = parsed_args.required;
                let kw = extract_kwargs_no_draft(ruby, parsed_args.keywords)?;

                let json_schema = to_schema_value(ruby, schema)?;
                let parsed = build_parsed_options::<Magnus>(ruby, kw, Some($draft))?;
                let BuiltValidator {
                    validator,
                    callback_roots,
                    compilation_roots,
                } = build_validator(
                    ruby,
                    parsed.options,
                    parsed.registry,
                    parsed.retriever,
                    parsed.callback_roots,
                    parsed.compilation_roots,
                    &json_schema,
                )?;
                Ok($name {
                    inner: Validator {
                        validator,
                        mask: parsed.mask,
                        callback_roots,
                        _compilation_roots: compilation_roots,
                    },
                })
            }

            fn is_valid(ruby: &Ruby, rb_self: &Self, instance: Value) -> Result<bool, Error> {
                Validator::is_valid(ruby, &rb_self.inner, instance)
            }

            fn validate(ruby: &Ruby, rb_self: &Self, instance: Value) -> Result<(), Error> {
                Validator::validate(ruby, &rb_self.inner, instance)
            }

            fn iter_errors(ruby: &Ruby, rb_self: &Self, instance: Value) -> Result<Value, Error> {
                Validator::iter_errors(ruby, &rb_self.inner, instance)
            }

            fn evaluate(ruby: &Ruby, rb_self: &Self, instance: Value) -> Result<Evaluation, Error> {
                Validator::evaluate(ruby, &rb_self.inner, instance)
            }

            fn inspect(&self) -> String {
                self.inner.inspect()
            }
        }
    };
}

define_draft_validator!(
    Draft4Validator,
    "JSONSchema::Draft4Validator",
    jsonschema::Draft::Draft4
);
define_draft_validator!(
    Draft6Validator,
    "JSONSchema::Draft6Validator",
    jsonschema::Draft::Draft6
);
define_draft_validator!(
    Draft7Validator,
    "JSONSchema::Draft7Validator",
    jsonschema::Draft::Draft7
);
define_draft_validator!(
    Draft201909Validator,
    "JSONSchema::Draft201909Validator",
    jsonschema::Draft::Draft201909
);
define_draft_validator!(
    Draft202012Validator,
    "JSONSchema::Draft202012Validator",
    jsonschema::Draft::Draft202012
);

// A Ruby string holds JSON text; anything else is read in place.
fn json_text_schema(schema: Value) -> Option<serde_json::Value> {
    let rstring = RString::from_value(schema)?;
    #[allow(unsafe_code)]
    let bytes = unsafe { rstring.as_slice() };
    serde_json::from_slice(bytes).ok()
}

// Checks against a compiled-in meta-schema, reading the Ruby object in place; `None` when `$schema`
// names none of them.
fn compiled_meta_is_valid(schema: Value) -> Option<Result<bool, Error>> {
    #[allow(unsafe_code)]
    let node = RbNode::new(schema.as_raw());
    match jsonschema::meta::magnus::draft_of(node) {
        jsonschema::Draft::Unknown => None,
        draft => Some(jsonschema::meta::magnus::is_valid_fn(draft)(&schema)),
    }
}

fn compiled_meta_validate(
    schema: &Value,
) -> Option<Result<Result<(), jsonschema::ValidationError<'_>>, Error>> {
    #[allow(unsafe_code)]
    let node = RbNode::new(schema.as_raw());
    match jsonschema::meta::magnus::draft_of(node) {
        jsonschema::Draft::Unknown => None,
        draft => Some(jsonschema::meta::magnus::validate_fn(draft)(schema)),
    }
}

// A meta-schema outside the bundled drafts is fetched, which other Ruby threads must not wait for.
fn meta_validate_json(schema: &serde_json::Value) -> Result<(), jsonschema::ValidationError<'_>> {
    match jsonschema::Draft::default().detect(schema) {
        jsonschema::Draft::Unknown => without_gvl(|| jsonschema::meta::validate(schema)),
        _ => jsonschema::meta::validate(schema),
    }
}

fn meta_result_to_bool(
    ruby: &Ruby,
    result: Result<(), jsonschema::ValidationError<'_>>,
) -> Result<bool, Error> {
    match result {
        Ok(()) => Ok(true),
        Err(error) => {
            if let jsonschema::error::ValidationErrorKind::Referencing(err) = error.kind() {
                return Err(referencing_error(ruby, err.to_string()));
            }
            Ok(false)
        }
    }
}

fn meta_is_valid(ruby: &Ruby, args: &[Value]) -> Result<bool, Error> {
    use magnus::scan_args::get_kwargs;
    let parsed_args = scan_args::<(Value,), (), (), (), _, ()>(args)?;
    let (schema,) = parsed_args.required;
    let kw: magnus::scan_args::KwArgs<(), (Option<Option<&Registry>>,), ()> =
        get_kwargs(parsed_args.keywords, &[], &[*options::KW_REGISTRY])?;
    let registry = kw.optional.0.flatten();

    if let Some(registry) = registry {
        let json_schema = to_schema_value(ruby, schema)?;
        let result = jsonschema::meta::options()
            .with_registry(registry.inner.as_ref())
            .validate(&json_schema);
        return meta_result_to_bool(ruby, result);
    }
    if let Some(json_schema) = json_text_schema(schema) {
        return meta_result_to_bool(ruby, meta_validate_json(&json_schema));
    }
    surface_pending_errors(schema, |node| {
        if let Some(result) = compiled_meta_is_valid(schema) {
            return result;
        }
        // Values with no JSON form are read in place: they fail only where the meta-schema reads them.
        if let Ok(json_schema) = to_value(ruby, schema) {
            return meta_result_to_bool(ruby, meta_validate_json(&json_schema));
        }
        match jsonschema::meta::is_valid_for::<Magnus>(node) {
            Ok(valid) => Ok(valid),
            Err(error) => meta_result_to_bool(ruby, Err(error)),
        }
    })
}

fn meta_validate(ruby: &Ruby, args: &[Value]) -> Result<(), Error> {
    use magnus::scan_args::get_kwargs;
    let parsed_args = scan_args::<(Value,), (), (), (), _, ()>(args)?;
    let (schema,) = parsed_args.required;
    let kw: magnus::scan_args::KwArgs<(), (Option<Option<&Registry>>,), ()> =
        get_kwargs(parsed_args.keywords, &[], &[*options::KW_REGISTRY])?;
    let registry = kw.optional.0.flatten();

    let raise = |error: jsonschema::ValidationError<'_>| {
        if let jsonschema::error::ValidationErrorKind::Referencing(err) = error.kind() {
            return referencing_error(ruby, err.to_string());
        }
        #[allow(unsafe_code)]
        let node = RbNode::new(schema.as_raw());
        raise_validation_error(ruby, error, Some(InstanceRoot::Object(node)), None)
    };
    if let Some(registry) = registry {
        let json_schema = to_schema_value(ruby, schema)?;
        return jsonschema::meta::options()
            .with_registry(registry.inner.as_ref())
            .validate(&json_schema)
            .map_err(raise);
    }
    if let Some(json_schema) = json_text_schema(schema) {
        return meta_validate_json(&json_schema).map_err(raise);
    }
    surface_pending_errors(schema, |node| {
        if let Some(result) = compiled_meta_validate(&schema) {
            return result?.map_err(raise);
        }
        // Values with no JSON form are read in place: they fail only where the meta-schema reads them.
        if let Ok(json_schema) = to_value(ruby, schema) {
            return meta_validate_json(&json_schema).map_err(raise);
        }
        jsonschema::meta::validate_for::<Magnus>(node).map_err(raise)
    })
}

// ValidationError instance methods (defined from Rust, called on exception instances)

fn validation_error_to_s(ruby: &Ruby, rb_self: Value) -> Result<Value, Error> {
    let obj = RObject::from_value(rb_self).ok_or_else(|| {
        Error::new(
            Ruby::get().expect("Ruby").exception_type_error(),
            "expected object",
        )
    })?;
    let message: Value = obj.ivar_get(*ID_AT_MESSAGE)?;
    if message.is_nil() {
        ruby.call_super(())
    } else {
        Ok(message)
    }
}

fn validation_error_inspect(_ruby: &Ruby, rb_self: Value) -> Result<String, Error> {
    let msg: String = rb_self.funcall("to_s", ())?;
    Ok(format!("#<JSONSchema::ValidationError: {msg}>"))
}

fn validation_error_eq(ruby: &Ruby, rb_self: Value, other: Value) -> Result<bool, Error> {
    let exc_class = ruby.get_inner(&VALIDATION_ERROR_CLASS);
    let other_obj = match RObject::from_value(other) {
        Some(obj) if obj.is_kind_of(exc_class) => obj,
        _ => return Ok(false),
    };
    let self_obj = RObject::from_value(rb_self)
        .ok_or_else(|| Error::new(ruby.exception_type_error(), "expected object"))?;

    let self_key = ruby.ary_new_capa(3);
    self_key.push(self_obj.ivar_get::<_, Value>(*ID_AT_MESSAGE)?)?;
    self_key.push(self_obj.ivar_get::<_, Value>(*ID_AT_SCHEMA_PATH)?)?;
    self_key.push(self_obj.ivar_get::<_, Value>(*ID_AT_INSTANCE_PATH)?)?;

    let other_key = ruby.ary_new_capa(3);
    other_key.push(other_obj.ivar_get::<_, Value>(*ID_AT_MESSAGE)?)?;
    other_key.push(other_obj.ivar_get::<_, Value>(*ID_AT_SCHEMA_PATH)?)?;
    other_key.push(other_obj.ivar_get::<_, Value>(*ID_AT_INSTANCE_PATH)?)?;

    self_key.funcall("==", (other_key,))
}

fn validation_error_hash(ruby: &Ruby, rb_self: Value) -> Result<Value, Error> {
    let obj = RObject::from_value(rb_self)
        .ok_or_else(|| Error::new(ruby.exception_type_error(), "expected object"))?;
    let arr = ruby.ary_new_capa(3);
    arr.push(obj.ivar_get::<_, Value>(*ID_AT_MESSAGE)?)?;
    arr.push(obj.ivar_get::<_, Value>(*ID_AT_SCHEMA_PATH)?)?;
    arr.push(obj.ivar_get::<_, Value>(*ID_AT_INSTANCE_PATH)?)?;
    arr.funcall("hash", ())
}

#[magnus::init(name = "jsonschema_rb")]
fn init(ruby: &Ruby) -> Result<(), Error> {
    // Silence panic output inside `catch_unwind_silent`, which wraps every validation call; other
    // panics keep the default output.
    let default_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let suppress = SUPPRESS_PANIC_OUTPUT.with(|flag| *flag.borrow());
        if !suppress {
            default_hook(info);
        }
    }));

    let module = ruby.define_module("JSONSchema")?;

    // ValidationError < StandardError
    let validation_error_class =
        module.define_error("ValidationError", ruby.exception_standard_error())?;
    let validation_error_rclass =
        RClass::from_value(validation_error_class.as_value()).expect("ExceptionClass is an RClass");
    for sym_id in [
        &*ID_SYM_MESSAGE,
        &*ID_SYM_VERBOSE_MESSAGE,
        &*ID_SYM_INSTANCE_PATH,
        &*ID_SYM_SCHEMA_PATH,
        &*ID_SYM_EVALUATION_PATH,
        &*ID_SYM_KIND,
        &*ID_SYM_INSTANCE,
        &*ID_SYM_INSTANCE_PATH_POINTER,
        &*ID_SYM_SCHEMA_PATH_POINTER,
        &*ID_SYM_EVALUATION_PATH_POINTER,
        &*ID_SYM_ABSOLUTE_KEYWORD_LOCATION,
    ] {
        let _: Value = validation_error_rclass.funcall("attr_reader", (sym_id.to_symbol(),))?;
    }
    validation_error_rclass.define_method("message", method!(validation_error_to_s, 0))?;
    validation_error_rclass.define_method("to_s", method!(validation_error_to_s, 0))?;
    validation_error_rclass.define_method("inspect", method!(validation_error_inspect, 0))?;
    validation_error_rclass.define_method("==", method!(validation_error_eq, 1))?;
    validation_error_rclass.define_alias("eql?", "==")?;
    validation_error_rclass.define_method("hash", method!(validation_error_hash, 0))?;

    // ReferencingError < StandardError
    module.define_error("ReferencingError", ruby.exception_standard_error())?;

    // Module-level functions
    module.define_singleton_method("validator_cls_for", function!(validator_cls_for, 1))?;
    module.define_singleton_method("validator_for", function!(validator_for, -1))?;
    module.define_singleton_method("validator_map_for", function!(validator_map_for, -1))?;
    module.define_singleton_method("validator_at", function!(validator_at, -1))?;
    module.define_singleton_method("bundle", function!(bundle, -1))?;
    module.define_singleton_method("dereference", function!(dereference, -1))?;
    module.define_singleton_method("valid?", function!(is_valid, -1))?;
    module.define_singleton_method("validate!", function!(validate, -1))?;
    module.define_singleton_method("each_error", function!(each_error, -1))?;
    module.define_singleton_method("evaluate", function!(evaluate, -1))?;

    canonical::init_canonical(ruby, &module)?;

    // Validator class
    json_text::define_class(ruby, &module)?;
    let validator_class = module.define_class("Validator", ruby.class_object())?;
    validator_class.define_method("valid?", method!(Validator::is_valid, 1))?;
    validator_class.define_method("validate!", method!(Validator::validate, 1))?;
    validator_class.define_method("each_error", method!(Validator::iter_errors, 1))?;
    validator_class.define_method("evaluate", method!(Validator::evaluate, 1))?;
    validator_class.define_method("inspect", method!(Validator::inspect, 0))?;

    // Draft-specific validators
    macro_rules! define_draft_class {
        ($ruby:expr, $module:expr, $name:ident, $class_str:expr, $superclass:expr) => {
            let cls = $module.define_class($class_str, $superclass)?;
            cls.define_singleton_method("new", function!($name::new_impl, -1))?;
            cls.define_method("valid?", method!($name::is_valid, 1))?;
            cls.define_method("validate!", method!($name::validate, 1))?;
            cls.define_method("each_error", method!($name::iter_errors, 1))?;
            cls.define_method("evaluate", method!($name::evaluate, 1))?;
            cls.define_method("inspect", method!($name::inspect, 0))?;
        };
    }

    define_draft_class!(
        ruby,
        module,
        Draft4Validator,
        "Draft4Validator",
        validator_class
    );
    define_draft_class!(
        ruby,
        module,
        Draft6Validator,
        "Draft6Validator",
        validator_class
    );
    define_draft_class!(
        ruby,
        module,
        Draft7Validator,
        "Draft7Validator",
        validator_class
    );
    define_draft_class!(
        ruby,
        module,
        Draft201909Validator,
        "Draft201909Validator",
        validator_class
    );
    define_draft_class!(
        ruby,
        module,
        Draft202012Validator,
        "Draft202012Validator",
        validator_class
    );

    // Internal implementation detail for shared validator behavior.
    let _: Value = module.funcall("private_constant", ("Validator",))?;

    module.const_set("Draft4", 4u8)?;
    module.const_set("Draft6", 6u8)?;
    module.const_set("Draft7", 7u8)?;
    module.const_set("Draft201909", 19u8)?;
    module.const_set("Draft202012", 20u8)?;

    evaluation::define_class(ruby, &module)?;
    registry::define_class(ruby, &module)?;
    error_kind::define_class(ruby, &module)?;
    options::define_classes(ruby, &module)?;
    validator_map::define_class(ruby, &module)?;

    let meta_module = module.define_module("Meta")?;
    meta_module.define_singleton_method("valid?", function!(meta_is_valid, -1))?;
    meta_module.define_singleton_method("validate!", function!(meta_validate, -1))?;

    Ok(())
}
