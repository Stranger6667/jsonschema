import enum
from decimal import Decimal

import pytest
from conftest import DIGITS_PAST_LIMIT, digit_limit_error, requires_digit_limit

import jsonschema_rs
from jsonschema_rs import CanonicalSchema, ValidationError, canonical, canonicalize
from jsonschema_rs.canonical import (
    CanonicalKind,
    Containment,
    Distinctness,
    Satisfiability,
    UnknownContainmentReason,
    UnknownSatisfiabilityReason,
    UnsatisfiableReason,
    find_always_valid,
    find_unsatisfiable,
    find_unsatisfiable_branches,
)

DRAFT202012 = "https://json-schema.org/draft/2020-12/schema"
# `dependencies` is the one conditional applicator canonicalization does not split beside an
# `unevaluated*`, so this stays raw. Swap in another unmodeled construct once canonicalization
# models it.
UNSUPPORTED = {"dependencies": {}, "unevaluatedProperties": False}


@pytest.mark.parametrize(
    "schema",
    [
        UNSUPPORTED,
    ],
)
def test_unsupported_round_trips_verbatim(schema):
    result = canonicalize(schema)
    assert isinstance(result, CanonicalSchema)
    assert result.to_json_schema() == schema
    assert result.kind == CanonicalKind.RAW


@pytest.mark.parametrize(
    ("schema", "expected"),
    [
        ({"enum": [5]}, {"$schema": DRAFT202012, "const": 5}),
        ({"enum": ["z", 2, None, 1]}, {"$schema": DRAFT202012, "enum": [None, 1, 2, "z"]}),
        ({"const": None}, {"$schema": DRAFT202012, "type": "null"}),
        ({"type": ["integer", "string"]}, {"$schema": DRAFT202012, "type": ["integer", "string"]}),
        ({"type": "boolean", "enum": [True]}, {"$schema": DRAFT202012, "const": True}),
        ({"type": "integer", "enum": [1, "x", 2]}, {"$schema": DRAFT202012, "enum": [1, 2]}),
        (
            {"allOf": [{"type": ["integer", "string"]}, {"enum": [1, "x", None]}]},
            {"$schema": DRAFT202012, "enum": [1, "x"]},
        ),
        (
            {"anyOf": [{"const": 5}, {"type": "string"}]},
            {"$schema": DRAFT202012, "anyOf": [{"type": "string"}, {"const": 5}]},
        ),
        (
            {"anyOf": [{"type": "integer"}, {"type": "string"}]},
            {"$schema": DRAFT202012, "type": ["integer", "string"]},
        ),
    ],
)
def test_valueset_canonical_forms(schema, expected):
    assert canonicalize(schema).to_json_schema() == expected


def subschema(json):
    return CanonicalSchema, json


# A `CanonicalSchema` and a plain dict stay apart, so a view that holds the wrong one fails.
def comparable(value):
    if isinstance(value, CanonicalSchema):
        return subschema(value.to_json_schema())
    if isinstance(value, list):
        return [comparable(item) for item in value]
    if isinstance(value, dict):
        return {key: comparable(item) for key, item in value.items()}
    return value


def assert_view(view, view_type, expected):
    assert isinstance(view, view_type)
    actual = {name: comparable(getattr(view, name)) for name in expected}
    assert actual == expected
    # `1 == 1.0 == True` in Python
    assert [type(value) for value in actual.values()] == [type(value) for value in expected.values()]


