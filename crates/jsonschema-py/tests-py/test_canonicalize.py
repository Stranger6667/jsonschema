import gc
import json
from decimal import Decimal

import pytest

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
    find_unsatisfiable,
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


def test_view_const():
    match canonicalize({"enum": [5]}).view():
        case canonical.ConstView(value=value):
            assert value == 5
        case other:
            pytest.fail(f"unexpected view: {other!r}")


def test_view_enum():
    match canonicalize({"enum": [2, 1]}).view():
        case canonical.EnumView(values=values):
            assert values == [1, 2]
        case other:
            pytest.fail(f"unexpected view: {other!r}")


def test_view_multi_type():
    match canonicalize({"type": ["string", "integer"]}).view():
        case canonical.MultiTypeView(types=types):
            assert types == ["integer", "string"]
        case other:
            pytest.fail(f"unexpected view: {other!r}")


def test_view_true_false():
    assert isinstance(canonicalize({}).view(), canonical.TrueView)
    assert isinstance(canonicalize(False).view(), canonical.FalseView)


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


def test_view_string():
    match canonicalize({"type": "string", "minLength": 2, "pattern": "^a"}).view():
        case canonical.StringView(min_length=min_length, max_length=max_length, patterns=patterns):
            assert min_length == 2
            assert max_length is None
            assert patterns == ["^a"]
        case other:
            pytest.fail(f"unexpected view: {other!r}")


# Bounds past `u64` stay exact under arbitrary precision.
@pytest.mark.parametrize("keyword, attribute", [("minLength", "min_length"), ("maxLength", "max_length")])
def test_view_string_bound_past_u64(keyword, attribute):
    huge = 10**23
    match canonicalize({"type": "string", keyword: huge}).view():
        case canonical.StringView() as view:
            assert getattr(view, attribute) == huge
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
    # Same-object contentEncoding+contentMediaType decode-then-check and stay raw; separate allOf
    # branches model independently, which the view then exposes.
    schema = {"allOf": [{"type": "string", "contentEncoding": "base64"}, {"contentMediaType": "application/json"}]}
    match canonicalize(schema, draft=7).view():
        case canonical.StringView(content_media_types=content_media_types, content_encodings=content_encodings):
            assert content_media_types == ["application/json"]
            assert content_encodings == ["base64"]
        case other:
            pytest.fail(f"unexpected view: {other!r}")


def test_view_array_lengths():
    schema = {"type": "array", "minItems": 1, "maxItems": 3, "uniqueItems": True, "items": {"type": "integer"}}
    match canonicalize(schema).view():
        case canonical.ArrayView(
            min_items=min_items,
            max_items=max_items,
            distinctness=distinctness,
            prefix_items=prefix_items,
            items=items,
        ):
            assert min_items == 1
            assert max_items == 3
            assert distinctness == Distinctness.ALL_DISTINCT
            assert prefix_items == []
            assert items.to_json_schema() == {"$schema": DRAFT202012, "type": "integer"}
        case other:
            pytest.fail(f"unexpected view: {other!r}")


@pytest.mark.parametrize(
    ("schema", "expected"),
    (
        ({"type": "array", "minItems": 1}, Distinctness.UNCONSTRAINED),
        ({"type": "array", "uniqueItems": True}, Distinctness.ALL_DISTINCT),
        (
            {"type": "array", "allOf": [{"not": {"type": "array", "uniqueItems": True}}]},
            Distinctness.SOME_REPEATED,
        ),
    ),
)
def test_view_array_distinctness(schema, expected):
    match canonicalize(schema).view():
        case canonical.ArrayView(distinctness=distinctness):
            assert distinctness == expected
        case other:
            pytest.fail(f"unexpected view: {other!r}")


