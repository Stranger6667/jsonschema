pub(crate) mod json;

use std::{
    collections::BTreeMap,
    hash::{Hash, Hasher},
};

use jsonschema::canonical::{
    CanonicalKind, CanonicalSchema, CanonicalView, Cause, Containment, Distinctness,
    ObjectViolationView, RawReason, Satisfiability, UnknownContainmentReason,
    UnknownSatisfiabilityReason, UnsatisfiableReason,
};

use pyo3::{
    prelude::*,
    types::{PyDict, PyFrozenSet, PyTuple},
};

/// A Python enum mirroring a core one: the same variants, converting both ways, exposing the
/// core's `snake_case` label as `.value`.
macro_rules! label_enum {
    (
        $(#[$attr:meta])*
        $py:ident => $core:ident as $name:literal {
            $($variant:ident = $member:literal),+ $(,)?
        }
    ) => {
        $(#[$attr])*
        #[pyclass(
            eq,
            hash,
            frozen,
            module = "jsonschema_rs.canonical",
            name = $name
        )]
        #[derive(Clone, Copy, PartialEq, Eq, Hash)]
        pub(crate) enum $py {
            $(#[pyo3(name = $member)] $variant),+
        }

        impl From<$py> for $core {
            fn from(value: $py) -> Self {
                match value {
                    $($py::$variant => Self::$variant),+
                }
            }
        }

        impl From<$core> for $py {
            fn from(value: $core) -> Self {
                match value {
                    $($core::$variant => Self::$variant),+
                }
            }
        }

        #[pymethods]
        impl $py {
            /// `snake_case` label of this member (e.g. `"yes"`, `"multi_type"`), fixed per member
            /// and suitable for matching.
            #[getter]
            #[allow(clippy::trivially_copy_pass_by_ref)]
            fn value(&self) -> &'static str {
                $core::from(*self).as_str()
            }

            /// The label, so a member reads as itself in text.
            #[allow(clippy::trivially_copy_pass_by_ref)]
            fn __str__(&self) -> &'static str {
                $core::from(*self).as_str()
            }
        }
    };
}

/// A Python enum of the two decided results of a check, exposing each one's `snake_case`
/// label as `.value`.
macro_rules! decided_enum {
    ($(#[$attr:meta])* $py:ident as $name:literal) => {
        $(#[$attr])*
        #[pyclass(
            eq,
            hash,
            frozen,
            module = "jsonschema_rs.canonical",
            name = $name
        )]
        #[derive(Clone, Copy, PartialEq, Eq, Hash)]
        pub(crate) enum $py {
            #[pyo3(name = "YES")]
            Yes,
            #[pyo3(name = "NO")]
            No,
        }

        #[pymethods]
        impl $py {
            /// `snake_case` label of this member (e.g. `"yes"`), fixed per member and suitable for
            /// matching.
            #[getter]
            #[allow(clippy::trivially_copy_pass_by_ref)]
            fn value(&self) -> &'static str {
                match self {
                    Self::Yes => "yes",
                    Self::No => "no",
                }
            }

            /// The label, so a member reads as itself in text.
            #[allow(clippy::trivially_copy_pass_by_ref)]
            fn __str__(&self) -> &'static str {
                self.value()
            }
        }
    };
}

