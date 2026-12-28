//! Facilities for working with paths within schemas or validated instances.
use std::{
    borrow::Cow,
    cell::{Cell, RefCell},
    cmp::Ordering,
    fmt,
    hash::{Hash, Hasher},
    ops::Deref,
    sync::{Arc, OnceLock},
};

use referencing::{
    parse_index, unescape_segment, write_escaped_str, write_index, JsonPointerNode,
    JsonPointerSegment,
};
use serde_json::Value;

use crate::keywords::{BuiltinKeyword, Keyword};

/// A location segment.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum LocationSegment<'a> {
    /// Property name within a JSON object.
    Property(Cow<'a, str>),
    /// Index within a JSON array.
    Index(usize),
}

impl fmt::Display for LocationSegment<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            LocationSegment::Property(property) => f.write_str(property),
            LocationSegment::Index(idx) => f.write_str(itoa::Buffer::new().format(*idx)),
        }
    }
}

/// A lazily constructed location within a JSON instance.
///
/// [`LazyLocation`] builds a path incrementally during JSON Schema validation without allocating
/// memory until required by storing each segment on the stack.
pub type LazyLocation<'a, 'b> = JsonPointerNode<'a, 'b>;

#[cfg(all(target_arch = "x86_64", target_pointer_width = "64"))]
const _: () = assert!(std::mem::size_of::<LazyLocation<'static, 'static>>() == 32);

/// Cached empty location - very common for root-level errors.
static EMPTY_LOCATION: OnceLock<Location> = OnceLock::new();
/// [`EMPTY_LOCATION`] as a [`KeywordLocation`].
static EMPTY_KEYWORD_LOCATION: OnceLock<KeywordLocation> = OnceLock::new();

/// Cached single-index paths for indices 0-15.
/// Cloning these is just an atomic increment (Arc clone).
static CACHED_INDEX_PATHS: OnceLock<[Location; 16]> = OnceLock::new();

thread_local! {
    static LOCATION_BUFFER: RefCell<String> = const { RefCell::new(String::new()) };
}

/// Build an `Arc<str>` in a single allocation.
///
/// `Arc::from(String)` would allocate a second time and copy, so format into a reused
/// buffer instead. `write` must not build a location itself - that panics on the borrow.
#[inline]
pub(crate) fn build_arc_str(capacity: usize, write: impl Fn(&mut String)) -> Arc<str> {
    LOCATION_BUFFER
        .try_with(|buffer| {
            let mut buffer = buffer.borrow_mut();
            buffer.clear();
            buffer.reserve(capacity);
            write(&mut buffer);
            Arc::from(buffer.as_str())
        })
        .unwrap_or_else(|_| build_arc_str_at_exit(write))
}

/// [`build_arc_str`] once the exiting thread dropped the buffer.
#[cold]
fn build_arc_str_at_exit(write: impl Fn(&mut String)) -> Arc<str> {
    let mut buffer = String::new();
    write(&mut buffer);
    Arc::from(buffer)
}

#[inline]
fn build_location(capacity: usize, write: impl Fn(&mut String)) -> Location {
    Location(build_arc_str(capacity, write))
}

#[inline]
fn starts_with_digit(name: &str) -> bool {
    name.as_bytes().first().is_some_and(u8::is_ascii_digit)
}

/// Whether a property name also reads as an array index.
#[inline]
pub(crate) fn reads_as_index(name: &str) -> bool {
    starts_with_digit(name) && parse_index(name).is_some()
}

/// Whether a path in generated code has names that read as an index.
#[cfg(feature = "macros")]
fn has_marked_names(path: &str) -> bool {
    path.ends_with('~') || path.contains("~/")
}

/// `pointer` up to its first `/`. Segments are short, so a plain loop beats a search for it.
#[inline]
fn first_segment(pointer: &str) -> &str {
    let end = pointer.bytes().position(|byte| byte == b'/');
    &pointer[..end.unwrap_or(pointer.len())]
}

/// Where the last segment of `pointer` that reads as an index starts.
#[inline]
fn last_index_start(pointer: &str) -> Option<usize> {
    let starts = pointer.as_bytes().windows(2).enumerate().rev();
    starts
        .filter(|(_, bytes)| bytes[0] == b'/' && bytes[1].is_ascii_digit())
        .map(|(slash, _)| slash + 1)
        .find(|start| reads_as_index(first_segment(&pointer[*start..])))
}

/// Where each segment of `pointer` starts.
fn segment_starts(pointer: &str) -> impl Iterator<Item = usize> + '_ {
    pointer.match_indices('/').map(|(slash, _)| slash + 1)
}

#[inline]
fn get_cached_index_paths() -> &'static [Location; 16] {
    CACHED_INDEX_PATHS.get_or_init(|| {
        std::array::from_fn(|i| {
            let mut itoa_buf = itoa::Buffer::new();
            let s = itoa_buf.format(i);
            let mut buffer = String::with_capacity(1 + s.len());
            buffer.push('/');
            buffer.push_str(s);
            Location(Arc::from(buffer))
        })
    })
}

impl<'a> From<&'a LazyLocation<'_, '_>> for Location {
    fn from(value: &'a LazyLocation<'_, '_>) -> Self {
        if value.parent().is_none() {
            return Location::new();
        }

        // Fast path: single index segment (very common for array validation)
        // Use cached locations for indices 0-15 to avoid allocation
        if let Some(parent) = value.parent() {
            if parent.parent().is_none() {
                if let JsonPointerSegment::Index(idx) = value.segment() {
                    if *idx < 16 {
                        return get_cached_index_paths()[*idx].clone();
                    }
                    let mut idx_buffer = itoa::Buffer::new();
                    let idx = idx_buffer.format(*idx);
                    return build_location(1 + idx.len(), |buffer| {
                        buffer.push('/');
                        buffer.push_str(idx);
                    });
                }
            }
        }

        // General path: multi-segment

        // First pass: count segments and calculate string capacity
        let mut capacity = 0;
        let mut string_capacity = 0;
        let mut may_have_names = false;
        let mut head = value;

        while let Some(next) = head.parent() {
            capacity += 1;
            string_capacity += match head.segment() {
                JsonPointerSegment::Key(property) => {
                    may_have_names |= starts_with_digit(property);
                    property.len() + 1
                }
                JsonPointerSegment::Index(idx) => idx.checked_ilog10().unwrap_or(0) as usize + 2,
            };
            head = next;
        }

        let location = build_location(string_capacity, |buffer| {
            write_segments(value, capacity, buffer);
        });
        if may_have_names {
            with_names_of(value, &location)
        } else {
            location
        }
    }
}

