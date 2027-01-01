use jsonschema::{
    canonical::json::{canonical_number, BorrowedNumber},
    json::{narrow_array, narrow_object, Array, Node, Object, Pyo3},
    JsonType,
};
use pyo3::{
    exceptions,
    prelude::*,
    types::{PyBool, PyDict, PyFloat, PyInt, PyList, PyString, PyTuple},
    Borrowed,
};
use serde::{
    ser::{self, Serialize, SerializeMap, SerializeSeq},
    Serializer,
};
use serde_json::ser::{CompactFormatter, Formatter};
use std::{cell::RefCell, io, mem};

/// A serde_json Formatter that writes integer-valued floats as integers.
///
/// NaN and Infinity are NOT handled here - the walk checks for those before calling
/// `serialize_f64`, so `write_f64` only receives finite values.
struct CanonicalFormatter {
    default: CompactFormatter,
}

const I64_UPPER_EXCLUSIVE_F64: f64 = 9_223_372_036_854_775_808.0;
const I64_LOWER_INCLUSIVE_F64: f64 = -9_223_372_036_854_775_808.0;
const U64_UPPER_EXCLUSIVE_F64: f64 = 18_446_744_073_709_551_616.0;
const MAX_SCRATCH_POOL_SIZE: usize = 8;
const MAX_SCRATCH_CAPACITY: usize = 16_384;

impl Formatter for CanonicalFormatter {
    #[inline]
    fn write_f64<W: io::Write + ?Sized>(&mut self, writer: &mut W, value: f64) -> io::Result<()> {
        // Integral floats expand to the exact value of the double, which is not the
        // shortest-roundtrip text, so they cannot go through `canonical_number`.
        if value.fract() == 0.0 {
            if (0.0..U64_UPPER_EXCLUSIVE_F64).contains(&value) {
                // SAFETY: range check above guarantees lossless conversion.
                let int = unsafe { value.to_int_unchecked::<u64>() };
                return self.default.write_u64(writer, int);
            }
            if (I64_LOWER_INCLUSIVE_F64..I64_UPPER_EXCLUSIVE_F64).contains(&value) {
                // SAFETY: range check above guarantees lossless conversion.
                let int = unsafe { value.to_int_unchecked::<i64>() };
                return self.default.write_i64(writer, int);
            }
            return write!(writer, "{value:.0}");
        }
        let mut buffer = zmij::Buffer::new();
        let text = buffer.format_finite(value);
        match canonical_number(text) {
            Some(canonical) => writer.write_all(canonical.as_bytes()),
            None => writer.write_all(text.as_bytes()),
        }
    }
}

type Member<'py> = (&'py str, Borrowed<'py, 'py, PyAny>);

/// The members of one dict, in a buffer the dicts written after it reuse.
struct MemberScratch<'scratch, 'py> {
    members: Vec<Member<'py>>,
    pool: &'scratch RefCell<Vec<Vec<Member<'py>>>>,
}

impl<'scratch, 'py> MemberScratch<'scratch, 'py> {
    fn sorted(
        pool: &'scratch RefCell<Vec<Vec<Member<'py>>>>,
        source: impl Iterator<Item = Member<'py>>,
        length: usize,
    ) -> Self {
        let mut members = pool.borrow_mut().pop().unwrap_or_default();
        members.reserve(length);
        members.extend(source);
        let mut has_repeated = false;
        // By the UTF-8 bytes of the names
        members.sort_by(|(left, _), (right, _)| {
            let order = left.cmp(right);
            has_repeated |= order.is_eq();
            order
        });
        if has_repeated {
            // Of the members of one name the last one counts, as in the JSON value of the dict
            members.dedup_by(|next, kept| {
                let repeated = next.0 == kept.0;
                if repeated {
                    mem::swap(next, kept);
                }
                repeated
            });
        }
        MemberScratch { members, pool }
    }
}

