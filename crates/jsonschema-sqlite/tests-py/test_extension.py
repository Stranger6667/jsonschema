import json
import sqlite3
from pathlib import Path

import jsonschema_sqlite
import pytest

ROOT = Path(__file__).resolve().parents[3]
SUITE = ROOT / "crates" / "jsonschema" / "tests" / "suite" / "validation" / "tests"

MINIMUM_SQLITE = (3, 31, 0)
MINIMUM_SQLITE_VERSION = ".".join(map(str, MINIMUM_SQLITE))
SUPPORTED = sqlite3.sqlite_version_info >= MINIMUM_SQLITE

INTEGER = '{"type": "integer"}'
OBJECT = (
    '{"type": "object", "properties": {"id": {"type": "integer"}}, "required": ["id"]}'
)


@pytest.fixture
def connection():
    if not SUPPORTED:
        pytest.skip(
            f"SQLite {sqlite3.sqlite_version} is older than the extension supports"
        )
    connection = sqlite3.connect(":memory:")
    jsonschema_sqlite.load(connection)
    yield connection
    connection.close()


@pytest.mark.skipif(
    SUPPORTED, reason=f"needs SQLite older than {MINIMUM_SQLITE_VERSION}"
)
def test_older_sqlite_is_rejected():
    connection = sqlite3.connect(":memory:")
    with pytest.raises(sqlite3.OperationalError) as error:
        jsonschema_sqlite.load(connection)
    assert str(error.value) == (
        "error during initialization: jsonschema-sqlite requires "
        f"SQLite {MINIMUM_SQLITE_VERSION} or newer, found {sqlite3.sqlite_version}"
    )


def test_load_disables_extension_loading(connection):
    with pytest.raises(sqlite3.OperationalError) as error:
        connection.load_extension(jsonschema_sqlite.library_path())
    assert str(error.value) == "not authorized"


# Python built without `--enable-loadable-sqlite-extensions` lacks the method, as pyenv builds do by default.
class ConnectionWithoutExtensionLoading(sqlite3.Connection):
    @property
    def enable_load_extension(self):
        raise AttributeError("enable_load_extension")


def test_load_without_extension_loading():
    connection = sqlite3.connect(":memory:", factory=ConnectionWithoutExtensionLoading)
    with pytest.raises(sqlite3.NotSupportedError) as error:
        jsonschema_sqlite.load(connection)
    assert str(error.value) == (
        "This Python's sqlite3 module cannot load extensions. "
        "With pyenv, reinstall Python with "
        'PYTHON_CONFIGURE_OPTS="--enable-loadable-sqlite-extensions"'
    )


def scalar(connection, sql, *parameters):
    return connection.execute(sql, parameters).fetchone()[0]


@pytest.mark.parametrize(
    ("instance", "expected"),
    [
        ("1", 1),
        ('"a"', 0),
    ],
)
def test_is_valid(connection, instance, expected):
    assert (
        scalar(connection, "SELECT jsonschema_is_valid(?, ?)", INTEGER, instance)
        == expected
    )


@pytest.mark.parametrize(
    ("instance", "expected"),
    [
        ("1", None),
        ('"a"', '"a" is not of type "integer"'),
    ],
)
def test_validate(connection, instance, expected):
    assert (
        scalar(connection, "SELECT jsonschema_validate(?, ?)", INTEGER, instance)
        == expected
    )


def test_iter_errors(connection):
    rows = connection.execute(
        "SELECT rowid, instance_path, schema_path, message FROM jsonschema_iter_errors(?, ?)",
        (
            '{"properties": {"a": {"type": "integer"}, "b": {"minimum": 3}}}',
            '{"a": "x", "b": 1}',
        ),
    ).fetchall()
    assert rows == [
        (0, "/a", "/properties/a/type", '"x" is not of type "integer"'),
        (1, "/b", "/properties/b/minimum", "1 is less than the minimum of 3"),
    ]


def test_iter_errors_filtered_by_column(connection):
    rows = connection.execute(
        "SELECT instance_path FROM jsonschema_iter_errors(?, ?) WHERE schema_path = ?",
        (
            '{"properties": {"a": {"type": "integer"}, "b": {"minimum": 3}}}',
            '{"a": "x", "b": 1}',
            "/properties/b/minimum",
        ),
    ).fetchall()
    assert rows == [("/b",)]


def test_iter_errors_arguments_as_columns(connection):
    rows = connection.execute(
        "SELECT schema, instance FROM jsonschema_iter_errors(?, ?)", (INTEGER, '"a"')
    ).fetchall()
    assert rows == [(INTEGER, '"a"')]


def test_iter_errors_without_arguments(connection):
    assert connection.execute("SELECT * FROM jsonschema_iter_errors").fetchall() == []


def test_iter_errors_valid(connection):
    assert (
        connection.execute(
            "SELECT * FROM jsonschema_iter_errors(?, ?)", (INTEGER, "1")
        ).fetchall()
        == []
    )


