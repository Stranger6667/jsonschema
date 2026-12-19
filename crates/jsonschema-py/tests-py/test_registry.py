import pytest

from jsonschema_rs import (
    Draft4,
    Draft4Validator,
    Draft6,
    Draft6Validator,
    Draft7,
    Draft7Validator,
    Draft201909,
    Draft201909Validator,
    Draft202012,
    Draft202012Validator,
    Registry,
    ValidationError,
    is_valid,
    iter_errors,
    validate,
    validator_at,
    validator_for,
)

BASIC_RESOURCES = [("https://example.com/string-schema", {"type": "string"})]
NESTED_RESOURCES = [
    (
        "https://example.com/address.json",
        {
            "type": "object",
            "properties": {"street": {"type": "string"}, "city": {"type": "string"}},
            "required": ["street", "city"],
        },
    ),
    (
        "https://example.com/person.json",
        {
            "type": "object",
            "properties": {"name": {"type": "string"}, "address": {"$ref": "https://example.com/address.json"}},
            "required": ["name", "address"],
        },
    ),
]

VALID_PERSON = {"name": "John Doe", "address": {"street": "123 Main St", "city": "Springfield"}}
INVALID_PERSON = {"name": "John Doe", "address": {"street": "123 Main St"}}

VALIDATOR_CLASSES = [
    (Draft4Validator, Draft4),
    (Draft6Validator, Draft6),
    (Draft7Validator, Draft7),
    (Draft201909Validator, Draft201909),
    (Draft202012Validator, Draft202012),
]


@pytest.mark.parametrize("validator_class, draft", VALIDATOR_CLASSES)
def test_validator_classes_with_registry(validator_class, draft):
    registry = Registry(BASIC_RESOURCES, draft=draft)
    schema = {"$ref": "https://example.com/string-schema"}

    validator = validator_class(schema, registry=registry)

    assert validator.is_valid("test")
    assert not validator.is_valid(123)

    validator.validate("test")
    with pytest.raises(ValidationError):
        validator.validate(123)

    assert list(validator.iter_errors("test")) == []
    assert list(validator.iter_errors(123)) != []


@pytest.mark.parametrize("function", [validate, is_valid, iter_errors])
def test_top_level_functions_with_registry(function):
    registry = Registry(NESTED_RESOURCES)
    schema = {"$ref": "https://example.com/person.json"}

    if function == is_valid:
        assert function(schema, VALID_PERSON, registry=registry)
        assert not function(schema, INVALID_PERSON, registry=registry)
    elif function == validate:
        function(schema, VALID_PERSON, registry=registry)
        with pytest.raises(ValidationError):
            function(schema, INVALID_PERSON, registry=registry)
    else:
        assert list(function(schema, VALID_PERSON, registry=registry)) == []
        assert list(function(schema, INVALID_PERSON, registry=registry)) != []


def test_validator_for_with_registry():
    registry = Registry(NESTED_RESOURCES)
    schema = {"$ref": "https://example.com/person.json"}

    validator = validator_for(schema, registry=registry)

    assert validator.is_valid(VALID_PERSON)
    assert not validator.is_valid(INVALID_PERSON)


def test_validator_for_with_registry_and_explicit_draft4_legacy_id_root():
    registry = Registry([("urn:string", {"type": "string"})], draft=Draft4)
    schema = {
        "id": "urn:root",
        "type": "object",
        "properties": {"value": {"$ref": "urn:string"}},
        "required": ["value"],
    }

    validator = Draft4Validator(schema, registry=registry)

    assert validator.is_valid({"value": "ok"})
    assert not validator.is_valid({"value": 42})


def test_registry_with_retriever_and_validation():
    def retrieve(uri: str):
        if uri == "https://example.com/dynamic.json":
            return {"type": "number"}
        raise KeyError(f"Schema not found: {uri}")

    registry = Registry(
        BASIC_RESOURCES + [("https://example.com/inner.json", {"$ref": "https://example.com/dynamic.json"})],
        retriever=retrieve,
    )

    static_schema = {"$ref": "https://example.com/string-schema"}
    static_validator = validator_for(static_schema, registry=registry)
    assert static_validator.is_valid("test")
    assert not static_validator.is_valid(123)

    dynamic_schema = {"$ref": "https://example.com/inner.json"}
    dynamic_validator = validator_for(dynamic_schema, registry=registry)
    assert dynamic_validator.is_valid(123)
    assert not dynamic_validator.is_valid("test")


