import sys
import uuid
from collections import OrderedDict, namedtuple
from contextlib import suppress
import enum as E
from functools import partial, reduce
import sysconfig
from itertools import permutations
from decimal import Decimal

import pytest
from conftest import DIGITS_PAST_LIMIT, digit_limit_error, requires_digit_limit
from hypothesis import given
from hypothesis import strategies as st

from jsonschema_rs import (
    Draft4Validator,
    Draft6Validator,
    Draft7Validator,
    Draft201909Validator,
    Draft202012Validator,
    Draft4,
    Draft6,
    Draft7,
    Draft201909,
    Draft202012,
    JsonTextValidator,
    ReferencingError,
    Registry,
    ValidationError,
    ValidationErrorKind,
    bundle,
    canonicalize,
    evaluate,
    is_valid,
    iter_errors,
    known_formats,
    number_format,
    validate,
    validator_cls_for,
    validator_for,
    validator_map_for,
)

try:
    import greenlet
except ImportError:
    greenlet = None

json = st.recursive(
    st.none() | st.booleans() | st.floats() | st.integers() | st.text(),
    lambda children: st.lists(children, min_size=1) | st.dictionaries(st.text(), children, min_size=1),
)


SURROGATE_ERROR = "'utf-8' codec can't encode character '\\ud800' in position 0: surrogates not allowed"


@pytest.mark.parametrize("func", (is_valid, validate))
@given(instance=json)
def test_instance_processing(func, instance):
    with suppress(Exception):
        func(True, instance)


@pytest.mark.parametrize("func", (is_valid, validate))
@given(instance=json)
def test_schema_processing(func, instance):
    try:
        func(instance, True)
    except Exception:
        pass


@pytest.mark.parametrize("func", (is_valid, validate))
def test_invalid_schema(func):
    with pytest.raises(ValueError):
        func(2**64, True)


@pytest.mark.parametrize("func", (is_valid, validate))
def test_invalid_type(func):
    with pytest.raises(ValueError, match="Unsupported type: 'set'"):
        func(set(), True)


@pytest.mark.parametrize("method", ("is_valid", "validate"))
def test_invalid_instance_type(backend, method):
    with pytest.raises(ValueError, match="Unsupported type: 'set'"):
        getattr(backend, method)(True, set())


def test_lone_surrogate_instance_raises(backend):
    with pytest.raises(ValueError, match="surrogates not allowed"):
        backend.is_valid(True, "\ud800")


def test_lone_surrogate_nested_raises(backend):
    with pytest.raises(ValueError, match="surrogates not allowed"):
        backend.is_valid({"properties": {"n": {"const": "x"}}}, {"n": "\ud800"})


@pytest.mark.parametrize(
    ("schema", "instance"),
    [
        ({"propertyNames": {"maxLength": 2}}, {"\ud800": 1}),
        ({"uniqueItems": True}, ["\ud800", "a"]),
        ({"uniqueItems": True}, [["\ud800"], ["a"]]),
        ({"uniqueItems": True}, [*range(16), "\ud800"]),
    ],
)
def test_lone_surrogate_read_by_keyword_raises(schema, instance):
    with pytest.raises(UnicodeEncodeError) as exc:
        is_valid(schema, instance)
    assert str(exc.value) == SURROGATE_ERROR


@pytest.mark.parametrize(
    "schema, expected",
    (
        ({"minimum": 5}, "<Draft202012Validator>"),
        ({"$schema": "http://json-schema.org/draft-04/schema#", "minimum": 5}, "<Draft4Validator>"),
        ({"$schema": "http://json-schema.org/draft-06/schema#", "minimum": 5}, "<Draft6Validator>"),
        ({"$schema": "http://json-schema.org/draft-07/schema#", "minimum": 5}, "<Draft7Validator>"),
        ({"$schema": "https://json-schema.org/draft/2019-09/schema", "minimum": 5}, "<Draft201909Validator>"),
        ({"$schema": "https://json-schema.org/draft/2020-12/schema", "minimum": 5}, "<Draft202012Validator>"),
    ),
)
def test_repr(schema, expected):
    assert repr(validator_for(schema)) == expected


@pytest.mark.parametrize(
    "func",
    (
        validator_for({"minimum": 5}).validate,
        validator_for('{"minimum": 5}').validate,
        partial(validate, {"minimum": 5}),
    ),
)
def test_validate(func):
    with pytest.raises(ValidationError, match="2 is less than the minimum of 5") as exc:
        func(2)
    assert isinstance(exc.value.kind, ValidationErrorKind.Minimum)
    assert exc.value.instance == 2


def test_from_str_error():
    with pytest.raises(ValidationError, match='42 is not of types "boolean", "object"'):
        validator_for(42)  # type: ignore


@pytest.mark.parametrize(
    "val",
    (
        ("A", "B", "C"),
        ["A", "B", "C"],
    ),
)
def test_array_tuple(backend, val):
    schema = {"type": "array", "items": {"type": "string"}}
    backend.validate(schema, val)


@pytest.mark.parametrize(
    "val",
    ((1, 2, 3), [1, 2, 3], {"foo": 1}),
)
def test_array_tuple_invalid(backend, val):
    schema = {"type": "array", "items": {"type": "string"}}
    with pytest.raises(ValueError):
        backend.validate(schema, val)


def test_named_tuple(backend):
    Person = namedtuple("Person", "first_name last_name")
    person_a = Person("Joe", "Smith")
    schema = {"type": "array", "items": {"type": "string"}}
    with pytest.raises(ValueError):
        backend.validate(schema, person_a)


RECURSIVE_OBJECT_SCHEMA = {
    "$defs": {"node": {"type": "object", "additionalProperties": {"$ref": "#/$defs/node"}}},
    "$ref": "#/$defs/node",
}
RECURSIVE_ARRAY_SCHEMA = {
    "$defs": {"node": {"type": "array", "items": {"$ref": "#/$defs/node"}}},
    "$ref": "#/$defs/node",
}


# A schema that actually walks the cycle, so the test fails without cycle detection
def test_recursive_dict(backend):
    instance = {}
    instance["foo"] = instance
    assert backend.is_valid(RECURSIVE_OBJECT_SCHEMA, instance)


def test_recursive_list(backend):
    instance = []
    instance.append(instance)
    assert backend.is_valid(RECURSIVE_ARRAY_SCHEMA, instance)


def test_recursive_dict_through_one_of(backend):
    schema = {"additionalProperties": {"oneOf": [{"type": "string"}, {"$ref": "#"}]}, "type": "object"}
    instance = {"a": "b"}
    instance["c"] = instance
    assert backend.is_valid(schema, instance)
    instance["a"] = 1
    assert not backend.is_valid(schema, instance)


def test_recursive_list_through_one_of(backend):
    schema = {"items": {"oneOf": [{"type": "string"}, {"$ref": "#"}]}, "type": "array"}
    instance = ["a"]
    instance.append(instance)
    assert backend.is_valid(schema, instance)
    instance.append(1)
    assert not backend.is_valid(schema, instance)


def test_recursive_list_through_recursive_ref_with_unevaluated_items(backend):
    schema = {
        "$schema": "https://json-schema.org/draft/2019-09/schema",
        "$recursiveAnchor": True,
        "anyOf": [{"items": [{"$recursiveRef": "#"}]}],
        "unevaluatedItems": False,
    }
    instance = []
    instance.append(instance)
    assert backend.is_valid(schema, instance)
    instance.append(1)
    assert not backend.is_valid(schema, instance)


def test_recursive_list_through_ref_from_an_item_with_recursive_anchor(backend):
    schema = {
        "$schema": "https://json-schema.org/draft/2019-09/schema",
        "$id": "https://example.com/root",
        "items": {
            "$id": "item",
            "$recursiveAnchor": True,
            "type": "array",
            "anyOf": [{"$ref": "root"}, {"items": [{"$recursiveRef": "#"}]}],
            "unevaluatedItems": False,
        },
    }
    instance = []
    instance.append(instance)
    assert backend.is_valid(schema, instance)
    instance.append(1)
    assert not backend.is_valid(schema, instance)


def test_recursive_dict_through_recursive_ref_with_unevaluated_properties(backend):
    schema = {
        "$schema": "https://json-schema.org/draft/2019-09/schema",
        "$recursiveAnchor": True,
        "anyOf": [{"properties": {"x": {"$recursiveRef": "#"}}}],
        "unevaluatedProperties": False,
    }
    instance = {}
    instance["x"] = instance
    assert backend.is_valid(schema, instance)
    instance["y"] = 1
    assert not backend.is_valid(schema, instance)


def self_containing_dict(**extra):
    instance = {"value": 1, **extra}
    instance["next"] = instance
    return instance


def dicts_containing_each_other(**extra):
    instance = {"value": 1}
    instance["next"] = {"value": 1, "next": instance, **extra}
    return instance


@pytest.mark.parametrize("build", (self_containing_dict, dicts_containing_each_other))
@pytest.mark.parametrize(
    ("draft", "anchor", "reference"),
    (
        ("draft/2020-12", {}, {"$ref": "#"}),
        ("draft/2020-12", {"$dynamicAnchor": "node"}, {"$dynamicRef": "#node"}),
        ("draft/2019-09", {"$recursiveAnchor": True}, {"$recursiveRef": "#"}),
        ("draft/2020-12", {}, {"allOf": [{"$ref": "#"}]}),
        ("draft/2020-12", {}, {"anyOf": [{"$ref": "#"}]}),
        ("draft/2020-12", {}, {"oneOf": [{"$ref": "#"}]}),
        ("draft/2020-12", {}, {"if": {"$ref": "#"}}),
        ("draft/2020-12", {}, {"if": True, "then": {"$ref": "#"}}),
        ("draft/2020-12", {}, {"dependentSchemas": {"value": {"$ref": "#"}}}),
    ),
)
def test_recursive_dict_with_unevaluated_properties(build, draft, anchor, reference):
    schema = {
        "$schema": f"https://json-schema.org/{draft}/schema",
        **anchor,
        "properties": {"value": True, "next": {**reference, "unevaluatedProperties": False}},
    }
    validator = validator_for(schema)
    instance = build()
    assert validator.is_valid(instance)
    assert validator.validate(instance) is None
    assert list(validator.iter_errors(instance)) == []
    assert validator.evaluate(instance).valid
    assert not validator.is_valid(build(extra=1))


@pytest.mark.parametrize(
    ("draft", "anchor", "keyword", "reference"),
    (
        ("draft/2020-12", {}, "prefixItems", {"$ref": "#"}),
        ("draft/2020-12", {"$dynamicAnchor": "node"}, "prefixItems", {"$dynamicRef": "#node"}),
        ("draft/2019-09", {"$recursiveAnchor": True}, "items", {"$recursiveRef": "#"}),
        ("draft/2020-12", {}, "prefixItems", {"allOf": [{"$ref": "#"}]}),
        ("draft/2020-12", {}, "prefixItems", {"anyOf": [{"$ref": "#"}]}),
        ("draft/2020-12", {}, "prefixItems", {"oneOf": [{"$ref": "#"}]}),
        ("draft/2020-12", {}, "prefixItems", {"if": {"$ref": "#"}}),
        ("draft/2020-12", {}, "prefixItems", {"if": True, "then": {"$ref": "#"}}),
    ),
)
def test_recursive_list_with_unevaluated_items(draft, anchor, keyword, reference):
    schema = {
        "$schema": f"https://json-schema.org/{draft}/schema",
        **anchor,
        keyword: [{**reference, "unevaluatedItems": False}],
    }
    validator = validator_for(schema)
    instance = []
    instance.append(instance)
    assert validator.is_valid(instance)
    assert validator.validate(instance) is None
    assert list(validator.iter_errors(instance)) == []
    assert validator.evaluate(instance).valid
    instance.append(1)
    assert not validator.is_valid(instance)


# The walk of the member meets the instance again while the members the instance evaluates are collected
def test_member_of_an_instance_that_contains_itself_is_walked_again():
    schema = {
        "$defs": {
            "A": {
                "if": {"$ref": "#/$defs/B", "unevaluatedProperties": False, "properties": {"c": {"$ref": ""}}},
                "then": {},
                "properties": {"a": {"$ref": "#/$defs/B"}},
            },
            "B": {
                "allOf": [{"$ref": ""}, {"$ref": ""}, {"$ref": "#/$defs/C"}, {"$ref": ""}],
                "not": {"allOf": [{"$ref": ""}], "unevaluatedProperties": False},
            },
            # `#` and the empty reference reach the root through separate targets
            "C": {"allOf": [{"$ref": "#"}]},
        },
        "$ref": "#/$defs/A",
    }
    validator = validator_for(schema)
    instance = {}
    instance.update(a={"c": instance}, c=instance)
    assert validator.is_valid(instance)
    assert validator.evaluate(instance).valid


def cyclic_dict():
    instance = {}
    instance["foo"] = instance
    return instance


def cyclic_list():
    instance = []
    instance.append(instance)
    return instance


def dict_in_its_own_member():
    instance = {}
    instance["x"] = instance
    return instance


def list_in_its_own_item():
    instance = []
    instance.append([instance, 1])
    return instance


