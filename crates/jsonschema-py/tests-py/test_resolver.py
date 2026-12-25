import pytest

from jsonschema_rs import (
    Draft4,
    Draft6,
    Draft7,
    Draft201909,
    Draft202012,
    ReferencingError,
    Registry,
    validator_for,
)

NESTED_RESOURCES = [
    (
        "https://example.com/address.json",
        {
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "type": "object",
            "properties": {"street": {"type": "string"}, "city": {"type": "string"}},
            "required": ["street", "city"],
        },
    ),
    (
        "https://example.com/person.json",
        {
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "type": "object",
            "properties": {"name": {"type": "string"}, "address": {"$ref": "address.json"}},
            "required": ["name", "address"],
        },
    ),
]

ANCHOR_RESOURCE = [
    (
        "https://example.com/anchors.json",
        {
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "$defs": {
                "thing": {
                    "$anchor": "thing",
                    "type": "string",
                }
            },
        },
    )
]


def test_registry_resolver_returns_base_uri_and_lookup_api():
    registry = Registry(NESTED_RESOURCES)

    resolver = registry.resolver("https://example.com/person.json")

    assert resolver.base_uri == "https://example.com/person.json"
    assert resolver.dynamic_scope == ()


@pytest.mark.parametrize(
    ("reference", "expected"),
    [
        ("#", ANCHOR_RESOURCE[0][1]),
        ("#/$defs/thing", {"$anchor": "thing", "type": "string"}),
        ("#thing", {"$anchor": "thing", "type": "string"}),
    ],
)
def test_resolver_with_empty_fragment_in_base_uri(reference, expected):
    resolver = Registry(ANCHOR_RESOURCE).resolver("https://example.com/anchors.json#")
    assert resolver.base_uri == "https://example.com/anchors.json"

    resolved = resolver.lookup(reference)

    assert resolved.contents == expected
    assert resolved.resolver.base_uri == "https://example.com/anchors.json"
    assert resolved.resolver.dynamic_scope == ("https://example.com/anchors.json",)


def test_resolver_lookup_returns_contents_follow_up_resolver_and_draft():
    registry = Registry(NESTED_RESOURCES)

    root = registry.resolver("https://example.com/person.json")
    resolved_root = root.lookup("")

    assert resolved_root.contents["properties"]["address"]["$ref"] == "address.json"
    assert resolved_root.draft == Draft202012
    assert resolved_root.resolver.base_uri == "https://example.com/person.json"
    assert resolved_root.resolver.dynamic_scope == ("https://example.com/person.json",)

    ref = resolved_root.contents["properties"]["address"]["$ref"]
    resolved_address = resolved_root.resolver.lookup(ref)

    assert resolved_address.contents["required"] == ["street", "city"]
    assert resolved_address.resolver.base_uri == "https://example.com/address.json"
    assert resolved_address.resolver.dynamic_scope == (
        "https://example.com/person.json",
        "https://example.com/person.json",
    )


def test_resolver_lookup_supports_retriever_backed_resources():
    def retrieve(uri: str):
        if uri == "https://example.com/dynamic.json":
            return {"type": "number"}
        raise KeyError(f"Schema not found: {uri}")

    registry = Registry(
        [("https://example.com/inner.json", {"$ref": "https://example.com/dynamic.json"})],
        retriever=retrieve,
    )

    root = registry.resolver("https://example.com/inner.json")
    resolved_inner = root.lookup("")
    resolved_dynamic = resolved_inner.resolver.lookup(resolved_inner.contents["$ref"])

    assert resolved_dynamic.contents == {"type": "number"}
    assert resolved_dynamic.resolver.base_uri == "https://example.com/dynamic.json"


@pytest.mark.parametrize(
    "base_uri",
    ["https://example.com/root.json", "https://example.com/sub/root.json"],
    ids=["uri it was added under", "its id"],
)
def test_dynamic_ref_lands_at_the_id_of_its_resource(base_uri):
    registry = Registry(
        [
            (
                "https://example.com/root.json",
                {
                    "$id": "https://example.com/sub/root.json",
                    "$defs": {
                        "node": {"$dynamicAnchor": "node", "$ref": "name.json"},
                        "tree": {"$dynamicRef": "#node"},
                    },
                },
            ),
            ("https://example.com/sub/name.json", {"type": "string"}),
        ]
    )

    tree = registry.resolver(base_uri).lookup("#/$defs/tree")
    node = tree.resolver.lookup_dynamic_ref("#node")

    assert node.resolver.base_uri == "https://example.com/sub/root.json"
    assert node.resolver.lookup("name.json").contents == {"type": "string"}