/// A frozen Python class whose attributes are its fields, listed in `__match_args__` in the order
/// they are declared. Methods may follow the fields.
macro_rules! view_class {
    (
        $(#[$attr:meta])*
        struct $name:ident {
            $($field:ident: $ty:ty),+ $(,)?
        }
        $($method:tt)*
    ) => {
        $(#[$attr])*
        #[pyclass(frozen, get_all, module = "jsonschema_rs.canonical")]
        pub(crate) struct $name {
            $($field: $ty),+
        }

        #[pymethods]
        impl $name {
            #[classattr]
            fn __match_args__(py: Python<'_>) -> PyResult<Bound<'_, PyTuple>> {
                PyTuple::new(py, [$(stringify!($field)),+])
            }

            $($method)*
        }
    };
}

decided_enum! {
    /// Whether one schema accepts every value another accepts, where that is decided.
    PyContainment as "Containment"
}

decided_enum! {
    /// Whether any value satisfies a schema, where that is decided.
    PySatisfiability as "Satisfiability"
}

label_enum! {
    /// Why ``covers`` could not decide.
    PyUnknownContainmentReason => UnknownContainmentReason as "UnknownContainmentReason" {
        TooManyRecursiveReferences = "TOO_MANY_RECURSIVE_REFERENCES",
        TooManyCombinations = "TOO_MANY_COMBINATIONS",
        InexactKeywordCombination = "INEXACT_KEYWORD_COMBINATION",
        DifferenceTooLarge = "DIFFERENCE_TOO_LARGE",
        DifferenceNotExpressible = "DIFFERENCE_NOT_EXPRESSIBLE",
        CounterexampleNotFound = "COUNTEREXAMPLE_NOT_FOUND",
    }
}

label_enum! {
    /// Why ``satisfiability`` could not decide.
    PyUnknownSatisfiabilityReason => UnknownSatisfiabilityReason as "UnknownSatisfiabilityReason" {
        UnsupportedSchema = "UNSUPPORTED_SCHEMA",
        ExampleSearchTooLarge = "EXAMPLE_SEARCH_TOO_LARGE",
        ExampleNotFound = "EXAMPLE_NOT_FOUND",
    }
}

label_enum! {
    /// What an array requires of its elements: all distinct, some repeated, or neither.
    PyDistinctness => Distinctness as "Distinctness" {
        Unconstrained = "UNCONSTRAINED",
        AllDistinct = "ALL_DISTINCT",
        SomeRepeated = "SOME_REPEATED",
    }
}

label_enum! {
    /// Why canonicalization kept a document as ``Raw``.
    PyRawReason => RawReason as "RawReason" {
        UnknownDialect = "UNKNOWN_DIALECT",
        Unmodeled = "UNMODELED",
        OutgrewIntersections = "OUTGREW_INTERSECTIONS",
        OutgrewCases = "OUTGREW_CASES",
        InexactIntersection = "INEXACT_INTERSECTION",
    }
}

label_enum! {
    /// Structural discriminant of a canonical node, one member per view class.
    PyCanonicalKind => CanonicalKind as "CanonicalKind" {
        MultiType = "MULTI_TYPE",
        TypedGroup = "TYPED_GROUP",
        String = "STRING",
        Integer = "INTEGER",
        Number = "NUMBER",
        Array = "ARRAY",
        Object = "OBJECT",
        Const = "CONST",
        Enum = "ENUM",
        Not = "NOT",
        AllOf = "ALL_OF",
        AnyOf = "ANY_OF",
        OneOf = "ONE_OF",
        Reference = "REFERENCE",
        True = "TRUE",
        False = "FALSE",
        Raw = "RAW",
    }
}

/// Canonical representation of a JSON Schema, obtained via :func:`canonicalize`.
#[pyclass(frozen, name = "CanonicalSchema")]
pub(crate) struct PyCanonicalSchema {
    inner: CanonicalSchema,
}

#[pymethods]
impl PyCanonicalSchema {
    /// Convert this canonical schema back to a plain Python JSON value.
    /// A node below the document root keeps that root, so a `#` inside it keeps naming
    /// the document.
    fn to_json_schema(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        crate::value_to_python(py, &self.inner.to_json_schema())
    }

    /// The JSON Schema draft as an integer: 4, 6, 7, 19 (2019-09), or 20 (2020-12).
    #[getter]
    fn draft(&self) -> u8 {
        match self.inner.draft() {
            jsonschema::Draft::Draft4 => 4,
            jsonschema::Draft::Draft6 => 6,
            jsonschema::Draft::Draft7 => 7,
            jsonschema::Draft::Draft201909 => 19,
            _ => 20,
        }
    }

    /// Whether an `integer` of this schema rejects a whole number written with a fraction, like
    /// `1.0`. Draft 4 says so, and a schema of a later draft that reads a Draft 4 resource keeps
    /// it.
    #[getter]
    fn excludes_integer_valued_floats(&self) -> bool {
        self.inner.excludes_integer_valued_floats()
    }

    /// Structural kind of this node.
    #[getter]
    fn kind(&self) -> PyCanonicalKind {
        self.inner.kind().into()
    }

    /// Return the single view object for this node; dispatch with ``match``.
    fn view(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        Ok(match self.inner.view() {
            CanonicalView::MultiType(set) => Py::new(
                py,
                MultiTypeView {
                    types: set.iter().map(|ty| ty.to_string()).collect(),
                },
            )?
            .into_any(),
            CanonicalView::TypedGroup(group) => Py::new(
                py,
                TypedGroupView {
                    type_name: group.ty.to_string(),
                    body: Py::new(py, PyCanonicalSchema { inner: group.body })?.into_any(),
                },
            )?
            .into_any(),
            CanonicalView::Const(value) => Py::new(
                py,
                ConstView {
                    value: crate::value_to_python(py, &value)?,
                },
            )?
            .into_any(),
            CanonicalView::Enum(values) => Py::new(
                py,
                EnumView {
                    values: values
                        .iter()
                        .map(|value| crate::value_to_python(py, value))
                        .collect::<PyResult<_>>()?,
                },
            )?
            .into_any(),
            CanonicalView::AnyOf(branches) => Py::new(
                py,
                AnyOfView {
                    branches: branches
                        .into_iter()
                        .map(|branch| {
                            Ok(Py::new(py, PyCanonicalSchema { inner: branch })?.into_any())
                        })
                        .collect::<PyResult<_>>()?,
                },
            )?
            .into_any(),
            CanonicalView::OneOf(branches) => Py::new(
                py,
                OneOfView {
                    branches: branches
                        .into_iter()
                        .map(|branch| {
                            Ok(Py::new(py, PyCanonicalSchema { inner: branch })?.into_any())
                        })
                        .collect::<PyResult<_>>()?,
                },
            )?
            .into_any(),
            CanonicalView::AllOf(branches) => Py::new(
                py,
                AllOfView {
                    branches: branches
                        .into_iter()
                        .map(|branch| {
                            Ok(Py::new(py, PyCanonicalSchema { inner: branch })?.into_any())
                        })
                        .collect::<PyResult<_>>()?,
                },
            )?
            .into_any(),
            CanonicalView::Not(schema) => Py::new(
                py,
                NotView {
                    schema: Py::new(py, PyCanonicalSchema { inner: *schema })?,
                },
            )?
            .into_any(),
            CanonicalView::Reference(uri) => Py::new(py, ReferenceView { uri })?.into_any(),
            CanonicalView::String(view) => Py::new(
                py,
                StringView {
                    min_length: view
                        .min_length
                        .map(|number| {
                            crate::value_to_python(py, &serde_json::Value::Number(number))
                        })
                        .transpose()?,
                    max_length: view
                        .max_length
                        .map(|number| {
                            crate::value_to_python(py, &serde_json::Value::Number(number))
                        })
                        .transpose()?,
                    patterns: view.patterns,
                    excluded_patterns: view.excluded_patterns,
                    formats: view.formats,
                    excluded_formats: view.excluded_formats,
                    content_media_types: view.content_media_types,
                    content_encodings: view.content_encodings,
                    excluded: view.excluded,
                    encoded_contents: view
                        .encoded_contents
                        .into_iter()
                        .map(|content| {
                            Py::new(
                                py,
                                EncodedContentView {
                                    encoding: content.encoding,
                                    media_type: content.media_type,
                                },
                            )
                        })
                        .collect::<PyResult<_>>()?,
                },
            )?
            .into_any(),
            CanonicalView::Number(view) => Py::new(
                py,
                NumberView {
                    minimum: view
                        .minimum
                        .map(|number| {
                            crate::value_to_python(py, &serde_json::Value::Number(number))
                        })
                        .transpose()?,
                    exclusive_minimum: view.exclusive_minimum,
                    maximum: view
                        .maximum
                        .map(|number| {
                            crate::value_to_python(py, &serde_json::Value::Number(number))
                        })
                        .transpose()?,
                    exclusive_maximum: view.exclusive_maximum,
                    multiple_of: divisors_to_python(py, view.multiple_of)?,
                    not_multiple_of: divisors_to_python(py, view.not_multiple_of)?,
                    excludes_integers: view.excludes_integers,
                },
            )?
            .into_any(),
            CanonicalView::Integer(view) => Py::new(
                py,
                IntegerView {
                    minimum: view
                        .minimum
                        .map(|number| {
                            crate::value_to_python(py, &serde_json::Value::Number(number))
                        })
                        .transpose()?,
                    maximum: view
                        .maximum
                        .map(|number| {
                            crate::value_to_python(py, &serde_json::Value::Number(number))
                        })
                        .transpose()?,
                    multiple_of: divisors_to_python(py, view.multiple_of)?,
                    not_multiple_of: divisors_to_python(py, view.not_multiple_of)?,
                },
            )?
            .into_any(),
            CanonicalView::Array(view) => Py::new(
                py,
                ArrayView {
                    min_items: view
                        .min_items
                        .map(|number| {
                            crate::value_to_python(py, &serde_json::Value::Number(number))
                        })
                        .transpose()?,
                    max_items: view
                        .max_items
                        .map(|number| {
                            crate::value_to_python(py, &serde_json::Value::Number(number))
                        })
                        .transpose()?,
                    distinctness: view.distinctness.into(),
                    prefix_items: view
                        .prefix_items
                        .into_iter()
                        .map(|schema| Py::new(py, PyCanonicalSchema { inner: schema }))
                        .collect::<PyResult<_>>()?,
                    items: view
                        .items
                        .map(|items| Py::new(py, PyCanonicalSchema { inner: items }))
                        .transpose()?,
                    contains: view
                        .contains
                        .into_iter()
                        .map(|entry| {
                            Py::new(
                                py,
                                ContainsView {
                                    schema: Py::new(
                                        py,
                                        PyCanonicalSchema {
                                            inner: entry.schema,
                                        },
                                    )?,
                                    min_contains: entry
                                        .min_contains
                                        .map(|number| {
                                            crate::value_to_python(
                                                py,
                                                &serde_json::Value::Number(number),
                                            )
                                        })
                                        .transpose()?,
                                    max_contains: entry
                                        .max_contains
                                        .map(|number| {
                                            crate::value_to_python(
                                                py,
                                                &serde_json::Value::Number(number),
                                            )
                                        })
                                        .transpose()?,
                                },
                            )
                        })
                        .collect::<PyResult<_>>()?,
                },
            )?
            .into_any(),
            CanonicalView::Object(view) => Py::new(
                py,
                ObjectView {
                    min_properties: view
                        .min_properties
                        .map(|number| {
                            crate::value_to_python(py, &serde_json::Value::Number(number))
                        })
                        .transpose()?,
                    max_properties: view
                        .max_properties
                        .map(|number| {
                            crate::value_to_python(py, &serde_json::Value::Number(number))
                        })
                        .transpose()?,
                    required: view.required,
                    property_names: view
                        .property_names
                        .map(|names| Py::new(py, PyCanonicalSchema { inner: names }))
                        .transpose()?,
                    properties: view
                        .properties
                        .into_iter()
                        .map(|(key, schema)| {
                            Ok((key, Py::new(py, PyCanonicalSchema { inner: schema })?))
                        })
                        .collect::<PyResult<_>>()?,
                    pattern_properties: view
                        .pattern_properties
                        .into_iter()
                        .map(|(pattern, schema)| {
                            Ok((pattern, Py::new(py, PyCanonicalSchema { inner: schema })?))
                        })
                        .collect::<PyResult<_>>()?,
                    additional_properties: view
                        .additional_properties
                        .map(|additional| Py::new(py, PyCanonicalSchema { inner: additional }))
                        .transpose()?,
                    violations: view
                        .violations
                        .into_iter()
                        .map(|violation| object_violation_to_python(py, violation))
                        .collect::<PyResult<_>>()?,
                },
            )?
            .into_any(),
            CanonicalView::True => Py::new(py, TrueView)?.into_any(),
            CanonicalView::False => Py::new(py, FalseView)?.into_any(),
            CanonicalView::Raw(raw) => Py::new(
                py,
                RawView {
                    schema: crate::value_to_python(py, &raw.schema)?,
                    reason: raw.reason.into(),
                    pointer: raw.pointer,
                },
            )?
            .into_any(),
        })
    }

    /// Every value both schemas accept.
    fn intersect(&self, py: Python<'_>, other: &Self) -> PyResult<Self> {
        self.inner
            .intersect(&other.inner)
            .map(|inner| Self { inner })
            .map_err(|error| canonicalization_error(py, error))
    }

    /// Every value either schema accepts.
    fn union(&self, py: Python<'_>, other: &Self) -> PyResult<Self> {
        self.inner
            .union(&other.inner)
            .map(|inner| Self { inner })
            .map_err(|error| canonicalization_error(py, error))
    }

    /// Every value this schema accepts and ``other`` rejects.
    ///
    /// ``old.subtract(new)`` is unsatisfiable when ``new`` accepts every value ``old`` accepts.
    /// With two drafts, the result is written under the earlier draft. Raises ``UnsupportedResult``
    /// when that draft has no keyword for the result.
    fn subtract(&self, py: Python<'_>, other: &Self) -> PyResult<Self> {
        self.inner
            .subtract(&other.inner)
            .map(|inner| Self { inner })
            .map_err(|error| canonicalization_error(py, error))
    }

    /// Whether this schema accepts every value ``other`` accepts.
    ///
    /// ``Containment.YES`` or ``Containment.NO`` where that is decided, and otherwise the
    /// ``UnknownContainmentReason`` member saying why it is not. Only ``YES`` proves containment: test for it,
    /// and treat an ``UnknownContainmentReason`` result like ``NO``.
    fn covers(&self, py: Python<'_>, other: &Self) -> PyResult<Py<PyAny>> {
        let result = self
            .inner
            .covers(&other.inner)
            .map_err(|error| canonicalization_error(py, error))?;
        Ok(match result {
            Containment::Yes => PyContainment::Yes.into_pyobject(py)?.into_any().unbind(),
            Containment::No => PyContainment::No.into_pyobject(py)?.into_any().unbind(),
            Containment::Unknown(reason) => PyUnknownContainmentReason::from(reason)
                .into_pyobject(py)?
                .into_any()
                .unbind(),
        })
    }

    /// Every value this schema rejects.
    ///
    /// Raises ``UnsupportedOperand`` when this schema is a ``Raw`` pass-through, and
    /// ``UnsupportedResult`` when the canonical form does not support the negation.
    fn negate(&self, py: Python<'_>) -> PyResult<Self> {
        self.inner
            .negate()
            .map(|inner| Self { inner })
            .map_err(|error| canonicalization_error(py, error))
    }

    /// The reference target registered under ``uri``, or the document itself under ``#``.
    ///
    /// A ``#`` inside the target names the document the target was written in.
    fn definition(&self, uri: &str) -> Option<Self> {
        self.inner.definition(uri).map(|inner| Self { inner })
    }

    /// Map of reference URI -> canonical target for every known target reachable from this schema.
    fn definitions<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, pyo3::types::PyDict>> {
        let dict = pyo3::types::PyDict::new(py);
        for (uri, target) in self.inner.definitions() {
            dict.set_item(uri, PyCanonicalSchema { inner: target })?;
        }
        Ok(dict)
    }

    fn __hash__(&self) -> u64 {
        let mut hasher = ahash::AHasher::default();
        self.inner.hash(&mut hasher);
        hasher.finish()
    }

    /// Whether any value satisfies this schema.
    ///
    /// ``Satisfiability.YES`` or ``Satisfiability.NO`` where that is decided, and otherwise the
    /// ``UnknownSatisfiabilityReason`` member saying why it is not. Only ``NO`` proves the schema
    /// accepts nothing: test for it, and treat an ``UnknownSatisfiabilityReason`` result like ``YES``.
    fn satisfiability(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        Ok(match self.inner.satisfiability() {
            Satisfiability::Yes => PySatisfiability::Yes.into_pyobject(py)?.into_any().unbind(),
            Satisfiability::No => PySatisfiability::No.into_pyobject(py)?.into_any().unbind(),
            Satisfiability::Unknown(reason) => PyUnknownSatisfiabilityReason::from(reason)
                .into_pyobject(py)?
                .into_any()
                .unbind(),
        })
    }

    fn __eq__(&self, other: &Bound<'_, PyAny>) -> bool {
        other
            .cast::<PyCanonicalSchema>()
            .is_ok_and(|other| self.inner == other.get().inner)
    }

    fn __repr__(&self) -> String {
        // Bounded: `repr` runs implicitly (REPLs, debuggers, f-strings) and a full
        // `to_json_schema` re-emits the whole document.
        format!(
            "<CanonicalSchema kind={} draft={:?}>",
            self.inner.kind().as_str(),
            self.inner.draft()
        )
    }
}

view_class! {
    /// A schema the canonical form does not support structurally, kept verbatim.
    struct RawView {
        schema: Py<PyAny>,
        reason: PyRawReason,
        pointer: Option<String>,
    }
}

/// Matches any value.
#[pyclass(frozen, name = "TrueView", module = "jsonschema_rs.canonical")]
pub(crate) struct TrueView;

/// Matches no value.
#[pyclass(frozen, name = "FalseView", module = "jsonschema_rs.canonical")]
pub(crate) struct FalseView;

view_class! {
    /// Accepts a value when its JSON type is in ``types``.
    struct MultiTypeView {
        types: Vec<String>,
    }
}

view_class! {
    /// Accepts a value when its JSON type is ``type_name`` and ``body`` accepts it.
    struct TypedGroupView {
        type_name: String,
        body: Py<PyAny>,
    }
}

view_class! {
    /// A string within ``min_length``/``max_length``, matching every listed constraint and none of the
    /// excluded ones.
    struct StringView {
        min_length: Option<Py<PyAny>>,
        max_length: Option<Py<PyAny>>,
        patterns: Vec<String>,
        excluded_patterns: Vec<String>,
        formats: Vec<String>,
        excluded_formats: Vec<String>,
        content_media_types: Vec<String>,
        content_encodings: Vec<String>,
        excluded: Vec<String>,
        encoded_contents: Vec<Py<EncodedContentView>>,
    }
}

view_class! {
    /// The string decodes from ``encoding`` to a string of ``media_type``.
    struct EncodedContentView {
        encoding: String,
        media_type: String,
    }
}

view_class! {
    /// An array value's constraints.
    // The fields are named after the keywords they came from, whose names share the suffix.
    #[allow(clippy::struct_field_names)]
    struct ArrayView {
        min_items: Option<Py<PyAny>>,
        max_items: Option<Py<PyAny>>,
        distinctness: PyDistinctness,
        prefix_items: Vec<Py<PyCanonicalSchema>>,
        items: Option<Py<PyCanonicalSchema>>,
        contains: Vec<Py<ContainsView>>,
    }
}

view_class! {
    /// One `contains` requirement of an array. An absent minimum means the default of one.
    struct ContainsView {
        schema: Py<PyCanonicalSchema>,
        min_contains: Option<Py<PyAny>>,
        max_contains: Option<Py<PyAny>>,
    }
}

view_class! {
    /// An object value's constraints.
    struct ObjectView {
        min_properties: Option<Py<PyAny>>,
        max_properties: Option<Py<PyAny>>,
        required: Vec<String>,
        property_names: Option<Py<PyCanonicalSchema>>,
        properties: std::collections::BTreeMap<String, Py<PyCanonicalSchema>>,
        pattern_properties: std::collections::BTreeMap<String, Py<PyCanonicalSchema>>,
        additional_properties: Option<Py<PyCanonicalSchema>>,
        violations: Vec<Py<PyAny>>,
    }
}

view_class! {
    /// The object has a key whose name ``schema`` rejects.
    struct NameFailsView {
        schema: Py<PyCanonicalSchema>,
    }
}

view_class! {
    /// The object has a key outside ``names``, matching no ``patterns``, whose value ``additional``
    /// rejects.
    struct UndeclaredValueFailsView {
        names: Vec<String>,
        patterns: Vec<String>,
        additional: Py<PyCanonicalSchema>,
    }
}

view_class! {
    /// The object has a key matching ``pattern`` whose value ``schema`` rejects.
    struct PatternValueFailsView {
        pattern: String,
        schema: Py<PyCanonicalSchema>,
    }
}

view_class! {
    /// A number value within a real interval.
    struct NumberView {
        minimum: Option<Py<PyAny>>,
        exclusive_minimum: bool,
        maximum: Option<Py<PyAny>>,
        exclusive_maximum: bool,
        multiple_of: Vec<Py<PyAny>>,
        not_multiple_of: Vec<Py<PyAny>>,
        excludes_integers: bool,
    }
}

view_class! {
    /// An integer value within a range, a multiple of every ``multiple_of`` divisor and of no
    /// ``not_multiple_of`` divisor.
    struct IntegerView {
        minimum: Option<Py<PyAny>>,
        maximum: Option<Py<PyAny>>,
        multiple_of: Vec<Py<PyAny>>,
        not_multiple_of: Vec<Py<PyAny>>,
    }
}

view_class! {
    /// Accepts a value when at least one branch accepts it.
    struct AnyOfView {
        branches: Vec<Py<PyAny>>,
    }
}

view_class! {
    /// Accepts a value when exactly one branch accepts it.
    struct OneOfView {
        branches: Vec<Py<PyAny>>,
    }
}

view_class! {
    /// Accepts a value when every branch accepts it.
    struct AllOfView {
        branches: Vec<Py<PyAny>>,
    }
}

view_class! {
    /// Accepts the values ``schema`` rejects, keeping its references symbolic.
    struct NotView {
        schema: Py<PyCanonicalSchema>,
    }
}

view_class! {
    /// A symbolic JSON Schema reference.
    struct ReferenceView {
        uri: String,
    }
}

view_class! {
    /// Exactly one accepted value.
    struct ConstView {
        value: Py<PyAny>,
    }
}

view_class! {
    /// A sorted, deduplicated finite set of accepted values.
    struct EnumView {
        values: Vec<Py<PyAny>>,
    }
}

/// One part of a schema object, as a reason names it.
#[pyclass(
    eq,
    frozen,
    hash,
    from_py_object,
    name = "Cause",
    module = "jsonschema_rs.canonical"
)]
#[derive(Clone, PartialEq, Eq, Hash)]
pub(crate) struct PyCause {
    /// JSON Pointer of the schema object holding `keywords`, or of the subschema itself.
    #[pyo3(get)]
    pointer: String,
    /// Keywords of one family that constrain values at `pointer`; empty for a whole subschema.
    #[pyo3(get)]
    keywords: Vec<String>,
}

#[pymethods]
impl PyCause {
    #[classattr]
    fn __match_args__() -> (&'static str, &'static str) {
        ("pointer", "keywords")
    }

    fn __repr__(&self, py: Python<'_>) -> PyResult<String> {
        // Through Python's own `repr`, so a pointer holding a quote reads back as it was written.
        let pointer = pyo3::types::PyString::new(py, &self.pointer).repr()?;
        let keywords = pyo3::types::PyList::new(py, &self.keywords)?.repr()?;
        Ok(format!("Cause(pointer={pointer}, keywords={keywords})"))
    }
}

impl From<Cause> for PyCause {
    fn from(cause: Cause) -> Self {
        Self {
            pointer: cause.pointer,
            keywords: cause.keywords,
        }
    }
}

/// Why a subschema accepts no value.
#[pyclass(eq, name = "UnsatisfiableReason", module = "jsonschema_rs.canonical")]
#[derive(Clone, PartialEq)]
pub(crate) enum PyUnsatisfiableReason {
    /// Written as `false`.
    Literal {},
    /// One part every value must satisfy accepts nothing by itself. A subschema part has a reason
    /// of its own under its pointer.
    Empty { cause: PyCause },
    /// Each part accepts values; no value satisfies all of them together.
    Conflict { causes: Vec<PyCause> },
}

impl From<UnsatisfiableReason> for PyUnsatisfiableReason {
    fn from(reason: UnsatisfiableReason) -> Self {
        match reason {
            UnsatisfiableReason::Literal => Self::Literal {},
            UnsatisfiableReason::Empty(cause) => Self::Empty {
                cause: cause.into(),
            },
            UnsatisfiableReason::Conflict(causes) => Self::Conflict {
                causes: causes.into_iter().map(Into::into).collect(),
            },
        }
    }
}

view_class! {
    /// The subschemas and keywords of a document that accept every value, by JSON Pointer. A
    /// subschema is read with all its keywords, a keyword only with the ones it depends on.
    struct AlwaysValid {
        subschemas: Py<PyFrozenSet>,
        keywords: Py<PyFrozenSet>,
    }

    fn __eq__(&self, py: Python<'_>, other: &Self) -> PyResult<bool> {
        Ok(self.subschemas.bind(py).eq(&other.subschemas)?
            && self.keywords.bind(py).eq(&other.keywords)?)
    }

    fn __repr__(&self, py: Python<'_>) -> PyResult<String> {
        let subschemas = self.subschemas.bind(py).repr()?;
        let keywords = self.keywords.bind(py).repr()?;
        Ok(format!("AlwaysValid(subschemas={subschemas}, keywords={keywords})"))
    }
}

/// Read the keyword arguments every canonicalization entry point takes.
fn build_options<'r>(
    py: Python<'_>,
    draft: Option<u8>,
    formats: Option<&Bound<'_, PyDict>>,
    validate_formats: Option<bool>,
    ignore_unknown_formats: Option<bool>,
    pattern_options: Option<&Bound<'_, PyAny>>,
    retriever: Option<&Bound<'_, PyAny>>,
    registry: Option<&'r crate::registry::Registry>,
    base_uri: Option<String>,
    offline: Option<bool>,
) -> PyResult<jsonschema::canonical::CanonicalizeOptions<'r>> {
    let offline = offline.unwrap_or(false);
    if offline && retriever.is_some() {
        return Err(pyo3::exceptions::PyValueError::new_err(
            "`offline` cannot be used together with `retriever`",
        ));
    }
    let mut options = jsonschema::canonical::options();
    if let Some(draft) = draft {
        options = options.with_draft(crate::get_draft(draft)?);
    }
    if let Some(formats) = formats {
        for (name, check) in formats.iter() {
            options = if check.is_instance_of::<crate::NumberFormat>() {
                options.with_custom_number_format(name.to_string())
            } else if check.is_callable() {
                options.with_custom_format(name.to_string())
            } else {
                return Err(pyo3::exceptions::PyValueError::new_err(format!(
                    "Format checker for '{name}' must be a callable",
                )));
            };
        }
    }
    if let Some(validate_formats) = validate_formats {
        options = options.should_validate_formats(validate_formats);
    }
    if let Some(ignore_unknown_formats) = ignore_unknown_formats {
        options = options.should_ignore_unknown_formats(ignore_unknown_formats);
    }
    if let Some(retriever) = retriever {
        let func = crate::retriever::into_retriever(retriever)?;
        options = options.with_retriever(crate::retriever::Retriever { func });
    }
    if let Some(registry) = registry {
        if retriever.is_none() && !offline {
            if let Some(registry_retriever) = registry.retriever() {
                let func = crate::retriever::into_retriever(registry_retriever.bind(py))?;
                options = options.with_retriever(crate::retriever::Retriever { func });
            }
        }
        options = options.with_registry(registry.inner.as_ref());
    }
    if offline {
        options = options.offline();
    }
    if let Some(base_uri) = base_uri {
        options = options.with_base_uri(base_uri);
    }
    if let Some(pattern_options) = pattern_options {
        match crate::regex::extract_pattern_options(pattern_options)? {
            crate::regex::PyPatternOptions::Fancy(inner) => {
                options = options.with_pattern_options(inner);
            }
            crate::regex::PyPatternOptions::Regex(inner) => {
                options = options.with_pattern_options(inner);
            }
        }
    }
    Ok(options)
}

