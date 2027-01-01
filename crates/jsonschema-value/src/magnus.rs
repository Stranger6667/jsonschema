//! Validating native Ruby objects.
//!
//! Nodes borrow the root instance, which the caller's Ruby frame keeps alive for the whole call.
#![allow(unsafe_code)]
// Ruby's FFI lengths are `c_long`; the conversions are bounded by the container.
#![allow(
    clippy::cast_sign_loss,
    clippy::cast_possible_truncation,
    clippy::cast_possible_wrap,
    clippy::elidable_lifetime_names
)]

use std::{
    borrow::Cow,
    cell::{Cell, RefCell},
    collections::BTreeMap,
    ffi::CStr,
    hash::{Hash, Hasher},
    marker::PhantomData,
    ops::ControlFlow,
    os::raw::c_long,
    str::FromStr,
    sync::{
        atomic::{AtomicUsize, Ordering},
        Mutex, PoisonError,
    },
};

use ::magnus::{
    rb_sys::FromRawValue as _,
    value::{LazyId, ReprValue as _},
    Value as MagnusValue,
};
use ahash::{AHashMap, AHashSet, AHasher};
use rb_sys::{
    rb_ary_entry, rb_ary_new_capa, rb_ary_store, rb_ascii8bit_encoding, rb_big2str, rb_enc_get,
    rb_enc_str_coderange, rb_fiber_current, rb_float_value, rb_gc_count,
    rb_gc_register_mark_object, rb_hash_foreach, rb_hash_lookup2, rb_hash_size, rb_id2sym,
    rb_intern3, rb_obj_class, rb_obj_id, rb_obj_is_kind_of, rb_sym2str, rb_usascii_encoding,
    rb_utf8_encoding, rb_utf8_str_new, ruby_coderange_type, ruby_value_type, special_consts, VALUE,
};
use serde_json::{Map, Number, Value};

use crate::{
    cmp, types::JsonType, unique::hash_number, Array, Json, JsonNumber, Node, NodeIdentity, Object,
};

/// Depth cap for the walks that materialize a node. A self-referential instance has no bottom, so
/// they stop here and report instead of overflowing the stack.
const RECURSION_LIMIT: u16 = 255;

pub struct Magnus;

static PREPARED_KEYS: Mutex<Option<AHashMap<Box<str>, PreparedKey>>> = Mutex::new(None);

/// A property name in both the forms a Ruby hash may key on.
#[derive(Clone, Copy)]
pub struct PreparedKey {
    string: VALUE,
    symbol: VALUE,
}

impl Magnus {
    /// The text of a `String`, or `None` when it is not UTF-8.
    #[doc(hidden)]
    #[must_use]
    pub fn utf8_text(string: ::magnus::RString) -> Option<String> {
        let value = ::magnus::rb_sys::AsRawValue::as_raw(string);
        // SAFETY: the string outlives the copy, and nothing between runs Ruby code
        let bytes = unsafe { string.as_slice() };
        let text = std::str::from_utf8(bytes).ok()?;
        (is_ascii_only(value) || holds_utf8(value)).then(|| text.to_owned())
    }
}

impl Json for Magnus {
    type Node<'a> = RbNode<'a>;
    type PreparedKey = PreparedKey;
    // Nothing to reuse: the node has to be a Ruby string, and one held across `f` must be a fresh
    // object so the GC sees it on the stack rather than in a buffer the collector never scans.
    type StringBuffer = ();

    fn with_string_node<T>((): &mut (), string: &str, f: impl FnOnce(RbNode<'_>) -> T) -> T {
        f(string_node(string))
    }

    fn forget_errors() {
        drop(take_pending_error());
    }

    fn prepare_key(key: &str) -> PreparedKey {
        let mut cache = PREPARED_KEYS.lock().unwrap_or_else(PoisonError::into_inner);
        let cache = cache.get_or_insert_with(AHashMap::new);
        if let Some(prepared) = cache.get(key) {
            return *prepared;
        }
        // Ruby may read through the pointer even for an empty name, and that of an empty `str` can dangle.
        let bytes = if key.is_empty() {
            c"".as_ptr()
        } else {
            key.as_ptr().cast()
        };
        // Interning raw bytes assumes US-ASCII and raises above that range, so name the encoding.
        let id = unsafe { rb_intern3(bytes, key.len() as c_long, rb_utf8_encoding()) };
        let symbol = unsafe { rb_id2sym(id) };
        let string = unsafe { rb_sym2str(symbol) };
        // Pin the name: compaction would otherwise move it out from under the raw `VALUE` held
        // here. The cache bounds the pin list by the number of distinct property names.
        unsafe { rb_gc_register_mark_object(string) };
        let prepared = PreparedKey { string, symbol };
        cache.insert(key.into(), prepared);
        prepared
    }
}

#[derive(Clone, Copy)]
pub struct RbNode<'a> {
    value: VALUE,
    marker: PhantomData<&'a ()>,
}

impl<'a> RbNode<'a> {
    #[must_use]
    pub fn new(value: VALUE) -> Self {
        RbNode {
            value,
            marker: PhantomData,
        }
    }

    /// The object itself, for handing back to Ruby.
    #[must_use]
    pub fn raw(self) -> VALUE {
        self.value
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Null,
    True,
    False,
    Fixnum,
    Bignum,
    Float,
    Str,
    Symbol,
    Array,
    Hash,
    Decimal,
    Unsupported,
}

// Measured: without the forced inline the classifier costs ~6% on object-heavy validation,
// because each caller re-tests the tag it already narrowed.
#[allow(clippy::inline_always)]
#[inline(always)]
fn value_kind(value: VALUE) -> Kind {
    match unsafe { rb_sys::RB_TYPE(value) } {
        ruby_value_type::RUBY_T_NIL => Kind::Null,
        ruby_value_type::RUBY_T_TRUE => Kind::True,
        ruby_value_type::RUBY_T_FALSE => Kind::False,
        ruby_value_type::RUBY_T_FIXNUM => Kind::Fixnum,
        ruby_value_type::RUBY_T_BIGNUM => Kind::Bignum,
        ruby_value_type::RUBY_T_FLOAT => Kind::Float,
        ruby_value_type::RUBY_T_STRING => Kind::Str,
        ruby_value_type::RUBY_T_SYMBOL => Kind::Symbol,
        ruby_value_type::RUBY_T_ARRAY => Kind::Array,
        ruby_value_type::RUBY_T_HASH => Kind::Hash,
        ruby_value_type::RUBY_T_DATA if is_big_decimal(value) => Kind::Decimal,
        _ => Kind::Unsupported,
    }
}

fn is_undef(value: VALUE) -> bool {
    value == special_consts::Qundef as VALUE
}

// `BigDecimal` is absent until the library is required; a value of that class cannot exist before
// then, so an unresolved lookup is retried rather than cached as absent.
static BIG_DECIMAL: AtomicUsize = AtomicUsize::new(0);

fn is_big_decimal(value: VALUE) -> bool {
    let mut class = BIG_DECIMAL.load(Ordering::Relaxed);
    if class == 0 {
        let ruby = ::magnus::Ruby::get().expect("Ruby VM should be initialized");
        let resolved = ruby
            .eval::<::magnus::Value>("defined?(BigDecimal) && BigDecimal")
            .expect("`defined?` cannot raise");
        let raw = ::magnus::rb_sys::AsRawValue::as_raw(resolved);
        if raw == special_consts::Qnil as VALUE || raw == special_consts::Qfalse as VALUE {
            return false;
        }
        // Pin the class: compaction moves it, and the cache below holds a raw `VALUE`.
        unsafe { rb_gc_register_mark_object(raw) };
        BIG_DECIMAL.store(raw as usize, Ordering::Relaxed);
        class = raw as usize;
    }
    unsafe { rb_obj_is_kind_of(value, class as VALUE) != special_consts::Qfalse as VALUE }
}

// Errors an accessor cannot return, since the contract is infallible.
pub enum PendingError {
    Type(String),
    Encoding(String),
    Argument(String),
}

impl From<PendingError> for ::magnus::Error {
    fn from(error: PendingError) -> Self {
        let ruby = ::magnus::Ruby::get().expect("Ruby VM should be initialized");
        match error {
            PendingError::Type(message) => Self::new(ruby.exception_type_error(), message),
            PendingError::Encoding(message) => Self::new(ruby.exception_encoding_error(), message),
            PendingError::Argument(message) => Self::new(ruby.exception_arg_error(), message),
        }
    }
}

thread_local! {
    // By fiber: calls nest within one fiber, but a call suspended in an `Enumerator` ends in any
    // order with the calls of other fibers.
    static PENDING_ERRORS: RefCell<BTreeMap<VALUE, PendingError>> =
        const { RefCell::new(BTreeMap::new()) };
    // Whether `PENDING_ERRORS` holds any. Every call checks this several times, and almost none
    // records an error.
    static HAS_PENDING_ERRORS: Cell<bool> = const { Cell::new(false) };
}

// The object id: compaction moves the fiber itself, and a new fiber may reuse a collected one's
// address.
fn current_fiber() -> VALUE {
    unsafe { rb_obj_id(rb_fiber_current()) }
}

fn record(error: PendingError) {
    let fiber = current_fiber();
    PENDING_ERRORS.with(|errors| {
        errors.borrow_mut().entry(fiber).or_insert(error);
    });
    HAS_PENDING_ERRORS.set(true);
}

fn record_unsupported(value: VALUE) {
    record(PendingError::Type(format!(
        "Unsupported type: '{}'",
        class_name(value)
    )));
}

fn record_unusable_key(value: VALUE) {
    record(PendingError::Type(format!(
        "Hash keys must be strings or symbols. Got '{}'",
        class_name(value)
    )));
}

fn record_depth() {
    record(PendingError::Argument(format!(
        "Exceeded maximum nesting depth ({RECURSION_LIMIT})"
    )));
}

fn class_name(value: VALUE) -> String {
    let class = unsafe { rb_obj_class(value) };
    let name = unsafe { rb_sys::rb_class2name(class) };
    if name.is_null() {
        return String::new();
    }
    unsafe { CStr::from_ptr(name) }
        .to_string_lossy()
        .into_owned()
}

/// Take the error recorded while inspecting an instance, if any.
#[inline]
#[must_use]
pub fn take_pending_error() -> Option<PendingError> {
    if HAS_PENDING_ERRORS.get() {
        remove_pending_error()
    } else {
        None
    }
}

#[cold]
fn remove_pending_error() -> Option<PendingError> {
    let fiber = current_fiber();
    PENDING_ERRORS.with(|errors| {
        let mut errors = errors.borrow_mut();
        let error = errors.remove(&fiber);
        HAS_PENDING_ERRORS.set(!errors.is_empty());
        error
    })
}

/// RAII scope giving each call its own error slot, so a keyword that re-enters validation cannot
/// consume the outer call's error.
pub struct PendingErrorScope {
    saved: Option<PendingError>,
}

impl PendingErrorScope {
    #[must_use]
    pub fn enter() -> Self {
        Self {
            saved: take_pending_error(),
        }
    }
}

impl Drop for PendingErrorScope {
    fn drop(&mut self) {
        drop(take_pending_error());
        if let Some(error) = self.saved.take() {
            record(error);
        }
    }
}

/// Record the errors reachable from `node` itself.
///
/// Nested ones surface only when a keyword reads that value; scanning the whole instance would cost
/// a full traversal per call.
pub fn probe_root(node: RbNode<'_>) {
    match value_kind(node.value) {
        Kind::Str => drop(str_ref(node.value)),
        // Records when the float is not finite; deeper ones surface where a keyword reads them.
        Kind::Float => {
            let _ = float_of(node.value);
        }
        Kind::Unsupported => record_unsupported(node.value),
        _ => {}
    }
}

/// A fresh string node; the caller keeps it on the stack, where conservative marking pins it.
#[doc(hidden)]
#[must_use]
pub fn string_node<'a>(text: &str) -> RbNode<'a> {
    let value = unsafe { rb_utf8_str_new(text.as_ptr().cast(), text.len() as c_long) };
    RbNode::new(value)
}

/// Whether a node renders its children as named members rather than indices.
#[must_use]
pub fn is_object(node: RbNode<'_>) -> bool {
    value_kind(node.value) == Kind::Hash
}

/// The child at one instance-path segment, for rendering an error's location.
#[must_use]
pub fn child<'a>(node: RbNode<'a>, segment: &str, is_index: bool) -> Option<RbNode<'a>> {
    if is_index {
        let index: usize = segment.parse().ok()?;
        node.as_array()?.elements().nth(index)
    } else {
        node.as_object()?
            .members()
            .find(|(name, _)| name.as_ref() == segment)
            .map(|(_, value)| value)
    }
}