/// `rendered`, the pointer of `value`, with the names in `value` that read as an index.
#[cold]
fn with_names_of(value: &LazyLocation<'_, '_>, rendered: &Location) -> Location {
    let starts: Vec<_> = segment_starts(rendered.as_str()).collect();
    let mut names = Vec::new();
    let mut head = value;
    for start in starts.into_iter().rev() {
        if matches!(head.segment(), JsonPointerSegment::Key(name) if reads_as_index(name)) {
            names.push(start);
        }
        let Some(parent) = head.parent() else { break };
        head = parent;
    }
    if names.is_empty() {
        return rendered.clone();
    }
    names.reverse();
    Location::with_names(rendered.as_str(), names)
}

/// Writes `location`'s JSON Pointer to `buffer`.
#[cfg(feature = "macros")]
pub(crate) fn write_location(location: &LazyLocation<'_, '_>, buffer: &mut String) {
    let mut segments = 0;
    let mut head = location;
    while let Some(next) = head.parent() {
        segments += 1;
        head = next;
    }
    write_segments(location, segments, buffer);
}

/// Writes the `segments` segments of `value`, outermost first.
fn write_segments(value: &LazyLocation<'_, '_>, segments: usize, buffer: &mut String) {
    const STACK_CAPACITY: usize = 16;
    let write = |buffer: &mut String, segment: &JsonPointerSegment<'_>| {
        buffer.push('/');
        match segment {
            JsonPointerSegment::Key(property) => write_escaped_str(buffer, property),
            JsonPointerSegment::Index(idx) => write_index(buffer, *idx),
        }
    };
    if segments <= STACK_CAPACITY {
        // Stack-allocated storage with references - no cloning needed
        let mut stack_segments: [Option<&JsonPointerSegment<'_>>; STACK_CAPACITY] =
            [None; STACK_CAPACITY];
        let mut idx = 0;
        let mut head = value;
        while let Some(next) = head.parent() {
            stack_segments[idx] = Some(head.segment());
            idx += 1;
            head = next;
        }
        for segment in stack_segments[..idx].iter().rev().flatten() {
            write(buffer, segment);
        }
    } else {
        // Heap-allocated fallback for deep paths
        let mut stored: Vec<&JsonPointerSegment<'_>> = Vec::with_capacity(segments);
        let mut head = value;
        while let Some(next) = head.parent() {
            stored.push(head.segment());
            head = next;
        }
        for segment in stored.iter().rev() {
            write(buffer, segment);
        }
    }
}

/// Tracks `$ref` traversals during validation for evaluation path computation.
///
/// This is a stack-allocated linked list that gets pushed when crossing `$ref` boundaries.
/// Each entry stores the location of the `$ref` keyword. Its **suffix**, the part below the target
/// its parent entered (the root at the top), depends on the route, as one subschema can be applied
/// inline and as a `$ref` target.
///
/// Use `Option<&RefTracker>` throughout the validation code:
/// - `None` means no `$ref` has been traversed yet
/// - `Some(&tracker)` means at least one `$ref` has been crossed
///
/// # Example: Single $ref
///
/// ```text
/// Schema:
/// {
///   "properties": {
///     "user": { "$ref": "#/$defs/Person" }
///   },
///   "$defs": {
///     "Person": { "type": "object" }
///   }
/// }
///
/// Instance: { "user": "not-an-object" }
///
/// At the "type" validator:
///   tracker.prefix() = /properties/user/$ref
///   keyword suffix   = /type
///   evaluation path  = /properties/user/$ref/type
/// ```
///
/// # Example: Nested $refs
///
/// ```text
/// Schema:
/// {
///   "properties": {
///     "order": { "$ref": "#/$defs/Order" }
///   },
///   "$defs": {
///     "Order": {
///       "properties": {
///         "item": { "$ref": "#/$defs/Item" }
///       }
///     },
///     "Item": { "type": "string" }
///   }
/// }
///
/// Instance: { "order": { "item": 123 } }
///
/// At the "type" validator:
///   tracker has two entries:
///     1. location = /properties/order/$ref, suffix = /properties/order/$ref (from the root)
///     2. location = /$defs/Order/properties/item/$ref, suffix = /properties/item/$ref
///        (from /$defs/Order)
///   tracker.prefix() = /properties/order/$ref/properties/item/$ref
///   keyword suffix   = /type
///   evaluation path  = /properties/order/$ref/properties/item/$ref/type
/// ```
#[derive(Debug)]
pub(crate) struct RefTracker<'a> {
    /// Location of the `$ref` keyword, below the `target_base` of its parent.
    /// E.g., `/$defs/Order/properties/item/$ref`.
    location: &'a KeywordLocation,
    /// The resource base of the `$ref` target.
    /// Used to compute validator suffixes at runtime.
    /// E.g., `/$defs/Person` when `$ref` points to `#/$defs/Person`.
    target_base: &'a Location,
    /// Parent tracker for nested `$ref`s. `None` for the first `$ref` in the chain.
    parent: Option<&'a RefTracker<'a>>,
    /// Cached joined prefix (computed once on first access).
    cached_prefix: std::sync::OnceLock<Location>,
    /// Identifier of the canonical prefix in the current evaluation cache. Zero means uncached.
    cached_prefix_identifier: Cell<usize>,
}