@pytest.mark.parametrize(
    ("schema", "view_type", "expected"),
    [
        pytest.param({"enum": [5]}, canonical.ConstView, {"value": 5}, id="const"),
        pytest.param({"enum": [2, 1]}, canonical.EnumView, {"values": [1, 2]}, id="enum"),
        pytest.param(
            {"type": ["string", "integer"]},
            canonical.MultiTypeView,
            {"types": ["integer", "string"]},
            id="several types",
        ),
        pytest.param({}, canonical.TrueView, {}, id="true"),
        pytest.param(False, canonical.FalseView, {}, id="false"),
        pytest.param(
            {"type": "string", "minLength": 2, "pattern": "^a"},
            canonical.StringView,
            {"min_length": 2, "max_length": None, "patterns": ["^a"]},
            id="string",
        ),
        # Bounds past `u64` stay exact under arbitrary precision.
        pytest.param(
            {"type": "string", "minLength": 10**23},
            canonical.StringView,
            {"min_length": 10**23},
            id="minLength past u64",
        ),
        pytest.param(
            {"type": "string", "maxLength": 10**23},
            canonical.StringView,
            {"max_length": 10**23},
            id="maxLength past u64",
        ),
        pytest.param(
            {"type": "array", "minItems": 1, "maxItems": 3, "uniqueItems": True, "items": {"type": "integer"}},
            canonical.ArrayView,
            {
                "min_items": 1,
                "max_items": 3,
                "distinctness": Distinctness.ALL_DISTINCT,
                "prefix_items": [],
                "items": subschema({"$schema": DRAFT202012, "type": "integer"}),
            },
            id="array lengths and items",
        ),
        pytest.param(
            {"type": "array", "minItems": 1},
            canonical.ArrayView,
            {"distinctness": Distinctness.UNCONSTRAINED},
            id="array without uniqueItems",
        ),
        pytest.param(
            {"type": "array", "uniqueItems": True},
            canonical.ArrayView,
            {"distinctness": Distinctness.ALL_DISTINCT},
            id="uniqueItems",
        ),
        pytest.param(
            {"type": "array", "allOf": [{"not": {"type": "array", "uniqueItems": True}}]},
            canonical.ArrayView,
            {"distinctness": Distinctness.SOME_REPEATED},
            id="negated uniqueItems",
        ),
        pytest.param(
            {"type": "array", "prefixItems": [{"type": "integer"}, {"type": "string"}], "items": {"type": "boolean"}},
            canonical.ArrayView,
            {
                "prefix_items": [
                    subschema({"$schema": DRAFT202012, "type": "integer"}),
                    subschema({"$schema": DRAFT202012, "type": "string"}),
                ],
                "items": subschema({"$schema": DRAFT202012, "type": "boolean"}),
            },
            id="prefixItems",
        ),
        pytest.param(
            {
                "type": "object",
                "minProperties": 1,
                "maxProperties": 3,
                "required": ["a"],
                "propertyNames": {"maxLength": 4},
                "properties": {"a": {"type": "integer"}},
            },
            canonical.ObjectView,
            {
                "min_properties": None,
                "max_properties": 3,
                "required": ["a"],
                "property_names": subschema({"$schema": DRAFT202012, "type": "string", "maxLength": 4}),
                "properties": {"a": subschema({"$schema": DRAFT202012, "type": "integer"})},
            },
            id="object",
        ),
        pytest.param(
            {"type": "object", "patternProperties": {"^a": {"type": "integer"}}},
            canonical.ObjectView,
            {"pattern_properties": {"^a": subschema({"$schema": DRAFT202012, "type": "integer"})}},
            id="patternProperties",
        ),
        pytest.param(
            {"type": "object", "minProperties": 1, "maxProperties": 3, "additionalProperties": {"type": "string"}},
            canonical.ObjectView,
            {
                "min_properties": 1,
                "max_properties": 3,
                "additional_properties": subschema({"$schema": DRAFT202012, "type": "string"}),
            },
            id="object sizes and additionalProperties",
        ),
        pytest.param(
            {"type": "number", "multipleOf": 0.5},
            canonical.NumberView,
            {"multiple_of": [0.5]},
            id="number multipleOf",
        ),
        pytest.param(
            {"type": "number", "not": {"multipleOf": 0.5}},
            canonical.NumberView,
            {"multiple_of": [], "not_multiple_of": [0.5]},
            id="number negated multipleOf",
        ),
        pytest.param(
            {"$schema": "http://json-schema.org/draft-04/schema#", "type": "number", "not": {"type": "integer"}},
            canonical.NumberView,
            {"excludes_integers": True, "not_multiple_of": []},
            id="number except integers",
        ),
        pytest.param(
            {"type": "number", "minimum": 2, "exclusiveMaximum": 5},
            canonical.NumberView,
            {"minimum": 2, "exclusive_minimum": False, "maximum": 5, "exclusive_maximum": True},
            id="number bounds",
        ),
        pytest.param(
            {"type": "number", "multipleOf": 0.5, "exclusiveMinimum": 1},
            canonical.NumberView,
            {"minimum": 1.5},
            id="number bound a float holds",
        ),
        pytest.param(
            {"type": "integer", "multipleOf": 3},
            canonical.IntegerView,
            {"minimum": None, "multiple_of": [3]},
            id="integer multipleOf",
        ),
        pytest.param(
            {"type": "integer", "not": {"multipleOf": 3}},
            canonical.IntegerView,
            {"multiple_of": [], "not_multiple_of": [3]},
            id="integer negated multipleOf",
        ),
        pytest.param(
            {"type": "integer", "minimum": 10**23},
            canonical.IntegerView,
            {"minimum": 10**23},
            id="integer minimum past i64",
        ),
        pytest.param(
            {"type": "integer", "minimum": 2, "maximum": 9},
            canonical.IntegerView,
            {"minimum": 2, "maximum": 9},
            id="integer bounds",
        ),
        pytest.param(
            UNSUPPORTED,
            canonical.RawView,
            {"schema": UNSUPPORTED, "reason": canonical.RawReason.UNMODELED, "pointer": ""},
            id="raw",
        ),
        pytest.param(
            {"oneOf": [UNSUPPORTED, {"type": "string"}]},
            canonical.RawView,
            {"reason": canonical.RawReason.UNMODELED, "pointer": "/oneOf/0"},
            id="raw because of a subschema",
        ),
        pytest.param(
            {"$schema": "https://example.com/not-a-dialect"},
            canonical.RawView,
            {"reason": canonical.RawReason.UNKNOWN_DIALECT, "pointer": None},
            id="raw because of an unknown dialect",
        ),
    ],
)
def test_view(schema, view_type, expected):
    assert_view(canonicalize(schema).view(), view_type, expected)


def test_view_typed_group_draft4_integer():
    schema = {
        "$schema": "http://json-schema.org/draft-04/schema#",
        "type": "integer",
        "enum": [1, 2],
    }
    match canonicalize(schema).view():
        case canonical.TypedGroupView(type_name=type_name, body=body) if isinstance(body, CanonicalSchema):
            assert type_name == "integer"
            match body.view():
                case canonical.EnumView(values=values):
                    assert values == [1, 2]
                case other:
                    pytest.fail(f"unexpected body view: {other!r}")
        case other:
            pytest.fail(f"unexpected view: {other!r}")


@pytest.mark.parametrize(
    ("ignore_unknown_formats", "expected"),
    [
        (False, UnknownContainmentReason.DIFFERENCE_NOT_EXPRESSIBLE),
        (True, Containment.YES),
    ],
)
def test_covers_reads_an_unknown_format_as_told(ignore_unknown_formats, expected):
    def read(schema):
        return canonicalize(schema, validate_formats=True, ignore_unknown_formats=ignore_unknown_formats)

    assert read({"type": "string", "format": "snowflake"}).covers(read({"type": "string"})) == expected


def test_view_string_formats():
    match canonicalize({"type": "string", "format": "email"}, validate_formats=True).view():
        case canonical.StringView(patterns=patterns, formats=formats):
            assert patterns == []
            assert formats == ["email"]
        case other:
            pytest.fail(f"unexpected view: {other!r}")


def test_view_string_content():
    # In separate `allOf` branches, both keywords check the string itself.
    schema = {"allOf": [{"type": "string", "contentEncoding": "base64"}, {"contentMediaType": "application/json"}]}
    match canonicalize(schema, draft=7).view():
        case canonical.StringView(
            content_media_types=content_media_types,
            content_encodings=content_encodings,
            encoded_contents=encoded_contents,
        ):
            assert content_media_types == ["application/json"]
            assert content_encodings == ["base64"]
            assert encoded_contents == []
        case other:
            pytest.fail(f"unexpected view: {other!r}")


def test_view_string_encoded_content():
    schema = {"type": "string", "contentEncoding": "base64", "contentMediaType": "application/json"}
    match canonicalize(schema, draft=7).view():
        case canonical.StringView(
            content_media_types=[],
            content_encodings=[],
            encoded_contents=[canonical.EncodedContentView(encoding, media_type)],
        ):
            assert encoding == "base64"
            assert media_type == "application/json"
        case other:
            pytest.fail(f"unexpected view: {other!r}")


@pytest.mark.parametrize(
    ("schema", "expected"),
    [
        (
            {"type": "array", "contains": {"type": "string"}, "minContains": 0, "maxContains": 2},
            {"schema": subschema({"$schema": DRAFT202012, "type": "string"}), "min_contains": 0, "max_contains": 2},
        ),
        (
            {"type": "array", "contains": {"type": "null"}},
            {"schema": subschema({"$schema": DRAFT202012, "type": "null"}), "min_contains": None, "max_contains": None},
        ),
        (
            {"type": "array", "contains": {"type": "integer"}},
            {
                "schema": subschema({"$schema": DRAFT202012, "type": "integer"}),
                "min_contains": None,
                "max_contains": None,
            },
        ),
    ],
    ids=["both bounds", "default bounds", "default bounds of an integer"],
)
def test_view_array_contains(schema, expected):
    view = canonicalize(schema).view()
    assert isinstance(view, canonical.ArrayView)
    [entry] = view.contains
    assert_view(entry, canonical.ContainsView, expected)


