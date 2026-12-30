import json

import pytest

from jsonschema_rs import (
    Draft4Validator,
    Draft6Validator,
    Draft7Validator,
    Draft201909Validator,
    Draft202012Validator,
    ReferencingError,
    Registry,
    ValidationError,
    validator_for,
)


def test_basic_retriever():
    def retrieve(uri: str):
        schemas = {
            "https://example.com/person.json": {
                "type": "object",
                "properties": {"name": {"type": "string"}, "age": {"type": "integer"}},
                "required": ["name", "age"],
            }
        }
        return schemas[uri]

    schema = {"$ref": "https://example.com/person.json"}
    validator = validator_for(schema, retriever=retrieve)

    assert validator.is_valid({"name": "Alice", "age": 30})
    assert not validator.is_valid({"name": "Bob"})
    assert not validator.is_valid({"age": 25})


def test_retriever_error():
    def retrieve(uri: str):
        raise KeyError(f"Schema not found: {uri}")

    schema = {"$ref": "https://example.com/nonexistent.json"}
    with pytest.raises(ValidationError) as exc:
        validator_for(schema, retriever=retrieve)
    assert "Schema not found" in str(exc.value)


def test_nested_references():
    def retrieve(uri: str):
        schemas = {
            "https://example.com/address.json": {
                "type": "object",
                "properties": {"street": {"type": "string"}, "city": {"type": "string"}},
                "required": ["street", "city"],
            },
            "https://example.com/person.json": {
                "type": "object",
                "properties": {"name": {"type": "string"}, "address": {"$ref": "https://example.com/address.json"}},
                "required": ["name", "address"],
            },
        }
        return schemas[uri]

    schema = {"$ref": "https://example.com/person.json"}
    validator = validator_for(schema, retriever=retrieve)

    assert validator.is_valid({"name": "Alice", "address": {"street": "123 Main St", "city": "Springfield"}})
    assert not validator.is_valid({"name": "Bob", "address": {"street": "456 Oak Rd"}})


def test_retriever_type_error():
    schema = {"$ref": "https://example.com/schema.json"}
    with pytest.raises(ValueError):
        validator_for(schema, retriever="not_a_function")


def test_circular_references():
    def retrieve(uri: str):
        schemas = {
            "https://example.com/person.json": {
                "type": "object",
                "properties": {"name": {"type": "string"}, "friend": {"$ref": "https://example.com/person.json"}},
                "required": ["name"],
            }
        }
        return schemas[uri]

    schema = {"$ref": "https://example.com/person.json"}
    validator = validator_for(schema, retriever=retrieve)

    assert validator.is_valid({"name": "Alice", "friend": {"name": "Bob", "friend": {"name": "Charlie"}}})


def test_base_uri_resolution(tmp_path):
    b_schema = {"type": "object", "properties": {"age": {"type": "number"}}, "required": ["age"]}
    b_file = tmp_path / "b.json"
    b_file.write_text(json.dumps(b_schema))

    a_schema = {"$schema": "https://json-schema.org/draft/2020-12/schema", "$ref": "./b.json", "type": "object"}
    a_file = tmp_path / "a.json"
    a_file.write_text(json.dumps(a_schema))

    valid = {"age": 30}
    invalid = {"age": "thirty"}

    base_uri = tmp_path.absolute().as_uri() + "/"

    validator = validator_for(a_schema, base_uri=base_uri)

    assert validator.is_valid(valid)
    assert not validator.is_valid(invalid)


def test_offline_refuses_remote_reference():
    with pytest.raises(ValueError, match="Retrieval is disabled"):
        validator_for({"$ref": "https://example.com/schema.json"}, offline=True)


@pytest.mark.parametrize("method", ["is_valid", "validate", "iter_errors", "evaluate"])
@pytest.mark.parametrize(
    "branch", [{"$ref": "other"}, {"not": {"$ref": "other"}}, {"anyOf": [{"$ref": "other"}, True]}]
)
def test_defer_missing_raises_when_the_reference_is_used(method, branch):
    schema = {"$id": "https://example.com/root", "properties": {"item": branch}}
    validator = validator_for(schema, offline=True, defer_missing=True)
    check = getattr(validator, method)
    check({})
    with pytest.raises(ReferencingError, match="https://example.com/other"):
        check({"item": 1})
    assert validator.is_valid({})


@pytest.mark.parametrize("keyword", ["$ref", "$dynamicRef"])
@pytest.mark.parametrize("unevaluated", ["unevaluatedItems", "unevaluatedProperties"])
def test_defer_missing_in_conditional(keyword, unevaluated):
    schema = {"if": {"type": "string"}, "then": {keyword: "https://example.com/other"}, unevaluated: False}
    validator = validator_for(schema, offline=True, defer_missing=True)
    assert validator.is_valid([])
    with pytest.raises(ReferencingError):
        validator.is_valid("text")


def test_defer_missing_never_reads_files(tmp_path):
    path = tmp_path / "schema.json"
    path.write_text("{}")
    schema = {"properties": {"item": {"$ref": path.as_uri()}}}
    with pytest.raises(ValidationError, match="Retrieval is disabled"):
        validator_for(schema, offline=True)
    validator = validator_for(schema, offline=True, defer_missing=True)
    with pytest.raises(ReferencingError, match="schema.json"):
        validator.validate({"item": 1})


def test_defer_missing_requires_offline():
    with pytest.raises(ValueError, match="offline=True"):
        validator_for({}, defer_missing=True)


def test_defer_missing_respects_the_registry():
    retrieved = []

    def retrieve(uri):
        retrieved.append(uri)
        return {}

    registry = Registry([("https://example.com/known", {"type": "integer"})], retriever=retrieve)
    schema = {
        "if": {"type": "number"},
        "then": {"$ref": "https://example.com/known"},
        "else": {"$ref": "https://example.com/missing#/$defs/name"},
    }
    validator = Draft202012Validator(schema, registry=registry, offline=True, defer_missing=True)
    assert validator.is_valid(1)
    assert not validator.is_valid(1.5)
    with pytest.raises(ReferencingError, match="https://example.com/missing"):
        validator.is_valid("name")
    assert not retrieved


def test_defer_missing_keeps_pointer_errors_at_build_time():
    with pytest.raises(ValidationError, match="Pointer"):
        validator_for({"properties": {"item": {"$ref": "#/absent"}}}, offline=True, defer_missing=True)


def test_offline_rejects_a_retriever():
    def retrieve(uri: str):
        return {}

    with pytest.raises(ValueError, match="`offline` cannot be used together with `retriever`"):
        validator_for({"$ref": "https://example.com/schema.json"}, offline=True, retriever=retrieve)


def test_offline_allows_registry_references():
    registry = Registry([("https://example.com/defs.json", {"type": "integer", "minimum": 1})])
    validator = validator_for(
        {"$ref": "https://example.com/defs.json"},
        registry=registry,
        offline=True,
    )
    assert validator.is_valid(3)
    assert not validator.is_valid(0)


@pytest.mark.parametrize(
    "cls", [Draft4Validator, Draft6Validator, Draft7Validator, Draft201909Validator, Draft202012Validator]
)
def test_explicit_draft_does_not_retrieve_meta_schema(cls):
    retrieved = []

    def retrieve(uri: str):
        retrieved.append(uri)
        return {}

    validator = cls({"$schema": "https://example.com/dialect", "type": "string"}, retriever=retrieve)
    assert retrieved == []
    assert validator.is_valid("foo")
    assert not validator.is_valid(1)
