import pytest
from conftest import DIGITS_PAST_LIMIT, digit_limit_error, requires_digit_limit

import jsonschema_rs


class EvenValidator:
    def __init__(self, parent_schema, value, schema_path):
        self.enabled = value

    def validate(self, instance):
        if not self.enabled:
            return
        if isinstance(instance, int) and instance % 2 != 0:
            raise ValueError(f"{instance} is not even")


class OddValidator:
    def __init__(self, parent_schema, value, schema_path):
        pass

    def validate(self, instance):
        if isinstance(instance, int) and instance % 2 == 0:
            raise ValueError(f"{instance} is not odd")


class RangeValidator:
    def __init__(self, parent_schema, value, schema_path):
        self.min = value.get("min", float("-inf"))
        self.max = value.get("max", float("inf"))

    def validate(self, instance):
        if isinstance(instance, (int, float)):
            if not (self.min <= instance <= self.max):
                raise ValueError(f"Value {instance} not in range [{self.min}, {self.max}]")


class PositiveValidator:
    def __init__(self, parent_schema, value, schema_path):
        pass

    def validate(self, instance):
        if isinstance(instance, (int, float)) and instance <= 0:
            raise ValueError(f"{instance} is not positive")


class AllPositiveValidator:
    def __init__(self, parent_schema, value, schema_path):
        pass

    def validate(self, instance):
        for error in self.iter_errors(instance):
            raise error

    def iter_errors(self, instance):
        if isinstance(instance, list):
            for index, item in enumerate(instance):
                if item < 0:
                    yield ValueError(f"item {index} is negative")


class ValidSchemaValidator:
    def __init__(self, parent_schema, value, schema_path):
        pass

    def validate(self, instance):
        jsonschema_rs.meta.validate(instance)


@pytest.mark.parametrize(
    "instance, expected",
    [
        (2, True),
        (4, True),
        (0, True),
        (1, False),
        (3, False),
        ("not a number", True),
    ],
)
def test_is_valid(backend, instance, expected):
    assert backend.is_valid({"even": True}, instance, keywords={"even": EvenValidator}) == expected


@pytest.mark.parametrize(
    "instance, should_raise",
    [
        (2, False),
        (1, True),
        (3, True),
    ],
)
def test_validate(instance, should_raise):
    validator = jsonschema_rs.validator_for(
        {"even": True},
        keywords={"even": EvenValidator},
    )
    if should_raise:
        with pytest.raises(jsonschema_rs.ValidationError):
            validator.validate(instance)
    else:
        validator.validate(instance)


def test_error_message(backend):
    with pytest.raises(ValueError, match="^3 is not even"):
        backend.validate({"even": True}, 3, keywords={"even": EvenValidator})


def test_iter_errors():
    validator = jsonschema_rs.validator_for(
        {"even": True},
        keywords={"even": EvenValidator},
    )
    errors = list(validator.iter_errors(3))
    assert len(errors) == 1
    assert isinstance(errors[0], jsonschema_rs.ValidationError)


def test_iter_errors_multiple(backend):
    # A keyword that reports every offending item at once via `iter_errors`.
    errors = backend.iter_errors(
        {"all-positive": True}, [-1, 2, -3, -4], keywords={"all-positive": AllPositiveValidator}
    )
    assert [error.message for error in errors] == [
        "item 0 is negative",
        "item 2 is negative",
        "item 3 is negative",
    ]


def test_iter_errors_multiple_causes():
    validator = jsonschema_rs.validator_for(
        {"all-positive": True},
        keywords={"all-positive": AllPositiveValidator},
    )
    errors = list(validator.iter_errors([-1, 2, -3, -4]))
    # Each yielded exception is preserved as the error's cause, like `validate`.
    causes = [error.__cause__ for error in errors]
    assert all(isinstance(cause, ValueError) for cause in causes)
    assert [cause.args[0] for cause in causes] == [
        "item 0 is negative",
        "item 2 is negative",
        "item 3 is negative",
    ]