impl<'a> RefTracker<'a> {
    /// Create a new tracker for a `$ref` traversal.
    #[inline]
    #[must_use]
    pub(crate) fn new(
        location: &'a KeywordLocation,
        target_base: &'a Location,
        parent: Option<&'a RefTracker<'a>>,
    ) -> Self {
        RefTracker {
            location,
            target_base,
            parent,
            cached_prefix: std::sync::OnceLock::new(),
            cached_prefix_identifier: Cell::new(0),
        }
    }

    /// Get the joined prefix of all `$ref` suffixes.
    ///
    /// Computed once on first access, then cached.
    #[inline]
    pub(crate) fn prefix(&self) -> &Location {
        self.cached_prefix.get_or_init(|| self.compute_prefix())
    }

    /// Compute the suffix for a canonical location by stripping the `target_base`.
    ///
    /// E.g., for location `/$defs/Person/type` with `target_base` `/$defs/Person`,
    /// returns `/type`.
    #[inline]
    pub(crate) fn compute_suffix(&self, location: &Location) -> Location {
        location.suffix(self.below_target(location))
    }

    /// Compute the evaluation path for a validator with the given canonical location.
    ///
    /// This is: `prefix + (location - target_base)`
    #[inline]
    pub(crate) fn evaluation_path_with_prefix(
        &self,
        prefix: &Location,
        location: &Location,
    ) -> Location {
        prefix.join_suffix(location, self.below_target(location))
    }

    /// The part of `location` below the `target_base`.
    #[inline]
    fn below_target<'l>(&self, location: &'l Location) -> &'l str {
        let location = location.as_str();
        location
            .strip_prefix(self.target_base.as_str())
            .unwrap_or(location)
    }

    #[inline]
    pub(crate) fn parent(&self) -> Option<&RefTracker<'a>> {
        self.parent
    }

    /// Location of the `$ref` keyword, which with the parent's prefix identifies this prefix.
    #[inline]
    pub(crate) fn location(&self) -> &Location {
        self.location
    }

    /// The `$ref` keyword's location below the target its parent entered.
    #[inline]
    fn suffix(&self) -> &str {
        let base = self.parent.map_or("", |parent| parent.target_base.as_str());
        self.location
            .as_str()
            .strip_prefix(base)
            .expect("A `$ref` keyword lies below the target its parent entered")
    }

    #[inline]
    pub(crate) fn cached_prefix_identifier(&self) -> Option<usize> {
        match self.cached_prefix_identifier.get() {
            0 => None,
            identifier => Some(identifier),
        }
    }

    #[inline]
    pub(crate) fn cache_prefix_identifier(&self, identifier: usize) {
        debug_assert_ne!(identifier, 0);
        self.cached_prefix_identifier.set(identifier);
    }

    // Joins the suffixes up to the nearest cached ancestor without caching the ones in between:
    // a prefix per level would hold memory quadratic in the `$ref` chain depth.
    fn compute_prefix(&self) -> Location {
        let Some(parent) = self.parent else {
            return Location::clone(self.location);
        };
        let mut suffixes = vec![self.suffix()];
        let mut base = Location::empty();
        let mut has_names = self.location.has_names();
        let mut ancestor = Some(parent);
        while let Some(tracker) = ancestor {
            if let Some(prefix) = tracker.cached_prefix.get() {
                base = prefix;
                has_names |= prefix.has_names();
                break;
            }
            suffixes.push(tracker.suffix());
            has_names |= tracker.location.has_names();
            ancestor = tracker.parent;
        }
        let base = base.as_str();
        let capacity = base.len() + suffixes.iter().map(|suffix| suffix.len()).sum::<usize>();
        let mut prefix = build_location(capacity, |buffer| {
            buffer.push_str(base);
            for suffix in suffixes.iter().rev() {
                buffer.push_str(suffix);
            }
        });
        if has_names {
            prefix.add_names_of(self.prefix_parts().into_iter().rev());
        }
        prefix
    }

    /// The parts of the prefix, from the last one to the nearest cached prefix.
    #[cold]
    fn prefix_parts(&self) -> Vec<(&Location, &str)> {
        let mut parts: Vec<(&Location, &str)> = vec![(self.location, self.suffix())];
        let mut ancestor = self.parent;
        while let Some(tracker) = ancestor {
            if let Some(prefix) = tracker.cached_prefix.get() {
                parts.push((prefix, prefix.as_str()));
                break;
            }
            parts.push((tracker.location, tracker.suffix()));
            ancestor = tracker.parent;
        }
        parts
    }

    /// Capture evaluation path state at error creation time.
    ///
    /// Returns a lazy evaluation path that defers computation until needed.
    #[inline]
    pub(crate) fn capture(&self, location: &Location) -> LazyEvaluationPath {
        LazyEvaluationPath::Deferred {
            prefix: self.prefix().clone(),
            suffix: self.compute_suffix(location),
            cached: OnceLock::new(),
        }
    }
}

/// Compute the evaluation path, using the tracker if present.
#[inline]
pub(crate) fn evaluation_path(
    tracker: Option<&RefTracker<'_>>,
    location: &Location,
    ctx: &mut crate::validator::ValidationContext,
) -> Location {
    match tracker {
        None => location.clone(),
        Some(t) => ctx.evaluation_path(t, location),
    }
}

/// Capture evaluation path state at error creation time.
#[inline]
pub(crate) fn capture_evaluation_path(
    tracker: Option<&RefTracker<'_>>,
    location: &Location,
) -> LazyEvaluationPath {
    match tracker {
        None => LazyEvaluationPath::SameAsSchemaPath,
        Some(t) => t.capture(location),
    }
}

/// Capture evaluation path state on the first call, for validators that need it only once they
/// find an error.
#[inline]
pub(crate) fn lazy_evaluation_path<'a, 'b>(
    tracker: Option<&'a RefTracker<'b>>,
    location: &'a Location,
) -> impl FnMut() -> LazyEvaluationPath + use<'a, 'b> {
    let mut captured = None;
    move || {
        captured
            .get_or_insert_with(|| capture_evaluation_path(tracker, location))
            .clone()
    }
}