impl Drop for MemberScratch<'_, '_> {
    fn drop(&mut self) {
        self.members.clear();
        let members = mem::take(&mut self.members);
        if members.capacity() > MAX_SCRATCH_CAPACITY {
            return;
        }
        let mut pool = self.pool.borrow_mut();
        if pool.len() < MAX_SCRATCH_POOL_SIZE {
            pool.push(members);
            return;
        }
        if let Some(smallest) = pool.iter_mut().min_by_key(|members| members.capacity()) {
            if members.capacity() > smallest.capacity() {
                *smallest = members;
            }
        }
    }
}

/// Writes one Python value. What cannot be read is recorded for `inspect` to raise.
struct CanonicalNode<'scratch, 'py> {
    node: Borrowed<'py, 'py, PyAny>,
    recursion_depth: u8,
    scratch_pool: &'scratch RefCell<Vec<Vec<Member<'py>>>>,
}

impl<'py> CanonicalNode<'_, 'py> {
    /// The value `node` one level deeper.
    fn child(&self, node: Borrowed<'py, 'py, PyAny>) -> Self {
        CanonicalNode {
            node,
            recursion_depth: self.recursion_depth + 1,
            scratch_pool: self.scratch_pool,
        }
    }

    fn enter<E: ser::Error>(&self) -> Result<(), E> {
        if self.recursion_depth == Pyo3::RECURSION_LIMIT {
            return Err(ser::Error::custom("Recursion limit reached"));
        }
        Ok(())
    }

    #[inline]
    fn serialize_object<S>(
        &self,
        node: Borrowed<'py, 'py, PyAny>,
        serializer: S,
    ) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        self.enter()?;
        // A value of an unsupported type is classified as an object; reading it records the error
        let Some(object) = narrow_object(node) else {
            return serializer.serialize_unit();
        };
        let length = Object::len(&object);
        let members = object.members().take(length);
        if length <= 1 {
            let mut map = serializer.serialize_map(Some(length))?;
            for (name, value) in members {
                map.serialize_entry(name, &self.child(value))?;
            }
            return map.end();
        }
        let sorted = MemberScratch::sorted(self.scratch_pool, members, length);
        let mut map = serializer.serialize_map(Some(sorted.members.len()))?;
        for (name, value) in &sorted.members {
            map.serialize_entry(name, &self.child(*value))?;
        }
        map.end()
    }

    #[inline]
    fn serialize_array<S>(
        &self,
        node: Borrowed<'py, 'py, PyAny>,
        serializer: S,
    ) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        self.enter()?;
        let array = narrow_array(node).expect("the node holds an array");
        let mut sequence = serializer.serialize_seq(Some(Array::len(&array)))?;
        for element in array.elements() {
            sequence.serialize_element(&self.child(element))?;
        }
        sequence.end()
    }
}

impl Serialize for CanonicalNode<'_, '_> {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        let node = self.node;
        // The class is checked first, as a failed `cast_exact` costs more than the check
        if node.is_exact_instance_of::<PyString>() {
            if let Ok(string) = node.cast_exact::<PyString>() {
                // A string without UTF-8 text goes on to `as_string`, which records why
                if let Ok(text) = string.to_str() {
                    return serializer.serialize_str(text);
                }
            }
        }
        if node.is_exact_instance_of::<PyInt>() {
            return serialize_integer(node, serializer);
        }
        if node.is_exact_instance_of::<PyFloat>() {
            return serialize_float(node, serializer);
        }
        if node.is_none() {
            return serializer.serialize_unit();
        }
        if node.is_exact_instance_of::<PyBool>() {
            return serializer.serialize_bool(node.is(PyBool::new(node.py(), true)));
        }
        if node.is_exact_instance_of::<PyDict>() {
            return self.serialize_object(node, serializer);
        }
        if node.is_exact_instance_of::<PyList>() {
            return self.serialize_array(node, serializer);
        }
        let (json_type, node) = Pyo3::resolve_enum(node);
        match json_type {
            JsonType::String => serializer.serialize_str(&node.as_string().unwrap_or_default()),
            JsonType::Integer | JsonType::Number => serialize_number(node, serializer),
            JsonType::Boolean => serializer.serialize_bool(node.as_boolean() == Some(true)),
            JsonType::Null => serializer.serialize_unit(),
            JsonType::Object => self.serialize_object(node, serializer),
            JsonType::Array => self.serialize_array(node, serializer),
        }
    }
}