// The bytes of a `String`, borrowed for `'a`. Sound while the object outlives `'a` and is not
// mutated, which holds for anything reachable from the instance the caller pins.
fn str_ref<'a>(value: VALUE) -> Option<&'a str> {
    let bytes = unsafe {
        std::slice::from_raw_parts(
            rb_sys::RSTRING_PTR(value).cast::<u8>(),
            rb_sys::RSTRING_LEN(value) as usize,
        )
    };
    // 7-bit means every byte is ASCII in an ASCII-compatible encoding, hence valid UTF-8.
    if is_ascii_only(value) {
        return Some(unsafe { std::str::from_utf8_unchecked(bytes) });
    }
    let text = std::str::from_utf8(bytes)
        .ok()
        .filter(|_| holds_utf8(value));
    if text.is_none() {
        record(PendingError::Encoding(
            "String is not valid UTF-8".to_owned(),
        ));
    }
    text
}

// Whether non-ASCII bytes of a `String` stand for UTF-8 text. Bytes of a string without an encoding
// of its own are read as they are.
fn holds_utf8(value: VALUE) -> bool {
    let encoding = unsafe { rb_enc_get(value) };
    if encoding == unsafe { rb_utf8_encoding() }
        || encoding == unsafe { rb_ascii8bit_encoding() }
        || encoding == unsafe { rb_usascii_encoding() }
    {
        return true;
    }
    // Variants such as `UTF8-MAC` share the bytes
    unsafe { CStr::from_ptr((*encoding).name) }
        .to_bytes()
        .starts_with(b"UTF8")
}

fn is_ascii_only(value: VALUE) -> bool {
    let coderange = unsafe { rb_enc_str_coderange(value) };
    coderange == ruby_coderange_type::RUBY_ENC_CODERANGE_7BIT as i32
}

// A symbol's name is the interned string the symbol table pins.
fn symbol_str<'a>(value: VALUE) -> Option<&'a str> {
    str_ref(unsafe { rb_sym2str(value) })
}

fn text_of<'a>(value: VALUE) -> Option<&'a str> {
    match value_kind(value) {
        Kind::Str => str_ref(value),
        Kind::Symbol => symbol_str(value),
        _ => None,
    }
}

// The text of a hash key. A key that has none is recorded.
fn key_text<'a>(key: VALUE) -> Option<&'a str> {
    let text = text_of(key);
    if text.is_none() {
        record_unusable_key(key);
    }
    text
}

// A non-finite float has no JSON form, matching what the eager conversion rejects.
fn float_of(value: VALUE) -> Option<f64> {
    let float = unsafe { rb_float_value(value) };
    if float.is_finite() {
        return Some(float);
    }
    record(PendingError::Argument(
        "Cannot convert NaN or Infinity to JSON".to_owned(),
    ));
    None
}

fn parse_number(text: &str) -> Option<Number> {
    Number::from_str(text).ok()
}

fn big_number(value: VALUE) -> Option<Number> {
    let text = unsafe { rb_big2str(value, 10) };
    let number = parse_number(str_ref(text)?);
    if number.is_none() {
        // Without `arbitrary-precision` a number past `f64` has no representation
        record(PendingError::Argument("Number out of range".to_owned()));
    }
    number
}

static EXPONENT: LazyId = LazyId::new("exponent");
static TO_S: LazyId = LazyId::new("to_s");

/// The largest exponent a `BigDecimal` is written without. `1e1000000000` would take a gigabyte.
const MAX_PLAIN_EXPONENT: u64 = 10_000;

/// The JSON number a `BigDecimal` is written as; `NaN` and infinities have none and give their name.
///
/// # Errors
///
/// Returns the error Ruby raised.
pub fn big_decimal_text(value: MagnusValue) -> Result<String, ::magnus::Error> {
    let exponent: i64 = value.funcall(*EXPONENT, ())?;
    let format = if exponent.unsigned_abs() > MAX_PLAIN_EXPONENT {
        "E"
    } else {
        "F"
    };
    value.funcall(*TO_S, (format,))
}

fn big_decimal_number(value: VALUE) -> Option<Number> {
    let value = unsafe { MagnusValue::from_raw(value) };
    let Ok(text) = big_decimal_text(value) else {
        record(PendingError::Argument(
            "Cannot convert BigDecimal to JSON".to_owned(),
        ));
        return None;
    };
    let number = parse_number(&text);
    if number.is_none() {
        let message = if text
            .trim_start_matches('-')
            .starts_with(|first: char| first.is_ascii_digit())
        {
            "Number out of range"
        } else {
            "Cannot convert BigDecimal NaN or Infinity to JSON"
        };
        record(PendingError::Argument(message.to_owned()));
    }
    number
}

#[derive(Clone, Copy)]
enum NumberKind {
    Fixnum,
    Bignum,
    Float,
    Decimal,
}

/// How a number reads, or `None` when the value has no JSON number form.
///
/// One place, so `is_number` and `as_number` cannot drift apart.
#[inline]
fn number_kind(value: VALUE, kind: Kind) -> Option<NumberKind> {
    match kind {
        // Integers always read; only the float and decimal forms can fail.
        Kind::Fixnum => Some(NumberKind::Fixnum),
        Kind::Bignum => Some(NumberKind::Bignum),
        Kind::Float => float_of(value).is_some().then_some(NumberKind::Float),
        Kind::Decimal => big_decimal_number(value)
            .is_some()
            .then_some(NumberKind::Decimal),
        _ => None,
    }
}

pub struct RbNumber {
    value: VALUE,
    kind: NumberKind,
}

impl RbNumber {
    fn fixnum(&self) -> i64 {
        fixnum_of(self.value)
    }
}

// `FIX2LONG` yields `c_long`, which is 32-bit on Windows. Ruby caps the fixnum range at
// `LONG_MAX / 2`, so the widening never loses a bit; anything wider arrives as a bignum.
fn fixnum_of(value: VALUE) -> i64 {
    unsafe { rb_sys::FIX2LONG(value) as i64 }
}