/// Lazily-computed evaluation path stored in validation errors.
///
/// Validators like `anyOf` discard the branch errors they collect once a branch succeeds, so the
/// string join waits until `ValidationError::evaluation_path` or `into_parts` reads the path.
#[derive(Debug)]
pub(crate) enum LazyEvaluationPath {
    /// No `$ref` traversal: the evaluation path is `schema_path`, so nothing extra is stored.
    SameAsSchemaPath,

    /// Already computed evaluation path (e.g., from `into_owned`).
    Computed(Location),

    /// `$ref` was traversed - lazily compute `prefix + suffix`.
    Deferred {
        /// Chain of `$ref` locations (e.g., `/properties/user/$ref`)
        prefix: Location,
        /// Path relative to innermost `$ref` target (e.g., `/type`)
        suffix: Location,
        /// Cached result of `prefix.join_location(&suffix)`
        cached: OnceLock<Location>,
    },
}

impl Clone for LazyEvaluationPath {
    fn clone(&self) -> Self {
        match self {
            LazyEvaluationPath::SameAsSchemaPath => LazyEvaluationPath::SameAsSchemaPath,
            LazyEvaluationPath::Computed(loc) => LazyEvaluationPath::Computed(loc.clone()),
            LazyEvaluationPath::Deferred {
                prefix,
                suffix,
                cached,
            } => {
                let new_cached = OnceLock::new();
                if let Some(val) = cached.get() {
                    let _ = new_cached.set(val.clone());
                }
                LazyEvaluationPath::Deferred {
                    prefix: prefix.clone(),
                    suffix: suffix.clone(),
                    cached: new_cached,
                }
            }
        }
    }
}

impl From<Location> for LazyEvaluationPath {
    /// Convert a computed Location to `LazyEvaluationPath`.
    ///
    /// Used when an evaluation path has been computed (e.g., via `into_owned`) and needs
    /// to be preserved when creating a new error.
    #[inline]
    fn from(location: Location) -> Self {
        LazyEvaluationPath::Computed(location)
    }
}

impl LazyEvaluationPath {
    /// Resolve the evaluation path, computing it if necessary.
    ///
    /// For `SameAsSchemaPath`, caller must pass the `schema_path` reference.
    #[inline]
    #[must_use]
    pub(crate) fn resolve<'a>(&'a self, schema_path: &'a Location) -> &'a Location {
        match self {
            LazyEvaluationPath::SameAsSchemaPath => schema_path,
            LazyEvaluationPath::Computed(loc) => loc,
            LazyEvaluationPath::Deferred {
                prefix,
                suffix,
                cached,
            } => cached.get_or_init(|| prefix.join_location(suffix)),
        }
    }

    /// Consume self and return the owned evaluation path.
    #[inline]
    #[must_use]
    pub(crate) fn into_owned(self, schema_path: Location) -> Location {
        match self {
            LazyEvaluationPath::SameAsSchemaPath => schema_path,
            LazyEvaluationPath::Computed(loc) => loc,
            LazyEvaluationPath::Deferred {
                prefix,
                suffix,
                cached,
            } => cached
                .into_inner()
                .unwrap_or_else(|| prefix.join_location(&suffix)),
        }
    }
}

impl<'a> From<&'a Keyword> for LocationSegment<'a> {
    fn from(value: &'a Keyword) -> Self {
        match value {
            Keyword::Builtin(k) => LocationSegment::Property(k.as_str().into()),
            Keyword::Custom(s) => LocationSegment::Property(Cow::Borrowed(s)),
        }
    }
}

impl<'a> From<&'a str> for LocationSegment<'a> {
    #[inline]
    fn from(value: &'a str) -> LocationSegment<'a> {
        LocationSegment::Property(Cow::Borrowed(value))
    }
}

impl<'a> From<&'a String> for LocationSegment<'a> {
    #[inline]
    fn from(value: &'a String) -> LocationSegment<'a> {
        LocationSegment::Property(Cow::Borrowed(value))
    }
}

impl<'a> From<Cow<'a, str>> for LocationSegment<'a> {
    #[inline]
    fn from(value: Cow<'a, str>) -> LocationSegment<'a> {
        LocationSegment::Property(value)
    }
}

impl From<usize> for LocationSegment<'_> {
    #[inline]
    fn from(value: usize) -> Self {
        LocationSegment::Index(value)
    }
}

impl<'a> From<LocationSegment<'a>> for JsonPointerSegment<'a> {
    fn from(value: LocationSegment<'a>) -> Self {
        match value {
            LocationSegment::Property(property) => JsonPointerSegment::Key(property),
            LocationSegment::Index(idx) => JsonPointerSegment::Index(idx),
        }
    }
}

/// A cheap to clone JSON pointer that represents location with a JSON value.
///
/// The text alone does not tell the name `200` from an index. A pointer with such names is followed
/// by `~`, where they start, separated by commas, and another `~`. So is a malformed pointer that
/// ends with `~` itself, and no other text ends with one.
#[derive(Clone)]
pub struct Location(Arc<str>);

#[cfg(all(target_arch = "x86_64", target_pointer_width = "64"))]
const _: () = assert!(std::mem::size_of::<Location>() == 16);

/// The location of a keyword, joined on first use: only errors and evaluation read it.
#[derive(Debug)]
pub(crate) struct KeywordLocation {
    /// The schema's location, or the whole location without a `keyword`.
    schema: Location,
    keyword: Option<BuiltinKeyword>,
    joined: OnceLock<Location>,
}

impl KeywordLocation {
    pub(crate) fn new(schema: Location, keyword: BuiltinKeyword) -> Self {
        KeywordLocation {
            schema,
            keyword: Some(keyword),
            joined: OnceLock::new(),
        }
    }