# What a schema evaluates in such a value depends on where the walk entered it
@pytest.mark.parametrize(
    ("schema", "build", "expected"),
    (
        (
            {
                "allOf": [{"not": {"prefixItems": [{"$ref": "#/$defs/a"}]}, "unevaluatedItems": {"$ref": "#"}}],
                "$defs": {
                    "a": {
                        "not": {"not": {"$ref": "#"}, "unevaluatedItems": False},
                        "allOf": [
                            {
                                "if": {"items": {"$ref": "#"}},
                                "then": {"items": {"$ref": "#/$defs/a"}},
                                "unevaluatedProperties": False,
                            }
                        ],
                        "unevaluatedItems": {"type": "integer"},
                    }
                },
            },
            cyclic_list,
            False,
        ),
        (
            {
                "anyOf": [
                    {
                        "if": {
                            "anyOf": [{"if": {"unevaluatedItems": False}, "unevaluatedProperties": {}}],
                            "unevaluatedItems": False,
                        },
                        "else": {"if": {"prefixItems": [{"$ref": "#/$defs/a"}]}, "unevaluatedItems": False},
                    }
                ],
                "$defs": {
                    "a": {
                        "if": {"allOf": [{"contains": {"$ref": "#/$defs/a"}}, {"prefixItems": [{"$ref": "#"}]}]},
                        "then": {"not": {}},
                        "unevaluatedItems": {"$ref": "#"},
                    }
                },
            },
            list_in_its_own_item,
            True,
        ),
        (
            {
                "if": {"prefixItems": [{"$ref": "#/$defs/a"}], "minItems": 0},
                "unevaluatedItems": {},
                "$defs": {"a": {"anyOf": [{"$ref": "#"}], "unevaluatedItems": {}}},
            },
            cyclic_list,
            True,
        ),
        (
            {
                "if": {"properties": {"x": {"$ref": "#/$defs/a"}}, "minProperties": 0},
                "unevaluatedProperties": {},
                "$defs": {"a": {"anyOf": [{"$ref": "#"}], "unevaluatedProperties": {}}},
            },
            dict_in_its_own_member,
            True,
        ),
        ({"unevaluatedItems": {"not": {"$ref": "#"}}}, cyclic_list, True),
    ),
    ids=(
        "cycle_through_items",
        "nested_conditions",
        "condition_on_every_item",
        "condition_on_every_property",
        "negated_item",
    ),
)
def test_nested_unevaluated_in_a_value_that_contains_itself(backend, schema, build, expected):
    assert backend.is_valid(schema, build()) is expected


def dict_beside_a_number():
    instance = {"a": 1}
    instance["b"] = instance
    return instance


def dict_in_a_list_in_itself():
    instance = {"a": 1}
    instance["b"] = [instance]
    return instance


# Validation comes back to the value inside itself and assumes that it is valid there, which does not
# make its members evaluated
@pytest.mark.parametrize(
    ("schema", "build"),
    (
        (
            {
                "$ref": "#/$defs/a",
                "$defs": {
                    "a": {"unevaluatedProperties": {"$ref": "#/$defs/b"}},
                    "b": {
                        "anyOf": [{"$ref": "#", "unevaluatedProperties": False}],
                        "unevaluatedProperties": False,
                    },
                },
            },
            dict_beside_a_number,
        ),
        (
            {
                "$ref": "#/$defs/a",
                "unevaluatedProperties": False,
                "$defs": {
                    "a": {"unevaluatedProperties": {"$ref": "#"}, "unevaluatedItems": {"$ref": "#/$defs/b"}},
                    "b": {"$ref": "#", "unevaluatedProperties": False},
                },
            },
            dict_in_a_list_in_itself,
        ),
    ),
    ids=("branch", "reference"),
)
def test_unevaluated_properties_below_an_assumed_result(schema, build):
    assert not is_valid(schema, build())


def dict_containing_itself_twice():
    instance = {}
    instance.update(a=instance, b=instance)
    return instance


def enum_member_in_its_own_value():
    class Payload(E.Enum):
        MEMBER = {}

    Payload.MEMBER.value.update(a=Payload.MEMBER, b=Payload.MEMBER)
    return Payload.MEMBER


def enum_member_in_its_own_computed_value():
    members = {}

    class Computed(E.Enum):
        MEMBER = 1

        @property
        def value(self):
            return members

    members.update(a=Computed.MEMBER, b=Computed.MEMBER)
    return Computed.MEMBER


def dicts_containing_each_other_twice():
    instance, member = {}, {}
    member["a"] = instance
    instance.update(a=member, b=member)
    return instance


def dict_in_a_member_of_its_member():
    instance = {}
    instance["a"] = {"b": instance}
    return instance


def list_in_its_own_member():
    instance = []
    instance.append({"a": instance})
    return instance


# Validation comes back to a value it is inside of and assumes that it is valid there
@pytest.mark.parametrize(
    ("schema", "build", "expected"),
    (
        (
            {
                "$ref": "#/$defs/root",
                "$defs": {
                    "root": {"properties": {"a": {"properties": {"a": {"$ref": "#/$defs/branches"}}}}},
                    "branches": {
                        "properties": {
                            "a": {"anyOf": [{"$ref": "#/$defs/requires"}, {"$ref": "#/$defs/members"}]},
                            "b": {"$ref": "#"},
                        }
                    },
                    "members": {"properties": {"a": {"$ref": "#/$defs/root"}, "b": {"$ref": "#/$defs/both"}}},
                    "requires": {
                        "properties": {"a": {"$ref": "#"}},
                        "allOf": [{"properties": {"a": {"required": ["b"]}}}, {"$ref": "#/$defs/both"}],
                    },
                    "both": {"properties": {"a": {"allOf": [{"$ref": "#/$defs/requires"}, {"$ref": "#/$defs/root"}]}}},
                },
            },
            dicts_containing_each_other_twice,
            False,
        ),
        (
            {
                "$ref": "#/$defs/root",
                "$defs": {
                    "root": {"oneOf": [{"items": {"$ref": "#/$defs/nothing"}}, {"$ref": "#/$defs/anything"}]},
                    "anything": {"not": {"$ref": "#/$defs/nothing"}},
                    "nothing": {
                        "not": {},
                        "oneOf": [{"$ref": "#/$defs/anything", "additionalProperties": {"$ref": "#/$defs/nothing"}}],
                    },
                },
            },
            list_in_its_own_member,
            True,
        ),
        (
            {"not": {"$ref": "#", "additionalProperties": {"$ref": "#"}}},
            dict_in_a_member_of_its_member,
            True,
        ),
    ),
    ids=("accepting", "rejecting", "negation"),
)
def test_result_that_relies_on_an_assumed_one(backend, schema, build, expected):
    assert backend.is_valid(schema, build()) is expected


# What the root evaluates while it is assumed to be valid differs from what it evaluates otherwise
def test_evaluated_items_that_rely_on_an_assumed_result():
    schema = {
        "if": {"$ref": "#/$defs/a"},
        "else": {"oneOf": [{"oneOf": [{"$ref": "#"}], "unevaluatedItems": False}], "unevaluatedItems": False},
        "unevaluatedItems": {"$ref": "#"},
        "$defs": {"a": {"unevaluatedItems": False}},
    }
    assert is_valid(schema, list_in_its_own_item())


# `y` rejects the instance, and an error that holds such an instance cannot be built
def test_branch_rejecting_an_instance_that_contains_itself(backend):
    schema = {
        "properties": {"a": {"oneOf": [{"$ref": "#/$defs/x"}, {"$ref": "#/$defs/y"}]}},
        "$defs": {
            "x": {"properties": {"a": {"$ref": "#/$defs/x"}}},
            "y": {"allOf": [{"$ref": "#/$defs/x"}], "required": ["b"]},
        },
    }
    instance = {}
    instance["a"] = instance
    assert backend.validate(schema, instance) is None
    assert list(backend.iter_errors(schema, instance)) == []
    assert validator_for(schema).evaluate(instance).valid


# `E` accepts the instance only while `D` is assumed to accept it
def test_errors_that_rely_on_an_assumed_result(backend):
    schema = {
        "allOf": [{"$ref": "#/$defs/D"}, {"not": {"$ref": "#/$defs/E"}}],
        "$defs": {
            "D": {
                "properties": {
                    "a": {"allOf": [{"$ref": "#/$defs/D"}, {"anyOf": [{"$ref": "#/$defs/E"}, {"type": "object"}]}]},
                    "b": {"type": "string"},
                }
            },
            "E": {"properties": {"a": {"$ref": "#/$defs/D"}}},
        },
    }
    instance = {"b": 1}
    instance["a"] = instance
    messages = [error.message for error in backend.iter_errors(schema, instance)]
    assert messages == ['1 is not of type "string"', '1 is not of type "string"']


# `tree` rejects the instance in the dynamic scope of `strict` and accepts it in the one of `loose`
@pytest.mark.parametrize(
    ("strict", "loose", "tree", "siblings"),
    (
        ({"type": "string"}, {}, {"properties": {"a": {"$ref": "#"}, "b": {"$dynamicRef": "#item"}}}, {}),
        (
            {},
            {"properties": {"b": True}},
            {"properties": {"a": {"$ref": "#"}}, "$dynamicRef": "#item"},
            {"unevaluatedProperties": False},
        ),
    ),
    ids=("validity", "evaluated"),
)
def test_two_dynamic_scopes_on_a_dict_containing_itself(backend, strict, loose, tree, siblings):
    schema = {
        "$id": "https://example.com/root",
        "anyOf": [{"$ref": "strict"}, {"$ref": "loose"}],
        "$defs": {
            "strict": {
                "$id": "strict",
                "$ref": "tree",
                **siblings,
                "$defs": {"item": {"$dynamicAnchor": "item", **strict}},
            },
            "loose": {
                "$id": "loose",
                "$ref": "tree",
                **siblings,
                "$defs": {"item": {"$dynamicAnchor": "item", **loose}},
            },
            "tree": {"$id": "tree", **tree, "$defs": {"item": {"$dynamicAnchor": "item"}}},
        },
    }
    instance = {"b": 1}
    instance["a"] = instance
    assert backend.is_valid(schema, instance)


# Under the first `unevaluatedProperties`, `y` runs inside `x`, so its `$dynamicRef` back to `x` adds
# nothing. Under the second, `x` evaluates `q` for it. The chain is long enough to keep results.
def test_target_evaluating_first_inside_a_cycle(backend):
    count = 21
    chain = {
        str(index): {"patternProperties": {"^z": {}}, **({"$ref": f"#/$defs/{index + 1}"} if index < count - 1 else {})}
        for index in range(count)
    }
    schema = {
        "allOf": [
            {"$dynamicRef": "#x", "unevaluatedProperties": False},
            {"$dynamicRef": "#y", "unevaluatedProperties": False},
        ],
        "$defs": {
            "x": {"$dynamicAnchor": "x", "allOf": [{"$dynamicRef": "#y"}], "$ref": "#/$defs/member"},
            "member": {"properties": {"q": {}}},
            "y": {"$dynamicAnchor": "y", "$ref": "#/$defs/0", "$dynamicRef": "#x"},
            **chain,
        },
    }
    assert backend.is_valid(schema, {"q": 1})
    assert not backend.is_valid(schema, {"r": 1})


# Without kept results, each definition doubles the time
@pytest.mark.parametrize(
    "build", (dict_containing_itself_twice, enum_member_in_its_own_value, enum_member_in_its_own_computed_value)
)
def test_many_definitions_on_a_value_containing_itself(backend, build):
    count = 64
    definitions = {
        str(index): {
            "properties": {
                "a": {"$ref": f"#/$defs/{(index + 1) % count}"},
                "b": {"$ref": f"#/$defs/{(index + 2) % count}"},
            }
        }
        for index in range(count)
    }
    schema = {"$ref": "#/$defs/0", "$defs": definitions}
    instance = build()
    assert backend.is_valid(schema, instance)
    assert backend.validate(schema, instance) is None
    assert list(backend.iter_errors(schema, instance)) == []


# Validation comes back to the instance and reports nothing there again: each error comes up once per
# reference to the instance before that
@pytest.mark.parametrize(
    ("schema", "expected"),
    (
        (
            {
                "$ref": "#/$defs/node",
                "$defs": {
                    "node": {
                        "properties": {
                            "c": {"type": "string"},
                            "a": {"$ref": "#/$defs/node"},
                            "b": {"$ref": "#/$defs/node"},
                        }
                    }
                },
            },
            ['1 is not of type "string"'] * 3,
        ),
        (
            {
                "$ref": "#/$defs/node",
                "$defs": {
                    "node": {"type": "object", "allOf": [{"$ref": "#/$defs/members"}]},
                    "members": {"additionalProperties": {"$ref": "#/$defs/node"}, "$ref": "#/$defs/node"},
                },
            },
            ['1 is not of type "object"'] * 4,
        ),
    ),
    ids=("members", "instance"),
)
def test_errors_in_a_dict_containing_itself(backend, schema, expected):
    instance = dict_containing_itself_twice()
    instance["c"] = 1
    assert not backend.is_valid(schema, instance)
    assert [error.message for error in backend.iter_errors(schema, instance)] == expected


# Validating each nested schema again to see what it evaluates never finishes
@pytest.mark.parametrize(
    ("instance", "expected"),
    (({"a": 1}, True), ({"a": "x"}, False)),
)
def test_nested_unevaluated_properties(instance, expected):
    schema = {"properties": {"a": {"type": "integer"}}}
    for _ in range(64):
        schema = {"anyOf": [schema], "unevaluatedProperties": False}
    assert is_valid(schema, instance) is expected


def test_recursive_dict_reports_nested_error(backend):
    instance = {"a": {}}
    instance["a"]["b"] = instance
    schema = {
        "$defs": {
            "node": {
                "type": "object",
                "additionalProperties": {"$ref": "#/$defs/node"},
                "propertyNames": {"maxLength": 1},
            }
        },
        "$ref": "#/$defs/node",
    }
    assert backend.is_valid(schema, instance)
    instance["toolong"] = {}
    assert not backend.is_valid(schema, instance)