impl JsonNumber for RbNumber {
    fn as_u64(&self) -> Option<u64> {
        match self.kind {
            NumberKind::Fixnum => u64::try_from(self.fixnum()).ok(),
            NumberKind::Float => None,
            _ => self.to_number().as_u64(),
        }
    }

    fn as_i64(&self) -> Option<i64> {
        match self.kind {
            NumberKind::Fixnum => Some(self.fixnum()),
            NumberKind::Float => None,
            _ => self.to_number().as_i64(),
        }
    }

    fn as_f64(&self) -> Option<f64> {
        match self.kind {
            #[allow(clippy::cast_precision_loss)]
            NumberKind::Fixnum => Some(self.fixnum() as f64),
            NumberKind::Float => Some(unsafe { rb_float_value(self.value) }),
            _ => self.to_number().as_f64(),
        }
    }

    fn as_str(&self) -> Cow<'_, str> {
        match self.kind {
            NumberKind::Fixnum => Cow::Owned(self.fixnum().to_string()),
            // `rb_big2str` builds a fresh string that nothing roots. Copying it before returning
            // is what keeps it safe: no Ruby allocation runs between here and the copy, so no GC
            // can collect or move it in between.
            NumberKind::Bignum => {
                let text = unsafe { rb_big2str(self.value, 10) };
                Cow::Owned(str_ref(text).unwrap_or_default().to_owned())
            }
            _ => Cow::Owned(self.to_number().to_string()),
        }
    }

    fn to_number(&self) -> Cow<'_, Number> {
        number_of(self.value).map_or(Cow::Owned(Number::from(0)), Cow::Owned)
    }

    fn is_integer(&self) -> bool {
        match self.kind {
            NumberKind::Fixnum | NumberKind::Bignum => true,
            NumberKind::Float => {
                let float = unsafe { rb_float_value(self.value) };
                float.fract() == 0.0
            }
            NumberKind::Decimal => crate::types::number_is_integer(&self.to_number()),
        }
    }

    fn is_written_as_integer(&self) -> bool {
        match self.kind {
            NumberKind::Fixnum | NumberKind::Bignum => true,
            // `to_json` writes a `Float` with a fraction or exponent part either way.
            NumberKind::Float => false,
            NumberKind::Decimal => !self.as_str().contains(['.', 'e', 'E']),
        }
    }
}

fn number_of(value: VALUE) -> Option<Number> {
    match value_kind(value) {
        Kind::Fixnum => Some(Number::from(fixnum_of(value))),
        Kind::Float => float_of(value).and_then(crate::numeric::number_from_f64),
        Kind::Bignum => big_number(value),
        Kind::Decimal => big_decimal_number(value),
        _ => None,
    }
}

/// `None` for containers past the depth limit, whose error outranks any result. A value that
/// contains itself twice has 2^255 more nodes to visit there.
fn to_json(value: VALUE, depth: u16) -> Option<Value> {
    let value = match value_kind(value) {
        Kind::Array | Kind::Hash if depth >= RECURSION_LIMIT => {
            record_depth();
            return None;
        }
        Kind::Null => Value::Null,
        Kind::True => Value::Bool(true),
        Kind::False => Value::Bool(false),
        Kind::Fixnum | Kind::Bignum | Kind::Float | Kind::Decimal => {
            number_of(value).map_or(Value::Null, Value::Number)
        }
        Kind::Str | Kind::Symbol => Value::String(text_of(value).unwrap_or_default().to_owned()),
        Kind::Array => {
            let source = raw_elements(value);
            let mut elements = Vec::with_capacity(source.size_hint().0);
            for element in source {
                elements.push(to_json(element, depth + 1)?);
            }
            Value::Array(elements)
        }
        Kind::Hash => {
            let mut map = Map::new();
            for (key, element) in raw_members(value).iter() {
                let Some(name) = key_text(key) else {
                    continue;
                };
                map.insert(name.to_owned(), to_json(element, depth + 1)?);
            }
            Value::Object(map)
        }
        Kind::Unsupported => {
            record_unsupported(value);
            Value::Null
        }
    };
    Some(value)
}

fn raw_elements(value: VALUE) -> impl Iterator<Item = VALUE> {
    let len = unsafe { rb_sys::RARRAY_LEN(value) };
    (0..len).map(move |index| unsafe { rb_sys::rb_ary_entry(value, index) })
}

// Ruby exposes only callback-driven hash iteration, so members are snapshotted. Small snapshots
// live in an inline buffer: it sits on the machine stack, which the GC scans conservatively and
// therefore pins, so the handles stay valid. Larger ones fall back to a Ruby array, since a `Vec`
// would put them on Rust's heap where the GC never looks.
const INLINE_MEMBERS: usize = 16;

// The inline variant is deliberately the large one: boxing it would move the members to Rust's
// heap, where the GC cannot see them.
#[allow(clippy::large_enum_variant)]
enum Members {
    // Small snapshots live on the stack, which the GC scans conservatively and therefore pins.
    Inline {
        pairs: [(VALUE, VALUE); INLINE_MEMBERS],
        len: usize,
    },
    // Anything larger goes in a Ruby array; a `Vec` would sit on Rust's heap, which the GC never
    // scans, so compaction would move the members out from under it.
    Owned {
        entries: VALUE,
        len: usize,
    },
    // The reusable snapshot; releases the slot on drop.
    Shared {
        entries: VALUE,
        len: usize,
    },
}

// One object is often walked repeatedly in a row: every `oneOf` branch re-reads the same members.
// Reusing the last snapshot turns that into one hash walk instead of one per branch.
struct MembersCache {
    hash: VALUE,
    gc_count: usize,
    len: usize,
    // Held by the GC, so compaction updates the members in place instead of invalidating them.
    entries: VALUE,
    busy: bool,
    // The object walked last without the cache. Filling the cache costs more than a stack snapshot,
    // so only a repeat walk fills it; a stale identity only decides whether to fill.
    seen: VALUE,
}

thread_local! {
    static MEMBERS_CACHE: RefCell<Option<MembersCache>> = const { RefCell::new(None) };
}

/// Drop the reusable snapshot, which Ruby code may have invalidated by mutating the object.
///
/// Safe to call while a snapshot is being read: only the identity is cleared, and a refill needs
/// the slot to be free, so the live reader keeps the members it already has.
pub fn invalidate_members_cache() {
    MEMBERS_CACHE.with(|cache| {
        if let Some(cache) = cache.borrow_mut().as_mut() {
            cache.hash = special_consts::Qnil as VALUE;
        }
    });
}

impl Drop for Members {
    fn drop(&mut self) {
        if matches!(self, Members::Shared { .. }) {
            MEMBERS_CACHE.with(|cache| {
                if let Some(cache) = cache.borrow_mut().as_mut() {
                    cache.busy = false;
                }
            });
        }
    }
}

impl Members {
    #[inline]
    fn len(&self) -> usize {
        match self {
            Members::Inline { len, .. }
            | Members::Owned { len, .. }
            | Members::Shared { len, .. } => *len,
        }
    }

    #[inline]
    fn get(&self, index: usize) -> (VALUE, VALUE) {
        let entries = match self {
            Members::Inline { pairs, .. } => return pairs[index],
            Members::Owned { entries, .. } | Members::Shared { entries, .. } => *entries,
        };
        // In bounds: the array was created at its full length and never resized.
        debug_assert!(index * 2 + 1 < unsafe { rb_sys::RARRAY_LEN(entries) } as usize);
        let pairs = unsafe { rb_sys::RARRAY_CONST_PTR(entries) };
        unsafe { (*pairs.add(index * 2), *pairs.add(index * 2 + 1)) }
    }

    fn iter(&self) -> impl Iterator<Item = (VALUE, VALUE)> + '_ {
        (0..self.len()).map(|index| self.get(index))
    }
}

// Fills a `Members` in hash order. Raw pointer because Ruby hands the callback an opaque argument.
struct Collector {
    members: *mut Members,
    index: usize,
}

// `rb_hash_foreach` raises only when the callback mutates the hash; this one does not touch Ruby,
// so it cannot unwind past these frames and needs no `rb_protect`.
unsafe extern "C" fn collect(key: VALUE, value: VALUE, arg: VALUE) -> std::os::raw::c_int {
    let collector = unsafe { &mut *(arg as *mut Collector) };
    let members = unsafe { &mut *collector.members };
    // Stop rather than index past the snapshot: this frame cannot unwind into Ruby, so an
    // out-of-bounds write would abort the process instead of raising.
    if collector.index >= members.len() {
        return 1;
    }
    match members {
        Members::Inline { pairs, .. } => pairs[collector.index] = (key, value),
        Members::Owned { entries, .. } | Members::Shared { entries, .. } => unsafe {
            let base = (collector.index * 2) as isize;
            // Within the length the GC traces, so compaction updates every stored member.
            debug_assert!(base + 1 < rb_sys::RARRAY_LEN(*entries) as isize);
            let slots = rb_sys::RARRAY_CONST_PTR(*entries).cast_mut();
            *slots.offset(base) = key;
            *slots.offset(base + 1) = value;
        },
    }
    collector.index += 1;
    0
}

// Keyed lookup first; a symbol and a string with the same text denote one property, so a miss
// still has to compare text.
fn member_named(hash: VALUE, key: VALUE) -> Option<VALUE> {
    if !matches!(value_kind(key), Kind::Str | Kind::Symbol) {
        record_unusable_key(key);
        return None;
    }
    let undef = special_consts::Qundef as VALUE;
    let found = unsafe { rb_hash_lookup2(hash, key, undef) };
    if !is_undef(found) {
        return Some(found);
    }
    let name = key_text(key)?;
    raw_members(hash)
        .iter()
        .find(|(other, _)| key_text(*other) == Some(name))
        .map(|(_, value)| value)
}