class PairValidator:
    def __init__(self, parent_schema, value, schema_path):
        self.name = value

    def validate(self, instance):
        first = next(iter(self.iter_errors(instance)), None)
        if first is not None:
            raise first

    def iter_errors(self, instance):
        yield ValueError(f"{self.name} 0")
        yield ValueError(f"{self.name} 1")


def test_iter_errors_cause_alignment_across_keywords():
    # Each surfaced error keeps its own cause even when several multi-error keywords interleave.
    validator = jsonschema_rs.validator_for(
        {"x": "x", "y": "y"},
        keywords={"x": PairValidator, "y": PairValidator},
    )
    errors = list(validator.iter_errors(0))
    assert [error.__cause__.args[0] for error in errors] == ["x 0", "x 1", "y 0", "y 1"]


def test_iter_errors_cause_not_leaked_by_evaluate():
    # `evaluate` drives the keyword but does not surface exceptions; its queued cause must not leak
    # onto a later `iter_errors` on the same thread.
    validator = jsonschema_rs.validator_for(
        {"even": True},
        keywords={"even": EvenValidator},
    )
    validator.evaluate(3)
    errors = list(validator.iter_errors(5))
    assert errors[0].__cause__.args[0] == "5 is not even"


@pytest.mark.parametrize("keyword", ["anyOf", "oneOf"])
def test_iter_errors_cause_after_failed_branches(keyword):
    schema = {"allOf": [{keyword: [{"x": "a"}, {"x": "b"}]}, {"x": "last"}]}
    errors = jsonschema_rs.iter_errors(schema, 0, keywords={"x": PairValidator})
    assert [error.__cause__ and error.__cause__.args[0] for error in errors] == [None, "last 0", "last 1"]


@pytest.mark.parametrize("keyword", ["anyOf", "oneOf"])
def test_nested_errors_keep_their_cause(keyword):
    errors = list(
        jsonschema_rs.iter_errors(
            {keyword: [{"x": "a"}, {"type": "string"}, {"x": "b"}]}, 0, keywords={"x": PairValidator}
        )
    )
    assert [[error.__cause__ and error.__cause__.args[0] for error in branch] for branch in errors[0].kind.context] == [
        ["a 0", "a 1"],
        [None],
        ["b 0", "b 1"],
    ]


@pytest.mark.parametrize(
    "instance, expected",
    [
        (2, True),
        (100, True),
        (3, False),
        (-2, False),
        ("hello", False),
    ],
)
def test_with_standard_keywords(backend, instance, expected):
    schema = {"type": "integer", "minimum": 0, "even": True}
    assert backend.is_valid(schema, instance, keywords={"even": EvenValidator}) is expected


def test_multiple_custom_keywords():
    validator = jsonschema_rs.validator_for(
        {"even": True, "isPositive": True},
        keywords={
            "even": EvenValidator,
            "isPositive": PositiveValidator,
        },
    )
    assert validator.is_valid(2)
    assert validator.is_valid(100)
    assert not validator.is_valid(3)
    assert not validator.is_valid(-2)
    assert not validator.is_valid(-3)


@pytest.mark.parametrize(
    "instance, expected",
    [
        ({"count": 2}, True),
        ({"count": 100}, True),
        ({"count": 3}, False),
    ],
)
def test_nested_schema(backend, instance, expected):
    schema = {"type": "object", "properties": {"count": {"type": "integer", "even": True}}}
    assert backend.is_valid(schema, instance, keywords={"even": EvenValidator}) is expected


@pytest.mark.parametrize(("nested", "expected"), [({"type": "string"}, True), ({"type": 5}, False)])
def test_keyword_validating_inside_an_instance_that_contains_itself(backend, nested, expected):
    schema = {
        "$defs": {
            "node": {
                "properties": {"schema": {"valid-schema": True}},
                "additionalProperties": {"$ref": "#/$defs/node"},
            }
        },
        "$ref": "#/$defs/node",
    }
    instance = {"schema": nested}
    instance["a"] = instance
    assert backend.is_valid(schema, instance, keywords={"valid-schema": ValidSchemaValidator}) is expected


