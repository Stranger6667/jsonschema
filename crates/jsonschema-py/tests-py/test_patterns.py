import json
import re
from types import SimpleNamespace

import pytest

import jsonschema_rs
from jsonschema_rs import FancyRegexOptions, RegexOptions


@pytest.mark.parametrize(
    ("limit", "expected"),
    [(1, ["Error executing regex: Max limit for backtracking count exceeded"]), (1000, [])],
)
def test_fancy_regex_backtrack_limit(limit, expected):
    validator = jsonschema_rs.validator_for(
        {"pattern": "(?<=ab)c"}, pattern_options=FancyRegexOptions(backtrack_limit=limit)
    )

    assert [error.message for error in validator.iter_errors("abc")] == expected


@pytest.mark.parametrize(
    ("schema", "instance", "expected"),
    [
        ({"pattern": "^x$"}, "x\n", True),
        ({"pattern": r"(?P<letter>x)(?P=letter)"}, "yxx", True),
        ({"patternProperties": {"^x$": False}}, {"x\n": 1}, False),
        ({"patternProperties": {"^x$": True}, "additionalProperties": False}, {"x\n": 1}, True),
        ({"patternProperties": {"^x$": True}, "unevaluatedProperties": False}, {"x\n": 1}, True),
    ],
)
def test_python_patterns(schema, instance, expected):
    validator = jsonschema_rs.validator_for(schema, pattern_options=re.compile)
    assert validator.is_valid(instance) is expected
    assert validator.evaluate(instance).valid is expected
    assert (list(validator.iter_errors(instance)) == []) is expected
    text = jsonschema_rs.JsonTextValidator(schema, pattern_options=re.compile)
    assert text.is_valid(json.dumps(instance)) is expected


def test_pattern_compiler_error():
    with pytest.raises(re.error):
        jsonschema_rs.validator_for({"pattern": "("}, pattern_options=re.compile)


def test_pattern_search_must_be_callable():
    with pytest.raises(TypeError, match="search must be callable"):
        jsonschema_rs.validator_for({"pattern": "x"}, pattern_options=lambda _: SimpleNamespace(search=None))


def test_pattern_search_error():
    class Matcher:
        def __init__(self, pattern):
            pass

        def search(self, text):
            raise ValueError("search failed")

    with pytest.raises(ValueError, match="search failed"):
        jsonschema_rs.is_valid({"not": {"pattern": "^x$"}}, "x", pattern_options=Matcher)
    schema = {"properties": {"x": {}}, "patternProperties": {"^x$": False}, "additionalProperties": False}
    with pytest.raises(ValueError, match="search failed"):
        jsonschema_rs.validator_for(schema, pattern_options=Matcher)


def test_regex_engine_validation():
    schema = {"pattern": "^[a-z]+$"}

    validator = jsonschema_rs.validator_for(schema, pattern_options=RegexOptions())

    assert validator.is_valid("hello")

    assert not validator.is_valid("Hello123")


# The engine cannot finish the first alternative within the default backtrack limit; the second,
# `a+!$`, matches
UNFINISHED_PATTERN = r"^(?:((a|aa)(?=a?))+$|a+!$)"
UNFINISHED_SUBJECT = "a" * 64 + "!"
UNDECIDED = "Error executing regex: Max limit for backtracking count exceeded"


@pytest.mark.parametrize(
    ("schema", "expected"),
    [
        ({"not": {"pattern": UNFINISHED_PATTERN}}, (False, [UNDECIDED])),
        ({"anyOf": [{"pattern": UNFINISHED_PATTERN}, {"type": "string"}]}, (True, [])),
    ],
    ids=["undecided", "decided"],
)
def test_unfinished_regex_match(backend, schema, expected):
    assert (
        backend.is_valid(schema, UNFINISHED_SUBJECT),
        [error.message for error in backend.iter_errors(schema, UNFINISHED_SUBJECT)],
    ) == expected


def test_unfinished_regex_match_in_an_instance_that_contains_itself(backend):
    schema = {
        "properties": {"a": {"$ref": "#"}},
        "anyOf": [{"properties": {"b": {"pattern": UNFINISHED_PATTERN}}}, {"type": "object"}],
    }
    instance = {"b": UNFINISHED_SUBJECT}
    instance["a"] = instance
    assert backend.is_valid(schema, instance)
    assert list(backend.iter_errors(schema, instance)) == []


# Whether `string` accepts the instance depends on whether the pattern matches
def test_kept_results_of_an_unfinished_regex_match(backend):
    schema = {
        "properties": {
            "a": {
                "if": {"$ref": "#/$defs/string"},
                "else": {"properties": {"b": {"not": {"pattern": UNFINISHED_PATTERN}}}},
            }
        },
        "$defs": {"string": {"properties": {"a": {"$ref": "#/$defs/string"}, "b": {"pattern": UNFINISHED_PATTERN}}}},
    }
    instance = {"b": UNFINISHED_SUBJECT}
    instance["a"] = instance
    assert backend.is_valid(schema, instance)
    assert list(backend.iter_errors(schema, instance)) == []


@pytest.mark.parametrize(
    ("instance", "expected"),
    [("café", True), ("Café", False), ("cafe", True)],
)
def test_non_ascii_subject_on_sequence_pattern(instance, expected):
    assert jsonschema_rs.validator_for({"pattern": "^[a-zé]+$"}).is_valid(instance) is expected


@pytest.mark.parametrize("options", [FancyRegexOptions, RegexOptions], ids=["fancy_regex", "regex"])
@pytest.mark.parametrize(
    ("syntax", "expected"),
    [("ecma262", False), ("engine", True)],
)
@pytest.mark.parametrize(
    ("schema", "instance"),
    [
        ({"pattern": r"^\d+$"}, "٣"),
        ({"patternProperties": {r"^\d+$": {}}, "additionalProperties": False}, {"٣": 1}),
    ],
    ids=["pattern", "patternProperties"],
)
def test_pattern_syntax(options, syntax, expected, schema, instance):
    validator = jsonschema_rs.validator_for(schema, pattern_options=options(syntax=syntax))

    assert validator.is_valid(instance) is expected


@pytest.mark.parametrize("options", [FancyRegexOptions, RegexOptions], ids=["fancy_regex", "regex"])
def test_dfa_size_limit_does_not_change_matches(options):
    validator = jsonschema_rs.validator_for({"pattern": "^(ab|cd)+e{2,3}$"}, pattern_options=options(dfa_size_limit=1))

    assert validator.is_valid("abcdee")


@pytest.mark.parametrize("options", [FancyRegexOptions, RegexOptions], ids=["fancy_regex", "regex"])
def test_unknown_pattern_syntax(options):
    with pytest.raises(ValueError, match="Unknown pattern syntax: 'pcre'. Expected 'ecma262' or 'engine'"):
        options(syntax="pcre")