def test_view_array_prefix_items():
    schema = {"type": "array", "prefixItems": [{"type": "integer"}, {"type": "string"}], "items": {"type": "boolean"}}
    match canonicalize(schema).view():
        case canonical.ArrayView(prefix_items=prefix_items, items=items):
            assert [p.to_json_schema() for p in prefix_items] == [
                {"$schema": DRAFT202012, "type": "integer"},
                {"$schema": DRAFT202012, "type": "string"},
            ]
            assert items.to_json_schema() == {"$schema": DRAFT202012, "type": "boolean"}
        case other:
            pytest.fail(f"unexpected view: {other!r}")


def test_view_array_contains():
    schema = {"type": "array", "contains": {"type": "string"}, "minContains": 0, "maxContains": 2}
    match canonicalize(schema).view():
        case canonical.ArrayView(contains=[entry]):
            assert entry.schema.to_json_schema() == {"$schema": DRAFT202012, "type": "string"}
            assert entry.min_contains == 0
            assert entry.max_contains == 2
        case other:
            pytest.fail(f"unexpected view: {other!r}")


def test_view_array_contains_default_minimum():
    schema = {"type": "array", "contains": {"type": "null"}}
    match canonicalize(schema).view():
        case canonical.ArrayView(contains=[entry]):
            assert entry.schema.to_json_schema() == {"$schema": DRAFT202012, "type": "null"}
            assert entry.min_contains is None
            assert entry.max_contains is None
        case other:
            pytest.fail(f"unexpected view: {other!r}")


def test_view_object_sizes():
    schema = {
        "type": "object",
        "minProperties": 1,
        "maxProperties": 3,
        "required": ["a"],
        "propertyNames": {"maxLength": 4},
        "properties": {"a": {"type": "integer"}},
    }
    match canonicalize(schema).view():
        case canonical.ObjectView(
            min_properties=min_properties,
            max_properties=max_properties,
            required=required,
            property_names=property_names,
            properties=properties,
        ):
            assert min_properties is None
            assert max_properties == 3
            assert required == ["a"]
            assert property_names is not None
            assert property_names.to_json_schema() == {
                "$schema": "https://json-schema.org/draft/2020-12/schema",
                "type": "string",
                "maxLength": 4,
            }
            assert list(properties) == ["a"]
            assert properties["a"].to_json_schema() == {
                "$schema": "https://json-schema.org/draft/2020-12/schema",
                "type": "integer",
            }
        case other:
            pytest.fail(f"unexpected view: {other!r}")


def test_view_object_pattern_properties():
    schema = {"type": "object", "patternProperties": {"^a": {"type": "integer"}}}
    match canonicalize(schema).view():
        case canonical.ObjectView(pattern_properties=pattern_properties):
            assert list(pattern_properties) == ["^a"]
            assert pattern_properties["^a"].to_json_schema() == {
                "$schema": "https://json-schema.org/draft/2020-12/schema",
                "type": "integer",
            }
        case other:
            pytest.fail(f"unexpected view: {other!r}")


def test_object_view_violations():
    schema = canonicalize(
        {
            "type": "object",
            "minProperties": 1,
            "properties": {"filter": {"type": "string"}},
            "not": {"additionalProperties": False, "properties": {"filter": {"type": "string"}}},
        }
    )
    view = schema.view()
    assert len(view.violations) == 1
    [violation] = view.violations
    assert isinstance(violation, canonical.NameFailsView)
    assert violation.schema.to_json_schema()["const"] == "filter"


def test_object_view_size_window_and_additional_properties():
    schema = {"type": "object", "minProperties": 1, "maxProperties": 3, "additionalProperties": {"type": "string"}}
    match canonicalize(schema).view():
        case canonical.ObjectView(
            min_properties=min_properties, max_properties=max_properties, additional_properties=additional
        ):
            assert (min_properties, max_properties) == (1, 3)
            assert additional.to_json_schema() == {"$schema": DRAFT202012, "type": "string"}
        case other:
            pytest.fail(f"unexpected view: {other!r}")