@pytest.mark.parametrize("length", (2, 1000))
def test_cycle_through_several_levels_stays_valid(backend, length):
    instance = {}
    innermost = instance
    for _ in range(length - 1):
        innermost["next"] = {}
        innermost = innermost["next"]
    innermost["next"] = instance
    assert backend.is_valid(RECURSIVE_OBJECT_SCHEMA, instance)


# A deep sibling switches the cycle guard to counting before the cycle is entered
@pytest.mark.parametrize("prefix", (40, 100))
def test_cycle_after_a_deep_sibling_stays_valid(backend, prefix):
    instance = {}
    node = instance
    for _ in range(prefix):
        node["next"] = {}
        node = node["next"]
    deep = node["a"] = {}
    for _ in range(100):
        deep["next"] = {}
        deep = deep["next"]
    target = node["b"] = {}
    for _ in range(10):
        target["next"] = {}
        target = target["next"]
    innermost = target
    for _ in range(10):
        innermost["next"] = {}
        innermost = innermost["next"]
    innermost["next"] = target
    assert backend.is_valid(RECURSIVE_OBJECT_SCHEMA, instance)


def chain(length):
    outermost = {}
    innermost = outermost
    for _ in range(length):
        innermost["next"] = {}
        innermost = innermost["next"]
    return outermost, innermost


# Past the depth where the cycle guard starts counting
@pytest.mark.parametrize("length", (10, 100))
def test_self_loop_at_the_end_of_a_chain_stays_valid(backend, length):
    instance, innermost = chain(length)
    innermost["next"] = innermost
    assert backend.is_valid(RECURSIVE_OBJECT_SCHEMA, instance)


# Two references are entered for every object on the way down
TWO_STEP_RECURSIVE_SCHEMA = {
    "$defs": {
        "outer": {"$ref": "#/$defs/inner"},
        "inner": {"type": "object", "additionalProperties": {"$ref": "#/$defs/outer"}},
    },
    "$ref": "#/$defs/outer",
}


@pytest.mark.parametrize("length", (10, 100))
def test_two_references_per_level(length):
    instance, innermost = chain(length)
    assert is_valid(TWO_STEP_RECURSIVE_SCHEMA, instance)
    innermost["next"] = instance
    assert is_valid(TWO_STEP_RECURSIVE_SCHEMA, instance)
    innermost["next"] = 1
    [error] = iter_errors(TWO_STEP_RECURSIVE_SCHEMA, instance)
    assert error.instance_path == ["next"] * (length + 1)


# Each object is entered by `outer`, then again by `inner` walking the rest of the chain
NESTED_RECURSIVE_SCHEMA = {
    "$defs": {
        "outer": {"allOf": [{"$ref": "#/$defs/inner"}], "additionalProperties": {"$ref": "#/$defs/outer"}},
        "inner": {"type": "object", "additionalProperties": {"$ref": "#/$defs/inner"}},
    },
    "$ref": "#/$defs/outer",
}


@pytest.mark.parametrize("length", (40, 100))
def test_two_recursive_references_at_one_instance(length):
    instance, innermost = chain(length)
    assert is_valid(NESTED_RECURSIVE_SCHEMA, instance)
    innermost["next"] = instance
    assert is_valid(NESTED_RECURSIVE_SCHEMA, instance)
    innermost["next"] = 1
    # `inner` reports the value once per `outer` above it, and once more from `outer` at the value
    paths = [error.instance_path for error in iter_errors(NESTED_RECURSIVE_SCHEMA, instance)]
    assert paths == [["next"] * (length + 1)] * (length + 2)


# Building the error materializes the instance, which walks the cycle
@pytest.mark.parametrize(
    ("schema", "build"),
    (
        ({"type": "object", "minProperties": 5}, cyclic_dict),
        ({"type": "array", "minItems": 5}, cyclic_list),
    ),
)
def test_error_at_cyclic_container(schema, build):
    with pytest.raises(ValueError, match="Recursion limit reached"):
        validate(schema, build())


@pytest.mark.parametrize("build", (cyclic_dict, cyclic_list))
@pytest.mark.parametrize("siblings", ([], [*range(16)]), ids=("pairwise", "hashed"))
def test_unique_items_with_cyclic_elements(build, siblings):
    with pytest.raises(ValueError, match="^Recursion limit reached$"):
        validate({"uniqueItems": True}, [*siblings, build(), build()])


def list_with_itself_before(member):
    instance = []
    instance.extend([instance, member])
    return instance


def dict_with_itself_before(member):
    instance = {}
    instance.update(a=instance, b=member)
    return instance


# A value that contains itself twice would take 2^255 visits; the second member here only counts them
@pytest.mark.parametrize("build", (list_with_itself_before, dict_with_itself_before))
@pytest.mark.parametrize(
    ("schema", "wrap"),
    (
        ({"type": "string"}, lambda value: value),
        ({"uniqueItems": True}, lambda value: [*range(16), value]),
    ),
    ids=("in an error", "hashed"),
)
@pytest.mark.parametrize(
    "check",
    (
        validate,
        lambda schema, instance: list(iter_errors(schema, instance)),
        lambda schema, instance: evaluate(schema, instance).list(),
    ),
    ids=("validate", "iter_errors", "evaluate"),
)
def test_no_member_is_read_past_the_recursion_limit(build, schema, wrap, check):
    reads = []

    class Member(E.Enum):
        A = 1

        @property
        def value(self):
            reads.append(self)
            return 1

    with pytest.raises(ValueError, match="^Recursion limit reached$"):
        check(schema, wrap(build(Member.A)))
    assert reads == []


@pytest.mark.parametrize(
    "instance",
    (
        [0, 1, 2, -0.0],
        # Beyond the pairwise threshold, so duplicates are found by hashing
        [*range(16), -0.0],
        [{"a": 0}, {"a": 1}, {"a": -0.0}],
        [{"a": i} for i in range(16)] + [{"a": -0.0}],
    ),
)
def test_unique_items_zero_and_negative_zero(instance):
    assert not is_valid({"uniqueItems": True}, instance)


class Payload(E.Enum):
    OBJECT = {"a": 1}
    ARRAY = [1, "x"]
    BOOLEAN = True
    NULL = None
    STRING = "abc"
    NUMBER = 5


class StrEnumKey(str, E.Enum):
    A = "a"


@pytest.mark.parametrize("siblings", ([], [*range(100, 116)]), ids=("pairwise", "hashed"))
@pytest.mark.parametrize(
    ("items", "unique"),
    (
        ([Payload.NUMBER, 5], False),
        ([5, Payload.NUMBER], False),
        ([Payload.NUMBER, 6], True),
        ([None, Payload.NULL], False),
        ([None, False, 0, "", [], {}], True),
        ([True, 1], True),
        ([True, False, True], False),
        (["a", "b", "a"], False),
        ([{StrEnumKey.A: 1}, {"a": 1}], False),
        ([{StrEnumKey.A: 1}, {"a": 2}], True),
        ([int("1" * 400), int("1" * 400)], False),
        ([int("1" * 400), int("1" * 399 + "2")], True),
        ([float("nan"), 1.0], True),
    ),
)
def test_unique_items_across_python_types(siblings, items, unique):
    assert is_valid({"uniqueItems": True}, [*siblings, *items]) is unique


@pytest.mark.parametrize(
    ("schema", "instance", "messages"),
    (
        ({"required": ["b"]}, Payload.OBJECT, ['"b" is a required property']),
        ({"properties": {"a": {"type": "string"}}}, Payload.OBJECT, ['1 is not of type "string"']),
        ({"items": {"type": "integer"}}, Payload.ARRAY, ['"x" is not of type "integer"']),
        ({"minItems": 3}, Payload.ARRAY, ['[1,"x"] has less than 3 items']),
        ({"const": True}, Payload.BOOLEAN, []),
        ({"const": False}, Payload.BOOLEAN, ["false was expected"]),
        ({"minLength": 3}, Payload.STRING, []),
        ({"maxLength": 2}, Payload.STRING, ['"abc" is longer than 2 characters']),
        ({"minimum": 6}, Payload.NUMBER, ["5 is less than the minimum of 6"]),
    ),
)
def test_enum_member_is_validated_as_its_value(schema, instance, messages):
    assert [error.message for error in iter_errors(schema, instance)] == messages


class Opaque:
    pass


@pytest.mark.parametrize(
    ("schema", "instance"),
    (
        ({"uniqueItems": True}, [Opaque(), Opaque()]),
        ({"uniqueItems": True}, [None, Opaque()]),
        ({"properties": {"a": {"const": 1}}}, {"a": Opaque()}),
        ({"properties": {"a": {"enum": [1, 2]}}}, {"a": Opaque()}),
        ({"items": {"const": 1}}, [Opaque()]),
    ),
)
def test_unsupported_type_raises(backend, schema, instance):
    with pytest.raises(ValueError, match="Unsupported type: 'Opaque'"):
        backend.is_valid(schema, instance)


@pytest.mark.parametrize(
    "schema",
    ({"required": ["x"]}, {"items": {"type": "string"}}, {"const": True}, {"pattern": "a"}, {"minimum": 1}),
)
def test_unsupported_nested_value_raises_when_read(schema):
    with pytest.raises(ValueError, match="^Unsupported type: 'Opaque'$"):
        is_valid({"properties": {"a": schema}}, {"a": Opaque()})


@pytest.mark.parametrize(
    ("items", "message"),
    (
        ([*range(16), Opaque()], "Unsupported type: 'Opaque'"),
        ([{1: 2}, {1: 3}], "Dict key must be str or str enum. Got 'int'"),
    ),
)
def test_unique_items_unreadable_element_raises(items, message):
    with pytest.raises(ValueError, match=f"^{message}$"):
        is_valid({"uniqueItems": True}, items)


@pytest.mark.parametrize("schema", ({"type": "null"}, {"const": None}))
def test_enum_member_wrapping_none_is_null(backend, schema):
    class Nothing(E.Enum):
        NOTHING = None

    assert backend.is_valid(schema, Nothing.NOTHING)


@pytest.mark.parametrize("method", ("is_valid", "validate", "iter_errors"))
@pytest.mark.parametrize(
    "schema", ({"type": "null"}, {"const": None}, {"type": "number"}, {"minLength": 1}, {"maxLength": 1})
)
def test_unsupported_type_in_a_property_raises(backend, schema, method):
    with pytest.raises(ValueError, match="^Unsupported type: 'Opaque'$"):
        getattr(backend, method)({"properties": {"a": schema}}, {"a": Opaque()})


INTEGER_PAST_THE_DIGIT_LIMIT = 10**5000


@requires_digit_limit
@pytest.mark.parametrize("schema", ({"type": "integer"}, {"type": "number"}))
def test_integer_past_the_digit_limit_is_a_number(backend, schema):
    assert backend.is_valid(schema, INTEGER_PAST_THE_DIGIT_LIMIT)


@requires_digit_limit
@pytest.mark.parametrize("method", ("is_valid", "validate", "iter_errors"))
@pytest.mark.parametrize(
    "schema",
    (
        {"const": 0},
        {"enum": [0, 1]},
        {"minimum": 1},
        {"maximum": 1},
        {"exclusiveMinimum": 1},
        {"exclusiveMaximum": 1},
        {"multipleOf": 2},
        {"multipleOf": 0.5},
    ),
)
def test_integer_past_the_digit_limit_raises_when_read(backend, schema, method):
    with pytest.raises(ValueError) as exc:
        getattr(backend, method)(schema, INTEGER_PAST_THE_DIGIT_LIMIT)
    assert (type(exc.value), str(exc.value)) == (ValueError, digit_limit_error(str, INTEGER_PAST_THE_DIGIT_LIMIT))


@requires_digit_limit
@pytest.mark.parametrize(
    ("schema", "instance"),
    (
        ({"type": "string"}, INTEGER_PAST_THE_DIGIT_LIMIT),
        ({"uniqueItems": True}, [INTEGER_PAST_THE_DIGIT_LIMIT, INTEGER_PAST_THE_DIGIT_LIMIT + 1]),
        ({"uniqueItems": True}, [*range(16), INTEGER_PAST_THE_DIGIT_LIMIT]),
    ),
    ids=("in an error", "compared", "hashed"),
)
def test_integer_past_the_digit_limit_raises_when_reported_or_compared(schema, instance):
    with pytest.raises(ValueError) as exc:
        validate(schema, instance)
    assert (type(exc.value), str(exc.value)) == (ValueError, digit_limit_error(str, INTEGER_PAST_THE_DIGIT_LIMIT))


def test_self_referential_enum_value_raises(backend):
    class Weird(E.Enum):
        A = 1

        @property
        def value(self):
            return self

    with pytest.raises(ValueError):
        backend.is_valid({"type": "integer"}, Weird.A)


def test_list_resized_during_validation_raises(backend):
    items = []

    class Shrinking(E.Enum):
        A = 1

        @property
        def value(self):
            items.clear()
            return 1

    items.extend([Shrinking.A, 1, 2])
    with pytest.raises(ValueError, match="Sequence changed size during validation"):
        backend.is_valid({"items": {"type": "integer"}}, items)


# Objects allocated into the memory a callback frees, kept alive so a read through a dangling
# reference sees them (or crashes) instead of the stale contents.
CHURN = []


def empty_and_churn(outer):
    outer.clear()
    CHURN.append([({f"k{j}": object() for j in range(8)}, [object()] * 64) for _ in range(2000)])


def emptying_member(outer):
    class Emptying(E.Enum):
        A = "a"

        @property
        def value(self):
            empty_and_churn(outer)
            return "a"

    return Emptying.A


# `first` is read before anything else in the first inner container, which only `outer` owns.
def nested_instance(shape, first):
    if shape == "list":
        return [[first] + [f"v{i}" * 50 for i in range(200)]] + [[f"w{i}"] * 10 for i in range(10)]
    return [{"a": first, **{f"k{i}": f"v{i}" * 50 for i in range(200)}}] + [{"w": f"w{i}"} for i in range(10)]