@pytest.mark.parametrize(
    "instance, expected",
    [
        (1, True),
        (3, True),
        (5, True),
        (2, False),
        (4, False),
        ("not a number", True),
    ],
)
def test_odd_validator(instance, expected):
    validator = jsonschema_rs.validator_for(
        {"odd": True},
        keywords={"odd": OddValidator},
    )
    assert validator.is_valid(instance) == expected


@pytest.mark.parametrize(
    "instance, expected",
    [
        (5, True),
        (10, True),
        (0, True),
        (-1, False),
        (11, False),
        (100, False),
    ],
)
def test_range_validator_is_valid(instance, expected):
    validator = jsonschema_rs.validator_for(
        {"customRange": {"min": 0, "max": 10}},
        keywords={"customRange": RangeValidator},
    )
    assert validator.is_valid(instance) == expected


@pytest.mark.parametrize(
    "instance, should_raise",
    [
        (5, False),
        (-1, True),
        (20, True),
    ],
)
def test_range_validator_validate(instance, should_raise):
    validator = jsonschema_rs.validator_for(
        {"customRange": {"min": 0, "max": 10}},
        keywords={"customRange": RangeValidator},
    )
    if should_raise:
        with pytest.raises(jsonschema_rs.ValidationError):
            validator.validate(instance)
    else:
        validator.validate(instance)


def test_standalone_is_valid():
    assert jsonschema_rs.is_valid(
        {"even": True},
        2,
        keywords={"even": EvenValidator},
    )
    assert not jsonschema_rs.is_valid(
        {"even": True},
        3,
        keywords={"even": EvenValidator},
    )


def test_standalone_validate():
    jsonschema_rs.validate(
        {"even": True},
        2,
        keywords={"even": EvenValidator},
    )
    with pytest.raises(jsonschema_rs.ValidationError):
        jsonschema_rs.validate(
            {"even": True},
            3,
            keywords={"even": EvenValidator},
        )


def test_standalone_iter_errors():
    errors = list(
        jsonschema_rs.iter_errors(
            {"even": True},
            3,
            keywords={"even": EvenValidator},
        )
    )
    assert len(errors) == 1
    assert isinstance(errors[0], jsonschema_rs.ValidationError)


def test_standalone_evaluate():
    evaluation = jsonschema_rs.evaluate(
        {"even": True},
        2,
        keywords={"even": EvenValidator},
    )
    result = evaluation.flag()
    assert result["valid"] is True


def test_draft_validators():
    for validator_class in [
        jsonschema_rs.Draft4Validator,
        jsonschema_rs.Draft6Validator,
        jsonschema_rs.Draft7Validator,
        jsonschema_rs.Draft201909Validator,
        jsonschema_rs.Draft202012Validator,
    ]:
        validator = validator_class(
            {"even": True},
            keywords={"even": EvenValidator},
        )
        assert validator.is_valid(2)
        assert not validator.is_valid(3)


def test_receives_correct_arguments():
    received_args = {}

    class CaptureArgs:
        def __init__(self, parent_schema, value, schema_path):
            received_args["parent_schema"] = parent_schema
            received_args["value"] = value
            received_args["schema_path"] = list(schema_path)

        def validate(self, instance):
            pass

    jsonschema_rs.validator_for(
        {"type": "string", "myKeyword": {"foo": "bar"}},
        keywords={"myKeyword": CaptureArgs},
    )

    assert "type" in received_args["parent_schema"]
    assert received_args["parent_schema"]["type"] == "string"
    assert received_args["value"] == {"foo": "bar"}


def test_non_callable_raises_error():
    with pytest.raises(ValueError) as exc_info:
        jsonschema_rs.validator_for(
            {"myKeyword": True},
            keywords={"myKeyword": "not a callable"},
        )
    assert "callable" in str(exc_info.value).lower()


def test_init_error_propagates():
    class FailingInit:
        def __init__(self, parent_schema, value, schema_path):
            raise RuntimeError("Init failed!")

        def validate(self, instance):
            pass

    with pytest.raises(jsonschema_rs.ValidationError) as exc_info:
        jsonschema_rs.validator_for(
            {"failing": True},
            keywords={"failing": FailingInit},
        )

    assert "Init failed" in str(exc_info.value)


