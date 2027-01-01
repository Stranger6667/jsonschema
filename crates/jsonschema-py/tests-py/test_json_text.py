import json
import sys

import pytest
from conftest import requires_digit_limit
from hypothesis import HealthCheck, given, settings
from hypothesis import strategies as st

import jsonschema_rs
from jsonschema_rs import JsonTextValidator, ValidationError

SCHEMA = {
    "type": "object",
    "properties": {"age": {"type": "integer", "minimum": 0}, "tags": {"type": "array", "uniqueItems": True}},
    "required": ["age"],
}


NAMES = st.sampled_from(["a", "b", "", "\u00e9", "\U0001f600", "\0", "a\0", "a/b", "~"])
NAME_LISTS = st.lists(NAMES, max_size=3, unique=True)
SCALARS = st.none() | st.booleans() | st.integers(-3, 3) | st.sampled_from([0.5, 1.0, -0.0]) | NAMES
INSTANCES = st.recursive(
    SCALARS,
    lambda children: st.dictionaries(NAMES, children, max_size=3) | st.lists(children, max_size=3),
    max_leaves=10,
)


def keyword(names, values):
    return st.dictionaries(st.sampled_from(names), values, min_size=1, max_size=1)


LEAF_SCHEMAS = st.one_of(
    st.booleans(),
    keyword(["type"], st.sampled_from(["null", "boolean", "integer", "number", "string", "array", "object"])),
    keyword(["const"], INSTANCES),
    keyword(["enum"], st.lists(INSTANCES, min_size=1, max_size=3)),
    keyword(["required"], NAME_LISTS),
    keyword(["dependentRequired"], st.dictionaries(NAMES, NAME_LISTS, max_size=2)),
    keyword(["minProperties", "maxProperties", "minItems", "maxItems", "minLength", "maxLength"], st.integers(0, 3)),
    keyword(["minimum", "maximum"], st.integers(0, 3)),
    keyword(["uniqueItems"], st.just(True)),
)


def nested_schemas(children):
    properties = st.dictionaries(NAMES, children, max_size=3)
    return st.one_of(
        st.fixed_dictionaries({"properties": properties, "required": NAME_LISTS, "additionalProperties": children}),
        st.fixed_dictionaries({"properties": properties, "unevaluatedProperties": children}),
        keyword(["dependentSchemas"], properties),
        keyword(["patternProperties"], keyword(["^$", "^a", "b$"], children)),
        keyword(["items", "contains", "propertyNames", "not"], children),
        keyword(["allOf", "anyOf", "oneOf"], st.lists(children, min_size=1, max_size=3)),
    )


SCHEMAS = st.recursive(LEAF_SCHEMAS, nested_schemas, max_leaves=8)


def results(validator, instance):
    errors = [
        (error.message, error.instance, error.instance_path, error.schema_path, error.kind.name)
        for error in validator.iter_errors(instance)
    ]
    return validator.is_valid(instance), errors, validator.evaluate(instance).list()


def unordered(outcome):
    is_valid, errors, evaluation = outcome
    details = [
        {key: sorted(value, key=repr) if isinstance(value, list) else value for key, value in detail.items()}
        for detail in evaluation["details"]
    ]
    return is_valid, sorted(errors, key=repr), evaluation["valid"], sorted(details, key=repr)


@pytest.mark.parametrize("text", ['{"age": 5}', b'{"age": 5}'])
def test_accepts_str_and_bytes(text):
    assert JsonTextValidator(SCHEMA).is_valid(text)


@pytest.mark.parametrize(
    "text",
    [
        '{"age": 5, "tags": ["a", "b"]}',
        '{"age": -1}',
        '{"tags": [1, 1.0]}',
        '{"age": "five", "tags": [{"a": 1}, {"a": 1}]}',
        "[]",
        '"text"',
        '{"age": 5, "age": "five"}',
        '{"age": "five", "age": 5}',
    ],
)
def test_verdicts_and_errors_match_validator(text):
    expected = jsonschema_rs.validator_for(SCHEMA)
    assert results(JsonTextValidator(SCHEMA), text) == results(expected, json.loads(text))


@given(schema=SCHEMAS, instance=st.dictionaries(NAMES, INSTANCES, max_size=3) | INSTANCES)
@settings(max_examples=3000, deadline=None, suppress_health_check=[HealthCheck.too_slow])
def test_generated_schemas_match_validator(schema, instance):
    text = json.dumps(instance)
    expected = jsonschema_rs.validator_for(schema)
    # Each representation picks its own order for visiting `properties`.
    assert unordered(results(JsonTextValidator(schema), text)) == unordered(results(expected, json.loads(text)))


