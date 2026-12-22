import json
import sys
from types import SimpleNamespace

import jsonschema_testsuite_pyo3
import pytest

import jsonschema_rs

# Python refuses to convert integers this long to and from text
DIGITS_PAST_LIMIT = "1" * 5000
requires_digit_limit = pytest.mark.skipif(
    not hasattr(sys, "get_int_max_str_digits"), reason="No limit on the number of digits in an integer"
)


def digit_limit_error(convert, value):
    with pytest.raises(ValueError) as exc:
        convert(value)
    return str(exc.value)


# `jsonschema_testsuite_pyo3` holds a `backend = Pyo3` validator for every schema in
# `codegen_schemas.json`, keyed as below.
def schema_key(schema):
    return json.dumps(schema, sort_keys=True, separators=(",", ":"))


# Custom keywords are compiled in, so `keywords` names the Python ones only the runtime reads.
class Codegen:
    @staticmethod
    def is_valid(schema, instance, keywords=None):
        return jsonschema_testsuite_pyo3.is_valid(schema_key(schema), instance)

    @staticmethod
    def validate(schema, instance, keywords=None):
        error = jsonschema_testsuite_pyo3.validate(schema_key(schema), instance)
        if error is not None:
            raise ValueError(error)

    @staticmethod
    def iter_errors(schema, instance, keywords=None):
        messages = jsonschema_testsuite_pyo3.iter_errors(schema_key(schema), instance)
        return [SimpleNamespace(message=message) for message in messages]


@pytest.fixture(params=(jsonschema_rs, Codegen), ids=("runtime", "codegen"))
def backend(request):
    return request.param