    /// The cached location of the document root.
    pub(crate) fn empty() -> &'static KeywordLocation {
        EMPTY_KEYWORD_LOCATION.get_or_init(|| Location::new().into())
    }
}

impl From<Location> for KeywordLocation {
    fn from(location: Location) -> Self {
        KeywordLocation {
            schema: location,
            keyword: None,
            joined: OnceLock::new(),
        }
    }
}

impl Deref for KeywordLocation {
    type Target = Location;

    fn deref(&self) -> &Location {
        match &self.keyword {
            Some(keyword) => self
                .joined
                .get_or_init(|| self.schema.join(keyword.as_str())),
            None => &self.schema,
        }
    }
}

impl fmt::Debug for Location {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("Location").field(&self.as_str()).finish()
    }
}

// Locations with the same text are equal, however their segments are listed.
impl PartialEq for Location {
    #[inline]
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0) || self.as_str() == other.as_str()
    }
}

impl Eq for Location {}

impl Hash for Location {
    #[inline]
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.as_str().hash(state);
    }
}

impl PartialOrd for Location {
    #[inline]
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for Location {
    #[inline]
    fn cmp(&self, other: &Self) -> Ordering {
        self.as_str().cmp(other.as_str())
    }
}

impl serde::Serialize for Location {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        serializer.serialize_str(self.as_str())
    }
}

impl Location {
    /// Create a new, empty `Location`.
    ///
    /// Returns a cached instance to avoid allocation.
    #[must_use]
    pub fn new() -> Self {
        Self::empty().clone()
    }