def test_validate_raises_the_first_error():
    with pytest.raises(ValidationError, match="-1 is less than the minimum of 0") as excinfo:
        JsonTextValidator(SCHEMA).validate('{"age": -1}')
    assert excinfo.value.instance == -1
    assert excinfo.value.instance_path == ["age"]


def test_json_path_distinguishes_indices_from_numeric_names():
    validator = JsonTextValidator({"items": {"properties": {"0": False}}})
    [error] = validator.iter_errors('[{"0": 1}]')
    assert error.instance_path == [0, "0"]
    assert error.json_path == "$[0]['0']"


@pytest.mark.parametrize("text", ['{"age": ', "", "NaN", "{'age': 5}", b"\xff", '{"age": 5} trailing'])
def test_malformed_text_raises_value_error(text):
    with pytest.raises(ValueError, match="^Invalid JSON: "):
        JsonTextValidator(SCHEMA).is_valid(text)


@pytest.mark.parametrize("instance", [5, None, {"age": 5}, ["{}"], bytearray(b"{}")])
def test_other_instances_raise_type_error(instance):
    with pytest.raises(TypeError, match="^JSON text must be str or bytes, not "):
        JsonTextValidator(SCHEMA).is_valid(instance)


@pytest.mark.parametrize(
    "schema, draft, valid",
    [
        ({"format": "email"}, None, True),
        ({"format": "email"}, jsonschema_rs.Draft7, False),
        ({"$schema": "http://json-schema.org/draft-07/schema#", "format": "email"}, None, False),
    ],
)
def test_draft_comes_from_the_argument_or_the_schema(schema, draft, valid):
    assert JsonTextValidator(schema, draft=draft).is_valid('"not an email"') is valid


def test_schema_as_text():
    assert not JsonTextValidator('{"type": "integer"}').is_valid('"5"')


def test_invalid_schema_raises_validation_error():
    with pytest.raises(ValidationError):
        JsonTextValidator({"type": "unknown"})


class Even:
    seen = []

    def __init__(self, parent_schema, value, schema_path):
        pass

    def validate(self, instance):
        Even.seen.append(instance)
        if instance % 2:
            raise ValueError(f"{instance} is odd")


def test_custom_keywords_receive_python_objects():
    validator = JsonTextValidator({"properties": {"n": {"even": True}}}, keywords={"even": Even})
    Even.seen.clear()
    assert validator.is_valid('{"n": 4}')
    assert not validator.is_valid('{"n": 3}')
    with pytest.raises(ValidationError, match="3 is odd") as excinfo:
        validator.validate('{"n": 3}')
    assert isinstance(excinfo.value.__cause__, ValueError)
    assert Even.seen == [4, 3, 3]


def test_custom_formats():
    validator = JsonTextValidator({"format": "upper"}, formats={"upper": str.isupper}, validate_formats=True)
    assert validator.is_valid('"ABC"')
    assert not validator.is_valid('"abc"')


def test_number_formats():
    is_even = jsonschema_rs.number_format(lambda number: number % 2 == 0)
    validator = JsonTextValidator({"format": "even"}, formats={"even": is_even}, validate_formats=True)
    assert validator.is_valid("4")
    assert not validator.is_valid("3")
    assert validator.is_valid('"3"')


def test_mask_hides_the_instance():
    with pytest.raises(ValidationError) as excinfo:
        JsonTextValidator({"type": "integer"}, mask="[REDACTED]").validate('"secret"')
    assert "secret" not in str(excinfo.value)
    assert "[REDACTED]" in str(excinfo.value)


@pytest.mark.parametrize(
    "uri, name",
    [
        ("http://json-schema.org/draft-04/schema#", "Draft4"),
        ("http://json-schema.org/draft-06/schema#", "Draft6"),
        ("http://json-schema.org/draft-07/schema#", "Draft7"),
        ("https://json-schema.org/draft/2019-09/schema", "Draft201909"),
        ("https://json-schema.org/draft/2020-12/schema", "Draft202012"),
    ],
)
def test_repr(uri, name):
    assert repr(JsonTextValidator({"$schema": uri})) == f"<JsonTextValidator: {name}>"


class OddMembers:
    def __init__(self, parent_schema, value, schema_path):
        pass

    def validate(self, instance):
        pass

    def iter_errors(self, instance):
        for key, value in instance.items():
            if value % 2:
                yield ValueError(f"{key} is odd")


def test_custom_keywords_report_every_error():
    schema = {"oddMembers": True}
    text = '{"a": 1, "b": 2, "c": 3}'
    keywords = {"oddMembers": OddMembers}
    expected = [
        error.message for error in jsonschema_rs.validator_for(schema, keywords=keywords).iter_errors(json.loads(text))
    ]
    assert expected == ["a is odd", "c is odd"]
    assert [error.message for error in JsonTextValidator(schema, keywords=keywords).iter_errors(text)] == expected