def nested_schema(shape, leaf):
    if shape == "list":
        return {"items": {"items": leaf}}
    return {"items": {"required": ["a"], "additionalProperties": leaf}}


def run(call, method):
    result = call()
    return list(result) if method == "iter_errors" else result


@pytest.mark.parametrize("method", ["is_valid", "validate", "iter_errors"])
@pytest.mark.parametrize("shape", ["list", "dict"])
def test_enum_value_emptying_the_instance_raises(backend, shape, method):
    outer = []
    outer.extend(nested_instance(shape, emptying_member(outer)))
    schema = nested_schema(shape, {"type": "string"})
    with pytest.raises(ValueError, match="Sequence changed size during validation"):
        run(partial(getattr(backend, method), schema, outer), method)


# Switching greenlets crashes free-threaded Python
requires_greenlet = pytest.mark.skipif(
    greenlet is None or bool(sysconfig.get_config_var("Py_GIL_DISABLED")),
    reason="greenlet is not installed or does not work on this Python",
)


def pause():
    greenlet.getcurrent().parent.switch()


def start(call):
    paused = greenlet.greenlet(call)
    paused.switch()
    assert not paused.dead
    return paused


def finish(paused):
    while not paused.dead:
        paused.switch()


class Pausing:
    def __init__(self, parent_schema, value, schema_path):
        pass

    def validate(self, instance):
        pause()


class PausingMember(E.Enum):
    A = "a"

    @property
    def value(self):
        pause()
        return "a"


@requires_greenlet
@pytest.mark.parametrize("order", list(permutations(range(3))), ids=str)
@pytest.mark.parametrize("method", ["is_valid", "validate", "iter_errors", "evaluate"])
@pytest.mark.parametrize(
    ("leaf", "value"),
    [({"pausing": True}, "a"), ({"format": "pausing"}, "a"), ({"type": "string"}, PausingMember.A)],
    ids=["keyword", "format", "enum"],
)
def test_interleaved_calls_raise_their_own_errors(leaf, value, method, order):
    # `x` is read before the call pauses at `y`
    validator = validator_for(
        {"allOf": [{"properties": {"x": {"maxLength": 3}}}, {"properties": {"y": leaf}}]},
        keywords={"pausing": Pausing},
        formats={"pausing": lambda _: pause() is None},
        validate_formats=True,
    )
    outcomes = {}

    def call(index, x):
        try:
            getattr(validator, method)({"x": x, "y": value})
        except ValueError as exc:
            outcomes[index] = str(exc)
        else:
            outcomes[index] = "accepted"

    paused = [start(partial(call, index, x)) for index, x in enumerate((Opaque(), "abc", {1}))]
    for index in order:
        finish(paused[index])
    assert outcomes == {0: "Unsupported type: 'Opaque'", 1: "accepted", 2: "Unsupported type: 'set'"}


@pytest.mark.parametrize("method", ["is_valid", "validate", "iter_errors"])
@pytest.mark.parametrize("shape", ["list", "dict"])
@pytest.mark.parametrize("callback", ["format", "keyword"])
@pytest.mark.parametrize("interleaved", [False, pytest.param(True, marks=requires_greenlet)])
def test_callback_emptying_the_instance_raises(interleaved, callback, shape, method):
    outer = nested_instance(shape, "a")
    expected = list(outer[0]) if shape == "list" else list(outer[0].values())
    seen = []

    def check(instance):
        seen.append(instance)
        if len(seen) == 1:
            if interleaved:
                outer.clear()
                finish(paused)
            empty_and_churn(outer)
        return True

    class Emptying:
        def __init__(self, parent_schema, value, schema_path):
            pass

        def validate(self, instance):
            check(instance)

    if interleaved:
        paused = start(partial(validator_for({"pausing": True}, keywords={"pausing": Pausing}).is_valid, 1))
    if callback == "format":
        validator = validator_for(
            nested_schema(shape, {"format": "emptying"}), formats={"emptying": check}, validate_formats=True
        )
    else:
        validator = validator_for(nested_schema(shape, {"emptying": True}), keywords={"emptying": Emptying})
    with pytest.raises(ValueError, match="Sequence changed size during validation"):
        run(partial(getattr(validator, method), outer), method)
    # The inner container outlives its parent's emptying and is walked in full
    assert seen == expected


RESIZING = {"type": "string", "format": "resizing"}


@pytest.mark.parametrize("method", ["is_valid", "validate", "iter_errors", "evaluate"])
@pytest.mark.parametrize(
    ("schema", "instance", "resize", "container"),
    [
        ({"additionalProperties": RESIZING}, {"a": "x", "z": "x"}, dict.clear, "Dictionary"),
        ({"additionalProperties": RESIZING}, {"a": "x", "z": "x"}, lambda instance: instance.update(b=1), "Dictionary"),
        ({"items": RESIZING}, ["x"], lambda instance: instance.append(1), "Sequence"),
    ],
    ids=["smaller dict", "larger dict", "larger list"],
)
def test_callback_resizing_the_instance_raises(schema, instance, resize, container, method):
    instance = instance.copy()
    validator = validator_for(schema, formats={"resizing": lambda _: resize(instance) is None}, validate_formats=True)
    with pytest.raises(ValueError, match=f"^{container} changed size during validation$"):
        run(partial(getattr(validator, method), instance), method)


@pytest.mark.parametrize("shape", ["list", "dict"])
def test_enum_value_emptying_the_schema(shape):
    outer = []
    outer.extend(nested_instance(shape, emptying_member(outer)))
    # The first inner container is read in full; the outer list stops where it was emptied
    assert validator_for({"const": outer}).is_valid(nested_instance(shape, "a")[:1])


@pytest.mark.parametrize(
    ("members", "resize"),
    [({}, lambda schema: schema.update(title="x")), ({"title": "x"}, lambda schema: schema.pop("title", None))],
    ids=["larger", "smaller"],
)
def test_enum_value_resizing_the_schema(members, resize):
    # Every member that is still in the schema is read
    schema = {}

    class Resizing(E.Enum):
        A = "integer"

        @property
        def value(self):
            resize(schema)
            return "integer"

    schema.update(type=Resizing.A, **members, minimum=0)
    assert not validator_for(schema).is_valid(-1)


def interrupt(*_):
    raise KeyboardInterrupt


class InterruptedKeyword:
    def __init__(self, parent_schema, value, schema_path):
        pass

    validate = iter_errors = interrupt


class InterruptedLookup(InterruptedKeyword):
    iter_errors = property(interrupt)


class InterruptedEnum(E.Enum):
    A = 1
    value = property(interrupt)


class InterruptedStrEnum(str, E.Enum):
    A = "a"
    value = property(interrupt)


class InterruptedKey:
    # Hashes like `name`, so a lookup for `name` compares against it.
    def __init__(self, name):
        self.name = name

    def __hash__(self):
        return hash(self.name)

    __eq__ = interrupt


REMOTE = "https://example.com/schema.json"


@pytest.mark.parametrize(
    "call",
    [
        lambda: validator_for({"k": 1}, keywords={"k": interrupt}),
        lambda: is_valid({"k": 1}, 1, keywords={"k": InterruptedKeyword}),
        lambda: validate({"k": 1}, 1, keywords={"k": InterruptedKeyword}),
        lambda: iter_errors({"k": 1}, 1, keywords={"k": InterruptedKeyword}),
        lambda: evaluate({"k": 1}, 1, keywords={"k": InterruptedLookup}),
        lambda: JsonTextValidator({"k": 1}, keywords={"k": InterruptedKeyword}).is_valid("1"),
        # The first branch records an error of its own
        lambda: is_valid(
            {"allOf": [{"uniqueItems": True}, {"k": 1}]}, [Opaque(), 1], keywords={"k": InterruptedKeyword}
        ),
        lambda: validator_for({"$ref": REMOTE}, retriever=interrupt),
        lambda: validator_for({"$schema": REMOTE}, retriever=interrupt),
        lambda: validator_for({"$ref": REMOTE}, registry=Registry([], retriever=interrupt)),
        lambda: Registry([(REMOTE, {"$ref": "other.json"})], retriever=interrupt),
        lambda: bundle({"$ref": REMOTE}, retriever=interrupt),
        lambda: canonicalize({"$ref": REMOTE}, retriever=interrupt),
        lambda: validator_for({"const": InterruptedEnum.A}),
        lambda: validator_cls_for({"$schema": InterruptedEnum.A}),
        lambda: is_valid({"const": 1}, InterruptedEnum.A),
        lambda: is_valid({"propertyNames": {"const": "a"}}, {InterruptedStrEnum.A: 1}),
        lambda: is_valid({"required": ["name"]}, {InterruptedKey("name"): 1}),
        lambda: validator_cls_for({InterruptedKey("$schema"): 1}),
    ],
    ids=[
        "keyword constructor",
        "keyword in is_valid",
        "keyword in validate",
        "keyword in iter_errors",
        "keyword without a readable iter_errors",
        "keyword over JSON text",
        "keyword after a recorded error",
        "retriever",
        "retriever of the meta-schema",
        "retriever of a registry",
        "retriever while building a registry",
        "retriever in bundle",
        "retriever in canonicalize",
        "enum value in a schema",
        "enum value of $schema",
        "enum value in an instance",
        "enum key in an instance",
        "key comparison",
        "key comparison in validator_cls_for",
    ],
)
def test_interruption_in_a_callback_is_raised(call):
    with pytest.raises(KeyboardInterrupt):
        call()


def test_first_of_two_errors_is_raised():
    def failing(_):
        raise RuntimeError("format")

    schema = {"allOf": [{"properties": {"a": {"uniqueItems": True}}}, {"properties": {"b": {"format": "failing"}}}]}
    validator = validator_for(schema, formats={"failing": failing}, validate_formats=True)
    with pytest.raises(ValueError, match="^Unsupported type: 'Opaque'$"):
        validator.is_valid({"a": [Opaque(), 1], "b": ""})


def test_nested_validation_keeps_outer_error():
    calls = []

    class Nested:
        def __init__(self, schema, *args, **kwargs):
            pass

        def is_valid(self, instance):
            calls.append(is_valid({"type": "string"}, "inner"))
            return True

        def validate(self, instance):
            self.is_valid(instance)
            return iter(())

    # `allOf` runs in order: the first branch records an error while still passing, then the
    # keyword nests a validation that must not consume it
    validator = validator_for(
        {"allOf": [{"properties": {"a": {"uniqueItems": True}}}, {"nested": 1}]},
        keywords={"nested": Nested},
    )
    with pytest.raises(ValueError, match="Unsupported type: 'Opaque'"):
        validator.is_valid({"a": [Opaque(), 1]})
    assert calls == [True]


def test_nested_validation_keeps_outer_holding():
    class Renamed(E.Enum):
        A = 1

        @property
        def value(self):
            return 2

    class Nested:
        def __init__(self, schema, *args, **kwargs):
            pass

        def is_valid(self, instance):
            return is_valid({"type": "string"}, "inner")

        def validate(self, instance):
            self.is_valid(instance)
            return iter(())

    # The keyword makes the outer call hold what it reads, the nested call holds nothing, and the
    # outer call reads the overridden `value` after it
    validator = validator_for(
        {"allOf": [{"nested": 1}, {"properties": {"a": {"const": 2}}}]},
        keywords={"nested": Nested},
    )
    assert validator.is_valid({"a": Renamed.A})


def test_paths():
    with pytest.raises(ValidationError) as exc:
        validate({"prefixItems": [{"type": "string"}]}, [1])
    assert exc.value.schema_path == ["prefixItems", 0, "type"]
    assert exc.value.instance_path == [0]
    assert exc.value.message == '1 is not of type "string"'
    assert isinstance(exc.value.kind, ValidationErrorKind.Type)
    assert exc.value.instance == 1


def test_validation_error_handles_huge_scientific_numbers():
    validator = validator_for('{"const": 1e10000}')
    with pytest.raises(ValidationError) as exc:
        validator.validate(0)
    assert isinstance(exc.value.kind, ValidationErrorKind.Constant)
    assert exc.value.kind.expected_value == Decimal("1e10000")


@requires_digit_limit
@pytest.mark.parametrize(
    "schema",
    [
        f'{{"const": [{DIGITS_PAST_LIMIT}]}}',
        f'{{"anyOf": [{{"const": [{DIGITS_PAST_LIMIT}]}}, {{"type": "string"}}]}}',
    ],
    ids=["const", "anyOf"],
)
def test_validation_error_with_integer_past_the_digit_limit(schema):
    validator = validator_for(schema)
    assert validator.is_valid(1) is False
    with pytest.raises(ValueError) as exc:
        validator.validate(1)
    assert (type(exc.value), str(exc.value)) == (ValueError, digit_limit_error(int, DIGITS_PAST_LIMIT))


# A whole float past 2^53 in the schema comes back as the same float, not a `Decimal`
@pytest.mark.parametrize("value", [2.0**55, -(2.0**55), 2.0**62])
def test_validation_error_returns_whole_float_past_2_53(value):
    with pytest.raises(ValidationError) as exc:
        validator_for({"const": value}).validate(0)
    assert repr(exc.value.kind.expected_value) == repr(value)