def test_resolver_lookup_supports_pointers_and_anchors():
    registry = Registry(ANCHOR_RESOURCE)
    resolver = registry.resolver("https://example.com/anchors.json")

    pointer = resolver.lookup("#/$defs/thing")
    anchor = resolver.lookup("#thing")

    assert pointer.contents == {"$anchor": "thing", "type": "string"}
    assert anchor.contents == {"$anchor": "thing", "type": "string"}
    assert anchor.resolver.base_uri == "https://example.com/anchors.json"


SAME_NAME_DYNAMIC_ANCHORS = [
    (
        "https://example.com/root",
        {
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "$defs": {
                "outer": {"$dynamicAnchor": "item", "type": "null"},
                "inner": {"$id": "inner", "$dynamicAnchor": "item", "type": "string"},
            },
        },
    )
]


@pytest.mark.parametrize(
    ("method", "expected", "base_uri"),
    [
        ("lookup", {"$id": "inner", "$dynamicAnchor": "item", "type": "string"}, "https://example.com/inner"),
        ("lookup_dynamic_ref", {"$dynamicAnchor": "item", "type": "null"}, "https://example.com/root"),
    ],
)
def test_resolver_lookup_of_dynamic_anchor(method, expected, base_uri):
    registry = Registry(SAME_NAME_DYNAMIC_ANCHORS)
    resolver = registry.resolver("https://example.com/root")

    resolved = getattr(resolver, method)("inner#item")

    assert resolved.contents == expected
    assert resolved.resolver.base_uri == base_uri


def test_resolver_lookup_raises_referencing_error_for_missing_resource():
    registry = Registry(NESTED_RESOURCES)
    resolver = registry.resolver("https://example.com/person.json")

    with pytest.raises(ReferencingError) as exc:
        resolver.lookup("https://example.com/missing.json")

    assert "missing.json" in str(exc.value)


@pytest.mark.parametrize(
    "dialect,draft",
    [
        ("http://json-schema.org/draft-04/schema#", Draft4),
        ("http://json-schema.org/draft-06/schema#", Draft6),
        ("http://json-schema.org/draft-07/schema#", Draft7),
        ("https://json-schema.org/draft/2019-09/schema", Draft201909),
    ],
)
def test_lookup_reports_the_draft_of_the_resource(dialect, draft):
    registry = Registry([("https://example.com/s.json", {"$schema": dialect})])
    assert registry.resolver("https://example.com/s.json").lookup("").draft == draft


@pytest.mark.parametrize(
    "build",
    [
        lambda: Registry([("http://[::1", {})]),
        lambda: Registry([]).resolver("http://[::1"),
    ],
    ids=["resource", "resolver base"],
)
def test_malformed_uri(build):
    with pytest.raises(ValueError, match=r"^Invalid URI reference 'http://\[::1': unexpected character at index 11$"):
        build()


OPENAPI_URI = "https://example.com/openapi.json"
OPENAPI_USER = {
    "$id": "https://example.com/schemas/user",
    "type": "object",
    "properties": {"name": {"$anchor": "name", "type": "string"}},
}
OPENAPI_DOCUMENT = {
    "openapi": "3.1.0",
    "paths": {
        "/users": {
            "get": {"parameters": [{"name": "limit", "in": "query", "schema": {"$anchor": "limit", "type": "integer"}}]}
        }
    },
    "components": {
        "schemas": {"User": OPENAPI_USER},
        "examples": {"user": {"value": {"$id": "https://example.com/examples/user", "$anchor": "example"}}},
    },
}


@pytest.mark.parametrize(
    ("reference", "expected"),
    [
        ("#limit", {"$anchor": "limit", "type": "integer"}),
        ("https://example.com/schemas/user", OPENAPI_USER),
        ("https://example.com/schemas/user#name", {"$anchor": "name", "type": "string"}),
        ("#/components/schemas/User/type", "object"),
    ],
    ids=["anchor", "id", "anchor-inside-id", "pointer"],
)
def test_openapi_document_reference_into_schema_object(reference, expected):
    registry = Registry([], openapi=[(OPENAPI_URI, OPENAPI_DOCUMENT)])
    assert registry.resolver(OPENAPI_URI).lookup(reference).contents == expected