    /// The cached empty `Location`, borrowed.
    pub(crate) fn empty() -> &'static Location {
        EMPTY_LOCATION.get_or_init(|| Self(Arc::from("")))
    }

    /// `pointer` with the names that read as an index, by where they start, in ascending order.
    #[cold]
    fn with_names(pointer: &str, names: impl IntoIterator<Item = usize>) -> Self {
        let mut text = format!("{pointer}~");
        for name in names {
            write_index(&mut text, name);
            text.push(',');
        }
        text.push('~');
        Self(Arc::from(text))
    }

    /// The pointer, and where the names in it that read as an index start.
    #[cold]
    fn split_names(&self) -> (&str, &str) {
        self.0[..self.0.len() - 1]
            .rsplit_once('~')
            .expect("a `~` starts the names")
    }

    /// Whether both have the same text, and the same segments of it are names.
    #[doc(hidden)]
    #[must_use]
    pub fn has_same_segments(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0) || self.0 == other.0
    }

    #[inline]
    fn has_names(&self) -> bool {
        self.0.as_bytes().last() == Some(&b'~')
    }

    fn names(&self) -> impl Iterator<Item = usize> + Clone + '_ {
        let names = if self.has_names() {
            self.split_names().1
        } else {
            ""
        };
        names.split_terminator(',').filter_map(parse_index)
    }

    /// `escaped`, whose segments are all indexes where they read as one.
    pub(crate) fn from_escaped(escaped: &str) -> Self {
        if escaped.ends_with('~') {
            return Self::with_names(escaped, []);
        }
        Self(Arc::from(escaped))
    }

    /// A location that generated code holds, with a `~` after each name that reads as an index.
    #[cfg(feature = "macros")]
    pub(crate) fn from_generated(path: &str) -> Self {
        if !has_marked_names(path) {
            return Self(Arc::from(path));
        }
        let mut names = Vec::new();
        let mut pointer = String::with_capacity(path.len());
        for segment in path.split('/').skip(1) {
            pointer.push('/');
            let name = segment
                .strip_suffix('~')
                .filter(|name| reads_as_index(name));
            if name.is_some() {
                names.push(pointer.len());
            }
            pointer.push_str(name.unwrap_or(segment));
        }
        Self::with_names(&pointer, names)
    }

    /// `suffix`, which ends `location`, below a path that generated code holds.
    #[cfg(feature = "macros")]
    pub(crate) fn below_generated(path: &str, location: &Location, suffix: &str) -> Self {
        if has_marked_names(path) || location.has_names() {
            return Self::from_generated(path).join_suffix(location, suffix);
        }
        build_location(path.len() + suffix.len(), |buffer| {
            buffer.push_str(path);
            buffer.push_str(suffix);
        })
    }

    /// `escaped`, which selects a value in the document. Only the document tells a numeric name
    /// from an index.
    pub(crate) fn within<'a>(escaped: &str, document: impl FnOnce() -> Option<&'a Value>) -> Self {
        let Some(last) = last_index_start(escaped) else {
            return Self::from_escaped(escaped);
        };
        let mut names = Vec::new();
        let mut node = document();
        let mut start = 1;
        while start <= last {
            let segment = first_segment(&escaped[start..]);
            node = if let Some(Value::Array(items)) = node {
                parse_index(segment).and_then(|idx| items.get(idx))
            } else {
                if reads_as_index(segment) {
                    names.push(start);
                }
                node.and_then(|node| node.get(unescape_segment(segment).as_ref()))
            };
            start += segment.len() + 1;
        }
        if names.is_empty() {
            Self::from_escaped(escaped)
        } else {
            Self::with_names(escaped, names)
        }
    }

    /// Adds the names of the parts this location is written from, each the end of a location.
    #[cold]
    fn add_names_of<'a>(&mut self, parts: impl IntoIterator<Item = (&'a Location, &'a str)>) {
        let mut names = Vec::new();
        let mut len = 0;
        for (location, part) in parts {
            let start = location.as_str().len() - part.len();
            let below = location.names().filter(|name| *name >= start);
            names.extend(below.map(|name| name - start + len));
            len += part.len();
        }
        self.add_names(names);
    }

    /// `suffix`, which ends this location.
    #[inline]
    pub(crate) fn suffix(&self, suffix: &str) -> Self {
        let mut location = Self(Arc::from(suffix));
        if self.has_names() {
            location.add_names_of([(self, suffix)]);
        }
        location
    }

    /// Append `suffix`, which ends `other`.
    /// This is more efficient than multiple `join` calls.
    #[must_use]
    pub(crate) fn join_suffix(&self, other: &Location, suffix: &str) -> Self {
        if suffix.is_empty() {
            return self.clone();
        }
        let has_names = self.has_names() || other.has_names();
        let parent = self.as_str();
        let mut location = build_location(parent.len() + suffix.len(), |buffer| {
            buffer.push_str(parent);
            buffer.push_str(suffix);
        });
        if has_names {
            location.add_names_of([(self, parent), (other, suffix)]);
        }
        location
    }

    #[must_use]
    pub(crate) fn join_location(&self, other: &Location) -> Self {
        self.join_suffix(other, other.as_str())
    }

    /// Whether this location is `other` or below it.
    pub(crate) fn is_within(&self, other: &Location) -> bool {
        self.as_str()
            .strip_prefix(other.as_str())
            .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
    }

    /// Append a segment taken straight from a [`LazyLocation`] frame.
    #[must_use]
    pub(crate) fn join_pointer_segment(&self, segment: &JsonPointerSegment<'_>) -> Self {
        match segment {
            JsonPointerSegment::Key(property) => self.join_name(property),
            JsonPointerSegment::Index(index) => self.join_index(*index),
        }
    }

    #[must_use]
    pub fn join<'a>(&self, segment: impl Into<LocationSegment<'a>>) -> Self {
        match segment.into() {
            LocationSegment::Property(property) => self.join_name(&property),
            LocationSegment::Index(idx) => self.join_index(idx),
        }
    }

    #[inline]
    fn join_name(&self, name: &str) -> Self {
        let has_names = self.has_names() || starts_with_digit(name);
        let parent = self.as_str();
        let mut location = build_location(parent.len() + name.len() + 1, |buffer| {
            buffer.push_str(parent);
            buffer.push('/');
            write_escaped_str(buffer, name);
        });
        if has_names {
            location.add_names_below(self, reads_as_index(name).then_some(parent.len() + 1));
        }
        location
    }

    #[inline]
    fn join_index(&self, index: usize) -> Self {
        let has_names = self.has_names();
        let parent = self.as_str();
        let mut buffer = itoa::Buffer::new();
        let index = buffer.format(index);
        let mut location = build_location(parent.len() + index.len() + 1, |buffer| {
            buffer.push_str(parent);
            buffer.push('/');
            buffer.push_str(index);
        });
        if has_names {
            location.add_names_below(self, None);
        }
        location
    }

    /// Adds the names of `parent`, which this location is below, and `name`.
    #[cold]
    fn add_names_below(&mut self, parent: &Location, name: Option<usize>) {
        self.add_names(parent.names().chain(name).collect());
    }

    fn add_names(&mut self, names: Vec<usize>) {
        // A pointer that ends with a lone `~` is written with its names, even if it has none.
        if !names.is_empty() || self.0.ends_with('~') {
            *self = Self::with_names(&self.0, names);
        }
    }

    /// Address of the backing string, stable while the owner is alive.
    #[must_use]
    pub(crate) fn as_ptr(&self) -> usize {
        Arc::as_ptr(&self.0).cast::<u8>() as usize
    }

    #[must_use]
    pub(crate) fn as_arc(&self) -> Arc<str> {
        if self.has_names() {
            Arc::from(self.as_str())
        } else {
            Arc::clone(&self.0)
        }
    }

    /// Get a string slice representing the location.
    #[must_use]
    #[inline]
    pub fn as_str(&self) -> &str {
        if self.has_names() {
            self.split_names().0
        } else {
            &self.0
        }
    }
    /// Whether this location points at the root of the document.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.as_str().is_empty()
    }
    /// Get a byte slice representing the location.
    #[must_use]
    pub fn as_bytes(&self) -> &[u8] {
        self.as_str().as_bytes()
    }

    #[must_use]
    pub fn iter(&self) -> std::vec::IntoIter<LocationSegment<'_>> {
        <&Self as IntoIterator>::into_iter(self)
    }
    /// Iterate the segments without materializing them.
    ///
    /// An empty property name is a segment of its own: `/` has one segment, the property `""`.
    pub fn segments(&self) -> impl Iterator<Item = LocationSegment<'_>> + Clone {
        let mut names = self.names().peekable();
        let mut end = 0;
        self.as_str().split('/').skip(1).map(move |segment| {
            let start = end + 1;
            end = start + segment.len();
            if names.next_if_eq(&start).is_some() {
                return LocationSegment::Property(Cow::Borrowed(segment));
            }
            parse_index(segment).map_or_else(
                || LocationSegment::Property(unescape_segment(segment)),
                LocationSegment::Index,
            )
        })
    }
}

impl Default for Location {
    fn default() -> Self {
        Self::new()
    }
}

impl fmt::Display for Location {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl<'a> IntoIterator for &'a Location {
    type Item = LocationSegment<'a>;
    type IntoIter = std::vec::IntoIter<LocationSegment<'a>>;

    fn into_iter(self) -> Self::IntoIter {
        self.segments().collect::<Vec<_>>().into_iter()
    }
}

impl<'a> FromIterator<LocationSegment<'a>> for Location {
    fn from_iter<T>(iter: T) -> Self
    where
        T: IntoIterator<Item = LocationSegment<'a>>,
    {
        fn inner<'a, 'b, 'c, I>(path_iter: &mut I, location: &'b LazyLocation<'b, 'a>) -> Location
        where
            I: Iterator<Item = LocationSegment<'c>>,
        {
            let Some(path) = path_iter.next() else {
                return location.into();
            };
            let location = location.push(path);
            inner(path_iter, &location)
        }

        let loc = LazyLocation::default();
        inner(&mut iter.into_iter(), &loc)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use test_case::test_case;