@pytest.mark.parametrize(
    ("schema", "view_type", "expected"),
    [
        (
            {
                "type": "object",
                "minProperties": 1,
                "properties": {"filter": {"type": "string"}},
                "not": {"additionalProperties": False, "properties": {"filter": {"type": "string"}}},
            },
            canonical.NameFailsView,
            {"schema": subschema({"$schema": DRAFT202012, "const": "filter"})},
        ),
        (
            {
                "type": "object",
                "not": {
                    "properties": {"a": True},
                    "patternProperties": {"^b": True},
                    "additionalProperties": {"type": "string"},
                },
            },
            canonical.UndeclaredValueFailsView,
            {"names": ["a"], "patterns": ["^b"], "additional": subschema({"$schema": DRAFT202012, "type": "string"})},
        ),
        (
            {"type": "object", "not": {"patternProperties": {"^a": {"type": "string"}}}},
            canonical.PatternValueFailsView,
            {"pattern": "^a", "schema": subschema({"$schema": DRAFT202012, "type": "string"})},
        ),
    ],
    ids=["a name", "an undeclared value", "a value under a pattern"],
)
def test_object_view_violations(schema, view_type, expected):
    [violation] = canonicalize(schema).view().violations
    assert_view(violation, view_type, expected)


@pytest.mark.parametrize(
    "draft,expected",
    [
        (jsonschema_rs.Draft4, 4),
        (jsonschema_rs.Draft6, 6),
        (jsonschema_rs.Draft7, 7),
        (jsonschema_rs.Draft201909, 19),
        (jsonschema_rs.Draft202012, 20),
    ],
)
def test_canonical_schema_draft(draft, expected):
    assert canonicalize({"type": "string"}, draft=draft).draft == expected


@pytest.mark.parametrize(
    ("schema", "expected"),
    [
        ({"type": "integer"}, False),
        ({"$schema": "http://json-schema.org/draft-04/schema#", "type": "integer"}, True),
        (
            {
                "$schema": "https://json-schema.org/draft/2020-12/schema",
                "allOf": [{"$schema": "http://json-schema.org/draft-04/schema#", "type": "integer"}],
            },
            True,
        ),
    ],
)
def test_canonical_schema_excludes_integer_valued_floats(schema, expected):
    assert canonicalize(schema).excludes_integer_valued_floats is expected


def test_canonical_schema_hashes_by_value():
    string = canonicalize({"type": "string"})
    assert {string, canonicalize({"type": "string"}), canonicalize({"type": "integer"})} == {
        string,
        canonicalize({"type": "integer"}),
    }


def test_canonical_schema_repr():
    assert repr(canonicalize({"type": "string"})) == "<CanonicalSchema kind=multi_type draft=Draft202012>"


def test_view_number_bound_off_the_float_grid():
    # Merging `multipleOf` into an exclusive bound lands a fraction past a number no float can hold
    # apart from its neighbour, and rounding it there would accept the value the schema rejects.
    schema = {"type": "number", "multipleOf": 0.1, "exclusiveMinimum": 10**20}
    match canonicalize(schema).view():
        case canonical.NumberView(minimum=minimum, exclusive_minimum=exclusive_minimum):
            assert minimum == Decimal("100000000000000000000.1")
            assert exclusive_minimum is False
            assert not jsonschema_rs.is_valid(schema, float(minimum))
        case other:
            pytest.fail(f"unexpected view: {other!r}")


# Python refuses to convert integers this long from text, and so does the pure-Python `Decimal`
PAST_DIGIT_LIMIT = Decimal((0, (1,) * 5000, 0))


@requires_digit_limit
@pytest.mark.parametrize(
    "schema",
    [
        {"enum": [1, PAST_DIGIT_LIMIT]},
        {"type": "string", "minLength": PAST_DIGIT_LIMIT},
        {"type": "string", "maxLength": PAST_DIGIT_LIMIT},
        {"type": "number", "minimum": PAST_DIGIT_LIMIT},
        {"type": "number", "maximum": PAST_DIGIT_LIMIT},
        {"type": "integer", "minimum": PAST_DIGIT_LIMIT},
        {"type": "integer", "maximum": PAST_DIGIT_LIMIT},
        {"type": "array", "minItems": PAST_DIGIT_LIMIT},
        {"type": "array", "maxItems": PAST_DIGIT_LIMIT},
        {"type": "array", "contains": {"type": "integer"}, "minContains": PAST_DIGIT_LIMIT},
        {"type": "array", "contains": {"type": "integer"}, "minContains": 2, "maxContains": PAST_DIGIT_LIMIT},
        {"type": "object", "minProperties": PAST_DIGIT_LIMIT},
        {"type": "object", "maxProperties": PAST_DIGIT_LIMIT},
    ],
    ids=lambda schema: list(schema)[-1],
)
def test_view_integer_past_the_digit_limit(schema):
    with pytest.raises(ValueError) as exc:
        canonicalize(schema).view()
    assert (type(exc.value), str(exc.value)) == (ValueError, digit_limit_error(int, DIGITS_PAST_LIMIT))


@pytest.mark.parametrize(
    ("schema", "view_type", "kinds"),
    [
        (
            {"anyOf": [{"const": 5}, {"type": "string"}]},
            canonical.AnyOfView,
            [CanonicalKind.MULTI_TYPE, CanonicalKind.CONST],
        ),
        (
            {
                "oneOf": [{"$ref": "#/$defs/plain"}, {"$ref": "#/$defs/tight"}],
                "$defs": {"plain": {"type": "string"}, "tight": {"type": "string", "minLength": 3}},
            },
            canonical.OneOfView,
            [CanonicalKind.REFERENCE, CanonicalKind.REFERENCE],
        ),
        # A cycle keeps the `allOf` symbolic: such a document is not simplified through its targets.
        (
            {
                "allOf": [{"$ref": "#/$defs/value"}, {"type": ["object", "string"]}],
                "$defs": {"value": {"type": "object", "properties": {"self": {"$ref": "#/$defs/value"}}}},
            },
            canonical.AllOfView,
            [CanonicalKind.MULTI_TYPE, CanonicalKind.REFERENCE],
        ),
    ],
    ids=["anyOf", "oneOf", "allOf"],
)
def test_view_branches(schema, view_type, kinds):
    view = canonicalize(schema).view()
    assert isinstance(view, view_type)
    assert all(isinstance(branch, CanonicalSchema) for branch in view.branches)
    assert [branch.kind for branch in view.branches] == kinds