/// find_unsatisfiable(schema, /, *, draft=None, formats=None, validate_formats=None, ignore_unknown_formats=None, pattern_options=None, retriever=None, registry=None, base_uri=None, offline=None)
///
/// Map the JSON Pointer of each subschema that accepts no value to the reason.
///
/// A pointer left out is not proven satisfiable: for a document the canonical form does not model,
/// the map is empty and ``satisfiability()`` returns ``UNKNOWN``.
///
/// Raises :class:`ValidationError` when the schema fails meta-schema validation and
/// :class:`CanonicalizationError` when the root is not a boolean or an object.
#[pyfunction]
#[pyo3(signature = (schema, /, *, draft=None, formats=None, validate_formats=None, ignore_unknown_formats=None, pattern_options=None, retriever=None, registry=None, base_uri=None, offline=None))]
pub(crate) fn find_unsatisfiable(
    schema: &Bound<'_, PyAny>,
    draft: Option<u8>,
    formats: Option<&Bound<'_, PyDict>>,
    validate_formats: Option<bool>,
    ignore_unknown_formats: Option<bool>,
    pattern_options: Option<&Bound<'_, PyAny>>,
    retriever: Option<&Bound<'_, PyAny>>,
    registry: Option<&crate::registry::Registry>,
    base_uri: Option<String>,
    offline: Option<bool>,
) -> PyResult<BTreeMap<String, PyUnsatisfiableReason>> {
    let schema_value = crate::ser::to_value(schema)?;
    let options = build_options(
        schema.py(),
        draft,
        formats,
        validate_formats,
        ignore_unknown_formats,
        pattern_options,
        retriever,
        registry,
        base_uri,
        offline,
    )?;
    let prepared = options
        .prepare(&schema_value)
        .map_err(|error| canonicalization_error(schema.py(), error))?;
    prepared
        .unsatisfiable()
        .map(reasons_to_python)
        .map_err(|error| canonicalization_error(schema.py(), error))
}

