import json
import subprocess
import sys

import pytest

from jsonschema_rs import (
    Draft202012Validator,
    ReferencingError,
    Registry,
    ValidationError,
    meta,
    validator_cls_for,
)


@pytest.mark.parametrize(
    "schema",
    [
        {"type": "string"},
        {"type": "number", "minimum": 0},
        {"type": "object", "properties": {"name": {"type": "string"}}, "required": ["name"]},
        # Boolean schemas are valid
        True,
        False,
    ],
)
def test_valid_schemas(schema):
    assert meta.is_valid(schema)
    meta.validate(schema)  # Should not raise


@pytest.mark.parametrize(
    ["schema", "expected"],
    [
        ({"type": "invalid_type"}, "is not valid"),
        ({"type": "number", "minimum": "0"}, 'is not of type "number"'),
        ({"type": "object", "required": "name"}, 'is not of type "array"'),
    ],
)
def test_invalid_schemas(schema, expected):
    assert not meta.is_valid(schema)
    with pytest.raises(ValidationError, match=expected):
        meta.validate(schema)


@pytest.mark.parametrize(
    ["schema", "expected"],
    [
        ({"anyOf": [{"type": "string"}, {"type": 1}]}, False),
        ({"anyOf": [{"type": "string"}, {"type": "integer"}]}, True),
    ],
)
def test_draft201909_nested_type(schema, expected):
    schema = {"$schema": "https://json-schema.org/draft/2019-09/schema", **schema}
    assert meta.is_valid(schema) is expected


DRAFT4 = "http://json-schema.org/draft-04/schema#"
DRAFT7 = "http://json-schema.org/draft-07/schema#"


@pytest.mark.parametrize("registry", [None, Registry([("http://example.com/other", {})])])
@pytest.mark.parametrize(
    "schema",
    [
        {"$schema": DRAFT7, "definitions": {"a": {"$schema": DRAFT4, "minimum": 0, "exclusiveMinimum": True}}},
        {"$defs": {"a": {"$schema": DRAFT7, "items": [{}]}}},
    ],
)
def test_valid_subschema_of_another_draft(schema, registry):
    assert meta.is_valid(schema, registry=registry)
    meta.validate(schema, registry=registry)


@pytest.mark.parametrize("registry", [None, Registry([("http://example.com/other", {})])])
@pytest.mark.parametrize(
    ["schema", "message", "instance_path"],
    [
        (
            {"$defs": {"a": {"$schema": DRAFT4, "exclusiveMinimum": 5}}},
            '5 is not of type "boolean"',
            ["$defs", "a", "exclusiveMinimum"],
        ),
        (
            {"allOf": [{}, {"$schema": DRAFT4, "definitions": {"b": {"$schema": DRAFT7, "minimum": "x"}}}]},
            '"x" is not of type "number"',
            ["allOf", 1, "definitions", "b", "minimum"],
        ),
    ],
)
def test_invalid_subschema_of_another_draft(schema, message, instance_path, registry):
    assert not meta.is_valid(schema, registry=registry)
    with pytest.raises(ValidationError) as exc_info:
        meta.validate(schema, registry=registry)
    assert exc_info.value.message == message
    assert exc_info.value.instance_path == instance_path


def test_unknown_schema_requires_known_meta():
    schema = {"$schema": "invalid-uri", "type": "string"}
    with pytest.raises(ReferencingError, match="invalid-uri"):
        meta.is_valid(schema)
    with pytest.raises(ReferencingError, match="invalid-uri"):
        meta.validate(schema)


def test_validation_error_details():
    schema = {"type": "invalid_type"}

    with pytest.raises(ValidationError) as exc_info:
        meta.validate(schema)

    error = exc_info.value
    assert hasattr(error, "message")
    assert hasattr(error, "instance_path")
    assert hasattr(error, "schema_path")
    assert "invalid_type" in str(error)


@pytest.mark.parametrize(
    "invalid_input",
    [
        None,
        lambda: None,
        object(),
        {1, 2, 3},
    ],
)
def test_type_errors(invalid_input):
    with pytest.raises((ValueError, ValidationError)):
        meta.validate(invalid_input)


def test_unsupported_type_in_read_position():
    schema = {"minimum": object()}
    with pytest.raises(ValueError, match="Unsupported type: 'object'"):
        meta.is_valid(schema)
    with pytest.raises(ValueError, match="Unsupported type: 'object'"):
        meta.validate(schema)


@pytest.mark.parametrize(
    "schema",
    [
        {"type": "string", "customKeyword": object()},
        {"$schema": DRAFT4, "if": 5, "customKeyword": object(), "default": object()},
        {"$defs": {"a": {"$schema": "https://example.com/meta", "customKeyword": object()}}},
    ],
)
def test_unsupported_type_in_unread_position(schema):
    # Keywords the meta-schema does not constrain are never converted
    assert meta.is_valid(schema)
    meta.validate(schema)