@requires_digit_limit
def test_parent_schema_with_integer_past_the_digit_limit():
    with pytest.raises(jsonschema_rs.ValidationError) as exc_info:
        jsonschema_rs.validator_for(
            f'{{"even": true, "maximum": {DIGITS_PAST_LIMIT}}}', keywords={"even": EvenValidator}
        )
    conversion_error = digit_limit_error(int, DIGITS_PAST_LIMIT)
    assert exc_info.value.message == f"Failed to convert schema to Python: ValueError: {conversion_error}"
    assert exc_info.value.schema_path == ["even"]


class DomainValidationError(Exception):
    def __init__(self, field, reason):
        self.field = field
        self.reason = reason
        super().__init__(f"Field '{field}': {reason}")


def test_custom_exception_class_as_cause():
    class StrictKeyword:
        def __init__(self, parent_schema, value, schema_path):
            pass

        def validate(self, instance):
            if not isinstance(instance, str):
                raise DomainValidationError("value", "must be a string")

    validator = jsonschema_rs.validator_for(
        {"strict": True},
        keywords={"strict": StrictKeyword},
    )
    with pytest.raises(jsonschema_rs.ValidationError) as exc_info:
        validator.validate(123)

    cause = exc_info.value.__cause__
    assert isinstance(cause, DomainValidationError)
    assert cause.field == "value"
    assert cause.reason == "must be a string"
    assert "Field 'value': must be a string" in str(exc_info.value)


def test_validate_cause_is_preserved():
    class FailingValidator:
        def __init__(self, parent_schema, value, schema_path):
            pass

        def validate(self, instance):
            raise ValueError("specific error detail")

    validator = jsonschema_rs.validator_for(
        {"kw": True},
        keywords={"kw": FailingValidator},
    )
    with pytest.raises(jsonschema_rs.ValidationError) as exc_info:
        validator.validate(42)
    assert isinstance(exc_info.value.__cause__, ValueError)
    assert "specific error detail" in str(exc_info.value.__cause__)
    assert exc_info.value.__suppress_context__ is True


def test_iter_errors_cause_is_preserved():
    class FailingValidator:
        def __init__(self, parent_schema, value, schema_path):
            pass

        def validate(self, instance):
            raise TypeError("type-level problem")

    validator = jsonschema_rs.validator_for(
        {"kw": True},
        keywords={"kw": FailingValidator},
    )
    errors = list(validator.iter_errors(42))
    assert len(errors) == 1
    assert isinstance(errors[0].__cause__, TypeError)
    assert "type-level problem" in str(errors[0].__cause__)


def test_keyword_disabled_by_value():
    validator = jsonschema_rs.validator_for(
        {"even": False},
        keywords={"even": EvenValidator},
    )
    assert validator.is_valid(1)
    assert validator.is_valid(2)
    assert validator.is_valid(3)

    validator_enabled = jsonschema_rs.validator_for(
        {"even": True},
        keywords={"even": EvenValidator},
    )
    assert validator_enabled.is_valid(2)
    assert not validator_enabled.is_valid(3)


class IterErrorsRaises:
    def __init__(self, parent_schema, value, schema_path):
        pass

    def validate(self, instance):
        pass

    def iter_errors(self, instance):
        raise ValueError("first")


class IterErrorsNotIterable(IterErrorsRaises):
    def iter_errors(self, instance):
        return 1


class IterErrorsRaisesMidway(IterErrorsRaises):
    def iter_errors(self, instance):
        yield ValueError("first")
        raise ValueError("second")


@pytest.mark.parametrize(
    "keyword,expected",
    [
        (IterErrorsRaises, [("first", ValueError)]),
        (IterErrorsNotIterable, [("'int' object is not iterable", TypeError)]),
        (IterErrorsRaisesMidway, [("first", ValueError), ("second", ValueError)]),
    ],
)
def test_iter_errors_failure_becomes_an_error_with_its_cause(keyword, expected):
    validator = jsonschema_rs.validator_for({"k": 1}, keywords={"k": keyword})
    errors = list(validator.iter_errors(1))
    assert [(error.message, type(error.__cause__)) for error in errors] == expected
    assert [error.kind.name for error in errors] == ["k"] * len(expected)
