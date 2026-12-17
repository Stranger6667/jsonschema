import gc

import jsonschema_rs
import pytest

LARGE_INTEGER = 2**128
SERIALIZATION_ATTEMPTS = 25

PERSON_SCHEMA = {
    "$id": "https://example.com/person.json",
    "$schema": "https://json-schema.org/draft/2020-12/schema",
    "type": "object",
    "properties": {"name": {"type": "string"}},
    "required": ["name"],
}


def large_integer_overflow_error_count():
    gc.collect()
    return sum(
        1
        for obj in gc.get_objects()
        if type(obj) is OverflowError and "convert" in str(obj) and ("too big" in str(obj) or "too large" in str(obj))
    )


def test_bundle_no_external_refs():
    bundled = jsonschema_rs.bundle({"type": "string"})
    assert isinstance(bundled, dict)
    assert "$defs" not in bundled


def test_bundle_single_external_ref():
    root = {
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "$ref": "https://example.com/person.json",
    }
    registry = jsonschema_rs.Registry(resources=[("https://example.com/person.json", PERSON_SCHEMA)])
    bundled = jsonschema_rs.bundle(root, registry=registry)
    assert bundled["$ref"] == "https://example.com/person.json"  # must not be rewritten
    assert "https://example.com/person.json" in bundled["$defs"]


def test_bundle_validates_identically():
    root = {
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "$ref": "https://example.com/person.json",
    }
    registry = jsonschema_rs.Registry(resources=[("https://example.com/person.json", PERSON_SCHEMA)])
    bundled = jsonschema_rs.bundle(root, registry=registry)
    validator = jsonschema_rs.validator_for(bundled)
    assert validator.is_valid({"name": "Alice"})
    assert not validator.is_valid({"age": 30})


def test_bundle_with_registry_and_explicit_draft4_legacy_id_root():
    root = {
        "id": "urn:root",
        "type": "object",
        "properties": {"value": {"$ref": "urn:string"}},
        "required": ["value"],
    }
    registry = jsonschema_rs.Registry(
        resources=[("urn:string", {"type": "string"})],
        draft=jsonschema_rs.Draft4,
    )

    bundled = jsonschema_rs.bundle(root, registry=registry, draft=jsonschema_rs.Draft4)

    assert bundled["properties"]["value"]["$ref"] == "urn:string"
    assert "urn:string" in bundled["definitions"]


def test_bundle_uses_call_retriever_when_inline_root_adds_external_ref():
    def retrieve(uri: str):
        if uri == "urn:external":
            return {"type": "string"}
        raise KeyError(f"Schema not found: {uri}")

    root = {
        "type": "object",
        "properties": {"value": {"$ref": "urn:external"}},
        "required": ["value"],
    }
    registry = jsonschema_rs.Registry(resources=[("urn:seed", {"type": "integer"})])

    bundled = jsonschema_rs.bundle(root, registry=registry, retriever=retrieve)

    assert bundled["properties"]["value"]["$ref"] == "urn:external"
    assert "urn:external" in bundled["$defs"]


def test_bundle_with_registry_accepts_equivalent_base_uri_with_empty_fragment():
    root = {"$id": "urn:root", "$ref": "urn:shared"}
    registry = jsonschema_rs.Registry(resources=[("urn:shared", {"type": "integer"})])

    bundled = jsonschema_rs.bundle(root, registry=registry, base_uri="urn:root#")

    assert bundled["$ref"] == "urn:shared"
    assert bundled["$defs"]["urn:shared"]["type"] == "integer"


def test_bundle_unresolvable_raises():
    with pytest.raises(jsonschema_rs.ReferencingError):
        jsonschema_rs.bundle({"$ref": "https://example.com/missing.json"})


def test_bundle_resolves_ref_with_nested_id_scope():
    root = {
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "$defs": {"A": {"$id": "https://example.com/A/", "$ref": "b.json"}},
    }
    registry = jsonschema_rs.Registry(resources=[("https://example.com/A/b.json", {"type": "integer"})])
    bundled = jsonschema_rs.bundle(root, registry=registry)
    assert "A" in bundled["$defs"]
    assert "https://example.com/A/b.json" in bundled["$defs"]


def test_bundle_ignores_ref_inside_const_annotation_payload():
    schema = {
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "const": {"$ref": "https://example.com/not-a-schema"},
    }
    bundled = jsonschema_rs.bundle(schema)
    assert bundled == schema
    assert "$defs" not in bundled