def test_object_view_undeclared_value_fails():
    schema = {
        "type": "object",
        "not": {
            "properties": {"a": True},
            "patternProperties": {"^b": True},
            "additionalProperties": {"type": "string"},
        },
    }
    match canonicalize(schema).view().violations:
        case [canonical.UndeclaredValueFailsView(names=names, patterns=patterns, additional=additional)]:
            assert names == ["a"]
            assert patterns == ["^b"]
            assert additional.to_json_schema() == {"$schema": DRAFT202012, "type": "string"}
        case other:
            pytest.fail(f"unexpected violations: {other!r}")


def test_object_view_pattern_value_fails():
    schema = {"type": "object", "not": {"patternProperties": {"^a": {"type": "string"}}}}
    match canonicalize(schema).view().violations:
        case [canonical.PatternValueFailsView(pattern=pattern, schema=inner)]:
            assert pattern == "^a"
            assert inner.to_json_schema() == {"$schema": DRAFT202012, "type": "string"}
        case other:
            pytest.fail(f"unexpected violations: {other!r}")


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


def test_view_number_multiple_of():
    match canonicalize({"type": "number", "multipleOf": 0.5}).view():
        case canonical.NumberView(multiple_of=multiple_of):
            assert multiple_of == [0.5]
        case other:
            pytest.fail(f"unexpected view: {other!r}")


def test_view_number_not_multiple_of():
    match canonicalize({"type": "number", "not": {"multipleOf": 0.5}}).view():
        case canonical.NumberView(multiple_of=multiple_of, not_multiple_of=not_multiple_of):
            assert multiple_of == []
            assert not_multiple_of == [0.5]
        case other:
            pytest.fail(f"unexpected view: {other!r}")


def test_view_integer_not_multiple_of():
    match canonicalize({"type": "integer", "not": {"multipleOf": 3}}).view():
        case canonical.IntegerView(multiple_of=multiple_of, not_multiple_of=not_multiple_of):
            assert multiple_of == []
            assert not_multiple_of == [3]
        case other:
            pytest.fail(f"unexpected view: {other!r}")


def test_view_number_excludes_integers():
    schema = {"$schema": "http://json-schema.org/draft-04/schema#", "type": "number", "not": {"type": "integer"}}
    match canonicalize(schema).view():
        case canonical.NumberView(excludes_integers=excludes_integers, not_multiple_of=not_multiple_of):
            assert excludes_integers is True
            assert not_multiple_of == []
        case other:
            pytest.fail(f"unexpected view: {other!r}")


def test_view_number_interval():
    match canonicalize({"type": "number", "minimum": 2, "exclusiveMaximum": 5}).view():
        case canonical.NumberView(
            minimum=minimum,
            exclusive_minimum=exclusive_minimum,
            maximum=maximum,
            exclusive_maximum=exclusive_maximum,
        ):
            assert minimum == 2
            assert exclusive_minimum is False
            assert maximum == 5
            assert exclusive_maximum is True
        case other:
            pytest.fail(f"unexpected view: {other!r}")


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


def test_view_number_bound_on_the_float_grid():
    match canonicalize({"type": "number", "multipleOf": 0.5, "exclusiveMinimum": 1}).view():
        case canonical.NumberView(minimum=minimum):
            assert minimum == 1.5
            assert isinstance(minimum, float)
        case other:
            pytest.fail(f"unexpected view: {other!r}")


def test_view_integer_multiple_of():
    match canonicalize({"type": "integer", "multipleOf": 3}).view():
        case canonical.IntegerView(minimum=minimum, multiple_of=multiple_of):
            assert minimum is None
            assert multiple_of == [3]
        case other:
            pytest.fail(f"unexpected view: {other!r}")


def test_view_integer_bound_past_i64():
    huge = 10**23
    match canonicalize({"type": "integer", "minimum": huge}).view():
        case canonical.IntegerView(minimum=minimum):
            assert minimum == huge
        case other:
            pytest.fail(f"unexpected view: {other!r}")