// An array with room for `pairs` members at its full length, so members are written in place
// rather than appended. Exempt from write barriers: the GC rescans it at every collection, so the
// members are stored without one.
fn snapshot_array(pairs: usize) -> VALUE {
    let slots = (pairs * 2) as c_long;
    let entries = unsafe { rb_ary_new_capa(slots) };
    unsafe { rb_ary_store(entries, slots - 1, special_consts::Qnil as VALUE) };
    unsafe { rb_sys::rb_gc_writebarrier_unprotect(entries) };
    entries
}

fn hash_len(value: VALUE) -> usize {
    fixnum_of(unsafe { rb_hash_size(value) }).max(0) as usize
}

#[allow(clippy::inline_always)]
#[inline(always)]
fn raw_members(value: VALUE) -> Members {
    let len = hash_len(value);
    if let Some(members) = cached_members(value, len) {
        return members;
    }
    let mut members = if len > INLINE_MEMBERS {
        Members::Owned {
            entries: snapshot_array(len),
            len,
        }
    } else {
        Members::Inline {
            pairs: [(0, 0); INLINE_MEMBERS],
            len,
        }
    };
    if len == 0 {
        return members;
    }
    let mut collector = Collector {
        members: &raw mut members,
        index: 0,
    };
    unsafe {
        rb_hash_foreach(value, Some(collect), (&raw mut collector) as VALUE);
    }
    // A hash mutated between the size read and the walk yields fewer pairs than expected.
    let seen = collector.index.min(len);
    match &mut members {
        Members::Inline { len, .. } | Members::Owned { len, .. } | Members::Shared { len, .. } => {
            *len = seen;
        }
    }
    members
}

// Reuse the snapshot when it describes the same object. A GC may have moved objects or freed the
// one this address named, and a size change means the object was rewritten; both refill.
/// Reuse the last snapshot when it still describes `value`.
///
/// Validity is `(identity, GC count, size)`: an address alone is not enough, because a GC may have
/// moved the object or freed the one that address named.
fn cached_members(value: VALUE, len: usize) -> Option<Members> {
    // Nothing to reuse for an empty object, and anything past the buffer has nowhere to live.
    if len == 0 || len > INLINE_MEMBERS {
        return None;
    }
    MEMBERS_CACHE.with(|cache| {
        let mut cache = cache.borrow_mut();
        let cache = cache.get_or_insert_with(|| {
            let entries = snapshot_array(INLINE_MEMBERS);
            unsafe { rb_gc_register_mark_object(entries) };
            MembersCache {
                hash: special_consts::Qnil as VALUE,
                gc_count: 0,
                len: 0,
                entries,
                busy: false,
                seen: special_consts::Qnil as VALUE,
            }
        });
        if cache.busy {
            return None;
        }
        if cache.hash != value && cache.seen != value {
            cache.seen = value;
            return None;
        }
        let gc_count = unsafe { rb_gc_count() } as usize;
        if cache.hash != value || cache.gc_count != gc_count || cache.len != len {
            // Written straight into the cache; staging first would walk every member twice.
            let mut target = Members::Owned {
                entries: cache.entries,
                len,
            };
            let mut collector = Collector {
                members: &raw mut target,
                index: 0,
            };
            unsafe {
                rb_hash_foreach(value, Some(collect), (&raw mut collector) as VALUE);
            }
            // Fewer members than the size promised: drop the entry rather than cache a partial
            // snapshot, and let the caller walk the object itself.
            if collector.index != len {
                cache.hash = special_consts::Qnil as VALUE;
                return None;
            }
            cache.hash = value;
            cache.gc_count = gc_count;
            cache.len = len;
        }
        cache.busy = true;
        Some(Members::Shared {
            entries: cache.entries,
            len,
        })
    })
}

impl<'a> Node<'a, Magnus> for RbNode<'a> {
    type Object = RbHash<'a>;
    type Array = RbArray<'a>;
    type Number = RbNumber;

    fn as_object(&self) -> Option<RbHash<'a>> {
        match value_kind(self.value) {
            Kind::Hash => Some(RbHash {
                value: self.value,
                marker: PhantomData,
            }),
            Kind::Unsupported => {
                record_unsupported(self.value);
                None
            }
            _ => None,
        }
    }

    fn as_array(&self) -> Option<RbArray<'a>> {
        match value_kind(self.value) {
            Kind::Array => Some(RbArray {
                value: self.value,
                len: unsafe { rb_sys::RARRAY_LEN(self.value) }.max(0) as usize,
                marker: PhantomData,
            }),
            Kind::Unsupported => {
                record_unsupported(self.value);
                None
            }
            _ => None,
        }
    }

    fn as_string(&self) -> Option<Cow<'a, str>> {
        match value_kind(self.value) {
            Kind::Str => str_ref(self.value).map(Cow::Borrowed),
            Kind::Symbol => symbol_str(self.value).map(Cow::Borrowed),
            Kind::Unsupported => {
                record_unsupported(self.value);
                None
            }
            _ => None,
        }
    }

    fn as_number(&self) -> Option<RbNumber> {
        match value_kind(self.value) {
            Kind::Unsupported => {
                record_unsupported(self.value);
                None
            }
            kind => number_kind(self.value, kind).map(|kind| RbNumber {
                value: self.value,
                kind,
            }),
        }
    }

    fn is_number(&self) -> bool {
        match value_kind(self.value) {
            Kind::Unsupported => {
                record_unsupported(self.value);
                false
            }
            kind => number_kind(self.value, kind).is_some(),
        }
    }

    fn as_boolean(&self) -> Option<bool> {
        match value_kind(self.value) {
            Kind::True => Some(true),
            Kind::False => Some(false),
            Kind::Unsupported => {
                record_unsupported(self.value);
                None
            }
            _ => None,
        }
    }

    fn is_null(&self) -> bool {
        match value_kind(self.value) {
            Kind::Null => true,
            Kind::Unsupported => {
                record_unsupported(self.value);
                false
            }
            _ => false,
        }
    }

    fn json_type(&self) -> JsonType {
        match value_kind(self.value) {
            Kind::Null => JsonType::Null,
            Kind::True | Kind::False => JsonType::Boolean,
            Kind::Fixnum | Kind::Bignum | Kind::Decimal => JsonType::Number,
            Kind::Float => {
                let _ = float_of(self.value);
                JsonType::Number
            }
            Kind::Str | Kind::Symbol => JsonType::String,
            Kind::Array => JsonType::Array,
            Kind::Hash => JsonType::Object,
            Kind::Unsupported => {
                record_unsupported(self.value);
                JsonType::Object
            }
        }
    }

    fn string_length(&self) -> Option<u64> {
        match value_kind(self.value) {
            Kind::Str if is_ascii_only(self.value) => {
                Some(unsafe { rb_sys::RSTRING_LEN(self.value) }.max(0) as u64)
            }
            Kind::Unsupported => {
                record_unsupported(self.value);
                None
            }
            _ => text_of(self.value).map(|text| text.chars().count() as u64),
        }
    }

    fn equals_value(&self, expected: &Value) -> bool {
        equals_value(self.value, expected)
    }

    fn to_value(&self) -> Cow<'a, Value> {
        Cow::Owned(to_json(self.value, 0).unwrap_or_default())
    }

    fn identity(&self) -> Option<NodeIdentity> {
        Some(NodeIdentity::new(self.value as usize))
    }

    fn push_containers(&self, containers: &mut Vec<Self>) {
        let is_container =
            |member: &RbNode<'a>| matches!(value_kind(member.value), Kind::Hash | Kind::Array);
        match value_kind(self.value) {
            Kind::Hash => {
                let members = raw_members(self.value);
                let values = members.iter().map(|(_, value)| RbNode::new(value));
                containers.extend(values.filter(is_container));
            }
            Kind::Array => {
                let elements = RbArray {
                    value: self.value,
                    len: unsafe { rb_sys::RARRAY_LEN(self.value) }.max(0) as usize,
                    marker: PhantomData,
                }
                .elements();
                containers.extend(elements.filter(is_container));
            }
            _ => {}
        }
    }
}

// Depth needs no cap: the walk only descends where `expected` does, and that is a finite value.
fn equals_value(value: VALUE, expected: &Value) -> bool {
    let node = RbNode::new(value);
    match expected {
        Value::Null => node.is_null(),
        Value::Bool(expected) => node.as_boolean() == Some(*expected),
        Value::Number(expected) => node
            .as_number()
            .is_some_and(|number| cmp::equal_numbers(&number, expected)),
        Value::String(expected) => node
            .as_string()
            .is_some_and(|text| text == expected.as_str()),
        Value::Array(expected) => {
            node.as_array().is_some()
                && (unsafe { rb_sys::RARRAY_LEN(value) }) as usize == expected.len()
                && raw_elements(value)
                    .zip(expected)
                    .all(|(element, expected)| equals_value(element, expected))
        }
        Value::Object(expected) => {
            node.as_object().is_some() && {
                let members = raw_members(value);
                members.len() == expected.len()
                    && members.iter().all(|(key, element)| {
                        key_text(key).is_some_and(|name| {
                            expected
                                .get(name)
                                .is_some_and(|expected| equals_value(element, expected))
                        })
                    })
            }
        }
    }
}

