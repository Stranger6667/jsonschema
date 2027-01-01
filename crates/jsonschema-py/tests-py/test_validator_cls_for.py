import enum
import json

import pytest

import jsonschema_rs
from jsonschema_rs import (
    Draft4Validator,
    Draft6Validator,
    Draft7Validator,
    Draft201909Validator,
    Draft202012Validator,
    ReferencingError,
    Registry,
    validator_cls_for,
    validator_for,
)


class MetaSchema(enum.Enum):
    DRAFT7 = "http://json-schema.org/draft-07/schema#"


@pytest.mark.parametrize(
    ["schema", "expected_cls"],
    [
        # No $schema defaults to Draft202012
        ({"type": "string"}, Draft202012Validator),
        ({}, Draft202012Validator),
        # Non-dict/non-string inputs → Draft202012
        (True, Draft202012Validator),
        (False, Draft202012Validator),
        (None, Draft202012Validator),
        (42, Draft202012Validator),
        ([], Draft202012Validator),
        # Draft 4 - both HTTP and HTTPS, with and without trailing #
        ({"$schema": "http://json-schema.org/draft-04/schema#"}, Draft4Validator),
        ({"$schema": "https://json-schema.org/draft-04/schema#"}, Draft4Validator),
        ({"$schema": "http://json-schema.org/draft-04/schema"}, Draft4Validator),
        # Draft 6
        ({"$schema": "http://json-schema.org/draft-06/schema#"}, Draft6Validator),
        ({"$schema": "https://json-schema.org/draft-06/schema#"}, Draft6Validator),
        # Draft 7
        ({"$schema": "http://json-schema.org/draft-07/schema#"}, Draft7Validator),
        ({"$schema": "https://json-schema.org/draft-07/schema#"}, Draft7Validator),
        # Draft 2019-09
        ({"$schema": "https://json-schema.org/draft/2019-09/schema"}, Draft201909Validator),
        ({"$schema": "http://json-schema.org/draft/2019-09/schema"}, Draft201909Validator),
        # Draft 2020-12
        ({"$schema": "https://json-schema.org/draft/2020-12/schema"}, Draft202012Validator),
        ({"$schema": "http://json-schema.org/draft/2020-12/schema"}, Draft202012Validator),
        # An enum member stands for its value
        ({"$schema": MetaSchema.DRAFT7}, Draft7Validator),
        # A `$schema` that is not a string names no meta-schema
        ({"$schema": 42}, Draft202012Validator),
    ],
)
def test_draft_detection(schema, expected_cls):
    assert validator_cls_for(schema) is expected_cls


@pytest.mark.parametrize("read", [validator_cls_for, validator_for])
def test_meta_schema_uri_that_cannot_be_read(read):
    with pytest.raises(ValueError, match="^Failed to get UTF-8 representation"):
        read({"$schema": "\ud800"})


# `inner` builds on Draft 4, `outer` on `inner`, and `loop` on itself
CUSTOM_META_SCHEMAS = [
    ("http://example.com/inner", {"$schema": "http://json-schema.org/draft-04/schema#"}),
    ("http://example.com/outer", {"$schema": "http://example.com/inner"}),
    ("http://example.com/loop", {"$schema": "http://example.com/loop"}),
]


@pytest.mark.parametrize("convert", [lambda schema: schema, json.dumps], ids=["dict", "string"])
@pytest.mark.parametrize(
    ["uri", "expected_cls"],
    [
        ("http://example.com/inner", Draft4Validator),
        ("http://example.com/inner#", Draft4Validator),
        ("http://example.com/outer", Draft4Validator),
        ("http://json-schema.org/draft-07/schema#", Draft7Validator),
    ],
)
def test_draft_detection_with_registry(uri, expected_cls, convert):
    registry = Registry(CUSTOM_META_SCHEMAS)
    schema = {"$schema": uri}
    assert validator_cls_for(convert(schema), registry=registry) is expected_cls
    assert type(validator_for(schema, registry=registry)) is expected_cls


