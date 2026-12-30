import gc
import json
from contextlib import suppress
from pathlib import Path

import fastjsonschema
import jsonschema
import jsonschema_bench_pyo3
import pytest

import jsonschema_rs


BENCHMARK_DATA = Path(__file__).parent.parent.parent / "benchmark/data"


def load_json(filename):
    with open(filename) as fd:
        return json.load(fd)


def load_json_str(filename):
    with open(filename) as fd:
        return fd.read()


def load_from_benches(filename, loader=load_json):
    return loader(BENCHMARK_DATA / filename)


OPENAPI = load_from_benches("openapi.json")
ZUORA = load_from_benches("zuora.json")
SWAGGER = load_from_benches("swagger.json")
KUBERNETES = load_from_benches("kubernetes.json")
# One error, on a scalar, in a large document: what building an error costs.
KUBERNETES_INVALID = {**KUBERNETES, "info": {**KUBERNETES["info"], "version": 1}}
GEOJSON = load_from_benches("geojson.json")
CANADA = load_from_benches("canada.json")
CITM_CATALOG_SCHEMA = load_from_benches("citm_catalog_schema.json")
CITM_CATALOG = load_from_benches("citm_catalog.json")
FAST_SCHEMA = load_from_benches("fast_schema.json")
FHIR_SCHEMA = load_from_benches("fhir.schema.json")
FHIR_INSTANCE = load_from_benches("patient-example-d.json")
RECURSIVE_SCHEMA = load_from_benches("recursive_schema.json")
RECURSIVE_INSTANCE = load_from_benches("recursive_instance.json")
# Each definition refers to the next two, and the instance is its own `a` and `b`.
CIRCULAR_INSTANCE_SCHEMA = load_from_benches("circular_instance_schema.json")
CIRCULAR_INSTANCE = {}
CIRCULAR_INSTANCE.update(a=CIRCULAR_INSTANCE, b=CIRCULAR_INSTANCE)
FAST_INSTANCE_VALID = [
    9,
    "hello",
    [1, "a", True],
    {"a": "a", "b": "b", "d": "d"},
    42,
    3,
]
FAST_INSTANCE_INVALID = [
    10,
    "world",
    [1, "a", True],
    {"a": "a", "b": "b", "c": "xy"},
    "str",
    5,
]

# Three errors in every record, from the same three places in the schema.
RECORDS_SCHEMA = {
    "$defs": {
        "record": {
            "type": "object",
            "properties": {
                "id": {"type": "integer"},
                "name": {"type": "string"},
                "address": {"type": "object", "properties": {"zip": {"type": "string", "maxLength": 5}}},
            },
            "required": ["id", "name", "email"],
        }
    },
    "properties": {"records": {"type": "array", "items": {"$ref": "#/$defs/record"}}},
}
RECORDS_INVALID = {
    "records": [{"id": str(index), "name": "Alice", "address": {"zip": "123456"}} for index in range(5000)]
}

# `fastjsonschema` resolves remote references over the network. Serve the draft 4 meta-schema the
# Swagger schema points at from `jsonschema` instead, as the other two libraries do internally.
HANDLERS = {"http": lambda uri: jsonschema.validators.Draft4Validator.META_SCHEMA}

if jsonschema_rs is not None:
    variants = [
        "jsonschema-rs-is-valid",
        "jsonschema-rs-validate",
        "jsonschema-rs-json-text-is-valid",
        "jsonschema-rs-json-text-validate",
        "jsonschema",
        "fastjsonschema",
    ]
else:
    variants = ["jsonschema", "fastjsonschema"]


SCHEMAS = (
    "openapi.json",
    "swagger.json",
    "geojson.json",
    "citm_catalog_schema.json",
    "fast_schema.json",
    "fhir.schema.json",
    "recursive_schema.json",
)

# Only benchmarks marked `codegen(name)` have a compile-time validator in `jsonschema_bench_pyo3`.
CODEGEN_VARIANTS = ["jsonschema-rs-codegen-is-valid", "jsonschema-rs-codegen-validate"]

DEFAULT_BENCHMARK_CONFIG = {"iterations": 10, "rounds": 10, "warmup_rounds": 10}


def pytest_generate_tests(metafunc):
    if "variant" in metafunc.fixturenames:
        codegen = CODEGEN_VARIANTS if metafunc.definition.get_closest_marker("codegen") else []
        metafunc.parametrize("variant", variants + codegen)


@pytest.fixture
def args(request, variant):
    schema, instance = request.node.get_closest_marker("data").args
    if variant in CODEGEN_VARIANTS:
        name = request.node.get_closest_marker("codegen").args[0]
        suffix = "is_valid" if variant == "jsonschema-rs-codegen-is-valid" else "validate"
        return getattr(jsonschema_bench_pyo3, f"{name}_{suffix}"), instance
    if variant == "jsonschema-rs-is-valid":
        return jsonschema_rs.validator_for(schema).is_valid, instance
    if variant == "jsonschema-rs-validate":
        return jsonschema_rs.validator_for(schema).validate, instance
    if variant == "jsonschema-rs-json-text-is-valid":
        return jsonschema_rs.JsonTextValidator(schema).is_valid, json.dumps(instance)
    if variant == "jsonschema-rs-json-text-validate":
        return jsonschema_rs.JsonTextValidator(schema).validate, json.dumps(instance)
    if variant == "jsonschema":
        return jsonschema.validators.validator_for(schema)(schema).is_valid, instance
    if variant == "fastjsonschema":
        return fastjsonschema.compile(schema, use_default=False, handlers=HANDLERS), instance