def test_view_reference_and_definitions():
    result = canonicalize({"$ref": "#/$defs/value", "$defs": {"value": {"type": "string"}}})

    match result.view():
        case canonical.ReferenceView(uri=uri):
            assert uri == "#/$defs/value"
        case other:
            pytest.fail(f"unexpected view: {other!r}")
    assert result.definitions()["#/$defs/value"].kind == CanonicalKind.MULTI_TYPE


def test_view_not_with_symbolic_reference():
    match canonicalize(
        {
            "not": {"$ref": "#/$defs/other"},
            "$defs": {"other": {"type": "object", "properties": {"child": {"$ref": "#/$defs/other"}}}},
        }
    ).view():
        case canonical.NotView(schema=inner):
            assert inner.kind == CanonicalKind.REFERENCE
        case other:
            pytest.fail(f"unexpected view: {other!r}")


@pytest.mark.parametrize(
    ("schema", "kind"),
    [
        ({"const": 5}, CanonicalKind.CONST),
        ({"enum": [1, 2]}, CanonicalKind.ENUM),
        ({"type": ["integer", "string"]}, CanonicalKind.MULTI_TYPE),
        ({"anyOf": [{"const": 5}, {"type": "string"}]}, CanonicalKind.ANY_OF),
        ({}, CanonicalKind.TRUE),
        (False, CanonicalKind.FALSE),
        ({"type": "string", "minLength": 3}, CanonicalKind.STRING),
        ({"type": "integer", "minimum": 0}, CanonicalKind.INTEGER),
        ({"pattern": "a"}, CanonicalKind.ANY_OF),
    ],
)
def test_kind(schema, kind):
    assert canonicalize(schema).kind == kind


@pytest.mark.parametrize(
    ("left", "right"),
    [
        ({"enum": [5]}, {"const": 5}),
        ({"const": 1}, {"const": 1.0}),
    ],
)
def test_value_equivalence(left, right):
    assert canonicalize(left) == canonicalize(right)


def test_invalid_schema_raises_validation_error():
    with pytest.raises(ValidationError):
        canonicalize({"type": 123})


@pytest.mark.parametrize("schema", [42, "string", [1], None])
def test_invalid_schema_type(schema):
    with pytest.raises(canonical.InvalidSchemaType):
        canonicalize(schema)


def test_invalid_pattern():
    with pytest.raises(canonical.InvalidPattern):
        canonicalize({"pattern": "["})


@pytest.mark.parametrize(
    ("schema", "expected"),
    [
        (
            {"type": "string", "minLength": 2, "maxLength": 4},
            {"$schema": DRAFT202012, "type": "string", "minLength": 2, "maxLength": 4},
        ),
        (
            {"pattern": "^a"},
            {
                "$schema": DRAFT202012,
                "anyOf": [
                    {"type": ["null", "boolean", "number", "array", "object"]},
                    {"type": "string", "pattern": "^a"},
                ],
            },
        ),
    ],
)
def test_string_canonical_forms(schema, expected):
    assert canonicalize(schema).to_json_schema() == expected


# A pattern whose compiled size exceeds the default regex limit; real AWS schemas include these.
LARGE_PATTERN_SCHEMA = {"type": "string", "pattern": "^x?.{0,100000}$"}


def test_large_pattern_is_rejected_by_default():
    with pytest.raises(jsonschema_rs.canonical.InvalidPattern):
        canonicalize(LARGE_PATTERN_SCHEMA)


@pytest.mark.parametrize(
    "options",
    [
        jsonschema_rs.FancyRegexOptions(size_limit=150_000_000),
        jsonschema_rs.RegexOptions(size_limit=150_000_000),
    ],
)
def test_large_pattern_with_raised_size_limit(options):
    canonical_schema = canonicalize(LARGE_PATTERN_SCHEMA, pattern_options=options)
    assert canonical_schema.kind == CanonicalKind.STRING


@pytest.mark.parametrize(
    ("syntax", "expected"),
    [("ecma262", {"const": "3"}), ("engine", {"enum": ["3", "٣"]})],
)
def test_pattern_syntax(syntax, expected):
    schema = {"type": "string", "pattern": r"^\d+$", "enum": ["3", "٣", "x"]}
    options = jsonschema_rs.RegexOptions(syntax=syntax)
    assert canonicalize(schema, pattern_options=options).to_json_schema() == {"$schema": DRAFT202012, **expected}


def test_pattern_options_rejects_other_types():
    with pytest.raises(TypeError):
        canonicalize(LARGE_PATTERN_SCHEMA, pattern_options=object())


@pytest.mark.parametrize(
    ("left", "right", "expected"),
    [
        (
            {"type": "string"},
            {"minLength": 4},
            {"$schema": DRAFT202012, "type": "string", "minLength": 4},
        ),
        ({"const": "A"}, {"pattern": "^A$"}, {"$schema": DRAFT202012, "const": "A"}),
        ({"const": "A"}, {"const": "B"}, {"$schema": DRAFT202012, "not": {}}),
        (
            {"type": "string", "maxLength": 3},
            {"type": "string", "pattern": "^VC-[0-9]{4}$"},
            {"$schema": DRAFT202012, "not": {}},
        ),
    ],
)
def test_intersect(left, right, expected):
    result = canonicalize(left).intersect(canonicalize(right))
    assert isinstance(result, CanonicalSchema)
    assert result.to_json_schema() == expected


@pytest.mark.parametrize(
    ("left", "right", "expected"),
    [
        (
            {"type": "string"},
            {"type": "integer"},
            {"$schema": DRAFT202012, "type": ["integer", "string"]},
        ),
        (
            {"const": "a"},
            {"enum": ["a", "b"]},
            {"$schema": DRAFT202012, "enum": ["a", "b"]},
        ),
        (
            {"type": "string", "minLength": 4},
            {"type": "string"},
            {"$schema": DRAFT202012, "type": "string"},
        ),
    ],
)
def test_union(left, right, expected):
    result = canonicalize(left).union(canonicalize(right))
    assert isinstance(result, CanonicalSchema)
    assert result.to_json_schema() == expected