def test_view_integer():
    match canonicalize({"type": "integer", "minimum": 2, "maximum": 9}).view():
        case canonical.IntegerView(minimum=minimum, maximum=maximum):
            assert minimum == 2
            assert maximum == 9
        case other:
            pytest.fail(f"unexpected view: {other!r}")


def test_view_any_of():
    match canonicalize({"anyOf": [{"const": 5}, {"type": "string"}]}).view():
        case canonical.AnyOfView(branches=branches):
            assert [branch.kind for branch in branches] == [
                CanonicalKind.MULTI_TYPE,
                CanonicalKind.CONST,
            ]
            assert all(isinstance(branch, CanonicalSchema) for branch in branches)
        case other:
            pytest.fail(f"unexpected view: {other!r}")


def test_view_one_of():
    schema = {
        "oneOf": [{"$ref": "#/$defs/plain"}, {"$ref": "#/$defs/tight"}],
        "$defs": {"plain": {"type": "string"}, "tight": {"type": "string", "minLength": 3}},
    }
    match canonicalize(schema).view():
        case canonical.OneOfView(branches=branches):
            assert [branch.kind for branch in branches] == [
                CanonicalKind.REFERENCE,
                CanonicalKind.REFERENCE,
            ]
            assert all(isinstance(branch, CanonicalSchema) for branch in branches)
        case other:
            pytest.fail(f"unexpected view: {other!r}")


def test_view_reference_and_definitions():
    result = canonicalize({"$ref": "#/$defs/value", "$defs": {"value": {"type": "string"}}})

    match result.view():
        case canonical.ReferenceView(uri=uri):
            assert uri == "#/$defs/value"
        case other:
            pytest.fail(f"unexpected view: {other!r}")
    assert result.definitions()["#/$defs/value"].kind == CanonicalKind.MULTI_TYPE


def test_view_all_of_with_symbolic_reference():
    # A cycle keeps the `allOf` symbolic: such a document is not simplified through its targets.
    schema = {
        "allOf": [
            {"$ref": "#/$defs/value"},
            {"type": "string"},
        ],
        "$defs": {"value": {"type": "object", "properties": {"self": {"$ref": "#/$defs/value"}}}},
    }
    match canonicalize(schema).view():
        case canonical.AllOfView(branches=branches):
            assert [branch.kind for branch in branches] == [
                CanonicalKind.MULTI_TYPE,
                CanonicalKind.REFERENCE,
            ]
        case other:
            pytest.fail(f"unexpected view: {other!r}")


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


def test_view_raw():
    match canonicalize(UNSUPPORTED).view():
        case canonical.RawView(schema=payload, reason=reason, pointer=pointer):
            assert payload == UNSUPPORTED
            assert reason == canonical.RawReason.UNMODELED
            assert pointer == ""
        case other:
            pytest.fail(f"unexpected view: {other!r}")


def test_view_raw_names_the_subschema_that_stopped_it():
    view = canonicalize({"oneOf": [UNSUPPORTED, {"type": "string"}]}).view()
    assert isinstance(view, canonical.RawView)
    assert view.reason == canonical.RawReason.UNMODELED
    assert view.pointer == "/oneOf/0"


def test_view_raw_reports_an_unknown_dialect():
    view = canonicalize({"$schema": "https://example.com/not-a-dialect"}).view()
    assert isinstance(view, canonical.RawView)
    assert view.reason == canonical.RawReason.UNKNOWN_DIALECT
    assert view.pointer is None


def test_contains_view_is_public():
    view = canonicalize({"type": "array", "contains": {"type": "integer"}}).view()
    assert isinstance(view, canonical.ArrayView)
    assert isinstance(view.contains[0], canonical.ContainsView)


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


def test_satisfiability():
    assert canonicalize({"const": 5}).satisfiability() != Satisfiability.NO
    assert canonicalize({"type": "integer", "enum": ["x"]}).satisfiability() == Satisfiability.NO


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


def cyclic_dict():
    schema = {"properties": {}}
    schema["properties"]["next"] = schema
    return schema