def test_validator_for_uses_call_retriever_when_inline_root_adds_external_ref():
    def retrieve(uri: str):
        if uri == "urn:external":
            return {"type": "string"}
        raise KeyError(f"Schema not found: {uri}")

    registry = Registry([("urn:seed", {"type": "integer"})])
    schema = {
        "type": "object",
        "properties": {"value": {"$ref": "urn:external"}},
        "required": ["value"],
    }

    validator = validator_for(schema, registry=registry, retriever=retrieve)
    assert validator.is_valid({"value": "ok"})
    assert not validator.is_valid({"value": 42})


def test_validator_for_uses_registry_retriever_when_inline_root_adds_external_ref():
    calls = []

    def retrieve(uri: str):
        calls.append(uri)
        if uri == "urn:external":
            return {"type": "string"}
        raise KeyError(f"Schema not found: {uri}")

    registry = Registry([("urn:seed", {"type": "integer"})], retriever=retrieve)
    schema = {
        "type": "object",
        "properties": {"value": {"$ref": "urn:external"}},
        "required": ["value"],
    }

    validator = validator_for(schema, registry=registry)
    assert validator.is_valid({"value": "ok"})
    assert not validator.is_valid({"value": 42})
    assert calls == ["urn:external"]


def test_validator_for_with_registry_accepts_equivalent_base_uri_with_empty_fragment():
    registry = Registry([("urn:shared", {"type": "integer"})])
    schema = {"$id": "urn:root", "$ref": "urn:shared"}

    validator = validator_for(schema, registry=registry, base_uri="urn:root#")

    assert validator.is_valid(1)
    assert not validator.is_valid("x")


def test_registry_error_propagation():
    registry = Registry(NESTED_RESOURCES)

    schema = {"$ref": "https://example.com/non-existent.json"}
    with pytest.raises(ValidationError) as exc:
        validator_for(schema, registry=registry)
    assert "non-existent.json" in str(exc.value)


def test_registry_error_on_retrieval():
    def retrieve(uri: str):
        raise KeyError(f"Schema not found: {uri}")

    with pytest.raises(ValueError):
        Registry(
            [("https://example.com/inner.json", {"$ref": "https://example.com/dynamic.json"})],
            retriever=retrieve,
        )


FORMAT_ASSERTION_META = {
    "$schema": "https://json-schema.org/draft/2020-12/schema",
    "$id": "https://example.com/dialect",
    "$vocabulary": {
        "https://json-schema.org/draft/2020-12/vocab/core": True,
        "https://json-schema.org/draft/2020-12/vocab/validation": True,
        "https://json-schema.org/draft/2020-12/vocab/format-assertion": True,
    },
}


def test_format_assertion_vocabulary_asserts_without_opt_in():
    registry = Registry([("https://example.com/dialect", FORMAT_ASSERTION_META)])
    validator = validator_for(
        {"$schema": "https://example.com/dialect", "type": "string", "format": "date-time"},
        registry=registry,
    )
    assert validator.is_valid("2026-08-22T12:00:00Z")
    assert not validator.is_valid("not-a-date")


MADE_UP_VOCABULARY_META = {
    "$schema": "https://json-schema.org/draft/2020-12/schema",
    "$id": "https://example.com/dialect",
    "$vocabulary": {
        "https://json-schema.org/draft/2020-12/vocab/core": True,
        "https://example.com/vocab/made-up": True,
    },
}


def test_required_unknown_vocabulary_is_rejected():
    registry = Registry([("https://example.com/dialect", MADE_UP_VOCABULARY_META)])
    with pytest.raises(ValidationError, match="Unknown vocabulary: 'https://example.com/vocab/made-up'"):
        validator_for({"$schema": "https://example.com/dialect"}, registry=registry)


def test_declared_unknown_vocabulary_is_accepted():
    registry = Registry([("https://example.com/dialect", MADE_UP_VOCABULARY_META)])
    validator = validator_for(
        {"$schema": "https://example.com/dialect"},
        registry=registry,
        vocabularies=["https://example.com/vocab/made-up"],
    )
    assert validator.is_valid(1)