@pytest.mark.parametrize(
    ("left", "right", "expected", "satisfiability"),
    [
        (
            {"type": "integer", "minimum": 10},
            {"type": "integer", "minimum": 15},
            {"$schema": DRAFT202012, "type": "integer", "minimum": 10, "maximum": 14},
            Satisfiability.YES,
        ),
        (
            {"enum": ["a", "b"]},
            {"enum": ["a"]},
            {"$schema": DRAFT202012, "const": "b"},
            Satisfiability.YES,
        ),
        (
            {"type": "integer"},
            {"type": ["integer", "string"]},
            {"$schema": DRAFT202012, "not": {}},
            Satisfiability.NO,
        ),
        # What a narrowed schema stopped accepting, which is the comparison workflow: the values
        # `old` accepts and `new` rejects.
        (
            {"type": "string"},
            {"type": "string", "maxLength": 50},
            {"$schema": DRAFT202012, "type": "string", "minLength": 51},
            Satisfiability.YES,
        ),
        # Empty the other way round, since `new` only narrowed - which is what proves nothing was
        # lost.
        (
            {"type": "string", "maxLength": 50},
            {"type": "string"},
            {"$schema": DRAFT202012, "not": {}},
            Satisfiability.NO,
        ),
    ],
)
def test_subtract(left, right, expected, satisfiability):
    result = canonicalize(left).subtract(canonicalize(right))
    assert isinstance(result, CanonicalSchema)
    assert result.to_json_schema() == expected
    assert result.satisfiability() == satisfiability


@pytest.mark.parametrize("swap", [False, True])
@pytest.mark.parametrize("operation", ["union", "subtract", "intersect", "covers"])
def test_set_operations_reject_unsupported_operands(operation, swap):
    raw = canonicalize(UNSUPPORTED)
    modeled = canonicalize({"type": "string"})
    left, right = (modeled, raw) if swap else (raw, modeled)
    with pytest.raises(canonical.UnsupportedOperand):
        getattr(left, operation)(right)


def test_result_carries_exactly_the_targets_it_still_names():
    left = canonicalize({"$defs": {"A": {"type": "string"}}, "$ref": "#/$defs/A"})
    right = canonicalize({"$defs": {"B": {"minLength": 4}}, "$ref": "#/$defs/B"})
    # Both pointers are read through and the intersection merges into one leaf, naming neither.
    result = left.intersect(right)
    assert result.definitions() == {}
    assert result.to_json_schema() == {
        "$schema": DRAFT202012,
        "type": "string",
        "minLength": 4,
    }


@pytest.mark.parametrize(
    ("operation", "left", "right"),
    [
        ("union", {"type": "string"}, {"type": "string"}),
        ("intersect", {"type": "string"}, {"type": "string"}),
        ("intersect", {"$defs": {"A": {"type": "string"}}, "$ref": "#/$defs/A"}, {"type": "string"}),
    ],
    ids=["union", "intersect", "intersect a reference"],
)
def test_set_operations_reject_draft_mismatch(operation, left, right):
    with pytest.raises(canonical.IncompatibleOperands):
        getattr(canonicalize(left, draft=7), operation)(canonicalize(right, draft=20))


def test_intersect_renames_a_definition_the_two_documents_bind_differently():
    # A `$defs` name is private to its document, so two documents binding it to different bodies
    # rename apart rather than refusing to combine.
    left = canonicalize({"$defs": {"A": {"type": "string"}}, "$ref": "#/$defs/A"})
    right = canonicalize({"$defs": {"A": {"minLength": 4}}, "$ref": "#/$defs/A"})
    assert left.intersect(right).to_json_schema() == {
        "$schema": DRAFT202012,
        "type": "string",
        "minLength": 4,
    }


def test_intersect_rejects_documents_binding_the_root_differently():
    # `#` names the document itself, so unlike a private key it cannot be renamed apart.
    left = canonicalize({"type": "object", "properties": {"next": {"$ref": "#"}}})
    right = canonicalize({"type": "object", "properties": {"next": {"$ref": "#"}}, "minProperties": 1})
    with pytest.raises(canonical.IncompatibleOperands):
        left.intersect(right)


@pytest.mark.parametrize(
    ("outer", "inner", "expected"),
    [
        ({"type": "integer"}, {"type": "integer"}, Containment.YES),
        ({"type": "integer"}, {"const": 1}, Containment.YES),
        ({"type": "integer"}, {"enum": [1, 2]}, Containment.YES),
        ({"type": "integer"}, {"const": "x"}, Containment.NO),
        ({"type": "integer"}, {"enum": [1, "x"]}, Containment.NO),
        ({"type": "integer"}, {"type": "string"}, Containment.NO),
        ({"type": "integer", "minimum": 5}, {"type": "integer"}, Containment.NO),
        ({"type": "string", "pattern": "^a"}, {"type": "string"}, Containment.NO),
    ],
)
def test_covers(outer, inner, expected):
    assert canonicalize(outer).covers(canonicalize(inner)) == expected


def test_covers_compares_schemas_of_different_drafts():
    draft7 = canonicalize({"type": "string"}, draft=7)
    latest = canonicalize({"type": "string"}, draft=20)
    assert draft7.covers(latest) is Containment.YES
    assert latest.covers(draft7) is Containment.YES


def test_subtract_writes_a_difference_with_draft_4_under_draft_4():
    draft4 = canonicalize({"type": "integer"}, draft=4)
    draft7 = canonicalize({"type": "integer"}, draft=7)
    assert draft7.subtract(draft4).to_json_schema() == {
        "$schema": "http://json-schema.org/draft-04/schema#",
        "type": "number",
        "multipleOf": 1,
        "not": {"type": "integer"},
    }


def test_covers_tells_a_draft_4_integer_from_a_later_one():
    draft4 = canonicalize({"type": "integer"}, draft=4)
    draft7 = canonicalize({"type": "integer"}, draft=7)
    assert draft7.covers(draft4) is Containment.YES
    assert draft4.covers(draft7) is Containment.NO


@pytest.mark.parametrize(
    ("receiver", "argument", "expected"),
    [
        (
            {"type": "string", "pattern": r"^(?=\d)(\d+(?:\.\d+)?)(ms|s|m)?$"},
            {"type": "string", "pattern": r"^(?=\d)(\d+)(s|m)$"},
            UnknownContainmentReason.COUNTEREXAMPLE_NOT_FOUND,
        ),
        (
            {
                "type": "array",
                "uniqueItems": True,
                "contains": {"type": "integer"},
                "minContains": 3,
                "items": {"enum": [1, 2, "a"]},
            },
            {
                "type": "array",
                "uniqueItems": True,
                "contains": {"type": "integer"},
                "minContains": 3,
                "items": {"enum": [1, 2, "b"]},
            },
            UnknownContainmentReason.DIFFERENCE_NOT_EXPRESSIBLE,
        ),
    ],
)
def test_covers_answers_with_the_reason_where_it_is_undecided(receiver, argument, expected):
    assert canonicalize(receiver).covers(canonicalize(argument)) is expected