@pytest.mark.parametrize("convert", [lambda schema: schema, json.dumps], ids=["dict", "string"])
@pytest.mark.parametrize(
    ["uri", "registry"],
    [
        ("http://example.com/inner", None),
        ("http://example.com/unknown", Registry(CUSTOM_META_SCHEMAS)),
        ("http://example.com/loop", Registry(CUSTOM_META_SCHEMAS)),
        ("", None),
    ],
    ids=["no_registry", "not_in_registry", "circular", "empty"],
)
def test_unknown_meta_schema(uri, registry, convert):
    with pytest.raises(ReferencingError) as exc:
        validator_cls_for(convert({"$schema": uri}), registry=registry)
    assert (
        str(exc.value)
        == f"Unknown meta-schema: '{uri}'. Custom meta-schemas must be registered in the registry before use"
    )


def test_returned_class_creates_working_validator():
    cls = validator_cls_for({"type": "string"})
    validator = cls({"type": "string"})
    assert validator.is_valid("hello")
    assert not validator.is_valid(42)


def test_no_meta_validation():
    # validator_cls_for performs no meta-validation — only draft detection.
    # Invalid schemas do not raise here; they raise only when cls(schema) is called.
    schema = {"$schema": "http://json-schema.org/draft-07/schema#", "type": "invalid_type"}
    cls = validator_cls_for(schema)
    assert cls is Draft7Validator
    with pytest.raises(jsonschema_rs.ValidationError):
        cls(schema)


@pytest.mark.parametrize(
    ["schema_str", "expected_cls"],
    [
        ('{"type": "string"}', Draft202012Validator),
        ('{"$schema": "http://json-schema.org/draft-04/schema#", "type": "string"}', Draft4Validator),
        ('{"$schema": "http://json-schema.org/draft-06/schema#"}', Draft6Validator),
        ('{"$schema": "http://json-schema.org/draft-07/schema#"}', Draft7Validator),
        ('{"$schema": "https://json-schema.org/draft/2019-09/schema"}', Draft201909Validator),
        ('{"$schema": "https://json-schema.org/draft/2020-12/schema"}', Draft202012Validator),
    ],
)
def test_draft_detection_from_string(schema_str, expected_cls):
    assert validator_cls_for(schema_str) is expected_cls


@pytest.mark.parametrize("read", [validator_cls_for, jsonschema_rs.validator_for, jsonschema_rs.JsonTextValidator])
@pytest.mark.parametrize(
    ("schema", "reason"),
    [("not valid json", "expected ident"), ('{"const": "\ud800"}', "UnicodeEncodeError")],
    ids=["not json", "lone surrogate"],
)
def test_invalid_string_raises(schema, reason, read):
    with pytest.raises(ValueError, match=f"^Invalid string: {reason}"):
        read(schema)


DRAFT_SCHEMAS = [
    ({"$schema": "http://json-schema.org/draft-04/schema#"}, Draft4Validator),
    ({"$schema": "http://json-schema.org/draft-06/schema#"}, Draft6Validator),
    ({"$schema": "http://json-schema.org/draft-07/schema#"}, Draft7Validator),
    ({"$schema": "https://json-schema.org/draft/2019-09/schema"}, Draft201909Validator),
    ({"$schema": "https://json-schema.org/draft/2020-12/schema"}, Draft202012Validator),
    ({}, Draft202012Validator),
]


@pytest.mark.parametrize(["schema", "expected_cls"], DRAFT_SCHEMAS)
@pytest.mark.parametrize(
    "build",
    [jsonschema_rs.validator_for, lambda schema: jsonschema_rs.Validator(schema)],
    ids=["validator_for", "Validator"],
)
def test_validator_is_draft_instance(build, schema, expected_cls):
    validator = build(schema)
    assert type(validator) is expected_cls
    assert isinstance(validator, expected_cls)
    assert isinstance(validator, jsonschema_rs.Validator)