def test_iter_errors_per_row(connection):
    connection.execute(
        "CREATE TABLE documents (id INTEGER PRIMARY KEY, schema TEXT, body TEXT)"
    )
    connection.executemany(
        "INSERT INTO documents (schema, body) VALUES (?, ?)",
        [(INTEGER, '"a"'), ('{"type": "string"}', '"a"'), ('{"type": "string"}', "1")],
    )
    rows = connection.execute(
        "SELECT documents.id, errors.message "
        "FROM documents, jsonschema_iter_errors(documents.schema, documents.body) AS errors "
        "ORDER BY documents.id"
    ).fetchall()
    assert rows == [
        (1, '"a" is not of type "integer"'),
        (3, '1 is not of type "string"'),
    ]


TYPE_ERROR = {
    "evaluationPath": "/type",
    "instanceLocation": "",
    "schemaLocation": "/type",
    "valid": False,
    "errors": {"type": '"a" is not of type "integer"'},
}
LIST_OUTPUT = {
    "valid": False,
    "details": [
        {
            "evaluationPath": "",
            "instanceLocation": "",
            "schemaLocation": "",
            "valid": False,
        },
        TYPE_ERROR,
    ],
}


@pytest.mark.parametrize(
    ("arguments", "expected"),
    [
        ((), LIST_OUTPUT),
        (("list",), LIST_OUTPUT),
        (("flag",), {"valid": False}),
        (
            ("hierarchical",),
            {
                "valid": False,
                "evaluationPath": "",
                "instanceLocation": "",
                "schemaLocation": "",
                "details": [TYPE_ERROR],
            },
        ),
    ],
)
def test_evaluate(connection, arguments, expected):
    placeholders = ", ".join("?" * (2 + len(arguments)))
    output = scalar(
        connection,
        f"SELECT jsonschema_evaluate({placeholders})",
        INTEGER,
        '"a"',
        *arguments,
    )
    assert json.loads(output) == expected


def test_evaluate_annotations(connection):
    rows = connection.execute(
        "SELECT json_extract(value, '$.instanceLocation'), json_extract(value, '$.annotations') "
        "FROM json_each(jsonschema_evaluate(?, ?), '$.details') "
        "WHERE json_extract(value, '$.annotations') IS NOT NULL",
        ('{"properties": {"a": {"title": "A"}}}', '{"a": 1}'),
    ).fetchall()
    assert rows == [("", '["a"]'), ("/a", '{"title":"A"}')]


@pytest.mark.parametrize(
    "sql",
    [
        "SELECT jsonschema_is_valid(?, ?)",
        "SELECT jsonschema_validate(?, ?)",
        "SELECT jsonschema_evaluate(?, ?)",
    ],
)
@pytest.mark.parametrize(("schema", "instance"), [(None, "1"), (INTEGER, None)])
def test_null_argument(connection, sql, schema, instance):
    assert scalar(connection, sql, schema, instance) is None


@pytest.mark.parametrize(("schema", "instance"), [(None, "1"), (INTEGER, None)])
def test_iter_errors_null_argument(connection, schema, instance):
    assert (
        connection.execute(
            "SELECT * FROM jsonschema_iter_errors(?, ?)", (schema, instance)
        ).fetchall()
        == []
    )


@pytest.mark.parametrize(
    ("schema", "instance", "message"),
    [
        (
            INTEGER,
            "{a:1}",
            "invalid JSON in instance: key must be a string at line 1 column 2",
        ),
        (
            "{",
            "1",
            "invalid JSON in schema: EOF while parsing an object at line 1 column 1",
        ),
        (
            '{"type": "unknown"}',
            "1",
            "invalid schema: \"unknown\" is not valid under any of the schemas listed in the 'anyOf' keyword",
        ),
        ('{"pattern": "(["}', '"a"', 'invalid schema: "([" is not a "regex"'),
        (
            '{"$schema": "http://json-schema.org/draft-04/schema#", "exclusiveMinimum": 1}',
            "1",
            'invalid schema: 1 is not of type "boolean"',
        ),
        (
            '{"$schema": "http://json-schema.org/draft-06/schema#", "exclusiveMinimum": true}',
            "1",
            'invalid schema: true is not of type "number"',
        ),
        (
            '{"$schema": "http://json-schema.org/draft-07/schema#", "exclusiveMinimum": true}',
            "1",
            'invalid schema: true is not of type "number"',
        ),
        (
            '{"$schema": "https://json-schema.org/draft/2019-09/schema", "exclusiveMinimum": true}',
            "1",
            'invalid schema: true is not of type "number"',
        ),
        (INTEGER, b"1", "instance must be JSON text, wrap JSONB in json()"),
        (INTEGER, 1, "instance must be JSON text"),
        (b"{}", "1", "schema must be JSON text"),
    ],
)
@pytest.mark.parametrize(
    "sql",
    [
        "SELECT jsonschema_is_valid(?, ?)",
        "SELECT jsonschema_validate(?, ?)",
        "SELECT jsonschema_evaluate(?, ?)",
        "SELECT count(*) FROM jsonschema_iter_errors(?, ?)",
    ],
)
def test_invalid_input(connection, sql, schema, instance, message):
    with pytest.raises(sqlite3.OperationalError) as error:
        connection.execute(sql, (schema, instance)).fetchall()
    assert str(error.value) == message