@pytest.mark.parametrize(
    ["schema", "instance", "kind", "attrs"],
    [
        ({"maxItems": 1}, [1, 2], ValidationErrorKind.MaxItems, {"limit": 1}),
        ({"const": "test"}, "wrong", ValidationErrorKind.Constant, {"expected_value": "test"}),
        ({"contains": {"type": "string"}}, [1, 2, 3], ValidationErrorKind.Contains, {}),
        ({"contains": {"const": 1}, "minContains": 2}, [1], ValidationErrorKind.MinContains, {"limit": 2}),
        ({"contains": {"const": 1}, "maxContains": 1}, [1, 1], ValidationErrorKind.MaxContains, {"limit": 1}),
        ({"enum": [1, 2, 3]}, 4, ValidationErrorKind.Enum, {"options": [1, 2, 3]}),
        ({"exclusiveMaximum": 5}, 5, ValidationErrorKind.ExclusiveMaximum, {"limit": 5}),
        ({"exclusiveMinimum": 5}, 5, ValidationErrorKind.ExclusiveMinimum, {"limit": 5}),
        (False, "anything", ValidationErrorKind.FalseSchema, {}),
        ({"format": "email"}, "not-an-email", ValidationErrorKind.Format, {"format": "email"}),
        ({"maximum": 5}, 6, ValidationErrorKind.Maximum, {"limit": 5}),
        ({"maxLength": 5}, "too long string", ValidationErrorKind.MaxLength, {"limit": 5}),
        ({"maxProperties": 1}, {"a": 1, "b": 2}, ValidationErrorKind.MaxProperties, {"limit": 1}),
        ({"minItems": 2}, [1], ValidationErrorKind.MinItems, {"limit": 2}),
        ({"minimum": 5}, 4, ValidationErrorKind.Minimum, {"limit": 5}),
        ({"minLength": 5}, "foo", ValidationErrorKind.MinLength, {"limit": 5}),
        ({"minProperties": 2}, {"a": 1}, ValidationErrorKind.MinProperties, {"limit": 2}),
        ({"multipleOf": 2}, 3, ValidationErrorKind.MultipleOf, {"multiple_of": 2.0}),
        ({"not": {"type": "string"}}, "string", ValidationErrorKind.Not, {"schema": {"type": "string"}}),
        ({"oneOf": [{"type": "string"}, {"type": "string"}]}, "1", ValidationErrorKind.OneOfMultipleValid, {}),
        ({"pattern": "^test$"}, "wrong", ValidationErrorKind.Pattern, {"pattern": "^test$"}),
        ({"required": ["missing"]}, {}, ValidationErrorKind.Required, {"property": "missing"}),
        ({"type": "string"}, 1, ValidationErrorKind.Type, {"types": ["string"]}),
        ({"uniqueItems": True}, [1, 1], ValidationErrorKind.UniqueItems, {}),
    ],
)
def test_validation_error_kinds(schema, instance, kind, attrs):
    with pytest.raises(ValidationError) as exc:
        validate(schema, instance, validate_formats=True)

    assert isinstance(exc.value.kind, kind)

    for attr, expected_value in attrs.items():
        assert hasattr(exc.value.kind, attr)
        assert getattr(exc.value.kind, attr) == expected_value


@pytest.mark.parametrize(
    ["schema", "instance", "kind", "context"],
    [
        (
            {"anyOf": [{"type": "string"}, {"type": "number"}]},
            True,
            ValidationErrorKind.AnyOf,
            [
                [
                    ValidationError(
                        'true is not of type "string"',
                        "",
                        ["anyOf", 0, "type"],
                        [],
                        ["anyOf", 0, "type"],
                        ValidationErrorKind.Type(["string"]),
                        True,
                    )
                ],
                [
                    ValidationError(
                        'true is not of type "number"',
                        "",
                        ["anyOf", 1, "type"],
                        [],
                        ["anyOf", 1, "type"],
                        ValidationErrorKind.Type(["number"]),
                        True,
                    )
                ],
            ],
        ),
        (
            {"oneOf": [{"type": "number"}, {"type": "number"}]},
            "1",
            ValidationErrorKind.OneOfNotValid,
            [
                [
                    ValidationError(
                        '"1" is not of type "number"',
                        "",
                        ["oneOf", 0, "type"],
                        [],
                        ["oneOf", 0, "type"],
                        ValidationErrorKind.Type(["number"]),
                        "1",
                    )
                ],
                [
                    ValidationError(
                        '"1" is not of type "number"',
                        "",
                        ["oneOf", 1, "type"],
                        [],
                        ["oneOf", 1, "type"],
                        ValidationErrorKind.Type(["number"]),
                        "1",
                    )
                ],
            ],
        ),
    ],
)
def test_validation_error_kinds_with_context(schema, instance, kind, context):
    with pytest.raises(ValidationError) as exc:
        validate(schema, instance, validate_formats=True)

    assert isinstance(exc.value.kind, kind)

    for schema_id, errors in enumerate(context):
        for index, expected_error in enumerate(errors):
            actual_error = exc.value.kind.context[schema_id][index]
            assert actual_error.message == expected_error.message
            assert actual_error.schema_path == expected_error.schema_path
            assert actual_error.instance_path == expected_error.instance_path
            assert isinstance(actual_error.kind, type(expected_error.kind))
            assert actual_error.instance == expected_error.instance


def test_one_of_multiple_valid_with_context():
    schema = {
        "oneOf": [
            {"type": "string"},
            {"minLength": 1},
            {"maxLength": 3},
        ]
    }
    instance = "hello"

    with pytest.raises(ValidationError) as exc:
        validate(schema, instance)

    assert isinstance(exc.value.kind, ValidationErrorKind.OneOfMultipleValid)
    assert len(exc.value.kind.context) == 3
    assert len(exc.value.kind.context[0]) == 0  # First schema (type: string) passed
    assert len(exc.value.kind.context[1]) == 0  # Second schema (minLength: 1) passed
    assert len(exc.value.kind.context[2]) == 1  # Third schema (maxLength: 3) failed


@pytest.mark.parametrize(
    "schema,instance,expected_name,draft",
    [
        # additionalItems is not a Draft 2020-12 keyword
        ({"additionalItems": False, "items": [{}]}, [1, 2], "additionalItems", Draft7Validator),
        (
            {"type": "object", "properties": {"x": {}}, "additionalProperties": False},
            {"a": 1},
            "additionalProperties",
            None,
        ),
        ({"anyOf": [{"type": "string"}, {"type": "number"}]}, True, "anyOf", None),
        ({"const": "test"}, "wrong", "const", None),
        ({"contains": {"type": "string"}}, [1, 2, 3], "contains", None),
        ({"contains": {"const": 1}, "minContains": 2}, [1], "minContains", None),
        ({"contains": {"const": 1}, "maxContains": 1}, [1, 1], "maxContains", None),
        ({"enum": [1, 2, 3]}, 4, "enum", None),
        ({"exclusiveMaximum": 5}, 5, "exclusiveMaximum", None),
        ({"exclusiveMinimum": 5}, 5, "exclusiveMinimum", None),
        (False, "anything", "falseSchema", None),
        ({"format": "email"}, "not-an-email", "format", None),
        ({"maxItems": 1}, [1, 2], "maxItems", None),
        ({"maximum": 5}, 6, "maximum", None),
        ({"maxLength": 5}, "too long", "maxLength", None),
        ({"maxProperties": 1}, {"a": 1, "b": 2}, "maxProperties", None),
        ({"minItems": 2}, [1], "minItems", None),
        ({"minimum": 5}, 4, "minimum", None),
        ({"minLength": 5}, "foo", "minLength", None),
        ({"minProperties": 2}, {"a": 1}, "minProperties", None),
        ({"multipleOf": 2}, 3, "multipleOf", None),
        ({"not": {"type": "string"}}, "string", "not", None),
        ({"oneOf": [{"type": "string"}, {"type": "string"}]}, "1", "oneOf", None),
        ({"oneOf": [{"type": "number"}, {"type": "number"}]}, "x", "oneOf", None),
        ({"pattern": "^test$"}, "wrong", "pattern", None),
        ({"propertyNames": {"minLength": 3}}, {"ab": 1}, "propertyNames", None),
        ({"required": ["missing"]}, {}, "required", None),
        ({"type": "string"}, 1, "type", None),
        ({"unevaluatedItems": False, "prefixItems": [{}]}, [1, 2], "unevaluatedItems", None),
        ({"unevaluatedProperties": False}, {"a": 1}, "unevaluatedProperties", None),
        ({"uniqueItems": True}, [1, 1], "uniqueItems", None),
    ],
)
def test_kind_name(schema, instance, expected_name, draft):
    if draft is not None:
        validator = draft(schema, validate_formats=True)
        errors = list(validator.iter_errors(instance))
    else:
        errors = list(iter_errors(schema, instance, validate_formats=True))
    assert len(errors) > 0
    assert errors[0].kind.name == expected_name


@pytest.mark.parametrize(
    "schema,instance,expected_value",
    [
        ({"minimum": 5}, 3, 5),
        ({"maximum": 10}, 15, 10),
        ({"minLength": 5}, "ab", 5),
        ({"maxLength": 2}, "abc", 2),
        ({"pattern": "^a$"}, "b", "^a$"),
        ({"type": "string"}, 42, ["string"]),
        ({"const": "expected"}, "actual", "expected"),
        ({"enum": [1, 2, 3]}, 4, [1, 2, 3]),
        ({"required": ["foo"]}, {}, "foo"),
        ({"multipleOf": 3}, 5, 3.0),
        ({"format": "email"}, "bad", "email"),
        ({"properties": {"x": {}}, "additionalProperties": False}, {"a": 1}, ["a"]),
        ({"unevaluatedProperties": False}, {"a": 1}, ["a"]),
        ({"unevaluatedItems": False}, [1], ["1"]),
        ({"exclusiveMaximum": 3}, 3, 3),
        ({"exclusiveMinimum": 3}, 3, 3),
        ({"maxItems": 1}, [1, 2], 1),
        ({"minItems": 1}, [], 1),
        ({"maxProperties": 0}, {"a": 1}, 0),
        ({"minProperties": 1}, {}, 1),
        ({"not": {"type": "integer"}}, 5, {"type": "integer"}),
    ],
)
def test_kind_value(schema, instance, expected_value):
    errors = list(iter_errors(schema, instance, validate_formats=True))
    assert errors[0].kind.value == expected_value


# Keywords Draft 7 asserts and later drafts read differently or only annotate.
@pytest.mark.parametrize(
    "schema,instance,expected_name,expected_value,expected_dict",
    [
        ({"items": [{}], "additionalItems": False}, [1, 2], "additionalItems", 1, {"limit": 1}),
        ({"contentEncoding": "base64"}, "!!", "contentEncoding", "base64", {"content_encoding": "base64"}),
        (
            {"contentMediaType": "application/json"},
            "{",
            "contentMediaType",
            "application/json",
            {"content_media_type": "application/json"},
        ),
        (
            {"contentEncoding": "base64", "contentMediaType": "application/json"},
            "/w==",
            "contentEncoding",
            "invalid utf-8 sequence of 1 bytes from index 0",
            {"error": "invalid utf-8 sequence of 1 bytes from index 0"},
        ),
    ],
)
def test_kind_payload_draft7(schema, instance, expected_name, expected_value, expected_dict):
    [error] = Draft7Validator(schema).iter_errors(instance)
    assert error.kind.name == expected_name
    assert error.kind.value == expected_value
    assert error.kind.as_dict() == expected_dict


@pytest.mark.parametrize(
    "schema,instance,expected_messages",
    [
        (
            {"anyOf": [{"type": "string"}, {"minimum": 5}]},
            1,
            [['1 is not of type "string"'], ["1 is less than the minimum of 5"]],
        ),
        (
            {"oneOf": [{"type": "string"}, {"minimum": 5}]},
            1,
            [['1 is not of type "string"'], ["1 is less than the minimum of 5"]],
        ),
        ({"oneOf": [{"type": "integer"}, {"minimum": 0}]}, 1, [[], []]),
    ],
)
def test_kind_context_lists_each_branch(schema, instance, expected_messages):
    [error] = iter_errors(schema, instance)
    for context in (error.kind.value, error.kind.as_dict()["context"]):
        assert [[inner.message for inner in branch] for branch in context] == expected_messages


def test_kind_property_names_carries_the_name_error():
    [error] = iter_errors({"propertyNames": {"maxLength": 1}}, {"ab": 1})
    assert error.kind.value.message == '"ab" is longer than 1 character'
    assert error.kind.as_dict()["error"].message == '"ab" is longer than 1 character'


@pytest.mark.parametrize(
    "schema,instance",
    [
        ({"contains": {"type": "string"}}, [1, 2, 3]),
        (False, "anything"),
        ({"uniqueItems": True}, [1, 1]),
    ],
)
def test_kind_value_none(schema, instance):
    errors = list(iter_errors(schema, instance))
    assert errors[0].kind.value is None


@pytest.mark.parametrize(
    "schema,instance,expected_dict",
    [
        ({"minimum": 5}, 3, {"limit": 5}),
        ({"type": "string"}, 42, {"types": ["string"]}),
        ({"required": ["foo"]}, {}, {"property": "foo"}),
        ({"pattern": "^a$"}, "b", {"pattern": "^a$"}),
        ({"contains": {"type": "string"}}, [1], {}),
        (False, 1, {}),
        ({"uniqueItems": True}, [1, 1], {}),
        ({"properties": {"x": {}}, "additionalProperties": False}, {"a": 1}, {"unexpected": ["a"]}),
        ({"const": 1}, 2, {"expected_value": 1}),
        ({"enum": [1, 2]}, 3, {"options": [1, 2]}),
        ({"format": "email"}, "bad", {"format": "email"}),
        ({"maxItems": 1}, [1, 2], {"limit": 1}),
        ({"multipleOf": 3}, 5, {"multiple_of": 3}),
        ({"not": {"type": "integer"}}, 5, {"schema": {"type": "integer"}}),
    ],
)
def test_kind_as_dict(schema, instance, expected_dict):
    errors = list(iter_errors(schema, instance, validate_formats=True))
    assert errors[0].kind.as_dict() == expected_dict