@pytest.mark.parametrize(
    "encoding", ["utf-8-sig", "utf-16", "utf-16-le", "utf-16-be", "utf-32", "utf-32-le", "utf-32-be"]
)
def test_bytes_in_the_encodings_json_loads_reads(encoding):
    data = '{"age": 5, "name": "é"}'.encode(encoding)
    assert json.loads(data) == {"age": 5, "name": "é"}
    assert JsonTextValidator(SCHEMA).is_valid(data)
    assert not JsonTextValidator({"properties": {"name": {"maxLength": 0}}}).is_valid(data)


DOCUMENT = '{"b": 1, "a": [2.50, 1E2, 12345678901234567890123, -0, "x"], "c": {"z": null, "y": true}}'


class Record:
    seen = []

    def __init__(self, parent_schema, value, schema_path):
        pass

    def validate(self, instance):
        Record.seen.append(instance)


def test_custom_keywords_receive_what_json_loads_builds():
    Record.seen.clear()
    assert JsonTextValidator({"record": True}, keywords={"record": Record}).is_valid(DOCUMENT)
    expected = json.loads(DOCUMENT)
    assert Record.seen == [expected]
    seen = Record.seen[0]
    assert [list(seen), list(seen["c"])] == [["b", "a", "c"], ["z", "y"]]
    assert [type(item) for item in seen["a"]] == [type(item) for item in expected["a"]]


def test_error_instances_are_what_json_loads_builds():
    error = next(JsonTextValidator({"maxProperties": 1}).iter_errors(DOCUMENT))
    expected = json.loads(DOCUMENT)
    assert error.instance == expected
    assert list(error.instance) == list(expected)
    assert [type(item) for item in error.instance["a"]] == [type(item) for item in expected["a"]]


def test_repeated_keys_report_like_json_loads():
    schema = {"properties": {"c": {}}, "additionalProperties": False}
    text = '{"a": 1, "b": 2, "a": 3}'
    expected = [error.message for error in jsonschema_rs.validator_for(schema).iter_errors(json.loads(text))]
    assert [error.message for error in JsonTextValidator(schema).iter_errors(text)] == expected


def test_errors_in_large_containers_report_their_own_instance():
    item = {"type": "object", "required": ["id"]}
    schema = {"properties": {"items": {"items": item}, "named": {"additionalProperties": item}}}
    members = ", ".join(f'"k{index}": {{"n": {index}}}' for index in range(40))
    # A repeated key holds its last value, at the place of its first occurrence.
    text = (
        '{"items": ['
        + ", ".join(f'{{"n": {index}}}' for index in range(40))
        + '], "named": {'
        + members
        + ', "k3": {"n": "last"}}}'
    )
    instance = json.loads(text)
    expected = [
        (error.instance_path, error.instance) for error in jsonschema_rs.validator_for(schema).iter_errors(instance)
    ]
    errors = [(error.instance_path, error.instance) for error in JsonTextValidator(schema).iter_errors(text)]
    assert errors == expected
    assert len(errors) == 80
    assert ["named", "k3"] in [path for path, _ in errors]
    assert {"n": "last"} in [value for _, value in errors]


# `json.loads` raises for integers past `sys.get_int_max_str_digits()`, so a keyword cannot get one.
@requires_digit_limit
@pytest.mark.parametrize("method", ["is_valid", "validate", "iter_errors", "evaluate"])
def test_custom_keywords_raise_for_integers_python_cannot_build(method):
    text = '{"n": ' + "1" * (sys.get_int_max_str_digits() + 1) + "}"
    with pytest.raises(ValueError, match="Exceeds the limit"):
        json.loads(text)
    validator = JsonTextValidator({"properties": {"n": {"record": True}}}, keywords={"record": Record})
    with pytest.raises(ValueError, match="Exceeds the limit") as excinfo:
        result = getattr(validator, method)(text)
        if method == "iter_errors":
            list(result)
    assert type(excinfo.value) is ValueError


# An error builds only its own instance, so values elsewhere in the document never need converting.
@requires_digit_limit
def test_errors_build_only_their_own_instance():
    text = '{"age": 5, "big": ' + "1" * (sys.get_int_max_str_digits() + 1) + ', "tags": [1, 1]}'
    validator = JsonTextValidator(SCHEMA)
    assert not validator.is_valid(text)
    with pytest.raises(ValidationError) as excinfo:
        validator.validate(text)
    assert excinfo.value.instance == [1, 1]
    assert [error.instance for error in validator.iter_errors(text)] == [[1, 1]]