def cyclic_list():
    branches = []
    branches.append({"anyOf": branches})
    return {"anyOf": branches}


@pytest.mark.parametrize("build", [cyclic_dict, cyclic_list], ids=["dict", "list"])
def test_cyclic_schema_raises(build):
    with pytest.raises(ValueError, match="^Recursion limit reached$"):
        canonicalize(build())


def test_non_string_key_raises():
    with pytest.raises(ValueError, match="Dict key must be str or str enum. Got 'int'"):
        canonicalize({"properties": {1: {"type": "string"}}})


def test_retriever_replacing_part_of_the_schema():
    def build():
        return {
            "$defs": {"a": {"$id": "https://example.com/a", "type": "string", "minLength": 1, "pattern": "^x"}},
            "properties": {"x": {"$ref": "https://example.com/a"}, "y": {"$ref": "https://example.com/other"}},
        }

    schema = build()
    filler = []

    def retrieve(uri):
        # An equal copy, so the original dict is freed unless canonicalization holds it.
        schema["$defs"]["a"] = dict(schema["$defs"]["a"])
        gc.collect()
        # Takes over freed dicts, so a dangling read sees another schema.
        filler.extend({"type": "null"} for _ in range(1000))
        return {"type": "integer"}

    assert canonicalize(schema, retriever=retrieve) == canonicalize(build(), retriever=lambda uri: {"type": "integer"})


def test_one_dict_under_two_resources():
    # The same dict resolves `item` against the base of each place it sits.
    shared = {"$ref": "item"}
    schema = {
        "$defs": {
            "a": {
                "$id": "https://example.com/a/",
                "$defs": {"item": {"$id": "item", "type": "string"}},
                "properties": {"x": shared},
            },
            "b": {
                "$id": "https://example.com/b/",
                "$defs": {"item": {"$id": "item", "type": "integer"}},
                "properties": {"x": shared},
            },
        },
        "anyOf": [{"$ref": "https://example.com/a/"}, {"$ref": "https://example.com/b/"}],
    }
    assert canonicalize(schema) == canonicalize(json.loads(json.dumps(schema)))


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


@pytest.mark.parametrize("operation", ["union", "subtract"])
def test_set_operations_reject_uncombinable_operands(operation):
    modeled = canonicalize({"type": "string"})
    with pytest.raises(canonical.UnsupportedOperand):
        getattr(modeled, operation)(canonicalize(UNSUPPORTED))


def test_union_rejects_draft_mismatch():
    with pytest.raises(canonical.IncompatibleOperands):
        canonicalize({"type": "string"}, draft=7).union(canonicalize({"type": "string"}, draft=20))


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


@pytest.mark.parametrize("swap", [False, True])
def test_intersect_rejects_unsupported_operand(swap):
    raw = canonicalize(UNSUPPORTED)
    modeled = canonicalize({"type": "string"})
    left, right = (modeled, raw) if swap else (raw, modeled)
    with pytest.raises(canonical.UnsupportedOperand):
        left.intersect(right)


@pytest.mark.parametrize(
    ("left", "right"),
    [
        ({"type": "string"}, {"type": "string"}),
        ({"$defs": {"A": {"type": "string"}}, "$ref": "#/$defs/A"}, {"type": "string"}),
    ],
)
def test_intersect_rejects_draft_mismatch(left, right):
    with pytest.raises(canonical.IncompatibleOperands):
        canonicalize(left, draft=7).intersect(canonicalize(right, draft=20))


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


@pytest.mark.parametrize("swap", [False, True])
def test_covers_rejects_unsupported_operand(swap):
    raw = canonicalize(UNSUPPORTED)
    modeled = canonicalize({"type": "string"})
    left, right = (modeled, raw) if swap else (raw, modeled)
    with pytest.raises(canonical.UnsupportedOperand):
        left.covers(right)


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
            {"type": "string", "pattern": r"^(\d+(?:\.\d+)?)(ms|s|m)?$"},
            {"type": "string", "pattern": r"^(\d+)(s|m)$"},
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
    ],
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