LABEL_MEMBERS = [
    (Containment.YES, "yes"),
    (Containment.NO, "no"),
    (UnknownContainmentReason.TOO_MANY_RECURSIVE_REFERENCES, "too_many_recursive_references"),
    (UnknownContainmentReason.TOO_MANY_COMBINATIONS, "too_many_combinations"),
    (UnknownContainmentReason.INEXACT_KEYWORD_COMBINATION, "inexact_keyword_combination"),
    (UnknownContainmentReason.DIFFERENCE_TOO_LARGE, "difference_too_large"),
    (UnknownContainmentReason.DIFFERENCE_NOT_EXPRESSIBLE, "difference_not_expressible"),
    (UnknownContainmentReason.COUNTEREXAMPLE_NOT_FOUND, "counterexample_not_found"),
    (Satisfiability.YES, "yes"),
    (Satisfiability.NO, "no"),
    (UnknownSatisfiabilityReason.UNSUPPORTED_SCHEMA, "unsupported_schema"),
    (UnknownSatisfiabilityReason.EXAMPLE_SEARCH_TOO_LARGE, "example_search_too_large"),
    (UnknownSatisfiabilityReason.EXAMPLE_NOT_FOUND, "example_not_found"),
    (Distinctness.UNCONSTRAINED, "unconstrained"),
    (Distinctness.ALL_DISTINCT, "all_distinct"),
    (Distinctness.SOME_REPEATED, "some_repeated"),
    (CanonicalKind.MULTI_TYPE, "multi_type"),
    (CanonicalKind.TYPED_GROUP, "typed_group"),
    (CanonicalKind.STRING, "string"),
    (CanonicalKind.INTEGER, "integer"),
    (CanonicalKind.NUMBER, "number"),
    (CanonicalKind.ARRAY, "array"),
    (CanonicalKind.OBJECT, "object"),
    (CanonicalKind.CONST, "const"),
    (CanonicalKind.ENUM, "enum"),
    (CanonicalKind.NOT, "not"),
    (CanonicalKind.ALL_OF, "all_of"),
    (CanonicalKind.ANY_OF, "any_of"),
    (CanonicalKind.ONE_OF, "one_of"),
    (CanonicalKind.REFERENCE, "reference"),
    (CanonicalKind.TRUE, "true"),
    (CanonicalKind.FALSE, "false"),
    (CanonicalKind.RAW, "raw"),
]


@pytest.mark.parametrize(("member", "label"), LABEL_MEMBERS)
def test_label_members_are_their_own_values(member, label):
    assert member not in (0, 1, True, False, label)


@pytest.mark.parametrize(("member", "label"), LABEL_MEMBERS)
def test_label_members_carry_their_label(member, label):
    assert member.value == label


@pytest.mark.parametrize(("member", "label"), LABEL_MEMBERS)
def test_label_members_read_as_their_label(member, label):
    assert str(member) == label
    assert f"{member}" == label


@pytest.mark.parametrize(("member", "label"), LABEL_MEMBERS)
def test_label_members_are_hashable(member, label):
    assert {member: "kept"}[member] == "kept"


def test_label_members_hash_apart():
    assert len({Containment.YES, Containment.NO, UnknownContainmentReason.COUNTEREXAMPLE_NOT_FOUND}) == 3
    assert len({CanonicalKind.RAW, CanonicalKind.OBJECT}) == 2


def test_definition():
    schema = canonicalize({"$defs": {"A": {"type": "string"}}, "$ref": "#/$defs/A"})
    uri, target = next(iter(schema.definitions().items()))
    assert schema.definition(uri) == target
    assert schema.definition("#/$defs/absent") is None


@pytest.mark.parametrize(
    ("schema", "expected"),
    [
        (
            {"type": "string", "minLength": 5},
            {
                "$schema": DRAFT202012,
                "anyOf": [
                    {"type": ["null", "boolean", "number", "array", "object"]},
                    {"type": "string", "maxLength": 4},
                ],
            },
        ),
        (
            {"type": "number", "minimum": 5},
            {
                "$schema": DRAFT202012,
                "anyOf": [
                    {"type": ["null", "boolean", "string", "array", "object"]},
                    {"type": "number", "exclusiveMaximum": 5},
                ],
            },
        ),
        (
            {"type": "integer", "minimum": 0},
            {
                "$schema": DRAFT202012,
                "anyOf": [
                    {"type": ["null", "boolean", "string", "array", "object"]},
                    {"type": "integer", "maximum": -1},
                    {"type": "number", "not": {"multipleOf": 1}},
                ],
            },
        ),
        (
            {"$schema": "http://json-schema.org/draft-04/schema#", "type": "integer"},
            {
                "$schema": "http://json-schema.org/draft-04/schema#",
                "anyOf": [
                    {"type": ["null", "boolean", "string", "array", "object"]},
                    {"type": "number", "not": {"type": "integer"}},
                ],
            },
        ),
        (
            {"$schema": "http://json-schema.org/draft-04/schema#", "type": "integer", "enum": [1, 2]},
            {
                "$schema": "http://json-schema.org/draft-04/schema#",
                "anyOf": [
                    {"type": ["null", "boolean", "string", "array", "object"]},
                    {"type": "integer", "maximum": 0},
                    {"type": "integer", "minimum": 3},
                    {"type": "number", "not": {"type": "integer"}},
                ],
            },
        ),
        (
            {"$defs": {"A": {"type": "string"}}, "$ref": "#/$defs/A"},
            {"$schema": DRAFT202012, "type": ["null", "boolean", "number", "array", "object"]},
        ),
    ],
    ids=["string", "number", "integer", "draft 4 integer", "draft 4 integer enum", "reference"],
)
def test_negate(schema, expected):
    result = canonicalize(schema).negate()
    assert isinstance(result, CanonicalSchema)
    assert result.to_json_schema() == expected


# A `Raw` operand raises `UnsupportedOperand`, not `UnsupportedResult`.
def test_negate_rejects_an_unsupported_schema():
    with pytest.raises(canonical.UnsupportedOperand):
        canonicalize(UNSUPPORTED).negate()


# The two declines are different results, so each needs its own reachable case.
def test_negate_raises_unsupported_result():
    schema = {"type": "array", "contains": {"type": "string"}, "minContains": 2}
    with pytest.raises(canonical.UnsupportedResult) as exc:
        canonicalize(schema).negate()
    assert str(exc.value) == "result is not supported in canonical form"


def test_subtract_raises_unsupported_result():
    plain = canonicalize({"type": "array"})
    hard = canonicalize({"type": "array", "contains": {"type": "string"}, "minContains": 2})
    with pytest.raises(canonical.UnsupportedResult):
        plain.subtract(hard)


def test_subtracting_a_schema_from_itself_needs_no_negation():
    schema = {"type": "array", "contains": {"type": "string"}, "minContains": 2}
    # Negating this schema declines, so the self-difference must not go through a negation.
    with pytest.raises(canonical.UnsupportedResult):
        canonicalize(schema).negate()
    assert canonicalize(schema).subtract(canonicalize(schema)).satisfiability() == Satisfiability.NO