/// JSON equality between two Ruby nodes: numbers compare mathematically, hashes ignore key order.
fn equal_nodes(left: VALUE, right: VALUE, depth: u16) -> bool {
    if left == right {
        return true;
    }
    match (value_kind(left), value_kind(right)) {
        (Kind::Array, Kind::Array) | (Kind::Hash, Kind::Hash) if depth >= RECURSION_LIMIT => {
            record_depth();
            false
        }
        (Kind::Str | Kind::Symbol, Kind::Str | Kind::Symbol) => {
            match (text_of(left), text_of(right)) {
                (Some(left), Some(right)) => left == right,
                _ => false,
            }
        }
        (Kind::Array, Kind::Array) => {
            #[allow(clippy::items_after_statements)]
            let (left_len, right_len) =
                unsafe { (rb_sys::RARRAY_LEN(left), rb_sys::RARRAY_LEN(right)) };
            left_len == right_len
                && raw_elements(left)
                    .zip(raw_elements(right))
                    .all(|(left, right)| equal_nodes(left, right, depth + 1))
        }
        (Kind::Hash, Kind::Hash) => {
            let left_members = raw_members(left);
            left_members.len() == hash_len(right)
                && left_members.iter().all(|(key, element)| {
                    member_named(right, key)
                        .is_some_and(|other| equal_nodes(element, other, depth + 1))
                        && key_text(key).is_some()
                })
        }
        (Kind::Unsupported, _) => {
            record_unsupported(left);
            false
        }
        (_, Kind::Unsupported) => {
            record_unsupported(right);
            false
        }
        _ => match (number_of(left), number_of(right)) {
            (Some(left), Some(right)) => cmp::equal_numbers(&left, &right),
            _ => false,
        },
    }
}

#[derive(Clone, Copy)]
pub struct RbHash<'a> {
    value: VALUE,
    marker: PhantomData<&'a ()>,
}

impl<'a> Object<'a, Magnus> for RbHash<'a> {
    type Node = RbNode<'a>;
    type MemberName = RbName<'a>;
    type MembersIter = RbMembers<'a>;

    fn len(&self) -> usize {
        ::magnus::RHash::from_value(unsafe { ::magnus::rb_sys::FromRawValue::from_raw(self.value) })
            .map_or(0, ::magnus::RHash::len)
    }

    fn get(&self, key: &PreparedKey) -> Option<RbNode<'a>> {
        let undef = special_consts::Qundef as VALUE;
        let mut found = unsafe { rb_hash_lookup2(self.value, key.string, undef) };
        if is_undef(found) {
            found = unsafe { rb_hash_lookup2(self.value, key.symbol, undef) };
        }
        (!is_undef(found)).then(|| RbNode::new(found))
    }

    #[allow(clippy::inline_always)]
    #[inline(always)]
    fn members(&self) -> RbMembers<'a> {
        let entries = raw_members(self.value);
        RbMembers {
            len: entries.len(),
            entries,
            index: 0,
            marker: PhantomData,
        }
    }

    fn try_for_each_name_node<B>(
        &self,
        (): &mut (),
        mut f: impl FnMut(RbNode<'_>) -> ControlFlow<B>,
    ) -> ControlFlow<B> {
        for (name, _) in self.members() {
            // A `String` key whose text decoded is already a string node; a symbol's name needs one.
            let decoded = value_kind(name.key) == Kind::Str
                && name.text.len() == unsafe { rb_sys::RSTRING_LEN(name.key) } as usize;
            let flow = if decoded {
                f(RbNode::new(name.key))
            } else {
                f(string_node(name.text))
            };
            if let ControlFlow::Break(value) = flow {
                return ControlFlow::Break(value);
            }
        }
        ControlFlow::Continue(())
    }
}

// Carries the key itself alongside its text: the `VALUE` on the stack is conservatively marked, so
// the object stays pinned and the borrow remains valid. Retaining a name copies instead.
pub struct RbName<'a> {
    // Keeps the key on the stack, where conservative marking pins it, so `text` stays valid.
    // Removing this field would let compaction move the bytes out from under the borrow.
    key: VALUE,
    text: &'a str,
}

impl<'a> RbName<'a> {
    fn new(key: VALUE) -> Self {
        RbName {
            key,
            text: key_text(key).unwrap_or_default(),
        }
    }
}

impl AsRef<str> for RbName<'_> {
    fn as_ref(&self) -> &str {
        self.text
    }
}

impl<'a> From<RbName<'a>> for Cow<'a, str> {
    fn from(name: RbName<'a>) -> Self {
        Cow::Owned(name.text.to_owned())
    }
}

pub struct RbMembers<'a> {
    entries: Members,
    index: usize,
    len: usize,
    marker: PhantomData<&'a ()>,
}

impl RbMembers<'_> {
    fn next_raw(&mut self) -> Option<(VALUE, VALUE)> {
        if self.index >= self.len {
            return None;
        }
        let entry = self.entries.get(self.index);
        self.index += 1;
        Some(entry)
    }
}

impl<'a> Iterator for RbMembers<'a> {
    type Item = (RbName<'a>, RbNode<'a>);

    fn next(&mut self) -> Option<Self::Item> {
        self.next_raw()
            .map(|(key, value)| (RbName::new(key), RbNode::new(value)))
    }
}

/// Member values only; the keys are never typed or decoded.
pub struct RbValues<'a>(RbMembers<'a>);

impl<'a> Iterator for RbValues<'a> {
    type Item = RbNode<'a>;

    fn next(&mut self) -> Option<RbNode<'a>> {
        self.0.next_raw().map(|(_, value)| RbNode::new(value))
    }
}

#[doc(hidden)]
#[must_use]
pub fn object_values(hash: RbHash<'_>) -> RbValues<'_> {
    RbValues(hash.members())
}

#[derive(Clone, Copy)]
pub struct RbArray<'a> {
    value: VALUE,
    len: usize,
    marker: PhantomData<&'a ()>,
}

impl<'a> Array<'a, Magnus> for RbArray<'a> {
    type Node = RbNode<'a>;
    type ElementsIter = RbElements<'a>;

    fn len(&self) -> usize {
        self.len
    }

    fn elements(&self) -> RbElements<'a> {
        RbElements {
            value: self.value,
            index: 0,
            len: self.len,
            marker: PhantomData,
        }
    }

    fn is_unique(&self) -> bool {
        if self.len <= 1 {
            return true;
        }
        let element = |index: usize| unsafe { rb_ary_entry(self.value, index as c_long) };
        if self.len <= crate::unique::ITEMS_SIZE_THRESHOLD {
            // Pairwise beats hashing for small arrays, even at O(N^2).
            for index in 0..self.len {
                for other in index + 1..self.len {
                    if equal_nodes(element(index), element(other), 0) {
                        return false;
                    }
                }
            }
            true
        } else {
            let mut seen = AHashSet::with_capacity(self.len);
            (0..self.len).all(|index| {
                seen.insert(HashedElement {
                    array: self.value,
                    index,
                })
            })
        }
    }
}

pub struct RbElements<'a> {
    value: VALUE,
    index: usize,
    len: usize,
    marker: PhantomData<&'a ()>,
}

impl<'a> Iterator for RbElements<'a> {
    type Item = RbNode<'a>;

    fn next(&mut self) -> Option<RbNode<'a>> {
        if self.index >= self.len {
            return None;
        }
        let element = unsafe { rb_sys::rb_ary_entry(self.value, self.index as c_long) };
        self.index += 1;
        Some(RbNode::new(element))
    }
}

// JSON-equality hashing: only what `equal_nodes` compares contributes. The element is addressed by
// index rather than held directly, so nothing the GC can move is stored outside its heap.
struct HashedElement {
    array: VALUE,
    index: usize,
}

impl HashedElement {
    fn value(&self) -> VALUE {
        unsafe { rb_ary_entry(self.array, self.index as c_long) }
    }
}

impl PartialEq for HashedElement {
    fn eq(&self, other: &Self) -> bool {
        equal_nodes(self.value(), other.value(), 0)
    }
}

impl Eq for HashedElement {}

impl Hash for HashedElement {
    fn hash<H: Hasher>(&self, state: &mut H) {
        let _ = hash_node(self.value(), state, 0);
    }
}

/// Breaks past the depth limit, as `to_json` does.
fn hash_node<H: Hasher>(value: VALUE, state: &mut H, depth: u16) -> ControlFlow<()> {
    match value_kind(value) {
        Kind::Array | Kind::Hash if depth >= RECURSION_LIMIT => {
            record_depth();
            return ControlFlow::Break(());
        }
        Kind::Null => state.write_u32(3_221_225_473),
        Kind::True => 1u8.hash(state),
        Kind::False => 2u8.hash(state),
        Kind::Str | Kind::Symbol => {
            text_of(value).unwrap_or_default().hash(state);
        }
        Kind::Array => {
            3u8.hash(state);
            for element in raw_elements(value) {
                hash_node(element, state, depth + 1)?;
            }
        }
        Kind::Hash => {
            // Key order must not matter, so member hashes are combined commutatively.
            let mut combined = 0u64;
            for (key, element) in raw_members(value).iter() {
                let mut member = AHasher::default();
                key_text(key).unwrap_or_default().hash(&mut member);
                hash_node(element, &mut member, depth + 1)?;
                combined ^= member.finish();
            }
            state.write_u64(combined);
        }
        Kind::Unsupported => record_unsupported(value),
        _ => {
            let Some(number) = number_of(value) else {
                return ControlFlow::Continue(());
            };
            hash_number(&number, state);
        }
    }
    ControlFlow::Continue(())
}