/// find_unsatisfiable_branches(schema, /, *, draft=None, formats=None, validate_formats=None, ignore_unknown_formats=None, pattern_options=None, retriever=None, registry=None, base_uri=None, offline=None)
///
/// Find why each branch of an ``anyOf`` or ``oneOf`` accepts no value.
///
/// Maps the JSON Pointer of each subschema that accepts no value because of one to the reasons its
/// branches fail, by the pointer of the branch.
///
/// A branch left out is not proven to fail.
///
/// Raises :class:`ValidationError` when the schema fails meta-schema validation and
/// :class:`CanonicalizationError` when the root is not a boolean or an object.
#[pyfunction]
#[pyo3(signature = (schema, /, *, draft=None, formats=None, validate_formats=None, ignore_unknown_formats=None, pattern_options=None, retriever=None, registry=None, base_uri=None, offline=None))]
pub(crate) fn find_unsatisfiable_branches(
    schema: &Bound<'_, PyAny>,
    draft: Option<u8>,
    formats: Option<&Bound<'_, PyDict>>,
    validate_formats: Option<bool>,
    ignore_unknown_formats: Option<bool>,
    pattern_options: Option<&Bound<'_, PyAny>>,
    retriever: Option<&Bound<'_, PyAny>>,
    registry: Option<&crate::registry::Registry>,
    base_uri: Option<String>,
    offline: Option<bool>,
) -> PyResult<BTreeMap<String, BTreeMap<String, PyUnsatisfiableReason>>> {
    let schema_value = crate::ser::to_value(schema)?;
    let options = build_options(
        schema.py(),
        draft,
        formats,
        validate_formats,
        ignore_unknown_formats,
        pattern_options,
        retriever,
        registry,
        base_uri,
        offline,
    )?;
    let prepared = options
        .prepare(&schema_value)
        .map_err(|error| canonicalization_error(schema.py(), error))?;
    prepared
        .unsatisfiable_branches()
        .map(|subschemas| {
            subschemas
                .into_iter()
                .map(|(pointer, branches)| (pointer, reasons_to_python(branches)))
                .collect()
        })
        .map_err(|error| canonicalization_error(schema.py(), error))
}