def test_kind_pattern_matching():
    errors = list(iter_errors({"minimum": 5}, 3))
    kind = errors[0].kind

    assert hasattr(type(kind), "__match_args__")

    match kind:
        case ValidationErrorKind.Minimum(limit=lim):
            assert lim == 5
        case _:
            pytest.fail("Pattern matching failed")


def test_custom_keyword_kind_name():
    class DivisibleBy:
        def __init__(self, parent_schema, value, schema_path):
            self.divisor = value

        def validate(self, instance):
            if isinstance(instance, int) and instance % self.divisor != 0:
                raise ValueError(f"not divisible by {self.divisor}")

    errors = list(iter_errors({"divisibleBy": 3}, 5, keywords={"divisibleBy": DivisibleBy}))
    assert len(errors) == 1
    assert errors[0].kind.name == "divisibleBy"
    assert errors[0].kind.value == "not divisible by 3"
    assert errors[0].kind.as_dict() == {"keyword": "divisibleBy", "message": "not divisible by 3"}


@given(minimum=st.integers().map(abs))
def test_minimum(minimum):
    with suppress(SystemError, ValueError):
        assert is_valid({"minimum": minimum}, minimum)
        assert is_valid({"minimum": minimum}, minimum - 1) is False


@given(maximum=st.integers().map(abs))
def test_maximum(maximum):
    with suppress(SystemError, ValueError):
        assert is_valid({"maximum": maximum}, maximum)
        assert is_valid({"maximum": maximum}, maximum + 1) is False


@pytest.mark.parametrize("method", ("is_valid", "validate"))
def test_invalid_value(method):
    schema = validator_for({"minimum": 42})
    with pytest.raises(ValueError, match="Unsupported type: 'object'"):
        getattr(schema, method)(object())


def test_invalid_schema_keyword():
    # An unknown meta-schema URI
    schema = {"$schema": "https://json-schema.org/draft-99/schema"}
    with pytest.raises(ValidationError, match="Unknown meta-schema: 'https://json-schema.org/draft-99/schema'") as exc:
        validator_for(schema)
    assert exc.value.kind.name == "$ref"
    assert isinstance(exc.value.kind.value, ReferencingError)


def test_error_message():
    schema = {"properties": {"foo": {"type": "integer"}}}
    instance = {"foo": None}
    try:
        validate(schema, instance)
        pytest.fail("Validation error should happen")
    except ValidationError as exc:
        assert (
            str(exc)
            == """null is not of type "integer"

Failed validating "type" in schema["properties"]["foo"]

On instance["foo"]:
    null"""
        )
        assert isinstance(exc.kind, ValidationErrorKind.Type)
        assert exc.instance is None


def test_error_instance():
    instance = {"a": [42]}
    try:
        validate({"type": "array"}, instance)
        pytest.fail("Validation error should happen")
    except ValidationError as exc:
        assert isinstance(exc.kind, ValidationErrorKind.Type)
        assert exc.instance == instance
    try:
        validate({"properties": {"a": {"type": "object"}}}, instance)
        pytest.fail("Validation error should happen")
    except ValidationError as exc:
        assert isinstance(exc.kind, ValidationErrorKind.Type)
        assert exc.instance == instance["a"]


@pytest.mark.parametrize(
    ("schema", "instance", "path"),
    [
        ({"type": "array"}, {"a": [42]}, []),
        ({"properties": {"a": {"type": "object"}}}, {"a": [42, "x", None, 1.5, True]}, ["a"]),
        ({"items": {"type": "string"}}, [{"b": {"c": 2**70}}], [0]),
        ({"items": {"type": "string"}}, ({"b": 1},), [0]),
        ({"properties": {"200": {"type": "string"}}}, {"200": [1]}, ["200"]),
        ({"properties": {"a/b~": {"type": "string"}}}, {"a/b~": [1]}, ["a/b~"]),
    ],
)
def test_error_instance_is_the_validated_object(schema, instance, path):
    expected = instance
    for segment in path:
        expected = expected[segment]
    with pytest.raises(ValidationError) as exc:
        validate(schema, instance)
    assert exc.value.instance is expected
    assert exc.value.instance_path == path
    error = next(iter_errors(schema, instance))
    assert error.instance is expected
    assert error.instance_path == path


def test_any_of_context_instance_is_the_validated_object():
    instance = {"a": {"b": 1}}
    with pytest.raises(ValidationError) as exc:
        validate({"properties": {"a": {"anyOf": [{"type": "string"}, {"required": ["c"]}]}}}, instance)
    assert exc.value.instance is instance["a"]
    assert [error.instance is instance["a"] for branch in exc.value.kind.context for error in branch] == [True, True]


class Color(E.Enum):
    RED = "red"


# Values Python and JSON represent differently keep the JSON form.
@pytest.mark.parametrize(
    ("value", "expected"),
    [
        ((1, 2), [1, 2]),
        ([Color.RED], ["red"]),
        ([Decimal("1.5")], [1.5]),
        ({"k": (1,)}, {"k": [1]}),
        ([OrderedDict(k=1)], [{"k": 1}]),
    ],
)
def test_error_instance_keeps_the_json_form(value, expected):
    with pytest.raises(ValidationError) as exc:
        validate({"properties": {"a": {"type": "string"}}}, {"a": value})
    assert exc.value.instance == expected
    assert type(exc.value.instance) is type(expected)
    assert [type(item) for item in exc.value.instance] == [type(item) for item in expected]


def test_property_names_reads_the_enum_value():
    with pytest.raises(ValidationError) as exc:
        validate({"propertyNames": {"maxLength": 2}}, {RenamedStrEnum.A: 1})
    assert exc.value.message == '"renamed" is longer than 2 characters'


def test_property_names_error_instance():
    instance = {"ab": 1}
    with pytest.raises(ValidationError) as exc:
        validate({"propertyNames": {"maxLength": 1}}, instance)
    assert exc.value.instance is instance
    assert exc.value.kind.error.instance == "ab"


SCHEMA = {"properties": {"foo": {"type": "integer"}, "bar": {"type": "string"}}}


@pytest.mark.parametrize(
    "func",
    (
        validator_for(SCHEMA).iter_errors,
        partial(iter_errors, SCHEMA),
    ),
)
def test_iter_err_message(func):
    errors = func({"foo": None, "bar": None})

    # Errors follow instance order
    first = next(errors)
    assert first.message == 'null is not of type "integer"'
    assert first.args == (first.verbose_message,)

    second = next(errors)
    assert second.message == 'null is not of type "string"'

    with suppress(StopIteration):
        next(errors)
        pytest.fail("Validation error should happen")


@pytest.mark.parametrize(
    "func",
    (
        validator_for({"properties": {"foo": {"type": "integer"}}}).iter_errors,
        partial(iter_errors, {"properties": {"foo": {"type": "integer"}}}),
    ),
)
def test_iter_err_empty(func):
    instance = {"foo": 1}
    errs = func(instance)
    with suppress(StopIteration):
        next(errs)
        pytest.fail("Validation error should happen")


REPEATED_ERRORS_SCHEMA = {"$defs": {"item": {"type": "integer"}}, "items": {"$ref": "#/$defs/item"}}


@pytest.mark.parametrize(
    ("func", "instance"),
    (
        (validator_for(REPEATED_ERRORS_SCHEMA).iter_errors, ["a", "b", "c"]),
        (JsonTextValidator(REPEATED_ERRORS_SCHEMA).iter_errors, '["a", "b", "c"]'),
    ),
    ids=("object", "text"),
)
def test_iter_err_changing_paths_of_one_error_keeps_the_others(func, instance):
    first, second, third = func(instance)
    for error in (first, second):
        error.schema_path.append("changed")
        error.evaluation_path.append("changed")
    assert first.schema_path == second.schema_path == ["$defs", "item", "type", "changed"]
    assert first.evaluation_path == second.evaluation_path == ["items", "$ref", "type", "changed"]
    assert third.schema_path == ["$defs", "item", "type"]
    assert third.evaluation_path == ["items", "$ref", "type"]


def test_numeric_names_in_schema_paths():
    schema = {
        "properties": {"200": {"prefixItems": [{"$ref": "#/$defs/1"}]}},
        "$defs": {"1": {"type": "string"}},
    }
    with pytest.raises(ValidationError) as exc:
        validate(schema, {"200": [1]})
    for error in (exc.value, *iter_errors(schema, {"200": [1]})):
        assert error.schema_path == ["$defs", "1", "type"]
        assert error.evaluation_path == ["properties", "200", "prefixItems", 0, "$ref", "type"]


# Both references enter a document at the same pointer, through an array in one and an object in the other.
@pytest.mark.parametrize("names", [["array", "object"], ["object", "array"]], ids="-".join)
def test_iter_err_paths_of_documents_with_the_same_pointer(names):
    documents = {"array": {"x": [{"type": "string"}]}, "object": {"x": {"0": {"type": "string"}}}}
    registry = Registry([(f"https://example.com/{name}", document) for name, document in documents.items()])
    schema = {"allOf": [{"$ref": f"https://example.com/{name}#/x/0"} for name in names]}
    segments = {"array": 0, "object": "0"}
    paths = [error.schema_path for error in iter_errors(schema, 1, registry=registry)]
    assert paths == [["x", segments[name], "type"] for name in names]


def test_evaluation_path_with_the_text_of_the_schema_path():
    registry = Registry([("https://example.com/object", {"allOf": {"0": {"$ref": {"type": "string"}}}})])
    schema = {"allOf": [{"$ref": "https://example.com/object#/allOf/0/$ref"}]}
    with pytest.raises(ValidationError) as exc:
        validator_for(schema, registry=registry).validate(1)
    assert exc.value.schema_path == ["allOf", "0", "$ref", "type"]
    assert exc.value.evaluation_path == ["allOf", 0, "$ref", "type"]


class StrEnum(E.Enum):
    bar = "bar"
    foo = "foo"


class IntEnum(E.Enum):
    bar = 1
    foo = 2


@pytest.mark.parametrize(
    "type_, value, expected",
    (
        ("number", IntEnum.bar, True),
        ("number", StrEnum.bar, False),
        ("string", IntEnum.bar, False),
        ("string", StrEnum.bar, True),
    ),
)
def test_enums(backend, type_, value, expected):
    schema = {"properties": {"foo": {"type": type_}}}
    instance = {"foo": value}
    assert backend.is_valid(schema, instance) is expected


class RaisingEqualityKey:
    # Hashes like "name", so a lookup for "name" compares against it.
    def __hash__(self):
        return hash("name")

    def __eq__(self, other):
        raise RuntimeError("comparison failed")


@pytest.mark.filterwarnings("error::pytest.PytestUnraisableExceptionWarning")
def test_lookup_through_raising_key_comparison_is_a_miss():
    validator = validator_for({"properties": {"inner": {"required": ["name"]}}})
    assert validator.is_valid({"inner": {RaisingEqualityKey(): 1}}) is False


def test_dict_with_non_str_keys(backend):
    schema = {"properties": {"a": {"type": "string"}}}
    instance = {uuid.uuid4(): "foo"}
    with pytest.raises(ValueError, match="Dict key must be str or str enum. Got 'UUID'"):
        backend.validate(schema, instance)


# Keys are checked where validation reads them
@pytest.mark.parametrize("instance", [{uuid.uuid4(): "foo"}, {"a": {uuid.uuid4(): "foo"}}], ids=["root", "nested"])
def test_unread_non_str_keys_are_accepted(backend, instance):
    assert backend.is_valid({"type": "object"}, instance)


class MyDict(dict):
    pass


class MyDict2(MyDict):
    pass


@pytest.mark.parametrize(
    "type_, value, expected",
    (
        (dict, 1, True),
        (dict, "bar", False),
        (OrderedDict, 1, True),
        (OrderedDict, "bar", False),
        (MyDict, 1, True),
        (MyDict, "bar", False),
        (MyDict2, 1, True),
        (MyDict2, "bar", False),
    ),
)
def test_dict_subclasses(backend, type_, value, expected):
    schema = {"type": "object", "properties": {"foo": {"type": "integer"}}}
    document = type_({"foo": value})
    assert backend.is_valid(schema, document) is expected


def test_custom_format():
    def is_currency(value):
        return len(value) == 3 and value.isascii()

    validator = validator_for(
        {"type": "string", "format": "currency"}, formats={"currency": is_currency}, validate_formats=True
    )
    assert validator.is_valid("USD")
    assert not validator.is_valid(42)
    assert not validator.is_valid("invalid")


def is_int32(number):
    return isinstance(number, int) and -(2**31) <= number < 2**31


@pytest.mark.parametrize(
    "instance, valid",
    [
        (42, True),
        (2**31, False),
        (1.5, False),
        (2**70, False),
        ("text", True),
        ([2**31], True),
    ],
)
def test_number_format(instance, valid):
    validator = validator_for({"format": "int32"}, formats={"int32": number_format(is_int32)}, validate_formats=True)
    assert validator.is_valid(instance) is valid
    assert (not list(validator.iter_errors(instance))) is valid


def test_number_format_receives_python_numbers():
    seen = []

    def record(number):
        seen.append(number)
        return True

    validator = validator_for(
        {"items": {"format": "any"}}, formats={"any": number_format(record)}, validate_formats=True
    )
    assert validator.is_valid([1, 1.5, 2**70, Decimal("1e400")])
    assert seen == [1, 1.5, 2**70, Decimal("1e400")]
    assert [type(number) for number in seen] == [int, float, int, Decimal]