// Needs a real interpreter, which only `magnus-tests` links in.
#[cfg(all(test, feature = "magnus-tests"))]
mod tests {
    use super::*;
    use ::magnus::{rb_sys::AsRawValue as _, Ruby};
    use serde_json::json;

    fn eval(ruby: &Ruby, code: &str) -> VALUE {
        ruby.eval::<::magnus::Value>(code)
            .unwrap_or_else(|error| panic!("eval {code}: {error}"))
            .as_raw()
    }

    fn parsed(ruby: &Ruby, value: &Value) -> VALUE {
        let text = serde_json::to_string(value).expect("serialize");
        let json: ::magnus::Value = ruby.eval("require 'json'; JSON").expect("json module");
        json.funcall::<_, _, ::magnus::Value>("parse", (text,))
            .expect("parse")
            .as_raw()
    }

    fn pending() -> Option<String> {
        take_pending_error().map(|error| match error {
            PendingError::Type(message)
            | PendingError::Encoding(message)
            | PendingError::Argument(message) => message,
        })
    }

    // Ruby must be initialized once and used only from the initializing thread, so every check
    // shares one harness.
    #[test]
    fn ruby_representation() {
        let ruby = unsafe { ::magnus::embed::init() };
        ruby.eval::<::magnus::Value>("require 'json'; require 'bigdecimal'")
            .expect("stdlib");

        conforms_to_contract(&ruby);
        symbol_keys_resolve(&ruby);
        symbol_values_are_strings(&ruby);
        big_integers_keep_precision(&ruby);
        big_decimals_keep_precision(&ruby);
        is_number_matches_as_number(&ruby);
        string_length_counts_code_points(&ruby);
        invalid_utf8_is_recorded(&ruby);
        utf8_text_reads_only_utf8(&ruby);
        unsupported_type_is_recorded(&ruby);
        cyclic_hash_to_value_reports_depth(&ruby);
        cyclic_array_to_value_reports_depth(&ruby);
        cyclic_element_is_unique(&ruby);
        cyclic_equals_value_reports_depth(&ruby);
        large_arrays_dedupe_by_hash(&ruby);
        equal_nodes_compares_every_shape(&ruby);
        equals_value_compares_every_shape(&ruby);
        comparisons_read_both_values(&ruby);
        wide_objects_use_the_owned_snapshot(&ruby);
        number_accessors_cover_every_kind(&ruby);
        #[cfg(feature = "arbitrary-precision")]
        integral_float_compares_as_its_value(&ruby);
        #[cfg(not(feature = "arbitrary-precision"))]
        number_past_f64_is_an_error(&ruby);
        error_path_helpers_walk_the_instance(&ruby);
        pending_errors_nest(&ruby);
        unsupported_values_are_recorded_where_read(&ruby);
        unsupported_reads_record(&ruby);
        hashing_covers_every_shape(&ruby);
        snapshot_edges(&ruby);
        non_ascii_keys_resolve(&ruby);
        hash_and_array_handles_copy(&ruby);
        object_values_skip_the_keys(&ruby);
        string_nodes_read_back();
        pending_errors_become_ruby_exceptions(&ruby);
    }

    fn pending_errors_become_ruby_exceptions(ruby: &Ruby) {
        for (error, class, expected) in [
            (
                PendingError::Type("t".to_owned()),
                ruby.exception_type_error(),
                "TypeError: t",
            ),
            (
                PendingError::Encoding("e".to_owned()),
                ruby.exception_encoding_error(),
                "EncodingError: e",
            ),
            (
                PendingError::Argument("a".to_owned()),
                ruby.exception_arg_error(),
                "ArgumentError: a",
            ),
        ] {
            let error = ::magnus::Error::from(error);
            assert!(error.is_kind_of(class), "{expected}");
            assert_eq!(error.to_string(), expected);
        }
    }

    // Schema-supplied text, such as a property name under `propertyNames`, becomes a string node.
    fn string_nodes_read_back() {
        let node = string_node("h\u{e9}llo");

        assert_eq!(node.json_type(), JsonType::String);
        assert_eq!(node.as_string().as_deref(), Some("h\u{e9}llo"));
        assert_eq!(node.string_length(), Some(5));
        assert!(node.equals_value(&json!("h\u{e9}llo")));
        assert_eq!(pending(), None);
    }

    // Values-only iteration never types a key, so one that `members()` rejects records nothing.
    fn object_values_skip_the_keys(ruby: &Ruby) {
        let node = RbNode::new(eval(ruby, "{ 1 => 'x', b: [true] }"));
        let object = node.as_object().expect("object");

        let values: Vec<Value> = object_values(object)
            .map(|value| value.to_value().into_owned())
            .collect();
        assert_eq!(values, [json!("x"), json!([true])]);
        assert_eq!(pending(), None);

        assert_eq!(object.members().count(), 2);
        assert_eq!(
            pending().as_deref(),
            Some("Hash keys must be strings or symbols. Got 'Integer'")
        );
    }

    fn hash_and_array_handles_copy(ruby: &Ruby) {
        let node = RbNode::new(eval(ruby, "{ 'a' => [1, 2] }"));
        let object = node.as_object().expect("object");
        let object_copy = object;
        assert_eq!(object.len(), object_copy.len());

        let array = object
            .get(&Magnus::prepare_key("a"))
            .and_then(|found| found.as_array())
            .expect("array");
        let array_copy = array;
        assert_eq!(array.len(), array_copy.len());
        assert_eq!(pending(), None);
    }

    fn non_ascii_keys_resolve(ruby: &Ruby) {
        let node = RbNode::new(parsed(ruby, &json!({"h\u{e9}llo": 1, "\u{1F409}": 2})));
        let object = node.as_object().expect("object");

        for (name, expected) in [("h\u{e9}llo", "1"), ("\u{1F409}", "2")] {
            assert_eq!(
                object
                    .get(&Magnus::prepare_key(name))
                    .and_then(|found| found.as_number().map(|number| number.as_str().into_owned())),
                Some(expected.to_owned()),
                "lookup of {name}"
            );
        }
        assert_eq!(pending(), None);
    }

    // Past `ITEMS_SIZE_THRESHOLD` uniqueness switches from pairwise comparison to hashing.
    fn large_arrays_dedupe_by_hash(ruby: &Ruby) {
        let distinct = RbNode::new(eval(ruby, "(1..40).map { |i| { 'k' => i } }"));
        assert!(distinct.as_array().expect("array").is_unique());

        let repeated = RbNode::new(eval(
            ruby,
            "(1..40).map { |i| { 'k' => i % 20 } } + [[1, 2], nil, true, 'x', :y, 1.5]",
        ));
        assert!(!repeated.as_array().expect("array").is_unique());

        // Key order must not change a hash's identity.
        let reordered = RbNode::new(eval(
            ruby,
            "(1..20).map { |i| { 'a' => i, 'b' => i } } + [{ 'b' => 1, 'a' => 1 }]",
        ));
        assert!(!reordered.as_array().expect("array").is_unique());
        assert_eq!(pending(), None);
    }

    #[cfg(not(feature = "arbitrary-precision"))]
    fn number_past_f64_is_an_error(ruby: &Ruby) {
        for code in ["10**400", "-10**400", "BigDecimal('1e400')"] {
            // The recorded error decides the outcome, not the returned answer
            let _ = RbNode::new(eval(ruby, code)).equals_value(&json!(0));
            assert_eq!(pending().as_deref(), Some("Number out of range"), "{code}");
        }
    }

    fn equal_nodes_compares_every_shape(ruby: &Ruby) {
        for (code, unique) in [
            ("[1, 1.0]", false),
            ("['a', :a]", false),
            ("[[1, [2]], [1, [2]]]", false),
            ("[[1], [1, 2]]", true),
            ("[{ 'a' => 1 }, { :a => 1 }]", false),
            ("[{ 'a' => 1 }, { 'a' => 2 }]", true),
            ("[{ 'a' => 1 }, { 'b' => 1 }]", true),
            ("[nil, false]", true),
            ("['a', 1]", true),
            ("[:a, nil]", true),
            ("[true, true]", false),
            ("[BigDecimal('1.5'), 1.5]", false),
            #[cfg(feature = "arbitrary-precision")]
            ("[10**30, 10**30 + 1]", true),
        ] {
            let node = RbNode::new(eval(ruby, code));
            assert_eq!(
                node.as_array().expect("array").is_unique(),
                unique,
                "uniqueness of {code}"
            );
        }
        drop(pending());
    }

    fn equals_value_compares_every_shape(ruby: &Ruby) {
        for (code, expected, equal) in [
            ("nil", json!(null), true),
            ("false", json!(false), true),
            ("true", json!(false), false),
            ("[1, 'a']", json!([1, "a"]), true),
            ("[1]", json!([1, 2]), false),
            ("[1, 2]", json!([1, 3]), false),
            ("{ 'a' => [1] }", json!({"a": [1]}), true),
            ("{ 'a' => 1 }", json!({"a": 1, "b": 2}), false),
            ("{ 'a' => 1 }", json!({"b": 1}), false),
            ("'x'", json!(null), false),
            ("1", json!("1"), false),
        ] {
            let node = RbNode::new(eval(ruby, code));
            assert_eq!(node.equals_value(&expected), equal, "{code} vs {expected}");
        }
        assert_eq!(pending(), None);
    }