fn reasons_to_python(
    reasons: BTreeMap<String, UnsatisfiableReason>,
) -> BTreeMap<String, PyUnsatisfiableReason> {
    reasons
        .into_iter()
        .map(|(pointer, reason)| (pointer, reason.into()))
        .collect()
}

/// find_always_valid(schema, /, *, draft=None, formats=None, validate_formats=None, ignore_unknown_formats=None, pattern_options=None, retriever=None, registry=None, base_uri=None, offline=None)
///
/// Find the subschemas and keywords that accept every value.
///
/// A pointer left out is not proven to reject a value.
///
/// Raises :class:`ValidationError` when the schema fails meta-schema validation and
/// :class:`CanonicalizationError` when the root is not a boolean or an object.
#[pyfunction]
#[pyo3(signature = (schema, /, *, draft=None, formats=None, validate_formats=None, ignore_unknown_formats=None, pattern_options=None, retriever=None, registry=None, base_uri=None, offline=None))]
pub(crate) fn find_always_valid(
    schema: &Bound<'_, PyAny>,
    draft: Option<u8>,
    formats: Option<&Bound<'_, PyDict>>,
    validate_formats: Option<bool>,
    ignore_unknown_formats: Option<bool>,
    pattern_options: Option<&Bound<'_, PyAny>>,
    retriever: Option<&Bound<'_, PyAny>>,
    registry: Option<&crate::registry::Registry>,
    base_uri: Option<String>,
    offline: Option<bool>,
) -> PyResult<AlwaysValid> {
    let py = schema.py();
    let schema_value = crate::ser::to_value(schema)?;
    let options = build_options(
        py,
        draft,
        formats,
        validate_formats,
        ignore_unknown_formats,
        pattern_options,
        retriever,
        registry,
        base_uri,
        offline,
    )?;
    let found = options
        .prepare(&schema_value)
        .map_err(|error| canonicalization_error(py, error))?
        .always_valid();
    Ok(AlwaysValid {
        subschemas: PyFrozenSet::new(py, found.subschemas)?.unbind(),
        keywords: PyFrozenSet::new(py, found.keywords)?.unbind(),
    })
}