def test_number_format_with_exception():
    def fail(_):
        raise ValueError("Invalid number")

    validator = validator_for({"format": "number"}, formats={"number": number_format(fail)}, validate_formats=True)
    with pytest.raises(ValueError, match="Invalid number"):
        validator.is_valid(42)
    assert validator.is_valid("text")


def test_number_format_is_callable():
    assert number_format(is_int32)(42) is True


@pytest.mark.parametrize(
    "draft, name, listed",
    [
        (Draft7, "duration", False),
        (Draft7, "uuid", False),
        (Draft202012, "duration", True),
        (Draft202012, "uuid", True),
        (Draft202012, "idn-hostname", True),
        (Draft202012, "currency", False),
    ],
)
def test_known_formats_follow_the_draft(draft, name, listed):
    assert (name in known_formats(draft)) is listed


@pytest.mark.parametrize("draft", [Draft4, Draft6, Draft7, Draft201909, Draft202012])
def test_known_formats_are_sorted_and_unique(draft):
    names = known_formats(draft, formats={"hostname": lambda _: True})
    assert names == sorted(set(names))


def test_known_formats_list_registered_formats():
    names = known_formats(Draft202012, formats={"currency": lambda _: True, "int32": number_format(is_int32)})
    assert "currency" in names
    assert "int32" in names


def test_known_formats_unknown_draft():
    with pytest.raises(ValueError, match="Unknown draft: 42"):
        known_formats(42)


def test_known_formats_require_callables():
    with pytest.raises(ValueError, match="Format checker for 'currency' must be a callable"):
        known_formats(Draft202012, formats={"currency": 42})


def test_number_format_requires_a_callable():
    with pytest.raises(TypeError, match="number_format expects a callable"):
        number_format(42)


def test_custom_format_invalid_callback():
    with pytest.raises(ValueError, match="Format checker for 'currency' must be a callable"):
        validator_for({"type": "string", "format": "currency"}, formats={"currency": 42})


def test_custom_format_with_exception():
    def is_currency(_):
        raise ValueError("Invalid currency")

    schema = {"type": "string", "format": "currency"}
    formats = {"currency": is_currency}
    validator = validator_for(schema, formats=formats, validate_formats=True)
    with pytest.raises(ValueError, match="Invalid currency"):
        validator.is_valid("USD")
    with pytest.raises(ValueError, match="Invalid currency"):
        validator.validate("USD")
    with pytest.raises(ValueError, match="Invalid currency"):
        for _ in validator.iter_errors("USD"):
            pass
    with pytest.raises(ValueError, match="Invalid currency"):
        is_valid(schema, "USD", formats=formats, validate_formats=True)
    with pytest.raises(ValueError, match="Invalid currency"):
        validate(schema, "USD", formats=formats, validate_formats=True)
    with pytest.raises(ValueError, match="Invalid currency"):
        for _ in iter_errors(schema, "USD", formats=formats, validate_formats=True):
            pass


@pytest.mark.parametrize(
    "cls,validate_formats,input,expected",
    [
        (Draft202012Validator, None, "2023-05-17", True),
        (Draft202012Validator, True, "2023-05-17", True),
        (Draft202012Validator, True, "not a date", False),
        (Draft202012Validator, False, "2023-05-17", True),
        (Draft202012Validator, False, "not a date", True),
        (Draft201909Validator, None, "2023-05-17", True),
        # Formats are not validated at all by default in these drafts
        (Draft202012Validator, None, "not a date", True),
        (Draft201909Validator, None, "not a date", True),
        (Draft7Validator, None, "2023-05-17", True),
        (Draft7Validator, None, "not a date", False),
        (Draft6Validator, None, "2023-05-17", True),
        (Draft6Validator, None, "not a date", False),
        (Draft4Validator, None, "2023-05-17", True),
        (Draft4Validator, None, "not a date", False),
    ],
)
def test_validate_formats(cls, validate_formats, input, expected):
    schema = {"type": "string", "format": "date"}
    validator = cls(schema, validate_formats=validate_formats)
    assert validator.is_valid(input) == expected


@pytest.mark.parametrize(
    "cls,ignore_unknown_formats,should_raise",
    [
        (Draft202012Validator, None, False),
        (Draft202012Validator, True, False),
        (Draft201909Validator, None, False),
        (Draft201909Validator, True, False),
        (Draft7Validator, None, False),
        (Draft7Validator, False, True),
        (Draft6Validator, None, False),
        (Draft6Validator, False, True),
        (Draft4Validator, None, False),
        (Draft4Validator, False, True),
        # Formats are not validated at all by default in these drafts
        (Draft202012Validator, False, False),
        (Draft201909Validator, False, False),
    ],
)
def test_ignore_unknown_formats(cls, ignore_unknown_formats, should_raise):
    unknown_format_schema = {"type": "string", "format": "unknown"}
    if should_raise:
        with pytest.raises(ValidationError):
            cls(unknown_format_schema, ignore_unknown_formats=ignore_unknown_formats)
    else:
        validator = cls(unknown_format_schema, ignore_unknown_formats=ignore_unknown_formats)
        assert validator.is_valid("any string")


def test_unicode_pattern():
    validator = Draft202012Validator({"pattern": "aaaaaaaèaaéaaaaéè"})
    assert not validator.is_valid("a")


enum_type_dec = pytest.mark.parametrize(
    "enum_type",
    (
        "old",
        pytest.param(
            "new",
            marks=pytest.mark.skipif(sys.version_info < (3, 11), reason="New style enums are supported from 3.11"),
        ),
    ),
)


@enum_type_dec
@pytest.mark.parametrize("valid", (True, False))
def test_enum_as_keys(backend, enum_type, valid):
    if enum_type == "old":
        bases = (str, E.Enum)
    else:
        bases = (E.StrEnum,)

    class EnumCls(*bases):
        A = "a"
        B = "b"

    schema = {
        "properties": {
            "a": {"type": "string"},
        },
        "additionalProperties": False,
    }
    if valid:
        schema["properties"]["b"] = {"type": "number"}

    assert backend.is_valid(schema, {EnumCls.A: "xyz", EnumCls.B: 42}) is valid


@enum_type_dec
def test_enum_as_keys_invalid(backend, enum_type):
    if enum_type == "old":

        class EnumCls(E.IntEnum):
            A = 42
    else:

        class EnumCls(E.Enum):
            A = "a"

    schema = {"properties": {"a": {"type": "string"}}}
    with pytest.raises(ValueError, match=f"Dict key must be str or str enum. Got '{EnumCls.__name__}'"):
        backend.is_valid(schema, {EnumCls.A: "xyz"})


class BrokenValueStrEnum(str, E.Enum):
    A = "a"

    def __getattribute__(self, name):
        if name == "value":
            raise RuntimeError("boom from value")
        return super().__getattribute__(name)


def test_enum_key_value_lookup_error(backend):
    schema = {"properties": {"a": {"type": "string"}}}
    with pytest.raises(ValueError, match="boom from value"):
        backend.is_valid(schema, {BrokenValueStrEnum.A: "xyz"})


def test_enum_value_lookup_error(backend):
    with pytest.raises(ValueError, match="boom from value"):
        backend.is_valid(True, BrokenValueStrEnum.A)


class RenamedStrEnum(str, E.Enum):
    A = "a"

    @property
    def value(self):
        return "renamed"


@pytest.mark.parametrize("key, name", [(StrEnumKey.A, "a"), (RenamedStrEnum.A, "renamed")])
def test_enum_key_in_schema(key, name):
    assert validator_for({"properties": {key: {"type": "integer"}}}).is_valid({name: "x"}) is False


class StrSubclass(str):
    pass


@pytest.mark.parametrize("key, name", [(StrEnumKey.A, "a"), (RenamedStrEnum.A, "renamed"), (StrSubclass("a"), "a")])
def test_format_name(key, name):
    validator = validator_for({"format": name}, formats={key: str.isdigit}, validate_formats=True)
    assert (validator.is_valid("1"), validator.is_valid("x")) == (True, False)


def test_format_name_must_be_a_string():
    with pytest.raises(ValueError, match="^Dict key must be str or str enum. Got 'int'$"):
        validator_for({}, formats={1: str.isdigit})


@pytest.mark.parametrize(
    "schema, message",
    [
        ({"properties": {BrokenValueStrEnum.A: {}}}, "Failed to access enum key value: RuntimeError: boom from value"),
        ({"const": BrokenValueStrEnum.A}, "Failed to access enum value: RuntimeError: boom from value"),
    ],
)
def test_enum_lookup_error_in_schema(schema, message):
    with pytest.raises(ValueError, match=message):
        validator_for(schema)


class ListSubclass(list):
    pass


@pytest.mark.parametrize(
    ("schema", "accepted", "rejected"),
    [
        ({"enum": [(1, 2)]}, [1, 2], [2, 1]),
        ({"const": ()}, [], [1]),
        (OrderedDict(properties=OrderedDict(a={"type": "string"})), {"a": "x"}, {"a": 1}),
        ({"enum": ListSubclass([[1, 2]])}, [1, 2], [2, 1]),
    ],
    ids=["tuple", "empty tuple", "dict subclass", "list subclass"],
)
def test_python_containers_in_schema(schema, accepted, rejected):
    validator = validator_for(schema)
    assert (validator.is_valid(accepted), validator.is_valid(rejected)) == (True, False)


class SurrogateStrEnum(str, E.Enum):
    A = "\ud800"


class IntValueStrEnum(str, E.Enum):
    A = "a"

    @property
    def value(self):
        return 1


class SelfValueEnum(E.Enum):
    A = 1

    @property
    def value(self):
        return self


def nested(wrap, depth):
    return reduce(lambda inner, _: wrap(inner), range(depth), 1)


@pytest.mark.parametrize(
    ("schema", "message"),
    [
        ({"const": "\ud800"}, f"Failed to get UTF-8 representation: UnicodeEncodeError: {SURROGATE_ERROR}"),
        ({"properties": {"\ud800": {}}}, f"Failed to get key as UTF-8: UnicodeEncodeError: {SURROGATE_ERROR}"),
        (
            {"properties": {SurrogateStrEnum.A: {}}},
            f"Failed to get key as UTF-8: UnicodeEncodeError: {SURROGATE_ERROR}",
        ),
        ({"properties": {1: {}}}, "Dict key must be str or str enum. Got 'int'"),
        ({"properties": {IntValueStrEnum.A: {}}}, "Dict key must be str or str enum. Got 'IntValueStrEnum'"),
        ({"const": SelfValueEnum.A}, "Enum value resolves to itself"),
        ({"minimum": Decimal("NaN")}, "Failed to parse Decimal as number"),
        ({"minimum": Decimal("Infinity")}, "Failed to parse Decimal as number"),
        ({"const": float("nan")}, "Failed to parse float as number"),
        ({"maximum": float("inf")}, "Failed to parse float as number"),
        (nested(lambda inner: {"not": inner}, 256), "Recursion limit reached"),
        ({"const": nested(lambda inner: [inner], 255)}, "Recursion limit reached"),
        ({"const": nested(lambda inner: (inner,), 255)}, "Recursion limit reached"),
    ],
    ids=[
        "lone surrogate",
        "lone surrogate in a key",
        "lone surrogate in an enum key",
        "integer key",
        "str enum key with an integer value",
        "enum member that is its own value",
        "decimal nan",
        "decimal infinity",
        "float nan",
        "float infinity",
        "nested dicts",
        "nested lists",
        "nested tuples",
    ],
)
def test_schema_without_a_json_form(schema, message):
    with pytest.raises(ValueError) as exc:
        validator_for(schema)
    assert (type(exc.value), str(exc.value)) == (ValueError, message)


@requires_digit_limit
def test_integer_past_the_digit_limit_in_schema():
    with pytest.raises(ValueError) as exc:
        validator_for({"minimum": INTEGER_PAST_THE_DIGIT_LIMIT})
    reason = digit_limit_error(str, INTEGER_PAST_THE_DIGIT_LIMIT)
    assert str(exc.value) == f"Failed to convert large integer to string: ValueError: {reason}"


@pytest.mark.skipif(not hasattr(sys, "getrefcount"), reason="PyPy does not have sys.getrefcount")
def test_enum_value_refcount_is_stable():
    class PayloadEnum(E.Enum):
        ITEM = [1]

    payload = PayloadEnum.ITEM.value
    baseline = sys.getrefcount(payload)
    for _ in range(200):
        assert is_valid(True, PayloadEnum.ITEM)
    assert sys.getrefcount(payload) == baseline


def test_error_absolute_keyword_location():
    schema = {
        "$id": "https://example.com/root",
        "$defs": {"positive": {"type": "integer", "minimum": 1}},
        "properties": {"n": {"$ref": "#/$defs/positive"}},
    }
    validator = validator_for(schema)

    error = next(iter(validator.iter_errors({"n": 0})))

    assert error.absolute_keyword_location == "https://example.com/root#/$defs/positive/minimum"


def test_validate_error_instance_path_traverses_instance():
    schema = {
        "type": "object",
        "properties": {
            "table-node": {
                "type": "array",
                "items": {
                    "type": "object",
                    "properties": {"~": {"type": "string", "minLength": 1}},
                    "required": ["~"],
                },
            }
        },
        "$schema": "https://json-schema.org/draft/2020-12/schema",
    }

    instance = {
        "table-node": [
            {"~": ""},
            {"other-value": ""},
        ],
    }

    with pytest.raises(ValidationError) as excinfo:
        validate(schema, instance)

    error = excinfo.value

    # Traverse instance using the `instance_path`` segments
    current = instance
    for segment in error.instance_path:
        if isinstance(segment, int):
            current = current[segment]
        elif isinstance(segment, str):
            current = current[segment]

    assert current == instance["table-node"][0]["~"]