    fn comparisons_read_both_values(ruby: &Ruby) {
        type Read = fn(RbNode<'_>) -> bool;
        let unique: Read = |node| node.as_array().expect("array").is_unique();
        let equals: Read = |node| node.equals_value(&json!("\u{e9}"));
        let equals_member: Read = |node| node.equals_value(&json!({"\u{e9}": 2}));
        let convert: Read = |node| node.to_value().is_array();
        let unsupported = Err("Unsupported type: 'Object'");
        let unusable_key = Err("Hash keys must be strings or symbols. Got 'Integer'");
        let encoding = Err("String is not valid UTF-8");
        let depth = Err("Exceeded maximum nesting depth (255)");
        for (code, read, expected) in [
            ("[1, Object.new]", unique, unsupported),
            ("[Object.new, 1]", unique, unsupported),
            ("['a', Object.new]", unique, unsupported),
            ("[Object.new, Object.new]", unique, unsupported),
            ("[*0...16, Object.new]", unique, unsupported),
            ("[{ 1 => 2 }, { 1 => 2 }]", unique, unusable_key),
            ("[{ 'a' => 2 }, { 1 => 2 }]", unique, unusable_key),
            ("[*0...16, { 1 => 2 }]", unique, unusable_key),
            (
                "['a', \"\\u00C3\\u00A9\".encode('ISO-8859-1')]",
                unique,
                encoding,
            ),
            ("{ 1 => 2 }", equals_member, unusable_key),
            // The bytes are also valid UTF-8
            ("\"\\u00C3\\u00A9\".encode('ISO-8859-1')", equals, encoding),
            (
                "{ \"\\u00C3\\u00A9\".encode('ISO-8859-1') => 2 }",
                equals_member,
                encoding,
            ),
            (
                "\"\\u00E9\".dup.force_encoding('UTF8-MAC')",
                equals,
                Ok(true),
            ),
            ("\"\\u00E9\".b", equals, Ok(true)),
            ("nested(255)", convert, Ok(true)),
            ("nested(256)", convert, depth),
            ("[nested(255), nested(255)]", unique, Ok(false)),
            ("[nested(256), nested(256)]", unique, depth),
            ("[*0...16, nested(255)]", unique, Ok(true)),
            ("[*0...16, nested(256)]", unique, depth),
        ] {
            let code = format!(
                "def nested(levels) = levels.times.reduce(1) {{ |inner, _| [inner] }}; {code}"
            );
            let result = read(RbNode::new(eval(ruby, &code)));
            let result = pending().map_or(Ok(result), Err);
            assert_eq!(result, expected.map_err(str::to_owned), "{code}");
        }
    }

    // Objects past the inline buffer snapshot into a Ruby array instead.
    fn wide_objects_use_the_owned_snapshot(ruby: &Ruby) {
        let node = RbNode::new(eval(ruby, "(1..40).to_h { |i| [\"k#{i}\", i] }"));
        let object = node.as_object().expect("object");
        assert_eq!(object.len(), 40);
        assert_eq!(object.members().count(), 40);
        assert_eq!(
            object
                .get(&Magnus::prepare_key("k40"))
                .and_then(|found| found.as_number().and_then(|n| n.as_i64())),
            Some(40)
        );
        assert_eq!(node.to_value().into_owned()["k7"], json!(7));
        assert!(node.equals_value(&node.to_value()));
        assert_eq!(pending(), None);
    }

    // Past 2^53 the shortest text of a float names a different integer than the float holds.
    #[cfg(feature = "arbitrary-precision")]
    fn integral_float_compares_as_its_value(ruby: &Ruby) {
        for (code, limit) in [
            ("22734393525036408.0", 22_734_393_525_036_408.0),
            ("2.0**63", 9_223_372_036_854_775_808.0),
            ("-(2.0**63)", -9_223_372_036_854_775_808.0),
        ] {
            let number = RbNode::new(eval(ruby, code)).as_number().expect("float");
            assert_eq!(
                [
                    crate::numeric::ge(&number, limit),
                    crate::numeric::gt(&number, limit),
                    crate::numeric::le(&number, limit),
                    crate::numeric::lt(&number, limit),
                ],
                [true, false, true, false],
                "{code}"
            );
            let exact: Number = format!("{}", limit as i128).parse().expect("integer");
            assert!(cmp::equal_numbers(&number, &exact), "{code}");
        }
    }

    fn number_accessors_cover_every_kind(ruby: &Ruby) {
        let big = RbNode::new(eval(ruby, "10**30"))
            .as_number()
            .expect("bignum");
        assert_eq!(big.as_str(), "1000000000000000000000000000000");
        assert!(big.is_integer());
        assert_eq!(big.as_i64(), None);
        assert_eq!(big.as_u64(), None);
        assert!(big.as_f64().is_some());

        let float = RbNode::new(eval(ruby, "1.5")).as_number().expect("float");
        assert_eq!(float.as_i64(), None);
        assert_eq!(float.as_u64(), None);
        assert_eq!(float.as_f64(), Some(1.5));
        assert!(!float.is_integer());
        assert_eq!(float.as_str(), "1.5");

        let whole = RbNode::new(eval(ruby, "2.0")).as_number().expect("float");
        assert!(whole.is_integer());

        let decimal = RbNode::new(eval(ruby, "BigDecimal('2.5')"))
            .as_number()
            .expect("decimal");
        assert_eq!(decimal.as_f64(), Some(2.5));
        assert!(!decimal.is_integer());
        assert_eq!(decimal.as_str(), "2.5");

        let negative = RbNode::new(eval(ruby, "-3")).as_number().expect("fixnum");
        assert_eq!(negative.as_i64(), Some(-3));
        assert_eq!(negative.as_u64(), None);
        assert_eq!(negative.as_str(), "-3");
        assert_eq!(pending(), None);
    }

    fn error_path_helpers_walk_the_instance(ruby: &Ruby) {
        let node = RbNode::new(parsed(ruby, &json!({"a": [{"b": 1}]})));
        assert!(is_object(node));

        let array = child(node, "a", false).expect("member a");
        assert!(!is_object(array));
        let element = child(array, "0", true).expect("element 0");
        assert_eq!(
            child(element, "b", false).and_then(|found| found.as_number().and_then(|n| n.as_i64())),
            Some(1)
        );
        assert!(child(array, "9", true).is_none());
        assert!(child(node, "missing", false).is_none());
        assert!(child(node, "a", true).is_none());
        assert_eq!(pending(), None);
    }

    fn pending_errors_nest(ruby: &Ruby) {
        let outer = RbNode::new(eval(ruby, "Object.new"));
        drop(outer.to_value());
        {
            let _scope = PendingErrorScope::enter();
            assert_eq!(pending(), None);
            let inner = RbNode::new(eval(ruby, "Object.new"));
            drop(inner.to_value());
            assert!(pending().is_some());
        }
        // The outer error survives the inner scope.
        assert!(pending().is_some());

        let node = RbNode::new(parsed(ruby, &json!({"a": 1})));
        assert_eq!(node.as_object().expect("object").members().count(), 1);
        invalidate_members_cache();
        assert_eq!(node.as_object().expect("object").members().count(), 1);
        assert_eq!(pending(), None);
    }

    fn unsupported_values_are_recorded_where_read(ruby: &Ruby) {
        let opaque = eval(ruby, "Object.new");
        let node = RbNode::new(opaque);
        assert_eq!(node.raw(), opaque);
        assert!(node.as_object().is_none());
        assert!(pending().is_some());

        let node = RbNode::new(eval(ruby, "Object.new"));
        assert_eq!(node.json_type(), JsonType::Object);
        assert!(pending().is_some());

        let node = RbNode::new(eval(ruby, "{ 1 => 2 }"));
        let names: Vec<String> = node
            .as_object()
            .expect("object")
            .members()
            .map(|(name, _)| name.as_ref().to_owned())
            .collect();
        assert_eq!(names, [""]);
        assert!(pending().is_some());

        let float = RbNode::new(eval(ruby, "Float::NAN"));
        probe_root(float);
        assert_eq!(
            pending().as_deref(),
            Some("Cannot convert NaN or Infinity to JSON")
        );
        let text = RbNode::new(eval(ruby, "'plain'"));
        probe_root(text);
        assert_eq!(pending(), None);
    }

    fn unsupported_reads_record(ruby: &Ruby) {
        type Read = fn(RbNode<'_>) -> bool;
        let reads: &[(&str, Read)] = &[
            ("is_null", |node| !node.is_null()),
            ("as_boolean", |node| node.as_boolean().is_none()),
            ("is_number", |node| !node.is_number()),
            ("as_number", |node| node.as_number().is_none()),
            ("string_length", |node| node.string_length().is_none()),
            ("as_string", |node| node.as_string().is_none()),
            ("as_array", |node| node.as_array().is_none()),
            ("equals_value(string)", |node| {
                !node.equals_value(&json!("x"))
            }),
            ("equals_value(array)", |node| !node.equals_value(&json!([]))),
            ("equals_value(object)", |node| {
                !node.equals_value(&json!({}))
            }),
        ];
        for &(name, read) in reads {
            let node = RbNode::new(eval(ruby, "Object.new"));
            assert!(read(node), "{name}");
            assert_eq!(
                pending().as_deref(),
                Some("Unsupported type: 'Object'"),
                "{name}"
            );
        }
    }

    // The hashing path only reaches a shape if no earlier element already collided, so the repeat
    // sits last.
    fn hashing_covers_every_shape(ruby: &Ruby) {
        let mixed = "[nil, true, false, 'text', :sym, 1, 1.5, 10**30, [1, [2]], { 'a' => 1 }, \
                     [], {}, 'other', 2, 3, 4, 5]";
        let node = RbNode::new(eval(ruby, mixed));
        assert!(node.as_array().expect("array").is_unique());

        let repeated = RbNode::new(eval(ruby, &format!("{mixed} + [nil]")));
        assert!(!repeated.as_array().expect("array").is_unique());

        let same_float = RbNode::new(eval(ruby, "(1..16).to_a + [2**100, 2.0**100]"));
        assert!(!same_float.as_array().expect("array").is_unique());

        let arrays = RbNode::new(eval(ruby, "(1..16).map { |i| [i] } + [[1]]"));
        assert!(!arrays.as_array().expect("array").is_unique());

        // Two separately built deep values: identity cannot short-circuit the comparison, and
        // past the depth cap they read as unequal.
        let deep = RbNode::new(eval(
            ruby,
            "build = ->(n) { v = 1; n.times { v = [v] }; v }; [build.call(300), build.call(300)]",
        ));
        assert!(deep.as_array().expect("array").is_unique());
        assert_eq!(
            pending().as_deref(),
            Some("Exceeded maximum nesting depth (255)")
        );

        // The same cap, reached while hashing rather than comparing.
        let deep_hashed = RbNode::new(eval(
            ruby,
            "build = ->(n) { v = 1; n.times { v = [v] }; v }; (1..16).to_a + [build.call(300)]",
        ));
        assert!(deep_hashed.as_array().expect("array").is_unique());
        assert_eq!(
            pending().as_deref(),
            Some("Exceeded maximum nesting depth (255)")
        );

        let opaque = RbNode::new(eval(ruby, "(1..16).to_a + [Object.new]"));
        assert!(opaque.as_array().expect("array").is_unique());
        assert_eq!(pending().as_deref(), Some("Unsupported type: 'Object'"));

        let single = RbNode::new(eval(ruby, "[1]"));
        assert!(single.as_array().expect("array").is_unique());
        assert_eq!(pending(), None);
    }

    fn snapshot_edges(ruby: &Ruby) {
        let empty = RbNode::new(eval(ruby, "{}"));
        assert_eq!(empty.as_object().expect("object").members().count(), 0);
        assert_eq!(empty.to_value().into_owned(), json!({}));

        // Retaining a name copies it; borrowing would not survive the object moving.
        let node = RbNode::new(parsed(ruby, &json!({"kept": 1})));
        let (name, _) = node
            .as_object()
            .expect("object")
            .members()
            .next()
            .expect("member");
        let owned: Cow<'_, str> = name.into();
        assert_eq!(owned, "kept");

        assert_eq!(
            RbNode::new(eval(ruby, "false")).to_value().into_owned(),
            json!(false)
        );

        let bad_key = RbNode::new(eval(ruby, "{ 1 => 2 }"));
        assert_eq!(bad_key.to_value().into_owned(), json!({}));
        assert!(pending().is_some());

        probe_root(RbNode::new(eval(ruby, "{ 'ok' => 1 }")));
        probe_root(RbNode::new(eval(ruby, "42")));
        probe_root(RbNode::new(eval(ruby, "[1, 2]")));
        assert_eq!(pending(), None);
    }

    fn conforms_to_contract(ruby: &Ruby) {
        let document = crate::conformance::document();
        let node = RbNode::new(parsed(ruby, &document));

        crate::conformance::assert_conformance::<Magnus>(&node);
        assert_eq!(node.to_value().into_owned(), document);
        assert_eq!(pending(), None);
    }

    fn symbol_keys_resolve(ruby: &Ruby) {
        let node = RbNode::new(eval(ruby, "{ foo: 1, 'bar' => 2 }"));
        let object = node.as_object().expect("object");

        assert_eq!(object.len(), 2);
        assert_eq!(
            object
                .get(&Magnus::prepare_key("foo"))
                .and_then(|found| found.as_number().map(|n| n.as_str().into_owned())),
            Some("1".to_owned())
        );
        assert_eq!(
            object
                .get(&Magnus::prepare_key("bar"))
                .and_then(|found| found.as_number().map(|n| n.as_str().into_owned())),
            Some("2".to_owned())
        );
        assert!(object.get(&Magnus::prepare_key("missing")).is_none());

        let names: Vec<String> = object
            .members()
            .map(|(name, _)| name.as_ref().to_owned())
            .collect();
        assert_eq!(names, ["foo", "bar"]);
        assert_eq!(node.to_value().into_owned(), json!({"foo": 1, "bar": 2}));
        assert_eq!(pending(), None);
    }

    fn symbol_values_are_strings(ruby: &Ruby) {
        let node = RbNode::new(eval(ruby, ":hello"));

        assert_eq!(node.json_type(), JsonType::String);
        assert_eq!(node.as_string().as_deref(), Some("hello"));
        assert_eq!(node.to_value().into_owned(), json!("hello"));
        assert!(node.equals_value(&json!("hello")));
        assert_eq!(pending(), None);
    }

    fn big_integers_keep_precision(ruby: &Ruby) {
        let node = RbNode::new(eval(ruby, "10**30"));

        assert!(node.is_number());
        assert_eq!(node.json_type(), JsonType::Number);
        // Compared against the same parser the schema side uses, so this holds with and without
        // arbitrary precision.
        let expected: Value =
            serde_json::from_str("1000000000000000000000000000000").expect("parse");
        assert!(node.equals_value(&expected));
        assert_eq!(pending(), None);
    }

    fn big_decimals_keep_precision(ruby: &Ruby) {
        let node = RbNode::new(eval(ruby, "BigDecimal('1.5')"));

        assert!(node.is_number());
        assert_eq!(node.json_type(), JsonType::Number);
        assert!(node.equals_value(&json!(1.5)));

        let not_a_number = RbNode::new(eval(ruby, "BigDecimal('NaN')"));
        assert!(!not_a_number.is_number());
        assert!(pending().is_some());
    }

    fn is_number_matches_as_number(ruby: &Ruby) {
        for code in [
            "1",
            "-1",
            "1.5",
            "0.0",
            "10**30",
            "-(10**30)",
            "Float::NAN",
            "Float::INFINITY",
            "'1'",
            ":a",
            "nil",
            "true",
            "[]",
            "{}",
        ] {
            let node = RbNode::new(eval(ruby, code));
            assert_eq!(
                node.is_number(),
                node.as_number().is_some(),
                "is_number disagrees with as_number for {code}"
            );
        }
        drop(pending());
    }

    fn string_length_counts_code_points(ruby: &Ruby) {
        for (code, expected) in [("''", 0), ("'abc'", 3), ("'héllo'", 5), ("'\u{1F600}'", 1)] {
            let node = RbNode::new(eval(ruby, code));
            assert_eq!(node.string_length(), Some(expected), "length of {code}");
        }
        assert_eq!(pending(), None);
    }

    fn invalid_utf8_is_recorded(ruby: &Ruby) {
        let node = RbNode::new(eval(ruby, "\"\\xFF\".dup.force_encoding('BINARY')"));

        assert!(node.as_string().is_none());
        assert_eq!(pending().as_deref(), Some("String is not valid UTF-8"));
    }

    fn utf8_text_reads_only_utf8(ruby: &Ruby) {
        for (code, expected) in [
            ("\"\\u00E9\"", Some("\u{e9}")),
            ("\"\\u00C3\\u00A9\".encode('ISO-8859-1')", None),
            ("\"\\xFF\"", None),
        ] {
            let string = ruby.eval(code).expect("a string");
            assert_eq!(Magnus::utf8_text(string).as_deref(), expected, "{code}");
        }
    }

    fn unsupported_type_is_recorded(ruby: &Ruby) {
        let node = RbNode::new(eval(ruby, "Object.new"));

        probe_root(node);
        assert_eq!(pending().as_deref(), Some("Unsupported type: 'Object'"));
    }

    fn cyclic_hash_to_value_reports_depth(ruby: &Ruby) {
        let node = RbNode::new(eval(ruby, "h = {}; h['a'] = h; h"));

        drop(node.to_value());
        assert_eq!(
            pending().as_deref(),
            Some("Exceeded maximum nesting depth (255)")
        );
    }

    fn cyclic_array_to_value_reports_depth(ruby: &Ruby) {
        let node = RbNode::new(eval(ruby, "a = []; a << a; a"));

        drop(node.to_value());
        assert_eq!(
            pending().as_deref(),
            Some("Exceeded maximum nesting depth (255)")
        );
    }

    fn cyclic_element_is_unique(ruby: &Ruby) {
        let node = RbNode::new(eval(ruby, "a = []; a << a; [a, 1]"));

        assert!(node.as_array().expect("array").is_unique());
        drop(pending());
    }

    fn cyclic_equals_value_reports_depth(ruby: &Ruby) {
        let node = RbNode::new(eval(ruby, "h = {}; h['a'] = h; h"));

        assert!(!node.equals_value(&json!({"a": {"a": {"a": 1}}})));
        drop(pending());
    }
}