/// canonicalize(schema, /, *, draft=None, formats=None, validate_formats=None, ignore_unknown_formats=None, pattern_options=None, retriever=None, registry=None, base_uri=None, offline=None)
///
/// Parse and normalize a JSON Schema to its canonical form.
///
/// Returns a :class:`CanonicalSchema` that accepts the same values as ``schema``. Raises
/// :class:`ValidationError` when the schema fails meta-schema validation and
/// :class:`canonical.CanonicalizationError` when the root is not a boolean or an object.
#[pyfunction]
#[pyo3(signature = (schema, /, *, draft=None, formats=None, validate_formats=None, ignore_unknown_formats=None, pattern_options=None, retriever=None, registry=None, base_uri=None, offline=None))]
pub(crate) fn canonicalize(
    schema: &Bound<'_, PyAny>,
    draft: Option<u8>,
    formats: Option<&Bound<'_, PyDict>>,
    validate_formats: Option<bool>,
    ignore_unknown_formats: Option<bool>,
    pattern_options: Option<&Bound<'_, PyAny>>,
    retriever: Option<&Bound<'_, PyAny>>,
    registry: Option<&crate::registry::Registry>,
    base_uri: Option<String>,
    offline: Option<bool>,
) -> PyResult<PyCanonicalSchema> {
    let schema_value = crate::ser::to_value(schema)?;
    let options = build_options(
        schema.py(),
        draft,
        formats,
        validate_formats,
        ignore_unknown_formats,
        pattern_options,
        retriever,
        registry,
        base_uri,
        offline,
    )?;
    options
        .canonicalize(&schema_value)
        .map(|inner| PyCanonicalSchema { inner })
        .map_err(|error| canonicalization_error(schema.py(), error))
}