def test_one_document_canonicalized_twice_combines():
    source = {"$defs": {"Id": {"type": "string"}}, "type": "object", "properties": {"id": {"$ref": "#/$defs/Id"}}}
    left = canonicalize(source)
    right = canonicalize(source)
    assert left == right
    assert left.intersect(right) == left
    assert left.covers(right) == Containment.YES


@pytest.mark.parametrize(
    ("schema", "expected"),
    [
        (True, Satisfiability.YES),
        ({"const": 5}, Satisfiability.YES),
        ({"enum": [1, 2]}, Satisfiability.YES),
        (False, Satisfiability.NO),
        ({"type": "integer", "enum": ["x"]}, Satisfiability.NO),
        ({"type": "string"}, Satisfiability.YES),
        ({"type": "string", "minLength": 2}, Satisfiability.YES),
        ({"type": "string", "pattern": "^a"}, Satisfiability.YES),
        ({"type": "string", "pattern": "a{100}"}, UnknownSatisfiabilityReason.EXAMPLE_NOT_FOUND),
        (UNSUPPORTED, UnknownSatisfiabilityReason.UNSUPPORTED_SCHEMA),
        (
            {
                "$ref": "#/$defs/L0",
                "$defs": {
                    f"L{level}": {
                        "type": "object",
                        "required": ["a", "b"],
                        "properties": {
                            key: {"$ref": f"#/$defs/L{level + 1}"} if level < 15 else {"type": "string"}
                            for key in ("a", "b")
                        },
                    }
                    for level in range(16)
                },
            },
            UnknownSatisfiabilityReason.EXAMPLE_SEARCH_TOO_LARGE,
        ),
    ],
)
def test_satisfiability_answers(schema, expected):
    assert canonicalize(schema).satisfiability() is expected


def retrieve_remote(uri):
    assert uri == "https://example.com/remote"
    return {"type": "string"}


EXTERNAL_REGISTRY = jsonschema_rs.Registry([("https://example.com/external", {"type": "string"})])


@pytest.mark.parametrize(
    ("reference", "options"),
    [
        ("https://example.com/external", {"registry": EXTERNAL_REGISTRY}),
        ("external", {"registry": EXTERNAL_REGISTRY, "base_uri": "https://example.com/root"}),
        ("https://example.com/remote", {"retriever": retrieve_remote}),
        ("https://example.com/remote", {"registry": jsonschema_rs.Registry([], retriever=retrieve_remote)}),
    ],
    ids=["registry", "base URI", "retriever", "retriever of the registry"],
)
def test_external_reference(reference, options):
    result = canonicalize({"$ref": reference}, **options)

    assert jsonschema_rs.is_valid(result.to_json_schema(), "value")
    assert not jsonschema_rs.is_valid(result.to_json_schema(), 1)


def test_retriever_failure_surfaces():
    def retrieve(uri):
        raise KeyError(f"Schema not found: {uri}")

    with pytest.raises(canonical.CanonicalizationError) as exc:
        canonicalize({"$ref": "https://example.com/remote"}, retriever=retrieve)
    assert "Schema not found" in str(exc.value)


def test_offline_refuses_remote_reference():
    with pytest.raises(ValueError, match="Retrieval is disabled"):
        canonicalize({"$ref": "https://example.com/schema.json"}, offline=True)


def test_offline_rejects_a_retriever():
    def retrieve(uri: str):
        return {}

    with pytest.raises(ValueError, match="`offline` cannot be used together with `retriever`"):
        canonicalize({"$ref": "https://example.com/schema.json"}, offline=True, retriever=retrieve)


def reason_data(reason):
    if isinstance(reason, UnsatisfiableReason.Literal):
        return "literal"
    if isinstance(reason, UnsatisfiableReason.Empty):
        return ("empty", (reason.cause.pointer, reason.cause.keywords))
    return ("conflict", [(cause.pointer, cause.keywords) for cause in reason.causes])


@pytest.mark.parametrize(
    ("schema", "expected"),
    [
        ({"type": "object", "properties": {"a": {"type": "string"}}}, {}),
        ({"$defs": {"I": {"type": "integer"}}, "$ref": "#/$defs/I", **UNSUPPORTED}, {}),
        ({"properties": {"a": False}}, {"/properties/a": "literal"}),
        (
            {"properties": {"a": {"type": "integer", "minimum": 5, "maximum": 3}}},
            {"/properties/a": ("conflict", [("/properties/a", ["type"]), ("/properties/a", ["minimum", "maximum"])])},
        ),
        (
            {"$defs": {"I": {"type": "integer"}}, "$ref": "#/$defs/I", "type": "string", "enum": [1]},
            {"": ("empty", ("", ["type", "enum"]))},
        ),
        (
            {"properties": {"a": {"type": "array", "minItems": 1, "items": False}}},
            {
                "/properties/a": (
                    "conflict",
                    [("/properties/a", ["type"]), ("/properties/a", ["items", "minItems"])],
                ),
                "/properties/a/items": "literal",
            },
        ),
        (
            {"$defs": {"A": {"type": "string"}}, "$ref": "#/$defs/A", "not": {"$ref": "#/$defs/A"}},
            {"": ("conflict", [("/$defs/A", ["type"]), ("", ["not"])])},
        ),
        (
            {
                "$defs": {"A": {"type": "object"}, "B": {"type": "object", "required": ["b"]}},
                "type": "string",
                "oneOf": [{"$ref": "#/$defs/A"}, {"$ref": "#/$defs/B"}],
            },
            {"": ("conflict", [("", ["type"]), ("", ["oneOf"])])},
        ),
    ],
    ids=[
        "a live document",
        "an unmodeled document",
        "a literal false",
        "a numeric window nothing falls in",
        "siblings empty beside a reference",
        "an array element no schema accepts",
        "a reference beside its own negation",
        "a choice of references beside a type none of them accepts",
    ],
)
def test_find_unsatisfiable_names_its_reason(schema, expected):
    assert {pointer: reason_data(reason) for pointer, reason in find_unsatisfiable(schema).items()} == expected


def test_find_unsatisfiable_reasons_match_by_pattern():
    reasons = find_unsatisfiable({"properties": {"a": {"type": "string", "minLength": 5, "maxLength": 2}}})

    match reasons["/properties/a"]:
        case UnsatisfiableReason.Conflict(causes):
            assert [(cause.pointer, cause.keywords) for cause in causes] == [
                ("/properties/a", ["type"]),
                ("/properties/a", ["minLength", "maxLength"]),
            ]
        case other:
            pytest.fail(f"expected a conflict, got {other!r}")