    #[test]
    fn error_location_renders_and_serializes() {
        let schema = json!({"properties": {"a": {"items": {"type": "string"}}}});
        let validator = crate::validator_for(&schema).expect("schema compiles");
        let instance = json!({"a": ["x", 1]});
        let error = validator.validate(&instance).expect_err("invalid");
        let path = error.instance_path();
        let rendered: Vec<String> = path.iter().map(|segment| segment.to_string()).collect();
        assert_eq!(rendered, ["a", "1"]);
        assert_eq!(serde_json::to_value(path).expect("a string"), json!("/a/1"));
    }

    #[test]
    fn test_location_default() {
        let loc = Location::default();
        assert_eq!(loc.as_str(), "");
    }

    #[test]
    fn test_location_new() {
        let loc = Location::new();
        assert_eq!(loc.as_str(), "");
    }

    #[test]
    fn test_location_is_empty() {
        let root = Location::new();
        assert!(root.is_empty());
        assert!(!root.join("foo").is_empty());
        assert!(!root.join(0).is_empty());
    }

    #[test]
    fn test_location_join_property() {
        let loc = Location::new();
        let loc = loc.join("property");
        assert_eq!(loc.as_str(), "/property");
    }

    #[test]
    fn test_location_join_index() {
        let loc = Location::new();
        let loc = loc.join(0);
        assert_eq!(loc.as_str(), "/0");
    }

    #[test_case(0, "/0"; "cached index 0")]
    #[test_case(15, "/15"; "cached index 15")]
    #[test_case(16, "/16"; "uncached index 16")]
    #[test_case(100, "/100"; "uncached index 100")]
    fn test_lazy_location_single_index(idx: usize, expected: &str) {
        let root = LazyLocation::new();
        let loc = root.push(idx);
        let location: Location = (&loc).into();
        assert_eq!(location.as_str(), expected);
    }

    #[test]
    fn test_location_join_multiple() {
        let loc = Location::new();
        let loc = loc.join("property").join(0);
        assert_eq!(loc.as_str(), "/property/0");
    }

    #[test]
    fn test_as_bytes() {
        let loc = Location::new().join("test");
        assert_eq!(loc.as_bytes(), b"/test");
    }

    #[test]
    fn test_display_trait() {
        let loc = Location::new().join("property");
        assert_eq!(format!("{loc}"), "/property");
    }

    #[test_case("tilde~character", "/tilde~0character"; "escapes tilde")]
    #[test_case("slash/character", "/slash~1character"; "escapes slash")]
    #[test_case("combo~and/slash", "/combo~0and~1slash"; "escapes tilde and slash combined")]
    #[test_case("multiple~/escapes~", "/multiple~0~1escapes~0"; "multiple escapes")]
    #[test_case("first/segment", "/first~1segment"; "escapes slash in nested segment")]
    fn test_location_escaping(segment: &str, expected: &str) {
        let loc = Location::new().join(segment);
        assert_eq!(loc.as_str(), expected);
    }