def test_schema_that_contains_itself():
    schema = {"type": "unknown"}
    schema["properties"] = {"a": schema}
    assert not meta.is_valid(schema)


def test_non_string_keys():
    with pytest.raises(ValueError, match="Dict key must be str or str enum. Got 'int'"):
        meta.is_valid({1: "x"})


@pytest.mark.parametrize(
    ["custom_meta", "schema", "valid"],
    [
        # Simple custom metaschema that only allows type: object
        (
            {
                "$schema": "https://json-schema.org/draft/2020-12/schema",
                "type": "object",
                "properties": {"type": {"const": "object"}},
            },
            {"$schema": "http://example.com/meta", "type": "object"},
            True,
        ),
        # Schema violating custom metaschema
        (
            {
                "$schema": "https://json-schema.org/draft/2020-12/schema",
                "type": "object",
                "properties": {"type": {"const": "object"}},
            },
            {"$schema": "http://example.com/meta", "type": "string"},
            False,
        ),
        # Custom metaschema requiring specific property
        (
            {
                "$schema": "https://json-schema.org/draft/2020-12/schema",
                "type": "object",
                "required": ["customRequired"],
            },
            {"$schema": "http://example.com/meta", "customRequired": "value"},
            True,
        ),
        # Schema missing required property
        (
            {
                "$schema": "https://json-schema.org/draft/2020-12/schema",
                "type": "object",
                "required": ["customRequired"],
            },
            {"$schema": "http://example.com/meta", "type": "object"},
            False,
        ),
    ],
)
def test_custom_metaschema_validation(custom_meta, schema, valid):
    registry = Registry([("http://example.com/meta", custom_meta)])

    assert meta.is_valid(schema, registry=registry) == valid

    if valid:
        meta.validate(schema, registry=registry)  # Should not raise
    else:
        with pytest.raises(ValidationError):
            meta.validate(schema, registry=registry)


def test_custom_metaschema_with_nested_references():
    # Custom metaschema that extends Draft 2020-12 with additional constraints
    custom_meta = {
        "$id": "http://example.com/custom-meta",
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "type": "object",
        "allOf": [
            {
                "properties": {
                    "type": {"type": "string"},
                    "customKeyword": {"type": "string"},
                }
            }
        ],
        "required": ["customKeyword"],
    }

    registry = Registry([("http://example.com/custom-meta", custom_meta)])

    # Valid schema with custom keyword
    valid_schema = {
        "$schema": "http://example.com/custom-meta",
        "type": "object",
        "customKeyword": "value",
    }
    assert meta.is_valid(valid_schema, registry=registry)
    meta.validate(valid_schema, registry=registry)

    # Invalid schema missing custom keyword
    invalid_schema = {
        "$schema": "http://example.com/custom-meta",
        "type": "object",
    }
    assert not meta.is_valid(invalid_schema, registry=registry)
    with pytest.raises(ValidationError, match="customKeyword"):
        meta.validate(invalid_schema, registry=registry)


def test_custom_metaschema_not_in_registry():
    # Registry doesn't contain the referenced metaschema
    registry = Registry([("http://example.com/meta1", {"type": "object"})])

    schema = {"$schema": "http://example.com/meta2", "type": "string"}

    # Should raise ReferencingError because metaschema not found
    with pytest.raises(ReferencingError, match="meta2"):
        meta.is_valid(schema, registry=registry)

    with pytest.raises(ReferencingError, match="meta2"):
        meta.validate(schema, registry=registry)


@pytest.mark.parametrize(
    ("schema", "expected"),
    [({"prefixItems": [{"type": "string"}]}, True), ({"prefixItems": {}}, False)],
)
def test_openapi_dialect(schema, expected):
    schema = {"$schema": "https://spec.openapis.org/oas/3.1/dialect/base", **schema}
    assert meta.is_valid(schema) is expected
    assert validator_cls_for(schema) is Draft202012Validator


def test_custom_metaschema_circular_reference():
    # Create circular reference: meta1 -> meta2 -> meta1
    meta1 = {
        "$id": "http://example.com/meta1",
        "$schema": "http://example.com/meta2",
        "type": "object",
    }

    meta2 = {
        "$id": "http://example.com/meta2",
        "$schema": "http://example.com/meta1",
        "type": "object",
    }

    registry = Registry(
        [
            ("http://example.com/meta1", meta1),
            ("http://example.com/meta2", meta2),
        ]
    )

    schema = {"$schema": "http://example.com/meta1", "type": "string"}

    # Should raise ReferencingError about circular reference
    with pytest.raises(ReferencingError, match="[Cc]ircular"):
        meta.is_valid(schema, registry=registry)

    with pytest.raises(ReferencingError, match="[Cc]ircular"):
        meta.validate(schema, registry=registry)