def test_bundle_large_integer_serialization_does_not_leak_overflow_errors():
    baseline = large_integer_overflow_error_count()
    for _ in range(SERIALIZATION_ATTEMPTS):
        assert jsonschema_rs.bundle({"const": LARGE_INTEGER})["const"] == LARGE_INTEGER
    assert large_integer_overflow_error_count() == baseline


def test_bundle_supports_legacy_drafts():
    resource_uri = "https://example.com/legacy/person.json"
    for schema_uri in (
        "http://json-schema.org/draft-04/schema#",
        "http://json-schema.org/draft-06/schema#",
        "http://json-schema.org/draft-07/schema#",
    ):
        root = {"$schema": schema_uri, "$ref": resource_uri}
        registry = jsonschema_rs.Registry(
            resources=[
                (
                    resource_uri,
                    {"$schema": schema_uri, "type": "integer", "minimum": 0},
                )
            ]
        )
        distributed = jsonschema_rs.validator_for(root, registry=registry)
        bundled = jsonschema_rs.bundle(root, registry=registry)
        bundled_validator = jsonschema_rs.validator_for(bundled)

        assert "$defs" not in bundled
        assert resource_uri in bundled["definitions"]
        embedded = bundled["definitions"][resource_uri]
        assert embedded.get("id") == resource_uri or embedded.get("$id") == resource_uri

        for instance in (0, 5):
            assert distributed.is_valid(instance)
            assert bundled_validator.is_valid(instance)
        for instance in (-1, "x", 1.5):
            assert not distributed.is_valid(instance)
            assert not bundled_validator.is_valid(instance)


def test_bundle_mixed_draft_refs_validate_identically():
    resource_uri = "https://example.com/mixed/schema.json"
    root = {"$schema": "http://json-schema.org/draft-07/schema#", "$ref": resource_uri}
    registry = jsonschema_rs.Registry(
        resources=[
            (
                resource_uri,
                {"$schema": "http://json-schema.org/draft-04/schema#", "type": "integer"},
            )
        ]
    )

    distributed = jsonschema_rs.validator_for(root, registry=registry)
    bundled = jsonschema_rs.bundle(root, registry=registry)
    bundled_validator = jsonschema_rs.validator_for(bundled)

    embedded = bundled["definitions"][resource_uri]
    assert embedded["id"] == resource_uri
    assert embedded["$id"] == resource_uri
    assert distributed.is_valid(1)
    assert bundled_validator.is_valid(1)
    assert not distributed.is_valid("x")
    assert not bundled_validator.is_valid("x")


def test_bundle_mixed_draft_const_semantics_are_preserved():
    resource_uri = "https://example.com/mixed/const.json"
    root = {"$schema": "http://json-schema.org/draft-04/schema#", "$ref": resource_uri}
    registry = jsonschema_rs.Registry(
        resources=[
            (
                resource_uri,
                {"$schema": "http://json-schema.org/draft-07/schema#", "const": 1},
            )
        ]
    )

    distributed = jsonschema_rs.validator_for(root, registry=registry)
    bundled = jsonschema_rs.bundle(root, registry=registry)
    bundled_validator = jsonschema_rs.validator_for(bundled)

    assert distributed.is_valid(1)
    assert bundled_validator.is_valid(1)
    assert not distributed.is_valid(2)
    assert not bundled_validator.is_valid(2)


OPENAPI_DOCUMENT = {
    "openapi": "3.1.0",
    "components": {
        "schemas": {
            "Name": {"$anchor": "name", "type": "string"},
            "Pet": {"$id": "https://example.com/pet", "type": "object"},
        }
    },
}


@pytest.mark.parametrize(
    "reference",
    ["https://example.com/openapi.json#/components/schemas/Name", "https://example.com/openapi.json#name"],
    ids=["pointer", "anchor"],
)
def test_bundle_rejects_reference_into_openapi_document(reference):
    registry = jsonschema_rs.Registry([], openapi=[("https://example.com/openapi.json", OPENAPI_DOCUMENT)])
    with pytest.raises(ValueError, match="is not a schema to embed in a bundle"):
        jsonschema_rs.bundle({"$ref": reference}, registry=registry)


def test_bundle_embeds_openapi_schema_object_with_id():
    registry = jsonschema_rs.Registry([], openapi=[("https://example.com/openapi.json", OPENAPI_DOCUMENT)])
    bundled = jsonschema_rs.bundle({"$ref": "https://example.com/pet"}, registry=registry)
    assert bundled["$defs"] == {"https://example.com/pet": OPENAPI_DOCUMENT["components"]["schemas"]["Pet"]}