    #[test_case("/a/b/c", &[LocationSegment::from("a"), LocationSegment::from("b"), LocationSegment::from("c")]; "location with properties")]
    #[test_case("/1/2/3", &[LocationSegment::Index(1), LocationSegment::Index(2), LocationSegment::Index(3)]; "location with indices")]
    #[test_case("/a/1/b/2", &[
        LocationSegment::from("a"),
        LocationSegment::Index(1),
        LocationSegment::from("b"),
        LocationSegment::Index(2)
    ]; "mixed properties and indices")]
    #[test_case("", &[]; "root")]
    #[test_case("/", &[LocationSegment::from("")]; "empty property")]
    #[test_case("/a//b/", &[
        LocationSegment::from("a"),
        LocationSegment::from(""),
        LocationSegment::from("b"),
        LocationSegment::from("")
    ]; "empty properties between and after others")]
    #[test_case("/0/01/+1/10", &[
        LocationSegment::Index(0),
        LocationSegment::from("01"),
        LocationSegment::from("+1"),
        LocationSegment::Index(10)
    ]; "names with a leading zero or plus between indices")]
    fn test_into_iter(location: &str, expected_segments: &[LocationSegment]) {
        let loc = Location(Arc::from(location.to_string()));
        assert_eq!(loc.into_iter().collect::<Vec<_>>(), expected_segments);
    }

    #[test_case(&[LocationSegment::from("200")]; "name")]
    #[test_case(&[LocationSegment::Index(200)]; "index")]
    #[test_case(&[LocationSegment::from("0"), LocationSegment::Index(0), LocationSegment::from("007"), LocationSegment::from("1")]; "names and indices")]
    #[test_case(&[LocationSegment::from("1"), LocationSegment::from("a/b~"), LocationSegment::from("")]; "name before escaped and empty ones")]
    fn numeric_names_are_not_indices(segments: &[LocationSegment]) {
        let location = Location::from_iter(segments.to_vec());
        assert_eq!(location.iter().collect::<Vec<_>>(), segments);
        assert_eq!(location, Location::from_escaped(location.as_str()));
    }

    #[test]
    fn locations_sort_by_their_text() {
        let mut locations = [
            Location::new().join("b"),
            Location::new().join(1).join("a"),
            Location::new().join("1"),
            Location::new().join(10),
        ];
        locations.sort();
        assert_eq!(
            locations.each_ref().map(Location::as_str),
            ["/1", "/1/a", "/10", "/b"]
        );
    }

    #[test_case(vec![LocationSegment::from("a"), LocationSegment::from("b")], "/a/b"; "properties only")]
    #[test_case(vec![LocationSegment::Index(1), LocationSegment::Index(2)], "/1/2"; "indices only")]
    #[test_case(vec![LocationSegment::from("a"), LocationSegment::Index(1)], "/a/1"; "mixed segments")]
    fn test_from_iter(segments: Vec<LocationSegment>, expected: &str) {
        assert_eq!(Location::from_iter(segments).as_str(), expected);
    }

    #[test]
    fn test_roundtrip_join_iter_rebuild_equals() {
        let loc = Location::new().join("a/b").join(2).join("x~y");

        let segments: Vec<_> = loc.into_iter().collect();

        let rebuilt = segments
            .into_iter()
            .fold(Location::new(), |acc, seg| match seg {
                LocationSegment::Property(p) => acc.join(p),
                LocationSegment::Index(i) => acc.join(i),
            });

        assert_eq!(loc, rebuilt);
    }

    #[test]
    fn test_roundtrip_empty_property_names() {
        let loc = Location::new().join("").join("a").join("").join(0);
        assert_eq!(loc.as_str(), "//a//0");

        let rebuilt: Location = loc.iter().collect();

        assert_eq!(loc, rebuilt);
    }

    #[test]
    fn test_error_instance_path_names_an_empty_property() {
        let schema = json!({"additionalProperties": {"type": "integer"}});
        let instance = json!({"": "bad"});

        let error = crate::validate(&schema, &instance).expect_err("Should fail");

        assert_eq!(error.instance_path().as_str(), "/");
        assert_eq!(
            error.instance_path().iter().collect::<Vec<_>>(),
            [LocationSegment::from("")]
        );
    }

    #[test]
    fn test_validate_error_instance_path_traverses_instance() {
        let schema = json!({
            "type": "object",
            "properties": {
                "table-node": {
                    "type": "array",
                    "items": {
                        "type": "object",
                        "properties": { "~": { "type": "string", "minLength": 1 } },
                        "required": ["~"],
                    }
                }
            },
            "$schema": "https://json-schema.org/draft/2020-12/schema",
        });
        let instance = json!({
            "table-node": [
                { "~": "" },
                { "other-value": "" },
            ],
        });

        let error = crate::validate(&schema, &instance).expect_err("Should fail");

        // Traverse instance using the `instance_path`` segments
        let mut current = &instance;
        for segment in error.instance_path() {
            match segment {
                LocationSegment::Property(property) => {
                    current = &current[property.as_ref()];
                }
                LocationSegment::Index(idx) => {
                    current = &current[idx];
                }
            }
        }
        assert_eq!(
            current,
            instance
                .pointer("/table-node/0/~0")
                .expect("Pointer is valid")
        );
    }

    #[test]
    fn test_deep_path_heap_allocation() {
        // Create a schema with >16 levels of nesting to exercise heap allocation path
        const DEPTH: usize = 20;

        let mut schema = json!({"type": "integer"});
        for i in (0..DEPTH).rev() {
            schema = json!({
                "type": "object",
                "properties": {
                    format!("level{i}"): schema
                }
            });
        }

        let mut instance = json!("not an integer");
        for i in (0..DEPTH).rev() {
            instance = json!({
                format!("level{i}"): instance
            });
        }

        let error = crate::validate(&schema, &instance).expect_err("Should fail");

        // Verify instance_path has correct depth (>16 exercises heap allocation)
        let instance_path = error.instance_path();
        assert_eq!(instance_path.into_iter().count(), DEPTH);
        let expected_instance_path = (0..DEPTH).fold(String::new(), |mut acc, i| {
            use std::fmt::Write;
            write!(acc, "/level{i}").unwrap();
            acc
        });
        assert_eq!(instance_path.as_str(), expected_instance_path);

        // Verify schema_path also has correct depth
        let schema_path = error.schema_path();
        let expected_schema_path = (0..DEPTH).fold(String::new(), |mut acc, i| {
            use std::fmt::Write;
            write!(acc, "/properties/level{i}").unwrap();
            acc
        }) + "/type";
        assert_eq!(schema_path.as_str(), expected_schema_path);
    }

    #[test]
    fn test_dynamic_ref_evaluation_path() {
        let schema = json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "$dynamicAnchor": "node",
            "type": "object",
            "properties": {
                "data": {"type": "string"},
                "child": {"$dynamicRef": "#node"}
            }
        });
        let instance = json!({
            "data": "parent",
            "child": {
                "data": 123
            }
        });

        let error = crate::validate(&schema, &instance).expect_err("Should fail");

        // schema_path is canonical (anchor resolves to root)
        assert_eq!(error.schema_path().as_str(), "/properties/data/type");
        // evaluation_path includes $dynamicRef traversal
        assert_eq!(
            error.evaluation_path().as_str(),
            "/properties/child/$dynamicRef/properties/data/type"
        );
        assert_eq!(error.instance_path().as_str(), "/child/data");
    }

    #[test]
    fn test_nested_ref_evaluation_path() {
        let schema = json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "properties": {
                "order": { "$ref": "#/$defs/Order" }
            },
            "$defs": {
                "Order": {
                    "properties": {
                        "item": { "$ref": "#/$defs/Item" }
                    }
                },
                "Item": { "type": "string" }
            }
        });
        let instance = json!({ "order": { "item": 123 } });

        let error = crate::validate(&schema, &instance).expect_err("Should fail");

        assert_eq!(error.schema_path().as_str(), "/$defs/Item/type");
        assert_eq!(
            error.evaluation_path().as_str(),
            "/properties/order/$ref/properties/item/$ref/type"
        );
        assert_eq!(error.instance_path().as_str(), "/order/item");
    }

    #[test]
    fn test_ref_to_boolean_schema_evaluation_path() {
        let schema = json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "$defs": {
                "deny": false
            },
            "$ref": "#/$defs/deny"
        });

        let instance = json!("anything");
        let error = crate::validate(&schema, &instance).expect_err("Should fail");

        assert_eq!(error.schema_path().as_str(), "/$defs/deny");
        assert_eq!(error.evaluation_path().as_str(), "/$ref");
    }

    #[test]
    fn test_no_ref_evaluation_path_equals_schema_path() {
        let schema = json!({
            "properties": {
                "name": { "type": "string" }
            }
        });
        let instance = json!({ "name": 123 });

        let error = crate::validate(&schema, &instance).expect_err("Should fail");

        assert_eq!(error.schema_path().as_str(), "/properties/name/type");
        assert_eq!(
            error.evaluation_path().as_str(),
            error.schema_path().as_str()
        );
    }
}