def test_find_unsatisfiable_branches_names_why_each_branch_fails():
    schema = {"type": "string", "minLength": 5, "anyOf": [{"type": "integer"}, {"maxLength": 2}, False]}

    branches = find_unsatisfiable_branches(schema)

    assert list(branches) == [""]
    assert {pointer: reason_data(reason) for pointer, reason in branches[""].items()} == {
        "/anyOf/0": ("conflict", [("", ["type"]), ("/anyOf/0", ["type"])]),
        "/anyOf/1": ("conflict", [("", ["type"]), ("", ["minLength"]), ("/anyOf/1", ["maxLength"])]),
        "/anyOf/2": ("empty", ("/anyOf/2", [])),
    }
    assert reason_data(find_unsatisfiable(schema)["/anyOf/2"]) == "literal"


def test_cause_compares_and_hashes_by_value():
    schema = {"properties": {"a": {"type": "string", "minLength": 5, "maxLength": 2}}}
    left = find_unsatisfiable(schema)["/properties/a"].causes
    right = find_unsatisfiable(schema)["/properties/a"].causes

    assert left == right
    assert len(set(left + right)) == len(left)


def test_cause_reads_as_itself():
    reason = find_unsatisfiable({"properties": {"a": {"enum": [], "unevaluatedProperties": True}}})["/properties/a"]

    assert repr(reason.cause) == "Cause(pointer='/properties/a', keywords=['enum'])"


def test_find_unsatisfiable_reads_the_registry():
    registry = jsonschema_rs.Registry([("https://example.com/int", {"type": "integer"})])

    reasons = find_unsatisfiable(
        {"allOf": [{"$ref": "https://example.com/int"}, {"type": "string"}]},
        registry=registry,
    )

    assert reason_data(reasons[""]) == ("conflict", [("/allOf/0", []), ("/allOf/1", ["type"])])


@pytest.mark.parametrize("find", [find_always_valid, find_unsatisfiable, find_unsatisfiable_branches])
def test_find_rejects_offline_with_a_retriever(find):
    def retrieve(uri: str):
        return {}

    with pytest.raises(ValueError, match="`offline` cannot be used together with `retriever`"):
        find({"$ref": "https://example.com/schema.json"}, offline=True, retriever=retrieve)


@pytest.mark.parametrize("find", [find_always_valid, find_unsatisfiable, find_unsatisfiable_branches])
def test_find_reports_a_schema_that_fails_meta_validation(find):
    with pytest.raises(ValidationError):
        find({"type": 1})


@pytest.mark.parametrize("find", [find_unsatisfiable, find_unsatisfiable_branches])
def test_find_unsatisfiable_reports_an_invalid_pattern(find):
    with pytest.raises(canonical.InvalidPattern) as exc:
        find({"properties": {"a": {"pattern": "("}}})
    assert str(exc.value) == 'invalid regular expression: "("'


@pytest.mark.parametrize(
    ("schema", "subschemas", "keywords"),
    [
        (True, {""}, set()),
        ({"type": "string", "minLength": 0}, set(), {"/minLength"}),
        ({"properties": {"a": {}, "b": {"type": "null"}}}, {"/properties/a"}, set()),
        ({"not": False}, {""}, {"/not"}),
        ({"not": {}}, {"/not"}, set()),
        (
            {
                "$schema": "http://json-schema.org/draft-07/schema#",
                "properties": {"a": {"pattern": "("}, "b": {}},
            },
            {"/properties/b"},
            set(),
        ),
    ],
    ids=[
        "a boolean schema",
        "a keyword beside others",
        "a property",
        "a keyword over a subschema",
        "a subschema under a keyword",
        "a property beside one with an invalid pattern",
    ],
)
def test_find_always_valid(schema, subschemas, keywords):
    found = find_always_valid(schema)

    assert (found.subschemas, found.keywords) == (subschemas, keywords)


def test_find_always_valid_takes_options():
    registry = jsonschema_rs.Registry([("https://example.com/any", {"title": "Any"})])
    schema = {"properties": {"a": {"$ref": "https://example.com/any"}, "b": {"format": "only-ok"}}}

    found = find_always_valid(
        schema,
        draft=jsonschema_rs.Draft7,
        validate_formats=True,
        ignore_unknown_formats=True,
        registry=registry,
    )

    assert found.keywords == {"/properties", "/properties/a/$ref", "/properties/b/format"}


class FormatName(str, enum.Enum):
    SNOWFLAKE = "snowflake"


@pytest.mark.parametrize(
    ("formats", "keywords"),
    [
        (None, {"/anyOf", "/anyOf/0/format", "/anyOf/1/format"}),
        ({}, {"/anyOf", "/anyOf/0/format", "/anyOf/1/format"}),
        ({"snowflake": str.isdigit}, {"/anyOf", "/anyOf/1/format"}),
        ({FormatName.SNOWFLAKE: str.isdigit}, {"/anyOf", "/anyOf/1/format"}),
        ({"int32": jsonschema_rs.number_format(lambda number: number < 2**31)}, {"/anyOf", "/anyOf/0/format"}),
        (
            {"snowflake": str.isdigit, "int32": jsonschema_rs.number_format(lambda number: number < 2**31)},
            {"/anyOf"},
        ),
        ({"snowflake": str.isdigit, "int32": str.isdigit}, set()),
    ],
    ids=[
        "no formats",
        "an empty dict",
        "a check of strings",
        "a name from an enum",
        "a check of numbers",
        "both",
        "two checks of strings",
    ],
)
def test_find_always_valid_reads_custom_formats(formats, keywords):
    schema = {"anyOf": [{"format": "snowflake"}, {"format": "int32"}]}

    found = find_always_valid(schema, formats=formats, validate_formats=True, ignore_unknown_formats=True)

    assert found.keywords == keywords


@pytest.mark.parametrize("find", [canonicalize, find_always_valid, find_unsatisfiable, find_unsatisfiable_branches])
def test_custom_format_must_be_callable(find):
    with pytest.raises(ValueError, match="^Format checker for 'snowflake' must be a callable$"):
        find({}, formats={"snowflake": 1})


def test_canonicalize_refuses_operands_with_different_custom_formats():
    custom = canonicalize({"type": "string"}, formats={"snowflake": str.isdigit})

    with pytest.raises(canonical.IncompatibleOperands, match="^operands have different custom formats$"):
        custom.intersect(canonicalize({"type": "string"}))


def test_always_valid_compares_and_reads_as_itself():
    found = find_always_valid({"minLength": 0})

    assert found == find_always_valid({"minLength": 0})
    assert found != find_always_valid({"minItems": 0})
    assert repr(found) == "AlwaysValid(subschemas=frozenset({''}), keywords=frozenset({'/minLength'}))"