def test_negate_draft4_integer_type():
    schema = {"$schema": "http://json-schema.org/draft-04/schema#", "type": "integer"}
    result = canonicalize(schema).negate()
    assert isinstance(result, CanonicalSchema)
    assert result.to_json_schema() == {
        "$schema": "http://json-schema.org/draft-04/schema#",
        "anyOf": [
            {"type": ["null", "boolean", "string", "array", "object"]},
            {"type": "number", "not": {"type": "integer"}},
        ],
    }


def test_negate_draft4_typed_group():
    schema = {"$schema": "http://json-schema.org/draft-04/schema#", "type": "integer", "enum": [1, 2]}
    result = canonicalize(schema).negate()
    assert isinstance(result, CanonicalSchema)
    assert result.to_json_schema() == {
        "$schema": "http://json-schema.org/draft-04/schema#",
        "anyOf": [
            {"type": ["null", "boolean", "string", "array", "object"]},
            {"type": "integer", "maximum": 0},
            {"type": "integer", "minimum": 3},
            {"type": "number", "not": {"type": "integer"}},
        ],
    }


def test_negate_integer_leaf():
    result = canonicalize({"type": "integer", "minimum": 0}).negate()
    assert isinstance(result, CanonicalSchema)
    assert result.to_json_schema() == {
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "anyOf": [
            {"type": ["null", "boolean", "string", "array", "object"]},
            {"type": "integer", "maximum": -1},
            {"type": "number", "not": {"multipleOf": 1}},
        ],
    }


def test_negate_resolves_a_reference():
    schema = canonicalize({"$defs": {"A": {"type": "string"}}, "$ref": "#/$defs/A"})
    negation = schema.negate()
    assert negation.to_json_schema() == {
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "type": ["null", "boolean", "number", "array", "object"],
    }


def test_registry_resolves_an_external_reference():
    registry = jsonschema_rs.Registry([("https://example.com/external", {"type": "string"})])
    result = canonicalize({"$ref": "https://example.com/external"}, registry=registry)

    assert jsonschema_rs.is_valid(result.to_json_schema(), "value")
    assert not jsonschema_rs.is_valid(result.to_json_schema(), 1)


def test_retriever_fetches_a_reference_absent_from_the_registry():
    def retrieve(uri):
        assert uri == "https://example.com/remote"
        return {"type": "string"}

    result = canonicalize({"$ref": "https://example.com/remote"}, retriever=retrieve)

    assert jsonschema_rs.is_valid(result.to_json_schema(), "value")
    assert not jsonschema_rs.is_valid(result.to_json_schema(), 1)


def test_registry_retriever_is_reused():
    def retrieve(uri):
        assert uri == "https://example.com/remote"
        return {"type": "string"}

    registry = jsonschema_rs.Registry([], retriever=retrieve)
    result = canonicalize({"$ref": "https://example.com/remote"}, registry=registry)

    assert jsonschema_rs.is_valid(result.to_json_schema(), "value")
    assert not jsonschema_rs.is_valid(result.to_json_schema(), 1)


def test_base_uri_resolves_a_relative_reference():
    registry = jsonschema_rs.Registry([("https://example.com/external", {"type": "string"})])
    result = canonicalize({"$ref": "external"}, registry=registry, base_uri="https://example.com/root")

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
            {"/properties/a": ("empty", ("/properties/a", ["minimum", "maximum"]))},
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


def test_find_unsatisfiable_rejects_offline_with_a_retriever():
    def retrieve(uri: str):
        return {}

    with pytest.raises(ValueError, match="`offline` cannot be used together with `retriever`"):
        find_unsatisfiable({"$ref": "https://example.com/schema.json"}, offline=True, retriever=retrieve)


def test_find_unsatisfiable_reports_a_schema_that_fails_meta_validation():
    with pytest.raises(ValidationError):
        find_unsatisfiable({"type": 1})