def test_custom_metaschema_chain_resolution():
    # Test resolving a chain: custom -> draft2020-12 (built-in)
    custom_meta = {
        "$id": "http://example.com/meta",
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "type": "object",
        "properties": {
            "$schema": {"type": "string"},
            "customProp": {"type": "string"},
        },
        "unevaluatedProperties": False,
    }

    registry = Registry([("http://example.com/meta", custom_meta)])

    # Valid schema
    valid_schema = {
        "$schema": "http://example.com/meta",
        "customProp": "value",
    }
    assert meta.is_valid(valid_schema, registry=registry)

    # Invalid schema with extra properties
    invalid_schema = {
        "$schema": "http://example.com/meta",
        "customProp": "value",
        "extraProp": "not allowed",
    }
    assert not meta.is_valid(invalid_schema, registry=registry)


def test_builtin_schemas_work_without_registry():
    schemas = [
        {"type": "string"},
        {"$schema": "http://json-schema.org/draft-04/schema#", "type": "number"},
        {"$schema": "http://json-schema.org/draft-06/schema#", "type": "boolean"},
        {"$schema": "http://json-schema.org/draft-07/schema#", "type": "array"},
        {"$schema": "https://json-schema.org/draft/2019-09/schema", "type": "object"},
        {"$schema": "https://json-schema.org/draft/2020-12/schema", "type": "null"},
    ]

    for schema in schemas:
        assert meta.is_valid(schema)
        meta.validate(schema)


DRAFT_URIS = [
    "http://json-schema.org/draft-04/schema#",
    "http://json-schema.org/draft-06/schema#",
    "http://json-schema.org/draft-07/schema#",
    "https://json-schema.org/draft/2019-09/schema",
    "https://json-schema.org/draft/2020-12/schema",
]


# As with an instance that contains itself, the schema is read in place and nothing in it is rejected
@pytest.mark.parametrize("draft", DRAFT_URIS)
@pytest.mark.parametrize(
    "keywords_with",
    [
        lambda schema: {"properties": {"a": schema}},
        lambda schema: {"allOf": [schema]},
        lambda schema: {"not": {"items": schema}},
    ],
    ids=["properties", "allOf", "not and items"],
)
def test_valid_schema_that_contains_itself(draft, keywords_with):
    schema = {"$schema": draft}
    schema.update(keywords_with(schema))
    assert meta.is_valid(schema) is True
    assert meta.validate(schema) is None


# The first pass through "a" checks the schema again, and the one below it stops
@pytest.mark.parametrize("draft", DRAFT_URIS)
def test_invalid_schema_that_contains_itself(draft):
    schema = {"$schema": draft}
    schema["properties"] = {"a": schema, "b": {"minLength": "1"}}
    assert meta.is_valid(schema) is False
    with pytest.raises(ValidationError) as exc_info:
        meta.validate(schema)
    assert exc_info.value.message == '"1" is not of type "integer"'
    assert exc_info.value.instance_path == ["properties", "a", "properties", "b", "minLength"]


# PyPy aborts calls into extensions past 768 KB of stack
@pytest.mark.parametrize("depth", [100, 200] if sys.implementation.name == "pypy" else [100, 200, 1000])
def test_error_below_many_levels(depth):
    schema = {"type": 5}
    for _ in range(depth):
        schema = {"properties": {"a": schema}}
    assert meta.is_valid(schema) is False
    with pytest.raises(ValidationError) as exc_info:
        meta.validate(schema)
    assert exc_info.value.instance_path == ["properties", "a"] * depth + ["type"]


def test_builtin_schemas_work_with_empty_registry():
    # Built-in schemas should still work even if registry is provided but doesn't contain them
    registry = Registry([("http://example.com/other", {"type": "object"})])

    builtin_schema = {"$schema": "https://json-schema.org/draft/2020-12/schema", "type": "string"}
    assert meta.is_valid(builtin_schema, registry=registry)
    meta.validate(builtin_schema, registry=registry)


