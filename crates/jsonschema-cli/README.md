# jsonschema-cli

[<img alt="crates.io" src="https://img.shields.io/crates/v/jsonschema-cli.svg?style=flat-square&color=fc8d62&logo=rust" height="20">](https://crates.io/crates/jsonschema-cli)
[<img alt="docs.rs" src="https://img.shields.io/badge/docs.rs-jsonschema-cli?style=flat-square&labelColor=555555&logo=docs.rs" height="20">](https://docs.rs/jsonschema-cli)

A fast command-line tool for JSON Schema validation and bundling, powered by the `jsonschema` crate.

## Playground

If you'd like to try `jsonschema`, you can check the WebAssembly-powered [playground](https://jsonschema.dygalo.dev/) to see the results instantly.

## Installation

### Pre-built Binaries

Download the latest binary for your platform from the [releases page](https://github.com/Stranger6667/jsonschema-rs/releases):

**Linux (x86_64):**
- `jsonschema-cli-x86_64-unknown-linux-gnu.tar.gz` - Standard GNU libc
- `jsonschema-cli-x86_64-unknown-linux-musl.tar.gz` - Static binary (MUSL), no dependencies

**Linux (ARM64):**
- `jsonschema-cli-aarch64-unknown-linux-gnu.tar.gz` - Standard GNU libc
- `jsonschema-cli-aarch64-unknown-linux-musl.tar.gz` - Static binary (MUSL), no dependencies

**macOS:**
- `jsonschema-cli-x86_64-apple-darwin.tar.gz` - Intel
- `jsonschema-cli-aarch64-apple-darwin.tar.gz` - Apple Silicon

**Windows:**
- `jsonschema-cli-x86_64-pc-windows-msvc.zip` - MSVC runtime
- `jsonschema-cli-x86_64-pc-windows-gnu.zip` - MinGW, no Visual Studio required
- `jsonschema-cli-aarch64-pc-windows-msvc.zip` - ARM64, MSVC runtime

> **Note:** MUSL variants are statically linked and work across all Linux distributions, including Alpine.

Example installation on Linux/macOS:
```bash
curl -LO https://github.com/Stranger6667/jsonschema-rs/releases/download/VERSION/jsonschema-cli-x86_64-unknown-linux-gnu.tar.gz
tar xzf jsonschema-cli-x86_64-unknown-linux-gnu.tar.gz
sudo mv jsonschema-cli /usr/local/bin/
```

Or with [cargo-binstall](https://github.com/cargo-bins/cargo-binstall):
```bash
cargo binstall jsonschema-cli
```

### From Source (requires Rust)

```bash
cargo install jsonschema-cli
```

## Usage

```
jsonschema-cli <COMMAND>
```

Five subcommands are available: `validate`, `bundle`, `dereference`, `canonicalize` and `compare`.

> ⚠️ **Deprecation notice:** The flat invocation `jsonschema-cli schema.json -i instance.json` still works but is deprecated. Migrate to `jsonschema-cli validate schema.json -i instance.json`.

---

## `jsonschema-cli validate` — validate instances

```
jsonschema-cli validate [OPTIONS] [SCHEMA]
```

`SCHEMA` may be `-` to read it from stdin; its relative `$ref`s then resolve against the working
directory. `SCHEMA` may be omitted when every instance names its own schema — see
[Self-describing instances](#self-describing-instances) below.

### Options

| Flag | Description |
|---|---|
| `-i, --instance <FILE>` | Instance(s) to validate (repeatable; `-` reads stdin) |
| `-d, --draft <DRAFT>` | Enforce a specific draft (`4`, `6`, `7`, `2019`, `2020`) |
| `--assert-format` / `--no-assert-format` | Enable/disable `format` keyword validation |
| `--vocabulary <URI>` | Declare support for a vocabulary the meta-schema requires (repeatable) |
| `--output <text\|flag\|list\|hierarchical>` | Output style (default: `text`) |
| `--errors-only` | Suppress successful validations |
| `--offline` | Refuse to fetch remote `$ref` targets |
| `--connect-timeout <SECONDS>` | Connection timeout for remote `$ref` retrieval |
| `--timeout <SECONDS>` | Total HTTP request timeout |
| `-k, --insecure` | Skip TLS certificate verification |
| `--cacert <FILE>` | Custom CA certificate (PEM) |

### Examples

Validate a single instance:
```
jsonschema-cli validate schema.json -i instance.json
```

Validate multiple instances and emit structured output:
```
jsonschema-cli validate schema.json -i a.json -i b.json --output list
{"output":"list","schema":"schema.json","instance":"a.json","payload":{"valid":true,...}}
{"output":"list","schema":"schema.json","instance":"b.json","payload":{"valid":false,...}}
```

### Self-describing instances

Omit `SCHEMA` and each instance is validated against the schema named in its own `$schema`
property — the convention editors follow for `tsconfig.json`, `renovate.json` and friends:

```
jsonschema-cli validate -i tsconfig.json
```

> **Note:** this is *not* JSON Schema's `$schema`, which declares the dialect of a **schema**
> document. Here the file is data, and `$schema` names the schema to validate it against.

- Remote `$schema` URLs are fetched, like remote `$ref`s. `--timeout`, `--connect-timeout`,
  `-k` and `--cacert` apply.
- A relative `$schema` (`"./schema.json"`) resolves against the **instance file**, not the
  working directory. A JSON pointer fragment (`"./schemas.json#/$defs/Config"`) is honored.
- An instance without a usable `$schema` is reported as an error; the remaining instances are
  still validated and the run exits `3`.
- Passing `SCHEMA` explicitly always wins — the instance's `$schema` is then ignored.
- In structured output modes the `schema` field holds the resolved URI, which varies per
  instance.

---

## `jsonschema-cli bundle` — embed external resources

Embeds all external `$ref` and `$dynamicRef` targets into a draft-appropriate container:
- `definitions` for Draft 4/6/7
- `$defs` for Draft 2019-09/2020-12
- For mixed-draft bundles, embedded resources may include both `id` and `$id` for interoperability, and have a `$schema` that names their draft.
- The custom meta-schemas that schemas in the bundle name in `$schema` are embedded too.

A `$ref` stays as written ([Appendix B](https://json-schema.org/draft/2020-12/json-schema-core#appendix-B)), except one that names a resource by a URI other than its `$id`: it points at that `$id`. An embedded Draft 4, 6 or 7 document that is a `$ref` holds it, with the keywords beside it, under `allOf`, and references to those keywords point there. The root gets the `file://` URI of its file as its `$id` when a reference needs it to resolve.

```
jsonschema-cli bundle [OPTIONS] <SCHEMA>
```

### Options

| Flag | Description |
|---|---|
| `--resource <[URI=]FILE>` | Register an external schema resource under `URI`, or under its own `$id` (repeatable) |
| `-o, --output <FILE>` | Write result to file instead of stdout |
| `--offline` | Refuse to fetch references outside `--resource` |
| `--connect-timeout`, `--timeout`, `-k`, `--cacert` | Same as `validate` |

### Examples

With a locally registered resource:
```
jsonschema-cli bundle root.json --resource https://example.com/address.json=address.json
```

Write to file:
```
jsonschema-cli bundle root.json -o bundled.json
```

---

## `jsonschema-cli dereference` — inline `$ref` targets

Replaces each `$ref` with the schema it points to. Circular references are left in place. An output that is too large or nested too deep is an error.

```
jsonschema-cli dereference [OPTIONS] <SCHEMA>
```

Takes the same options as `bundle`.

---

## `jsonschema-cli canonicalize` — reduce a schema to a normal form

Rewrites a schema to a normal form that accepts the same values. `allOf` branches merge into one schema, `$ref` targets are resolved, and a schema proven to accept nothing becomes `false`. Schemas that accept the same values reduce to the same form, so you can compare two outputs directly.

```
jsonschema-cli canonicalize [OPTIONS] <SCHEMA>
```

`SCHEMA` may be JSON or YAML (`.yaml`/`.yml`).

> ⚠️ **Experimental:** canonicalization is experimental and its output may change in minor releases.

### Options

| Flag | Description |
|---|---|
| `--at <POINTER>` | Canonicalize only the subschema at this JSON Pointer |
| `-d, --draft <DRAFT>` | Enforce a specific draft (`4`, `6`, `7`, `2019`, `2020`) |
| `--assert-format` / `--no-assert-format` | Turn `format` validation on or off (default: on for Drafts 4, 6 and 7, off for 2019-09 and 2020-12) |
| `--ignore-unknown-formats` | Treat a `format` without a built-in check as asserting nothing |
| `-o, --output <FILE>` | Write result to file instead of stdout |
| `--offline` | Refuse to fetch remote `$ref` targets |
| `--connect-timeout`, `--timeout`, `-k`, `--cacert` | Same as `validate` |

### Examples

`allOf` branches fold into one constraint set:

```console
$ cat pet.yaml
allOf:
  - type: object
    properties: {name: {type: string}}
    required: [name]
  - type: object
    properties: {age: {type: integer, minimum: 0}}

$ jsonschema-cli canonicalize pet.yaml
{
  "$schema": "https://json-schema.org/draft/2020-12/schema",
  "properties": {
    "age": {"minimum": 0, "type": "integer"},
    "name": {"type": "string"}
  },
  "required": ["name"],
  "type": "object"
}
```

Equivalent schemas share one form. Both `{"const": 1, "type": "integer"}` and
`{"type": "integer", "minimum": 1, "maximum": 1}` canonicalize to:

```json
{"$schema": "https://json-schema.org/draft/2020-12/schema", "const": 1}
```

A schema no value can satisfy collapses to `false`, written `{"not": {}}`:

```console
$ echo '{"type": "integer", "minimum": 10, "maximum": 5}' > empty.json
$ jsonschema-cli canonicalize empty.json
{
  "$schema": "https://json-schema.org/draft/2020-12/schema",
  "not": {}
}
```

A schema the canonical form cannot model exactly is printed unchanged, with exit status 0, so output identical to the input marks it. An error, such as an unresolvable `$ref` or a pointer that selects nothing, prints `error: ...` to stderr and exits with status 3.

### Selecting a subschema

`--at` canonicalizes one subschema in place, so its references into the rest of the document
still resolve:

```console
$ jsonschema-cli canonicalize openapi.yaml --at /components/schemas/Adult
{
  "$schema": "https://json-schema.org/draft/2020-12/schema",
  "properties": {
    "age": {"minimum": 3, "type": "integer"},
    "name": {"type": "string"}
  },
  "required": ["name"],
  "type": "object"
}
```

A leading `#` is accepted, so a `$ref` value can be pasted as-is, and an empty pointer selects the
whole document. A selection that refers to itself keeps the `$defs` it needs.

---

## `jsonschema-cli compare` - detect breaking schema changes

Compares two versions of a schema by the values they accept and reports two kinds of change:

- **narrowing**: the new schema rejects a value the old one accepts
- **widening**: the new schema accepts a value the old one rejects

```
jsonschema-cli compare [OPTIONS] <OLD> <NEW>
```

`OLD` and `NEW` may be JSON or YAML (`.yaml`/`.yml`), and may use different drafts: each is read
under its own. Draft 4 rejects `1.0` as an `integer` and later drafts accept it, so moving such a
schema to a later draft is reported as a widening.

> ⚠️ **Experimental:** the comparison is experimental and its report may change in minor releases.

### Options

| Flag | Description |
|---|---|
| `--fail-on <CHANGE>` | The change that makes the run fail: `narrowing` (default), `widening`, `any` or `none` |
| `--allow-undecided` | Exit with `0` when a change named by `--fail-on` could not be decided |
| `-d, --draft <DRAFT>` | Enforce a specific draft on both schemas (`4`, `6`, `7`, `2019`, `2020`) |
| `--assert-format` / `--no-assert-format` | Turn `format` validation on or off (default: on for Drafts 4, 6 and 7, off for 2019-09 and 2020-12) |
| `--ignore-unknown-formats` | Treat a `format` without a built-in check as asserting nothing |
| `--output <OUTPUT>` | `text` (default), `json`, or `github`: the text report and a GitHub Actions annotation per finding |
| `--resource <[URI=]FILE>` | Register an external schema resource under `URI`, or under its own `$id` (repeatable) |
| `--offline` | Refuse to fetch references outside `--resource` |
| `--connect-timeout`, `--timeout`, `-k`, `--cacert` | Same as `validate` |

Narrowing breaks clients that send data the schema validates, such as request bodies. Widening
breaks clients that read data the schema describes, such as responses. Pick `--fail-on` by which of
the two your schema is for.

### Examples

Making a property required rejects objects the old schema accepted. The report names the part of
the schema responsible and shows the rejected values as a schema:

```console
$ jsonschema-cli compare old.json new.json
narrowed: new.json rejects values old.json accepts
  at new.json#
{
  "$schema": "https://json-schema.org/draft/2020-12/schema",
  "properties": {
    "name": false
  },
  "type": "object"
}
not widened: new.json accepts no value old.json rejects
```

The same report as JSON:

```console
$ jsonschema-cli compare old.json new.json --output json
{
  "narrowed_at": [
    {
      "document": "new",
      "pointer": "",
      "title": null
    }
  ],
  "narrowing": "yes",
  "narrowing_reason": null,
  "narrowing_undecided_at": [],
  "newly_accepted": null,
  "no_longer_accepted": {
    "$schema": "https://json-schema.org/draft/2020-12/schema",
    "properties": {
      "name": false
    },
    "type": "object"
  },
  "widened_at": [],
  "widening": "no",
  "widening_reason": null,
  "widening_undecided_at": []
}
```

`narrowing` and `widening` are `yes`, `no` or `undecided`.

Each `at` line is a JSON Pointer to a part whose change alone narrows or widens the schema: the
root's own keywords, one entry of `$defs` or `definitions`, or one alternative of an entry's `oneOf`
or `anyOf`. A removed alternative is located in the old document. A location shows the subschema's
`title`, so giving alternatives a `title` names them in reports:

```console
$ jsonschema-cli compare old.json new.json
narrowed: new.json rejects values old.json accepts
  at new.json#/$defs/Leaf
  at old.json#/$defs/Node/oneOf/2 (Note)
```

`undecided at` marks a changed part the tool could not decide, with the reason on the
next line. In the JSON report each entry of `narrowing_undecided_at` and `widening_undecided_at`
holds it as `reason`.

In GitHub Actions, compare the schema with the one on the base branch and annotate the run with
each change:

```yaml
- run: |
    git show "origin/${{ github.base_ref }}:schema.json" > old.json
    jsonschema-cli compare old.json schema.json --output github
```

A change the tool cannot decide is reported as `undecided`, with the reason on the next line. It
fails the run when `--fail-on` names that change, unless `--allow-undecided` is set:

```console
$ jsonschema-cli compare old.json new.json
undecided: new.json may reject values old.json accepts
  reason: found no value old.json accepts and new.json rejects, but could not prove there is none
```

A schema with keywords that are not supported gives `undecided` too:

```console
$ jsonschema-cli compare old.json new.json
undecided: new.json may reject values old.json accepts
  reason: old.json cannot be compared: it uses keywords that are not supported, at #
```

## Output formats (`validate`)

| Mode | Description |
|---|---|
| `text` (default) | `<file> - VALID` or `<file> - INVALID. Errors: …` |
| `flag` | `{"valid": true/false}` per instance (ndjson) |
| `list` | Flat list of annotations/errors (ndjson) |
| `hierarchical` | Nested structure following schema hierarchy (ndjson) |

Structured modes emit newline-delimited JSON records:
```json
{"output":"list","schema":"schema.json","instance":"instance.json","payload":{...}}
```

The top-level record keys are stable: new releases may add keys, but never remove, rename, or
change the meaning of an existing one. Ignore unknown keys when parsing.

## Exit Codes

- `0` — all instances valid (or no instances provided); for `compare`, no change `--fail-on` names
- `1` — one or more instances invalid, or the schema invalid when validated alone; for `compare`,
  a change `--fail-on` names
- `2` — invalid command-line usage
- `3` — an error prevented a verdict: unreadable or unparsable input, a schema that fails to
  build, an unresolvable reference. Wins over `1` when both occur in one run.
- `4` — `compare` could not decide a change `--fail-on` names

Errors go to stderr; verdicts and structured records go to stdout.

## License

This project is licensed under the MIT License.