OPENAPI_URI = "https://example.com/openapi.json"
OPENAPI_DOCUMENT = {
    "openapi": "3.1.0",
    "info": {"title": "Users", "version": "1"},
    "paths": {
        "/users/{id}": {
            "get": {
                "parameters": [{"name": "id", "in": "path", "required": True, "schema": {"type": "integer"}}],
                "responses": {
                    "200": {
                        "description": "A user",
                        "content": {"application/json": {"schema": {"$ref": "#/components/schemas/User"}}},
                    }
                },
            }
        }
    },
    "components": {
        "schemas": {
            "User": {"type": "object", "required": ["name"], "properties": {"name": {"type": "string"}}},
            "Address": {"format": "ipv4"},
            "Legacy": {"$schema": "http://json-schema.org/draft-07/schema#", "type": "string"},
        }
    },
}


@pytest.mark.parametrize(
    ("pointer", "valid", "invalid"),
    [
        ("/paths/~1users~1{id}/get/responses/200/content/application~1json/schema", {"name": "Alice"}, {}),
        ("/paths/~1users~1{id}/get/parameters/0/schema", 1, "1"),
        ("/components/schemas/User/properties/name", "Alice", 1),
    ],
)
def test_validator_at_openapi_schema_object(pointer, valid, invalid):
    registry = Registry([], openapi=[(OPENAPI_URI, OPENAPI_DOCUMENT)])
    validator = validator_at(OPENAPI_URI, pointer, registry=registry)
    assert validator.is_valid(valid)
    assert not validator.is_valid(invalid)


@pytest.mark.parametrize(
    ("pointer", "cls"),
    [("/components/schemas/User", Draft202012Validator), ("/components/schemas/Legacy", Draft7Validator)],
)
def test_validator_at_draft_class(pointer, cls):
    registry = Registry([], openapi=[(OPENAPI_URI, OPENAPI_DOCUMENT)])
    assert type(validator_at(OPENAPI_URI, pointer, registry=registry)) is cls


def test_validator_at_schema_resource():
    uri = "https://example.com/schema.json"
    schema = {"$defs": {"Name": {"type": "string"}, "User": {"properties": {"name": {"$ref": "#/$defs/Name"}}}}}
    validator = validator_at(uri, "/$defs/User", registry=Registry([(uri, schema)]))
    assert validator.is_valid({"name": "Alice"})
    assert not validator.is_valid({"name": 1})


def test_validator_at_options():
    registry = Registry([], openapi=[(OPENAPI_URI, OPENAPI_DOCUMENT)])
    validator = validator_at(OPENAPI_URI, "/components/schemas/Address", registry=registry, validate_formats=True)
    assert validator.is_valid("127.0.0.1")
    assert not validator.is_valid("not-an-ipv4")


@pytest.mark.parametrize(
    ("uri", "pointer", "message"),
    [
        (OPENAPI_URI, "/components/schemas/Missing", "Pointer '/components/schemas/Missing' does not exist"),
        (OPENAPI_URI, "/info", "Pointer '/info' is not in a Schema Object"),
        (
            "https://example.com/unknown.json",
            "/components/schemas/User",
            "Resource 'https://example.com/unknown.json' is not present in a registry and retrieving it failed: "
            "Retrieval is disabled, cannot fetch https://example.com/unknown.json",
        ),
        (
            OPENAPI_URI + "#/components/schemas/User",
            "",
            "URI 'https://example.com/openapi.json#/components/schemas/User' has a fragment. "
            "Pass the location within the resource as the JSON Pointer",
        ),
    ],
)
def test_validator_at_error(uri, pointer, message):
    registry = Registry([], openapi=[(OPENAPI_URI, OPENAPI_DOCUMENT)])
    with pytest.raises(ValidationError) as exc:
        validator_at(uri, pointer, registry=registry, offline=True)
    assert exc.value.message == message


RETRIEVED = {
    "https://example.com/api.json": {
        "paths": {"/users/{id}": {"schema": {"$ref": "#/x-schemas/User"}}},
        "x-schemas": {"User": {"required": ["id"], "properties": {"id": {"$ref": "common.json#/$defs/Id"}}}},
    },
    "https://example.com/common.json": {"$defs": {"Id": {"type": "integer"}}},
}


@pytest.mark.parametrize(
    ("uri", "base_uri", "pointer"),
    [
        ("https://example.com/api.json", None, "/x-schemas/User"),
        ("https://example.com/api.json", None, "/paths/~1users~1{id}/schema"),
        ("api.json", "https://example.com/", "/x-schemas/User"),
    ],
)
def test_validator_at_retrieved_resource(uri, base_uri, pointer):
    validator = validator_at(uri, pointer, retriever=RETRIEVED.__getitem__, base_uri=base_uri)
    assert validator.is_valid({"id": 1})
    assert not validator.is_valid({"id": "1"})
    assert not validator.is_valid({})