def test_complex_custom_metaschema():
    meta_schema = {
        "$id": "http://example.com/meta/schema",
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "title": "Core schema definition",
        "type": "object",
        "allOf": [{"$ref": "#/$defs/core"}],
        "properties": {
            "properties": {
                "type": "object",
                "patternProperties": {
                    ".*": {
                        "type": "object",
                        "properties": {
                            "type": {
                                "type": "string",
                                "enum": ["array", "boolean", "integer", "number", "object", "string", "null"],
                            }
                        },
                    }
                },
                "propertyNames": {
                    "type": "string",
                    "pattern": "^[A-Za-z_][A-Za-z0-9_]*$",
                },
            }
        },
        "unevaluatedProperties": False,
        "required": ["properties"],
        "$defs": {
            "core": {
                "type": "object",
                "properties": {
                    "$id": {"type": "string"},
                    "$schema": {"type": "string"},
                    "type": {"const": "object"},
                    "title": {"type": "string"},
                    "description": {"type": "string"},
                },
                "required": ["$id", "$schema", "type"],
            }
        },
    }

    registry = Registry([("http://example.com/meta/schema", meta_schema)])

    # Valid schema according to custom metaschema
    valid_schema = {
        "$schema": "http://example.com/meta/schema",
        "$id": "http://example.com/schemas/element",
        "title": "Element",
        "properties": {
            "value": {"type": "string"},
            "count": {"type": "number"},
        },
        "type": "object",
    }
    assert meta.is_valid(valid_schema, registry=registry)
    meta.validate(valid_schema, registry=registry)

    # Invalid - missing required 'properties'
    invalid_schema1 = {
        "$schema": "http://example.com/meta/schema",
        "$id": "http://example.com/schemas/element",
        "type": "object",
    }
    assert not meta.is_valid(invalid_schema1, registry=registry)
    with pytest.raises(ValidationError, match="properties"):
        meta.validate(invalid_schema1, registry=registry)

    # Invalid - property name doesn't match pattern
    invalid_schema2 = {
        "$schema": "http://example.com/meta/schema",
        "$id": "http://example.com/schemas/element",
        "type": "object",
        "properties": {
            "123invalid": {"type": "string"},  # Starts with number
        },
    }
    assert not meta.is_valid(invalid_schema2, registry=registry)

    # Invalid - unevaluated property
    invalid_schema3 = {
        "$schema": "http://example.com/meta/schema",
        "$id": "http://example.com/schemas/element",
        "type": "object",
        "properties": {"value": {"type": "string"}},
        "extraKeyword": "not allowed",
    }
    assert not meta.is_valid(invalid_schema3, registry=registry)


@pytest.mark.parametrize("keywords", [{"required": ["owner"]}, {"$ref": "owned.json"}])
def test_custom_metaschema_in_a_file(tmp_path, keywords):
    path = tmp_path / "meta.json"
    path.write_text(json.dumps({"$schema": "https://json-schema.org/draft/2020-12/schema", **keywords}))
    (tmp_path / "owned.json").write_text(json.dumps({"required": ["owner"]}))
    uri = path.as_uri()

    accepted = {"$schema": uri, "owner": "me"}
    assert meta.is_valid(accepted) is True
    assert meta.validate(accepted) is None

    rejected = {"$schema": uri}
    assert meta.is_valid(rejected) is False
    with pytest.raises(ValidationError) as exc_info:
        meta.validate(rejected)
    assert exc_info.value.message == '"owner" is a required property'


def test_custom_metaschema_with_retriever():
    # Test that registry with retriever works for custom metaschemas
    def retrieve(uri: str):
        if uri == "http://example.com/dynamic-meta":
            return {
                "$schema": "https://json-schema.org/draft/2020-12/schema",
                "type": "object",
                "properties": {"dynamicProp": {"type": "boolean"}},
            }
        raise KeyError(f"Schema not found: {uri}")

    # Register a schema that references the dynamic metaschema
    static_meta = {
        "$id": "http://example.com/meta",
        "$schema": "http://example.com/dynamic-meta",
        "type": "object",
    }

    registry = Registry(
        [("http://example.com/meta", static_meta)],
        retriever=retrieve,
    )

    schema = {
        "$schema": "http://example.com/meta",
        "dynamicProp": True,
    }

    assert meta.is_valid(schema, registry=registry)
    meta.validate(schema, registry=registry)


def test_exceptions_remain_consistent_after_reload():
    # Module reloading affects global state and can contaminate other tests that import
    # exception classes at module level. Run in subprocess for complete isolation.
    result = subprocess.run(
        [
            sys.executable,
            "-c",
            """
import importlib
import jsonschema_rs

schema = {"type": "integer"}

# Test before reload
try:
    jsonschema_rs.validate(schema, "not-int")
    raise AssertionError("Expected ValidationError")
except jsonschema_rs.ValidationError:
    pass

# Reload the module
reloaded = importlib.reload(jsonschema_rs)
assert reloaded is jsonschema_rs

# Test after reload - exceptions should still work
try:
    jsonschema_rs.validate(schema, "still-not-int")
    raise AssertionError("Expected ValidationError")
except jsonschema_rs.ValidationError:
    pass

# Test meta-validation - invalid schema should raise ValidationError
try:
    jsonschema_rs.meta.validate({"type": "invalid_type"})
    raise AssertionError("Expected ValidationError")
except jsonschema_rs.ValidationError:
    pass
""",
        ],
        capture_output=True,
        text=True,
    )
    assert result.returncode == 0, f"Test failed with stdout:\n{result.stdout}\nstderr:\n{result.stderr}"
