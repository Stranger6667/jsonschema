# jsonschema-sqlite

[<img alt="crates.io" src="https://img.shields.io/crates/v/jsonschema-sqlite.svg?style=flat-square&color=fc8d62&logo=rust" height="20">](https://crates.io/crates/jsonschema-sqlite)
[<img alt="docs.rs" src="https://img.shields.io/badge/docs.rs-jsonschema--sqlite-66c2a5?style=flat-square&labelColor=555555&logo=docs.rs" height="20">](https://docs.rs/jsonschema-sqlite)

A SQLite extension for JSON Schema validation, powered by the `jsonschema` crate.

## Installation

For Python:

```bash
pip install jsonschema-sqlite
```

Otherwise, download the archive for your platform from the [releases page](https://github.com/Stranger6667/jsonschema/releases) and check it against `SHA256SUMS` there.

## Usage

```sql
.load ./libjsonschema_sqlite

CREATE TABLE events (
    body TEXT NOT NULL CHECK (jsonschema_is_valid('{"type": "object", "required": ["id"]}', body))
);

SELECT jsonschema_validate('{"type": "integer"}', '"a"');
-- "a" is not of type "integer"
```

Instances are JSON text. For a JSONB column, pass `json(column)`.

Every connection that writes to a table with such a `CHECK` must load the extension first. In Python:

```python
import jsonschema_sqlite

jsonschema_sqlite.load(connection)
```

Requires SQLite 3.31.0 or later.

## Functions

| Function | Returns |
|---|---|
| `jsonschema_is_valid(schema, instance)` | 1 if `instance` is valid, else 0 |
| `jsonschema_validate(schema, instance)` | NULL if valid, else the first error message |
| `jsonschema_iter_errors(schema, instance)` | One row per error: `instance_path`, `schema_path`, `message` |
| `jsonschema_evaluate(schema, instance[, format])` | The evaluation as JSON in the spec's `'flag'`, `'list'` (default) or `'hierarchical'` output format |

Schemas and instances are JSON text. A NULL schema or instance gives NULL, or no rows. Invalid JSON or an invalid schema raises an error.

`jsonschema_iter_errors` is a table-valued function, so you can join it to a table:

```sql
SELECT events.rowid, errors.instance_path, errors.message
FROM events, jsonschema_iter_errors(?1, events.body) AS errors;
```

Add `LIMIT 1` for the paths of the error `jsonschema_validate` reports.

`jsonschema_evaluate` also reports annotations:

```sql
SELECT value ->> 'instanceLocation', value -> 'annotations'
FROM json_each(jsonschema_evaluate(?1, ?2) -> 'details');
```

## Schemas

Drafts 4, 6, 7, 2019-09 and 2020-12 are supported. A schema without `$schema` is read as 2020-12. Drafts 4, 6 and 7 check `format`; 2019-09 and 2020-12 treat it as an annotation. `$ref` resolves within the schema and to the bundled meta-schemas; the extension never fetches remote or file references.

## Rust

Disable the default `loadable` feature to register the functions on a `rusqlite` connection of your own:

```toml
jsonschema-sqlite = { version = "0.66", default-features = false }
```

```rust,ignore
jsonschema_sqlite::register(&connection)?;
```