if jsonschema_rs is not None:

    @pytest.mark.parametrize("name", SCHEMAS)
    @pytest.mark.parametrize(
        "func",
        (
            lambda x: jsonschema_rs.validator_for(json.loads(x)),
            jsonschema_rs.validator_for,
        ),
        ids=["py-parse", "rs-parse"],
    )
    @pytest.mark.benchmark(group="create schema")
    def test_create_schema(benchmark, func, name):
        # `benchmark.group` exists only under pytest-benchmark; the CodSpeed
        # fixture groups by test id, so skip the rename there.
        if hasattr(benchmark, "group"):
            benchmark.group = f"{name}: {benchmark.group}"
        schema = load_from_benches(name, loader=load_json_str)
        benchmark(func, schema)

    @pytest.mark.parametrize("name", SCHEMAS)
    @pytest.mark.parametrize(
        "func", (jsonschema_rs.meta.is_valid, jsonschema_rs.meta.validate), ids=["is-valid", "validate"]
    )
    @pytest.mark.benchmark(group="meta-schema")
    def test_meta_schema(benchmark, func, name):
        if hasattr(benchmark, "group"):
            benchmark.group = f"{name}: {benchmark.group}"
        benchmark(func, load_from_benches(name))

    @pytest.mark.parametrize(
        ("validator_cls", "instance"),
        (
            (jsonschema_rs.Draft202012Validator, RECORDS_INVALID),
            (jsonschema_rs.JsonTextValidator, json.dumps(RECORDS_INVALID)),
        ),
        ids=["object", "text"],
    )
    @pytest.mark.benchmark(group="many errors")
    def test_iter_errors_many(benchmark, validator_cls, instance):
        validator = validator_cls(RECORDS_SCHEMA)

        def func():
            # Benchmarks run with the collector off, which hides the collections that building errors starts.
            gc.enable()
            return list(validator.iter_errors(instance))

        assert len(benchmark(func)) == 15000

    @pytest.mark.parametrize(
        "func",
        (
            jsonschema_rs.validator_for(CIRCULAR_INSTANCE_SCHEMA).is_valid,
            jsonschema_rs.validator_for(CIRCULAR_INSTANCE_SCHEMA).validate,
            jsonschema_bench_pyo3.circular_instance_is_valid,
            jsonschema_bench_pyo3.circular_instance_validate,
        ),
        ids=["jsonschema-rs-is-valid", "jsonschema-rs-validate", *CODEGEN_VARIANTS],
    )
    @pytest.mark.benchmark(group="circular-instance")
    def test_circular_instance(benchmark, func):
        benchmark(func, CIRCULAR_INSTANCE)


# Small schemas


@pytest.mark.data(True, True)
@pytest.mark.benchmark(group="boolean")
def test_boolean(benchmark, args):
    benchmark(*args)


@pytest.mark.data({"minimum": 10}, 10)
@pytest.mark.benchmark(group="minimum")
def test_minimum(benchmark, args):
    benchmark(*args)


@pytest.mark.data(FAST_SCHEMA, FAST_INSTANCE_VALID)
@pytest.mark.codegen("fast")
@pytest.mark.benchmark(group="fast-valid")
def test_fast_valid(benchmark, args):
    benchmark(*args)


@pytest.mark.data(FAST_SCHEMA, FAST_INSTANCE_INVALID)
@pytest.mark.codegen("fast")
@pytest.mark.benchmark(group="fast-invalid")
def test_fast_invalid(benchmark, args):
    def func():
        with suppress(Exception):
            args[0](*args[1:])

    benchmark(func)


# Large schemas


@pytest.mark.data(OPENAPI, ZUORA)
@pytest.mark.codegen("openapi")
@pytest.mark.benchmark(group="openapi")
def test_openapi(benchmark, args):
    benchmark(*args)


@pytest.mark.data(SWAGGER, KUBERNETES)
@pytest.mark.codegen("swagger")
@pytest.mark.benchmark(group="swagger")
def test_swagger(benchmark, args):
    benchmark(*args)


@pytest.mark.data(SWAGGER, KUBERNETES_INVALID)
@pytest.mark.codegen("swagger")
@pytest.mark.benchmark(group="swagger-invalid")
def test_swagger_invalid(benchmark, args):
    def func():
        with suppress(Exception):
            args[0](*args[1:])

    benchmark(func)


@pytest.mark.data(GEOJSON, CANADA)
@pytest.mark.codegen("geojson")
@pytest.mark.benchmark(group="canada")
def test_canada(benchmark, args):
    benchmark(*args)


@pytest.mark.data(CITM_CATALOG_SCHEMA, CITM_CATALOG)
@pytest.mark.codegen("citm")
@pytest.mark.benchmark(group="citm_catalog")
def test_citm_catalog(benchmark, args):
    benchmark(*args)


@pytest.mark.data(FHIR_SCHEMA, FHIR_INSTANCE)
@pytest.mark.codegen("fhir")
@pytest.mark.benchmark(group="fhir")
def test_fhir(benchmark, args):
    benchmark(*args)


@pytest.mark.data(RECURSIVE_SCHEMA, RECURSIVE_INSTANCE)
@pytest.mark.codegen("recursive")
@pytest.mark.benchmark(group="recursive")
def test_recursive(benchmark, args):
    benchmark(*args)