#[inline]
fn serialize_integer<S>(node: Borrowed<'_, '_, PyAny>, serializer: S) -> Result<S::Ok, S::Error>
where
    S: Serializer,
{
    match Pyo3::read_integer(node) {
        Some(value) => serializer.serialize_i64(value),
        None => serialize_number_text(node, serializer),
    }
}

#[inline]
fn serialize_float<S>(node: Borrowed<'_, '_, PyAny>, serializer: S) -> Result<S::Ok, S::Error>
where
    S: Serializer,
{
    match node.cast_exact::<PyFloat>().map(|float| float.value()) {
        // `CanonicalFormatter::write_f64` handles integer-valued conversion
        Ok(value) if value.is_finite() => serializer.serialize_f64(value),
        // JSON has no NaN/Infinity: canonicalize to null
        _ => serializer.serialize_unit(),
    }
}

fn serialize_number<S>(node: Borrowed<'_, '_, PyAny>, serializer: S) -> Result<S::Ok, S::Error>
where
    S: Serializer,
{
    if node.is_exact_instance_of::<PyInt>() {
        serialize_integer(node, serializer)
    } else if node.is_exact_instance_of::<PyFloat>() {
        serialize_float(node, serializer)
    } else {
        serialize_number_text(node, serializer)
    }
}

fn serialize_number_text<S>(node: Borrowed<'_, '_, PyAny>, serializer: S) -> Result<S::Ok, S::Error>
where
    S: Serializer,
{
    let Some(number) = Pyo3::read_number_text(node) else {
        return serializer.serialize_unit();
    };
    let text = number.to_str().unwrap_or_default();
    let canonical = canonical_number(text);
    BorrowedNumber(canonical.as_deref().unwrap_or(text)).serialize(serializer)
}

fn initial_output_capacity(node: Borrowed<'_, '_, PyAny>) -> usize {
    const MIN_CAPACITY: usize = 16;
    const MAX_PREALLOC: usize = 1 << 20; // 1 MiB

    let estimated = if let Ok(dict) = node.cast::<PyDict>() {
        dict.len().saturating_mul(24).saturating_add(2)
    } else if let Ok(list) = node.cast::<PyList>() {
        list.len().saturating_mul(12).saturating_add(2)
    } else if let Ok(tuple) = node.cast::<PyTuple>() {
        tuple.len().saturating_mul(12).saturating_add(2)
    } else {
        64
    };
    estimated.clamp(MIN_CAPACITY, MAX_PREALLOC)
}

fn to_canonical_string(object: Borrowed<'_, '_, PyAny>) -> PyResult<String> {
    Pyo3::inspect_document(object, || {
        let mut output = Vec::with_capacity(initial_output_capacity(object));
        let formatter = CanonicalFormatter {
            default: CompactFormatter,
        };
        let mut serializer = serde_json::Serializer::with_formatter(&mut output, formatter);
        CanonicalNode {
            node: object,
            recursion_depth: 0,
            scratch_pool: &RefCell::new(Vec::new()),
        }
        .serialize(&mut serializer)?;
        Ok(unsafe { String::from_utf8_unchecked(output) })
    })?
    .map_err(|error: serde_json::Error| exceptions::PyValueError::new_err(error.to_string()))
}

/// to_string(object)
///
/// Serialize a Python object to a canonical JSON string.
///
/// JSON values that differ only in key order or number form give equal strings, so the output
/// works as a dedup key.
///
/// - Dict keys are sorted by their UTF-8 bytes.
/// - Integer-valued floats are serialized as integers (1.0 becomes 1).
/// - NaN and Infinity are serialized as null.
/// - Output is always compact.
///
/// Raises ValueError on serialization failure (e.g., recursion limit exceeded,
/// unsupported type, lone surrogates in strings).
#[pyfunction(name = "to_string")]
pub(crate) fn canonical_json_to_string(object: &Bound<'_, PyAny>) -> PyResult<String> {
    to_canonical_string(object.as_borrowed())
}