def test_custom_meta_schema_unregistered():
    schema = {
        "$schema": "http://example.com/meta/custom-schema",
        "type": "object",
        "properties": {"name": {"type": "string"}},
        "required": ["name"],
    }

    with pytest.raises(ValidationError, match="Unknown meta-schema"):
        validator_for(schema)


def test_custom_meta_schema_registered():
    meta_schema = {
        "$id": "http://example.com/meta/schema",
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "title": "Core schema definition",
        "type": "object",
        "allOf": [{"$ref": "#/$defs/editable"}, {"$ref": "#/$defs/core"}],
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
                "propertyNames": {"type": "string", "pattern": "^[A-Za-z_][A-Za-z0-9_]*$"},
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
                    "additionalProperties": {"type": "boolean", "const": False},
                },
                "required": ["$id", "$schema", "type"],
            },
            "editable": {
                "type": "object",
                "properties": {
                    "creationDate": {"type": "string", "format": "date-time"},
                    "updateDate": {"type": "string", "format": "date-time"},
                },
                "required": ["creationDate"],
            },
        },
    }

    element_schema = {
        "$schema": "http://example.com/meta/schema",
        "$id": "http://example.com/schemas/element",
        "title": "Element",
        "description": "An element",
        "creationDate": "2024-12-31T12:31:53+01:00",
        "properties": {"value": {"type": "string"}},
        "type": "object",
    }

    registry = Registry(
        [("http://example.com/meta/schema", meta_schema), ("http://example.com/schemas/element", element_schema)]
    )

    validator = validator_for(element_schema, registry=registry)

    assert validator.is_valid({"value": "test string"})
    assert not validator.is_valid({"value": 123})


@pytest.mark.parametrize(
    "schema, instance, expected",
    [
        # minimum with large integers
        ({"minimum": 18446744073709551616}, 18446744073709551617, True),
        ({"minimum": 18446744073709551616}, 18446744073709551615, False),
        # maximum with large integers
        ({"maximum": 18446744073709551616}, 18446744073709551615, True),
        ({"maximum": 18446744073709551616}, 18446744073709551617, False),
        # exclusiveMinimum with large integers
        ({"exclusiveMinimum": 18446744073709551616}, 18446744073709551617, True),
        ({"exclusiveMinimum": 18446744073709551616}, 18446744073709551616, False),
        # exclusiveMaximum with large integers
        ({"exclusiveMaximum": 18446744073709551616}, 18446744073709551615, True),
        ({"exclusiveMaximum": 18446744073709551616}, 18446744073709551616, False),
        # negative large integers
        ({"minimum": -9223372036854775809}, -9223372036854775808, True),
        ({"minimum": -9223372036854775809}, -9223372036854775810, False),
        # multipleOf with large integers
        ({"multipleOf": 18446744073709551616}, 36893488147419103232, True),
        ({"multipleOf": 18446744073709551616}, 18446744073709551617, False),
        # limits at the i64/u64 boundary with instances just outside (f64 rounding window)
        ({"minimum": -9223372036854775808}, -9223372036854775809, False),
        ({"minimum": -9223372036854775808}, -9223372036854776807, False),
        ({"exclusiveMinimum": -9223372036854775808}, -9223372036854775809, False),
        ({"maximum": -9223372036854775808}, -9223372036854775809, True),
        ({"exclusiveMaximum": -9223372036854775808}, -9223372036854775809, True),
        ({"minimum": 18446744073709551615}, 18446744073709551616, True),
        ({"maximum": 18446744073709551615}, 18446744073709551616, False),
        # whole floats past 2^53 hold a different integer than their shortest text names
        ({"exclusiveMinimum": 22734393525036408}, float(22734393525036408), False),
        ({"minimum": 22734393525036408}, float(22734393525036408), True),
        ({"maximum": 22734393525036408}, float(22734393525036408), True),
        ({"exclusiveMaximum": 22734393525036408}, float(22734393525036408), False),
        ({"const": 22734393525036408}, float(22734393525036408), True),
        ({"enum": [22734393525036408]}, float(22734393525036408), True),
        ({"multipleOf": 8}, float(22734393525036408), True),
        ({"minimum": -9223372036854775808}, float(-(2**63)), True),
        ({"const": 2**70}, float(2**70), True),
        # whole floats past 2^53 in the schema hold the integer they are, not their shortest text
        ({"maximum": 2.0**55}, 2**55, True),
        ({"maximum": 2.0**55}, 2**55 + 1, False),
        ({"minimum": 2.0**55}, 2**55 - 1, False),
        ({"exclusiveMaximum": 2.0**55}, 2**55, False),
        ({"exclusiveMinimum": 2.0**55}, 2**55 + 1, True),
        ({"const": 2.0**55}, 2**55, True),
        ({"enum": [2.0**55]}, 2**55, True),
        ({"multipleOf": 2.0**62}, 2**62, True),
        ({"minimum": -(2.0**55)}, -(2**55) - 1, False),
        ({"const": -(2.0**55)}, -(2**55), True),
        ({"maximum": 2.0**52}, 2**52 + 1, False),
        ({"const": 2.0**52}, 2**52, True),
    ],
)
def test_large_integer_validation(schema, instance, expected):
    assert is_valid(schema, instance) == expected


@pytest.mark.parametrize(
    ["schema", "instance", "expected_instance_in_error", "expected_schema_in_error"],
    [
        # const with large integer - both values should be exact
        (
            {"const": 18446744073709551616},
            18446744073709551617,
            "18446744073709551617",
            "18446744073709551616",
        ),
        # const with negative large integer
        (
            {"const": -9223372036854775809},
            -9223372036854775808,
            "-9223372036854775808",
            "-9223372036854775809",
        ),
        # minimum with large integer - both should be exact
        (
            {"minimum": 18446744073709551616},
            18446744073709551615,
            "18446744073709551615",
            "18446744073709551616",
        ),
        # maximum with large integer
        (
            {"maximum": 18446744073709551616},
            18446744073709551617,
            "18446744073709551617",
            "18446744073709551616",
        ),
        # multipleOf with large integers
        (
            {"multipleOf": 18446744073709551616},
            18446744073709551617,
            "18446744073709551617",
            "18446744073709551616",
        ),
        # very large integer beyond u64 range
        (
            {"const": 99999999999999999999999999999999999999},
            99999999999999999999999999999999999998,
            "99999999999999999999999999999999999998",
            "99999999999999999999999999999999999999",
        ),
    ],
)
def test_large_number_precision_in_errors(schema, instance, expected_instance_in_error, expected_schema_in_error):
    with pytest.raises(ValidationError) as exc:
        validate(schema, instance)

    error_msg = str(exc.value)
    # Both the instance value and schema value should appear with full precision
    assert expected_instance_in_error in error_msg, (
        f"Instance value '{expected_instance_in_error}' not found in error message: {error_msg}"
    )
    assert expected_schema_in_error in error_msg, (
        f"Schema value '{expected_schema_in_error}' not found in error message: {error_msg}"
    )


@pytest.mark.parametrize(
    "schema, instance",
    [
        ({"minimum": 18446744073709551616}, 18446744073709551617),
        ({"multipleOf": 18446744073709551616}, 36893488147419103232),
        ({"const": 99999999999999999999}, 99999999999999999999),
        ({"multipleOf": 0.1}, 0.3),
    ],
)
def test_large_number_iter_errors(schema, instance):
    errors = list(iter_errors(schema, instance))
    assert len(errors) == 0


@pytest.mark.parametrize(
    "schema, instance",
    [
        ({"minimum": 18446744073709551616}, 18446744073709551615),
        ({"multipleOf": 18446744073709551616}, 18446744073709551617),
        ({"const": 99999999999999999999}, 99999999999999999998),
    ],
)
def test_large_number_validation_error_attributes(schema, instance):
    errors = list(iter_errors(schema, instance))
    assert len(errors) == 1
    error = errors[0]
    assert error.instance == instance
    assert isinstance(error.message, str)
    assert len(error.message) > 0


@pytest.mark.parametrize(
    "instance, expected",
    [
        (0.01, True),
        (0.02, True),
        (1.23, True),
        (0.015, False),
    ],
)
def test_float_precision_from_string_schema(instance, expected):
    # Schema numbers keep their decimal precision
    validator = validator_for('{"multipleOf": 0.01}')
    assert validator.is_valid(instance) == expected


@pytest.mark.parametrize(
    "instance, expected",
    [
        (Decimal("10.5"), True),
        (Decimal("5.5"), False),
        (Decimal("99999999999999999999.123456789"), True),
    ],
)
def test_decimal_support(instance, expected):
    # Python's Decimal type should be supported, preserving precision
    validator = validator_for({"type": "number", "minimum": 10})
    assert validator.is_valid(instance) == expected


def test_decimal_in_schema():
    # Test that Decimal can be used in schema definitions too
    validator = validator_for({"type": "number", "minimum": Decimal("10.5")})
    assert validator.is_valid(11) is True
    assert validator.is_valid(10) is False
    assert validator.is_valid(Decimal("10.6")) is True


@pytest.mark.parametrize(
    "validator_cls",
    [
        Draft4Validator,
        Draft6Validator,
        Draft7Validator,
        Draft201909Validator,
        Draft202012Validator,
    ],
)
@pytest.mark.parametrize(
    "value",
    [
        -9223372036854775809,  # i64::MIN - 1
        18446744073709551616,  # u64::MAX + 1
        99999999999999999999999999999999999999,  # Very large integer
        -99999999999999999999999999999999999999,  # Very large negative integer
    ],
)
def test_large_integer_type_validation_all_drafts(validator_cls, value):
    # Large integers outside i64/u64 range should be valid for type: integer in all drafts
    validator = validator_cls({"type": "integer"})
    assert validator.is_valid(value), f"{validator_cls.__name__} should accept {value} as integer"


@pytest.mark.parametrize(
    "validator_cls",
    [
        Draft4Validator,
        Draft6Validator,
        Draft7Validator,
        Draft201909Validator,
        Draft202012Validator,
    ],
)
@pytest.mark.parametrize(
    "value",
    [
        # Note: Large floats like 18446744073709551616.5 lose precision in Python
        # and become integer-valued, so we only test representable floats
        1.5,
        0.1,
    ],
)
def test_large_float_type_validation_all_drafts(validator_cls, value):
    # Floats should NOT be valid for type: integer in all drafts
    validator = validator_cls({"type": "integer"})
    assert not validator.is_valid(value), f"{validator_cls.__name__} should reject {value} as integer"


@pytest.mark.parametrize(
    "validator_cls",
    [
        Draft4Validator,
        Draft6Validator,
        Draft7Validator,
        Draft201909Validator,
        Draft202012Validator,
    ],
)
def test_large_integer_in_union_type_all_drafts(validator_cls):
    # Large integers should work in union types too
    validator = validator_cls({"type": ["integer", "string"]})
    assert validator.is_valid(-9223372036854775809)
    assert validator.is_valid(18446744073709551616)
    assert validator.is_valid("hello")
    assert not validator.is_valid(1.5)
    assert not validator.is_valid([])


@pytest.mark.parametrize(
    ("schema", "instance", "expected"),
    [
        ({"properties": {"a": {"type": "number"}}}, {"a": float("nan")}, False),
        ({"properties": {"a": {"type": "number"}}}, {"a": float("inf")}, False),
        ({"properties": {"a": {"type": "number"}}}, {"a": Decimal("NaN")}, False),
        ({"properties": {"a": {"type": ["number", "string"]}}}, {"a": float("nan")}, False),
        ({"anyOf": [{"type": "number"}, {"type": "string"}]}, float("nan"), False),
        ({"not": {"type": "number"}}, float("nan"), True),
    ],
)
def test_non_finite_numbers_in_typed_subschemas(schema, instance, expected):
    validator = validator_for(schema)
    assert validator.is_valid(instance) is expected
    assert (next(validator.iter_errors(instance), None) is None) is expected


def test_unknown_draft():
    with pytest.raises(ValueError, match="^Unknown draft: 99$"):
        is_valid({}, 1, draft=99)


@pytest.mark.parametrize(
    "kwargs,message",
    [
        ({"email_options": 1}, "email_options must be an instance of EmailOptions"),
        ({"http_options": 1}, "http_options must be an instance of HttpOptions"),
    ],
)
def test_options_of_the_wrong_type(kwargs, message):
    with pytest.raises(TypeError, match=f"^{message}$"):
        validator_for({}, **kwargs)


@pytest.mark.parametrize(
    "build",
    [
        lambda schema: list(iter_errors(schema, 1)),
        lambda schema: evaluate(schema, 1),
        lambda schema: validator_map_for(schema),
    ],
    ids=["iter_errors", "evaluate", "validator_map_for"],
)
def test_invalid_schema_is_reported_by_every_entry_point(build):
    with pytest.raises(ValidationError) as exc:
        build({"type": "nope"})
    assert exc.value.instance_path == ["type"]


@pytest.mark.parametrize("cls", [Draft4Validator, Draft6Validator, Draft7Validator])
def test_unapplied_pattern_without_format_validation(cls):
    schema = {"definitions": {"x": {"pattern": "["}}}
    assert cls(schema, validate_formats=False).is_valid(1)
    with pytest.raises(ValidationError) as exc:
        cls(schema)
    assert exc.value.message == '"[" is not a "regex"'


@pytest.mark.parametrize(
    "instance,expected",
    [(Decimal("1e-400"), False), (Decimal("-1e-400"), False), (Decimal("0.5"), False), (2**65, True), (0, True)],
)
def test_multiple_of_integer_divisor_past_u64(instance, expected):
    assert is_valid({"multipleOf": 2**64}, instance) is expected