@pytest.mark.parametrize(
    ("dialect", "keywords"),
    [
        (
            "http://json-schema.org/draft-04/schema#",
            {"minimum": 1, "exclusiveMinimum": True},
        ),
        ("http://json-schema.org/draft-06/schema#", {"exclusiveMinimum": 1}),
        ("http://json-schema.org/draft-07/schema#", {"exclusiveMinimum": 1}),
        ("https://json-schema.org/draft/2019-09/schema", {"exclusiveMinimum": 1}),
    ],
)
def test_older_drafts(connection, dialect, keywords):
    schema = json.dumps({"$schema": dialect, **keywords})
    assert [
        scalar(connection, "SELECT jsonschema_is_valid(?, ?)", schema, instance)
        for instance in ("1", "2")
    ] == [0, 1]


def test_evaluate_unknown_format(connection):
    with pytest.raises(sqlite3.OperationalError) as error:
        scalar(connection, "SELECT jsonschema_evaluate(?, ?, ?)", INTEGER, "1", "basic")
    assert (
        str(error.value)
        == "unknown output format 'basic': expected 'flag', 'list' or 'hierarchical'"
    )


def test_check_constraint(connection):
    connection.execute("PRAGMA trusted_schema = OFF")
    connection.execute(
        f"CREATE TABLE events (body TEXT NOT NULL CHECK (jsonschema_is_valid('{OBJECT}', body)))"
    )
    connection.execute("INSERT INTO events VALUES (?)", ('{"id": 1}',))
    with pytest.raises(sqlite3.IntegrityError) as error:
        connection.execute("INSERT INTO events VALUES (?)", ('{"id": "a"}',))
    assert (
        str(error.value)
        == f"CHECK constraint failed: jsonschema_is_valid('{OBJECT}', body)"
    )
    assert connection.execute("SELECT body FROM events").fetchall() == [('{"id": 1}',)]


# The same prepared statement, rebound with another schema.
@pytest.mark.parametrize(
    ("sql", "expected"),
    [
        ("SELECT jsonschema_is_valid(?, ?)", [1, 0, 1]),
        ("SELECT jsonschema_validate(?, ?)", [None, '1 is not of type "string"', None]),
        (
            "SELECT jsonschema_evaluate(?, ?, 'flag')",
            ['{"valid":true}', '{"valid":false}', '{"valid":true}'],
        ),
        ("SELECT count(*) FROM jsonschema_iter_errors(?, ?)", [0, 1, 0]),
    ],
)
def test_schema_rebound(connection, sql, expected):
    schemas = [INTEGER, '{"type": "string"}', INTEGER]
    assert [scalar(connection, sql, schema, "1") for schema in schemas] == expected


def test_schema_per_row(connection):
    connection.execute(
        "CREATE TABLE documents (id INTEGER PRIMARY KEY, schema TEXT, body TEXT)"
    )
    connection.executemany(
        "INSERT INTO documents (schema, body) VALUES (?, ?)",
        [
            (INTEGER, "1"),
            ('{"type": "string"}', "1"),
            (INTEGER, '"a"'),
            ('{"type": "string"}', '"a"'),
        ],
    )
    rows = connection.execute(
        "SELECT jsonschema_is_valid(schema, body) FROM documents ORDER BY id"
    ).fetchall()
    assert rows == [(1,), (0,), (0,), (1,)]


def accepts_2020(compatibility):
    # Bounds ascend, so the last one decides for the newest release.
    last = (compatibility or "2020").split(",")[-1]
    if last.startswith("<="):
        return int(last[2:]) >= 2020
    return last == "=2020" if last.startswith("=") else int(last) <= 2020


def suite_cases():
    for path in sorted(SUITE.glob("*.json")):
        if path.name.startswith("format-"):
            continue
        for group in json.loads(path.read_text())["tests"]:
            schema = json.dumps(group["schema"])
            # Remote references need retrieval, which the extension does not perform.
            if (
                not accepts_2020(group.get("compatibility"))
                or "localhost:1234" in schema
            ):
                continue
            for test in group["tests"]:
                yield pytest.param(
                    schema,
                    json.dumps(test["data"]),
                    test["valid"],
                    id=f"{path.stem}: {group['description']}: {test['description']}",
                )


@pytest.mark.parametrize(("schema", "instance", "valid"), list(suite_cases()))
def test_suite(connection, schema, instance, valid):
    assert (
        scalar(connection, "SELECT jsonschema_is_valid(?, ?)", schema, instance)
        == valid
    )
