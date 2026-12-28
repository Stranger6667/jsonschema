from decimal import Decimal

import pytest

import jsonschema_rs as js


def exact_int(value):
    return type(value) is int


def test_check_only_matching_alternatives():
    seen = []

    def check(value):
        seen.append(value)
        return exact_int(value)

    schema = {"$defs": {"index": {"type": ["integer", "null"]}}, "items": {"$ref": "#/$defs/index"}}
    validator = js.validator_for(schema, type_checks={"integer": check})
    assert validator.is_valid([2**100, None])
    assert not validator.is_valid([True])
    assert not validator.is_valid([1.5])
    assert seen == [2**100]

    for value in (1.0, Decimal(1)):
        error = next(validator.iter_errors([value]))
        assert isinstance(error.kind, js.ValidationErrorKind.Type)
        assert error.instance_path == [0]
        assert error.schema_path == ["$defs", "index", "type"]
        assert not validator.evaluate([value]).flag()["valid"]


def test_number_can_still_match():
    assert js.is_valid({"type": "integer"}, 1.0)
    checks = {"integer": exact_int}
    assert js.is_valid({"type": ["integer", "number"]}, 1.0, type_checks={"integer": pytest.fail})
    assert not js.JsonTextValidator({"type": "integer"}, type_checks=checks).is_valid("1.0")
    assert not js.Draft4Validator({"type": "integer"}, type_checks={"integer": lambda _: True}).is_valid(1.0)


def test_type_check_in_items():
    schema = {"type": "array", "items": {"type": "string"}}
    with pytest.raises(js.ValidationError) as exc:
        js.validate(schema, [""], type_checks={"string": bool})
    assert exc.value.instance_path == [0]
    assert exc.value.kind.types == ["string"]


def test_array_check_with_items():
    schema = {"type": "array", "items": {"type": "string"}}
    assert not js.is_valid(schema, [], type_checks={"array": bool})


def test_json_text_validate_only_checks_matching_types():
    schema = {"type": "array", "items": {"type": ["null", "string"]}}
    text = '[null, ""]'
    js.JsonTextValidator(schema, type_checks={"integer": pytest.fail}).validate(text)
    with pytest.raises(js.ValidationError) as exc:
        js.JsonTextValidator(schema, type_checks={"string": bool}).validate(text)
    assert exc.value.instance_path == [1]
    assert exc.value.schema_path == ["items", "type"]


def test_invalid_type_checks():
    with pytest.raises(ValueError, match="Unknown JSON type"):
        js.validator_for({}, type_checks={"typo": bool})
    with pytest.raises(ValueError, match="must be a callable"):
        js.validator_for({}, type_checks={"number": 1})


def test_type_check_exception():
    def check(value):
        raise RuntimeError("check failed")

    with pytest.raises(RuntimeError, match="check failed"):
        js.is_valid({"type": "integer"}, 1, type_checks={"integer": check})