/// Meta-validation failures surface as structured `ValidationError`; everything else maps to the
/// python-side `CanonicalizationError` subclass named after the variant.
fn canonicalization_error(
    py: Python<'_>,
    error: jsonschema::canonical::CanonicalizationError,
) -> PyErr {
    use jsonschema::canonical::CanonicalizationError;
    if let CanonicalizationError::ValidationError(validation) = error {
        return crate::into_py_err(py, validation, None, None).unwrap_or_else(|err| err);
    }
    let name = match &error {
        CanonicalizationError::InvalidSchemaType(_) => "InvalidSchemaType",
        CanonicalizationError::InvalidPattern { .. } => "InvalidPattern",
        CanonicalizationError::IncompatibleOperands(_) => "IncompatibleOperands",
        CanonicalizationError::UnsupportedOperand => "UnsupportedOperand",
        CanonicalizationError::UnsupportedResult => "UnsupportedResult",
        _ => "CanonicalizationError",
    };
    let built = py.import("jsonschema_rs").and_then(|module| {
        module
            .getattr("canonical")?
            .getattr(name)?
            .call1((error.to_string(),))
    });
    match built {
        Ok(object) => PyErr::from_value(object),
        Err(err) => err,
    }
}

pub(crate) fn init_module(py: Python<'_>, module: &Bound<'_, PyModule>) -> PyResult<()> {
    let canonical_module = PyModule::new(py, "canonical")?;

    canonical_module.add_class::<TrueView>()?;
    canonical_module.add_class::<FalseView>()?;
    canonical_module.add_class::<MultiTypeView>()?;
    canonical_module.add_class::<TypedGroupView>()?;
    canonical_module.add_class::<StringView>()?;
    canonical_module.add_class::<IntegerView>()?;
    canonical_module.add_class::<ArrayView>()?;
    canonical_module.add_class::<ContainsView>()?;
    canonical_module.add_class::<EncodedContentView>()?;
    canonical_module.add_class::<ObjectView>()?;
    canonical_module.add_class::<NameFailsView>()?;
    canonical_module.add_class::<UndeclaredValueFailsView>()?;
    canonical_module.add_class::<PatternValueFailsView>()?;
    canonical_module.add_class::<NumberView>()?;
    canonical_module.add_class::<NotView>()?;
    canonical_module.add_class::<AllOfView>()?;
    canonical_module.add_class::<AnyOfView>()?;
    canonical_module.add_class::<OneOfView>()?;
    canonical_module.add_class::<ReferenceView>()?;
    canonical_module.add_class::<ConstView>()?;
    canonical_module.add_class::<EnumView>()?;
    canonical_module.add_class::<RawView>()?;
    canonical_module.add_class::<PyContainment>()?;
    canonical_module.add_class::<PyUnknownContainmentReason>()?;
    canonical_module.add_class::<PySatisfiability>()?;
    canonical_module.add_class::<PyUnknownSatisfiabilityReason>()?;
    canonical_module.add_class::<PyDistinctness>()?;
    canonical_module.add_class::<PyRawReason>()?;
    canonical_module.add_class::<PyCanonicalKind>()?;
    canonical_module.add_class::<AlwaysValid>()?;
    canonical_module.add_class::<PyCause>()?;
    canonical_module.add_class::<PyUnsatisfiableReason>()?;
    canonical_module.add_function(pyo3::wrap_pyfunction!(
        find_always_valid,
        &canonical_module
    )?)?;
    canonical_module.add_function(pyo3::wrap_pyfunction!(
        find_unsatisfiable,
        &canonical_module
    )?)?;
    canonical_module.add_function(pyo3::wrap_pyfunction!(
        find_unsatisfiable_branches,
        &canonical_module
    )?)?;

    let canonical_json_module = PyModule::new(py, "json")?;
    canonical_json_module.add_function(pyo3::wrap_pyfunction!(
        json::canonical_json_to_string,
        &canonical_json_module
    )?)?;
    canonical_module.add_submodule(&canonical_json_module)?;

    let canonical_schema_module = PyModule::new(py, "schema")?;
    canonical_schema_module.add_function(pyo3::wrap_pyfunction!(
        crate::clone::canonical_schema_clone,
        &canonical_schema_module
    )?)?;
    canonical_module.add_submodule(&canonical_schema_module)?;

    module.add_submodule(&canonical_module)?;
    Ok(())
}

fn divisors_to_python(
    py: Python<'_>,
    divisors: Vec<serde_json::Number>,
) -> PyResult<Vec<Py<PyAny>>> {
    divisors
        .into_iter()
        .map(|number| crate::value_to_python(py, &serde_json::Value::Number(number)))
        .collect()
}

fn object_violation_to_python(
    py: Python<'_>,
    violation: ObjectViolationView,
) -> PyResult<Py<PyAny>> {
    Ok(match violation {
        ObjectViolationView::NameFails(schema) => Py::new(
            py,
            NameFailsView {
                schema: Py::new(py, PyCanonicalSchema { inner: schema })?,
            },
        )?
        .into_any(),
        ObjectViolationView::UndeclaredValueFails {
            names,
            patterns,
            additional,
        } => Py::new(
            py,
            UndeclaredValueFailsView {
                names,
                patterns,
                additional: Py::new(py, PyCanonicalSchema { inner: additional })?,
            },
        )?
        .into_any(),
        ObjectViolationView::PatternValueFails { pattern, schema } => Py::new(
            py,
            PatternValueFailsView {
                pattern,
                schema: Py::new(py, PyCanonicalSchema { inner: schema })?,
            },
        )?
        .into_any(),
    })
}