@pytest.mark.parametrize("reference", ["#example", "https://example.com/examples/user"], ids=["anchor", "id"])
def test_openapi_document_reference_into_example_is_unresolved(reference):
    registry = Registry([], openapi=[(OPENAPI_URI, OPENAPI_DOCUMENT)])
    with pytest.raises(ReferencingError):
        registry.resolver(OPENAPI_URI).lookup(reference)


def test_openapi_document_next_to_schema_resources():
    registry = Registry(
        [("https://example.com/pet.json", {"properties": {"owner": {"$ref": "schemas/user"}}})],
        openapi=[(OPENAPI_URI, OPENAPI_DOCUMENT)],
    )
    validator = validator_for({"$ref": "https://example.com/pet.json"}, registry=registry)
    assert validator.is_valid({"owner": {"name": "Ann"}})
    assert not validator.is_valid({"owner": {"name": 1}})


def test_openapi_document_with_invalid_uri():
    with pytest.raises(ValueError):
        Registry([], openapi=[("not a uri", OPENAPI_DOCUMENT)])


@pytest.mark.parametrize(
    ("openapi", "error"),
    [
        (5, TypeError),
        ([5], TypeError),
        ([(OPENAPI_URI,)], ValueError),
        ([(OPENAPI_URI, OPENAPI_DOCUMENT, OPENAPI_DOCUMENT)], ValueError),
        ([(5, OPENAPI_DOCUMENT)], TypeError),
    ],
    ids=["not iterable", "item is not a pair", "pair of one", "pair of three", "uri is not a string"],
)
def test_openapi_documents_of_unexpected_shape(openapi, error):
    with pytest.raises(error):
        Registry([], openapi=openapi)


def test_openapi_documents_as_none():
    registry = Registry([("https://example.com/name.json", {"type": "string"})], openapi=None)
    assert registry.resolver("https://example.com/name.json").lookup("").contents == {"type": "string"}


OPENAPI_SELF_URI = "https://example.com/api/openapi"
OPENAPI_DOCUMENT_WITH_SELF = {
    "openapi": "3.2.0",
    "$self": OPENAPI_SELF_URI,
    "components": {"schemas": {"Limit": {"$anchor": "limit", "type": "integer"}}},
}


@pytest.mark.parametrize("base_uri", [OPENAPI_URI, OPENAPI_SELF_URI], ids=["registered-uri", "self"])
def test_openapi_document_is_registered_under_its_self(base_uri):
    registry = Registry([], openapi=[(OPENAPI_URI, OPENAPI_DOCUMENT_WITH_SELF)])
    assert registry.resolver(base_uri).lookup("#limit").contents == {"$anchor": "limit", "type": "integer"}


def test_openapi_document_self_names_another_resource():
    with pytest.raises(ValueError, match="Two resources are registered under 'https://example.com/api/openapi'"):
        Registry([(OPENAPI_SELF_URI, {"type": "string"})], openapi=[(OPENAPI_URI, OPENAPI_DOCUMENT_WITH_SELF)])


def test_reference_to_an_identifier_of_two_documents():
    with pytest.raises(ValueError, match="Two resources are registered under 'https://example.com/shared'"):
        Registry(
            [
                ("https://example.com/a", {"$id": "https://example.com/shared", "type": "string"}),
                ("https://example.com/b", {"$id": "https://example.com/shared", "type": "integer"}),
                ("https://example.com/c", {"$ref": "https://example.com/shared"}),
            ]
        )


def test_reference_between_documents_with_one_identifier():
    registry = Registry(
        [
            ("https://example.com/a", {"$id": "https://example.com/shared", "$defs": {"v": {"type": "string"}}}),
            ("https://example.com/b", {"$id": "https://example.com/shared", "$defs": {"v": {"type": "integer"}}}),
        ]
    )
    second = registry.resolver("https://example.com/b")
    first = second.lookup("https://example.com/a").resolver
    assert first.lookup("#/$defs/v").contents == {"type": "string"}
    assert second.lookup("#/$defs/v").contents == {"type": "integer"}
