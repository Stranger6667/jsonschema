# Changelog

## [Unreleased]

### Added

- `json::JsonNumber::written_digits` for custom number types that keep numbers as they are written.

### Performance

#### Building a validator

- Building a validator up to 7% faster, most for schemas with many keywords.
- Building a validator up to 20% faster for small schemas such as `true` or `{"type": "string"}`, where most of the time is the fixed cost of a build.
- Building a validator up to 3x faster for schemas with `unevaluatedProperties` or `unevaluatedItems` and definitions that refer to each other in a loop.
- Building a validator up to 2% faster for schemas with `enum`.
- Building a validator for a `pattern` with many control character escapes, such as `\cA`, in time proportional to its length instead of the square of that length.

#### `Registry`

- Building a `Registry` in time proportional to the number of its documents instead of the square of that number.
- Building a validator with a shared `Registry` in time independent of the number of documents in it.
- Building a `Registry` of many documents about 17% faster.

#### Validation

- `evaluate` up to 17x faster, with less memory, for `contains` that rejects most items and for `if` that rejects the instance.
- First `is_valid` call for `allOf` in time proportional to the number of properties its branches declare instead of the square of that number.
- `uniqueItems` in time proportional to the number of items instead of its square for numbers that round to the same `f64`, with the `arbitrary-precision` feature.
- Validation up to 10x faster for recursive schemas where many definitions check the same string or number.
- `multipleOf` with a fractional divisor up to 7x faster, and up to 70x faster with the `arbitrary-precision` feature.
- `const`, `enum` and numeric bounds with fractions up to 20x faster with the `arbitrary-precision` feature.
- Validating JSON text up to 18x faster on objects checked against `required` with more than 16 names.
- `evaluate` up to 10% faster, with up to 59% fewer allocations, for schemas with `properties`.

#### Canonicalization

- `CanonicalSchema::covers` up to 190x faster for schemas with a long `enum`.
- `CanonicalSchema::covers` up to 2x faster for strings with several `pattern`s in a `oneOf` of objects, such as password rules.
- `canonicalize` up to 8x faster for `anyOf` with many separate ranges of numbers, string lengths or array lengths.
- `CanonicalSchema::intersect` and `CanonicalSchema::subtract` up to 800x faster for an object with many properties and a `not` over many required keys.
- `CanonicalSchema::union` up to 140x faster for an object with many properties and a `not` over many required keys.
- `canonicalize` up to 5% faster and `PreparedDocument::canonicalize_at` up to 20% faster for documents with many recursive `$ref`s.
- `canonicalize` with up to 3x lower peak memory use for schemas with thousands of nested or listed `allOf` branches.
- `canonicalize` up to 9x faster for long chains of `$ref`s between schemas that each have `unevaluatedProperties` or `unevaluatedItems`.
- `canonicalize` up to 14x faster for `anyOf` of objects that share many properties.
- `PreparedDocument::canonicalize_at` up to 20% faster when reading many subschemas of one document with many `$ref`s.
- `PreparedDocument::canonicalize_at` up to 11% faster and `CanonicalSchema::subtract` up to 14% faster for schemas with recursive `$ref`s.

### Changed

- **BREAKING**: `ValidationErrorKind::Not` to hold its schema as `Arc<Value>`, shared with the validator instead of copied per error. Code that needs an owned `Value` has to clone it.

### Fixed

- **CLI**: `jsonschema-cli validate` stopping at the first instance that cannot be read or parsed, leaving the instances after it unchecked.
- **CLI**: `--output` of `bundle`, `dereference` and `canonicalize` replacing a symbolic link, device or pipe with a regular file instead of writing to it.

#### Keywords

- `hostname` rejecting Punycode labels with an uppercase or mixed-case `xn--` prefix, such as `Xn--bcher-kva.example`, in Draft 7 and later.
- `hostname` accepting Punycode labels that decode to a label with `--` in the 3rd and 4th positions, such as `xn--aa---o47jg78q`, in Draft 7 and later.
- Valid `pattern` with a lookaround, an unescaped `]` and a control character escape, such as `(?=])\cA`, rejected as an invalid regular expression.
- Schemas with a non-string in a `required` of two names behind a reference building without an error when `properties` is also present.
- Schemas with a non-schema `items`, an empty `allOf`, `anyOf`, `oneOf` or `type`, or a `multipleOf` of zero or less behind a reference building without an error.
- Built-in `properties` and `patternProperties` applied beside `additionalProperties` when a custom keyword replaces them.
- `validate` naming only the first of several unexpected properties in the error for `additionalProperties: false`.
- Valid objects rejected when a `required` behind a `$ref` lists the same name twice.

#### Numbers

- Wrong results for numbers past `f64` range or precision in `const`, `enum`, `uniqueItems`, `type: integer`, `multipleOf` and numeric bounds when another crate in the build enables `serde_json/arbitrary_precision` while the `arbitrary-precision` feature is off.
- `canonicalize` rounding numbers past `f64` range or precision when another crate in the build enables `serde_json/arbitrary_precision` while the `arbitrary-precision` feature is off.
- `canonical::json::to_string` writing equal numbers, such as `1.0` and `1`, differently when another crate in the build enables `serde_json/arbitrary_precision` while the `arbitrary-precision` feature is off.
- Wrong results for `Jsonb` numbers past `f64` precision in `const`, `enum`, `multipleOf` and numeric bounds without the `arbitrary-precision` feature.
- Size keywords such as `maxLength` failing to build for a value past `f64`, such as `1e400`, with the `arbitrary-precision` feature.
- Draft 4 `type: integer` accepting floats between 2^63 and 2^64, such as `1e19`, without the `arbitrary-precision` feature.

#### Recursive schemas and instances

- Stack overflow during validation for schemas with `unevaluatedProperties` that refer back to themselves through `not` inside `if`.
- Stack overflow when building a validator for schemas with long chains of definitions under `unevaluatedProperties` or `unevaluatedItems`.
- Stack overflow in `Pyo3` and `Magnus` validators with `unevaluatedProperties` or `unevaluatedItems` on an instance that contains itself.
- Wrong results and exponential validation time in `Pyo3` and `Magnus` validators for recursive schemas on an instance that contains itself.
- Panic during validation for schemas with `unevaluatedProperties` and recursive references under `patternProperties`.

#### Exponential time and high memory use

- Exponential validation time for nested schemas that each check the same value with `unevaluatedProperties` or `unevaluatedItems`.
- Exponential validation time for schemas where many `$ref`s lead to the same definition.
- Slow validation and high memory use for deeply nested schemas that each have `unevaluatedProperties` or `unevaluatedItems`.
- Exponential time when building a validator for schemas with many `$id` documents that refer to each other.
- Exponential validation time and memory use for schemas with `unevaluatedProperties` where many `$ref`s lead to the same definition with `patternProperties`.
- Exponential time and memory use in canonicalization for some schemas where many `$ref`s lead to the same definition.
- Exponential time in `CanonicalSchema::satisfiability` and slow `canonicalize` for schemas with many levels of definitions that combine `additionalProperties` and `not`.
- Memory use growing with the square of the depth when building a validator for nested `not`.
- Slow build and high memory use for schemas where many definitions with `unevaluatedProperties` or `unevaluatedItems` refer to each other.
- Memory use growing with the square of the number of `allOf`, `anyOf` or `oneOf` branches when building a validator for branches with the same `$ref`.
- Memory leak for some schemas with `$ref` cycles at the end of long chains of definitions under `unevaluatedProperties` or `unevaluatedItems`.
- Exponential validation time for nested arrays and objects when the schema of each level has `unevaluatedProperties` or `unevaluatedItems`.
- Exponential validation time for nested arrays that `unevaluatedItems` rejects when its subschema has `unevaluatedItems` too.
- Errors of nested `anyOf` and `oneOf` keeping a copy of the instance for every level.

#### Instances held as Python and Ruby objects

- `KeyboardInterrupt` and `SystemExit` raised by an `Enum` member's `value` or by a key comparison replaced by another error or ignored in `Pyo3` validators.
- Items and properties skipped without an error in `Pyo3` validators when a custom keyword or format changes the size of the `list` or `dict` being read.
- Values of unsupported types ignored by `const`, `enum` and `uniqueItems` in `Magnus` validators.
- Strings in other encodings than UTF-8 read as UTF-8 in `Magnus` validators.
- Error for arrays and hashes nested exactly to the depth limit in `Magnus` validators.
- Numbers past `f64` range read as `0` in `Pyo3` and `Magnus` validators without the `arbitrary-precision` feature.
- Floats from 2^53 up not equal to the integer they hold in `Pyo3` and `Magnus` validators when another crate in the build enables `serde_json/arbitrary_precision` while the `arbitrary-precision` feature is off.

#### References

- `$ref` failing to resolve a JSON Pointer whose leading `/` is percent-encoded as `%2F`.
- `dereference` output failing to build when a keyword that a circular `$ref` overrides in Draft 4, 6 or 7 refers to a schema that is only in another such keyword.
- `$ref` failing to resolve when the base URI has a fragment.

#### Custom meta-schemas

- Custom meta-schema in `jsonSchemaDialect` of an Open API document having no effect.
- Schema Objects of an Open API document read as Draft 2020-12 when their custom `$schema` builds on another draft.
- Vocabularies of a custom `$schema` ignored for a `$ref` to a location below an unknown keyword.
- `Unknown vocabulary` error for Draft 4, 6 and 7 schemas when their custom meta-schema has a `$vocabulary`, which these drafts do not define.
- Schemas read as Draft 2020-12 when their custom meta-schema has no `$schema` and the registry gives it another draft.
- Retrieval of the meta-schema for `$schema` that names a known draft by another URI, such as `https://json-schema.org/draft-07/schema`.
- `meta` functions failing or rejecting valid schemas when `$schema` names a meta-schema embedded in the checked schema.
- `meta` functions with a registry failing for `$schema` that names a part of a draft, such as `https://json-schema.org/draft/2020-12/meta/validation`.
- `meta` functions rejecting valid subschemas whose custom meta-schema has to be retrieved, in a schema that has a custom meta-schema itself.
- `ValidationOptions::meta_validator_for` rejecting valid subschemas whose custom meta-schema has to be retrieved.

#### `evaluate`

- `$comment` and `$vocabulary` reported as annotations by `evaluate`.
- Wrong `evaluate` annotations for `items`, `prefixItems` and `additionalItems` that apply to no item.
- Output units for `$recursiveRef` in Draft 2020-12 from `evaluate` of validators generated by `#[jsonschema::validator]`.

#### Missing output units or annotations in `evaluate`

- For `uniqueItems: false`.
- For an unknown `format` when formats are validated.
- For numbers with a registered number format when formats are not validated.
- For `contentEncoding` and `contentMediaType` in Draft 7.
- For keywords that the draft or the vocabularies in use do not define.

#### `#[jsonschema::validator]`

- `#[validator]` validators accepting invalid values for Draft 2019-09 schemas with `$recursiveAnchor` in a subschema beside `unevaluatedProperties` or `unevaluatedItems`.
- `Pyo3` and `Magnus` validators failing to compile for Draft 2019-09 schemas with `$recursiveAnchor` and `unevaluatedProperties` or `unevaluatedItems`.
- `#[jsonschema::validator]` ignoring a non-string `contentEncoding` or `contentMediaType` in Draft 2019-09 and later instead of failing the build.
- `#[jsonschema::validator]` ignoring a non-boolean `exclusiveMinimum` or `exclusiveMaximum` in Draft 4 instead of failing the build.
- `#[jsonschema::validator]` accepting a number that only rounds to the integer `const` or `enum` of a `oneOf` branch, such as Python's `Decimal("1.00000000000000000000001")` for `1`.
- `#[jsonschema::validator]` building without an error for an invalid `type` beside keywords such as `items` or `minLength`.

#### Canonicalization

- Panic in `CanonicalSchema::covers` for some schemas with nested `not` and `$ref`s.
- Wrong `CanonicalSchema::covers` and `canonicalize` results for some `oneOf`s of overlapping objects and Draft 4 `integer`s.
- Stack overflow in `CanonicalSchema::intersect`, `union`, `subtract` and `negate` for some recursive schemas.
- Stack overflow in `canonicalize` for `unevaluatedProperties` or `unevaluatedItems` beside a long chain of `$ref`s.
- `canonicalize` and `CanonicalSchema::intersect` output changing when canonicalized again, for unions of objects whose properties are `$ref`s.
- Two branches per property instead of one in `canonicalize` output for a `not` over an object with 60 or more required `$ref` properties.
- `canonicalize` writing out a `$ref` beside a `not` that excludes none of its values.
- `CanonicalSchema::satisfiability` answering `Unknown` instead of `No` for a `$ref` to a recursive definition beside a `type` that the definition does not accept.
- `CanonicalSchema::satisfiability` answering `Unknown` instead of `Yes` for some arrays with both `uniqueItems` and `contains`.
- `canonicalize` keeping the keywords of a schema that accepts no value because its root and a definition require each other.
- `CanonicalSchema::satisfiability` and `CanonicalSchema::covers` answering `Unknown` for some schemas with `not`, including the difference of two recursive schemas.
- Definite `CanonicalSchema::covers` and `subtract` results that depend on a `format` without a checker.
- `PreparedDocument::always_valid` listing `additionalItems` in Draft 2020-12, which ignores it.
- `canonicalize` leaving a whole document unsimplified when merging a recursive definition takes it off its reference cycle.
- `canonicalize` leaving a whole document unsimplified when a recursive definition accepts every value or none through a `$ref` beside it in `allOf`.

#### `canonicalize` keeping a document `Raw`

- For `$recursiveRef`, `$recursiveAnchor`, `$dynamicRef` and `$dynamicAnchor` in drafts that ignore them.
- For a `$ref` and a `$dynamicRef` that name one `$dynamicAnchor` but lead to different schemas.
- For a `not`, `oneOf` or `if` that cannot be rewritten without it, such as `{"not": {"const": [1]}}`.
- For `unevaluatedProperties` and `unevaluatedItems` with a schema without keywords, such as `{}`, beside `dependencies`, `$dynamicRef` or `$recursiveRef`.
- For `unevaluatedProperties` and `unevaluatedItems` beside many `$ref`s that lead to the same definition.

#### `PreparedDocument::unsatisfiable`

- Leaving out subschemas that accept no value because a recursive definition requires itself.
- Leaving out subschemas that accept no value because a recursive definition requires itself through a `$ref` beside it in `allOf`.
- Leaving out a `$ref` beside a `$dynamicRef` or `$recursiveRef` when no value satisfies both.
- Leaving out a `not` directly under another `not`.
- Leaving out subschemas of a schema that has no canonical form and changes nothing where it is.
- Listing `contentSchema` beside a `$ref`, `unevaluatedProperties` or `unevaluatedItems`, and `additionalItems` there without an array in `items`.
- Naming keywords and subschemas in the reasons that accept every value, such as `uniqueItems: false`.
- Naming keywords in the reasons, and in those of `PreparedDocument::unsatisfiable_branches`, for a type that another keyword rules out, such as `maxItems` beside `type: object`.
- Naming keywords in the reasons because of an `unevaluatedProperties` or `unevaluatedItems` that the draft ignores.
- Leaving `type` out of the reasons for number keywords beside `type: integer`.

#### `CanonicalSchema::covers` answering `Unknown` instead of `No`

- For a `not` over a `oneOf` of objects with several required keys.
- For a schema that refers to itself under many properties.
- For a `oneOf` of objects and strings with many `pattern`s.
- For `patternProperties` whose patterns match different keys.
- For a `$ref` combined with other keywords in a recursive schema.
- For a `oneOf` of objects that forbid some properties.

## [0.68.0] - 2026-12-27

### Added

- `Draft::id_of`, `Draft::anchor_location` and `Draft::anchor_locations` for reading the identifier of a schema and finding the subschemas that declare anchors.
- `Draft::subresource_locations` for finding the direct subschemas of a schema with their JSON Pointers.
- `ValidationError::with_source` for attaching the error that caused a validation error, such as one from a custom keyword.
- `formats` module with the built-in `format` checks, for registering one with `ValidationOptions::with_format` in a draft that does not define the format.
- `CanonicalizeOptions::with_custom_format` and `CanonicalizeOptions::with_custom_number_format` for naming the formats that a validator reads with custom checks.
- `PreparedDocument::always_valid` and `PreparedOpenApi::always_valid` for finding the subschemas and keywords of a document that accept every value.
- `canonical::PreparedOpenApi::unsatisfiable` for finding the subschemas of an Open API document that accept no value.
- `canonical::PreparedDocument::unsatisfiable_branches` and `canonical::PreparedOpenApi::unsatisfiable_branches` for why each branch of an `anyOf` or `oneOf` accepts no value.

### Changed

- **BREAKING**: `canonical::StringView` to carry `encoded_contents`, the media types a string must have once decoded from its `contentEncoding`. Patterns that list its fields need the new one or `..`.
- **BREAKING**: `ReferencingError` to have `DereferencedSchemaTooLarge` and `DereferencedSchemaTooDeep` variants. Exhaustive matches on it need the new variants or `_`.
- Invalid `pattern` in a Draft 4, 6 or 7 document to be an error of `PreparedDocument::canonicalize`, `canonicalize_at` and `unsatisfiable` instead of `CanonicalizeOptions::prepare`.

### Fixed

- Missing `contains` annotation in Draft 2020-12 for valid arrays without a matching item.
- Process abort when validating from the destructor of a thread-local while its thread exits.
- `JsonText::parse` reserving up to 8 times as much memory as a large document takes.
- **CLI**: `jsonschema-cli validate --draft` without an instance checking the schema against the meta-schema that `$schema` names instead of the given draft.
- **CLI**: Panic when the schema is read from a pipe, such as `/dev/stdin` or `<(...)`.

#### Keywords

- `anyOf` and `oneOf` giving wrong results when a branch has another `$schema` than the schema around it.
- `evaluate` leaving out `if` and the annotations of its subschema when the schema has neither `then` nor `else`.
- Schemas with an unresolvable `$ref` or an invalid `pattern` under `if` building without an error when they have neither `then` nor `else`.
- `contains` errors located at `maxContains` when no item of the array matches.
- `unevaluatedProperties` and `unevaluatedItems` treating members as evaluated by keywords that the draft of a subschema ignores, such as `properties` beside `$ref` in Draft 7.
- Custom keywords named `then`, `else`, `minContains`, `maxContains`, `contentMediaType`, `contentEncoding`, or Draft 4 `exclusiveMinimum` and `exclusiveMaximum`, not replacing the built-in ones.
- `pattern` and `patternProperties` treating non-ASCII letters as word characters at `\b` and `\B` with the `regex` engine.
- `patternProperties` annotation repeating a name that several patterns match.
- `multipleOf` with a divisor above 2^53 giving wrong results for large `Jsonb` numbers, such as `1e30`, without the `arbitrary-precision` feature.
- Schemas with a value of the wrong type for `uniqueItems`, `propertyNames`, `contentMediaType`, `contentEncoding` or Draft 4 `exclusiveMinimum` and `exclusiveMaximum` building without an error when only a `$ref` reaches them.
- Missing expected type and wrong schema location in the error for `properties` that is not an object when `additionalProperties` is beside it and only a `$ref` reaches them.
- `propertyNames: false` reporting one `falseSchema` error for the whole object instead of a `propertyNames` error for each name.
- `evaluate` leaving out `additionalProperties`, `items`, `additionalItems` and `propertyNames` when their subschema is `true`.
- `evaluate` leaving out the annotations of `unevaluatedProperties` and `unevaluatedItems`, and both keywords when their subschema is `true`.

#### Recursive schemas and instances

- Validation hanging or running out of memory when a Python or Ruby instance contains itself more than once.
- Stack overflow in the meta-schema check of a Python or Ruby schema that contains itself.
- `is_valid` accepting an instance that `validate` rejects, and `validate` and `iter_errors` reporting wrong errors, when schemas refer to each other on one instance, such as through `allOf` or `oneOf`.
- `is_valid`, `validate` and `iter_errors` taking exponential time on a valid instance when schemas refer to each other through `allOf`.
- `unevaluatedProperties` and `unevaluatedItems` rejecting a valid instance when two schemas refer to each other or a Python or Ruby instance contains itself.
- `anyOf` and `oneOf` taking exponential time to build when schemas refer to each other through `allOf`.
- `iter_errors` and `evaluate` repeating the errors of a schema whose `$recursiveRef` leads to itself.

#### Drafts and custom meta-schemas

- Schemas, subschemas and referenced documents with a custom meta-schema being read as Draft 2020-12 instead of the draft the meta-schema builds on.
- Schemas failing to build when the retriever has their custom meta-schema and the registry does not.
- Schemas with an Open API 3.1 or 3.2 dialect as their `$schema`, such as `https://spec.openapis.org/oas/3.1/dialect/base`, failing to build when the dialect cannot be retrieved.
- Relative `$ref` failing to resolve in a custom meta-schema loaded from a file or URL.
- Circular custom meta-schemas from a retriever accepted, with keywords ignored, instead of raising an error.
- Keywords ignored in a subschema with its own `$schema` when the schema around it has a custom meta-schema of the same draft that turns their vocabulary off.
- Unknown required vocabularies accepted in the meta-schema of a subschema.
- `contains`, `minContains` and `maxContains` ignored in a subschema whose `$schema` cannot be retrieved.
- Meta-schema validation checking a subschema by the draft of the schema around it instead of its own `$schema`.
- `$ref` reading a schema under an unknown keyword by the draft of the schema around it instead of its own `$schema`.

#### References

- `$ref` to an anchor in Draft 4, 6 or 7 leading to a schema whose `id` or `$id` the draft ignores because of a `$ref` beside it.
- `$ref` accepting an array index with a leading `0` or `+`, such as `#/allOf/01`.
- Relative `$ref` under `items` or `dependencies` resolving against the `$id` of an object that is not a schema, before Draft 2020-12.
- References resolving against a URI with the directory of the root schema's relative `$id` written twice when no base URI is given. If you register resources under such a URI, write the directory once.
- References leading to the wrong document when two different documents have the same `$id` or the `$id` of one is the URI of the other. A reference that names such a URI is an error: give each document its own.
- Empty `$ref` and `$dynamicRef` accepting every value instead of leading to their own document.
- `$dynamicRef` failing to build when its target has a relative `$id` ending in `/`, or when no `$ref` names the external document or meta-schema it leads to.
- `$recursiveRef` in a `$ref` cycle leading to the wrong schema when the cycle enters a resource with `$recursiveAnchor: true`.
- `$recursiveRef` leading to a resource of another draft with `$recursiveAnchor: true`, which only Draft 2019-09 defines.
- `Registry::resolver` failing to look up local references when its base URI ends with `#`.
- `ValidationOptions::build_at` and the `meta` module finding the wrong resource, or none, when given the URI of a resource with a relative `$id`.

#### `$ref` failing to build

- When its target references an external resource and is under a keyword that holds no subschemas, such as `components`, in an object with its own `$id`.
- When its target is under a keyword that holds no subschemas, and a reference inside the target or another `$ref` into the same document names an `$anchor` or `$id` in it.
- When it leads into a retrieved document whose `$id` differs from its URI, and the target references another external resource.
- In a Draft 4, 6 or 7 schema whose `id` or `$id` is a URI with a fragment.
- When its target is in `dependencies` in Draft 2020-12.

#### Retrieval

- `$ref` failing with `error sending request` when the server closes a connection kept from an earlier request.
- `timeout` in `HttpOptions` restarting for the response body instead of covering the whole request.
- **CLI**: `jsonschema-cli validate` without an instance fetching a custom meta-schema despite `--offline`, and ignoring `--timeout`, `--connect-timeout`, `-k` and `--cacert` for it.

#### `bundle`

- Failing to resolve a relative `$ref` below a Draft 4 `id` when the root schema uses a later draft.
- Losing the draft that a registry gives to a document without `$schema`, or that a subschema with its own `$id` takes from its document.
- Leaving out a document when the `$ref` to it is under a keyword that holds no subschemas, such as `components`, and is reached through another `$ref`.
- Leaving out documents referenced under `dependencies` in Draft 2019-09 and later.

#### `bundle` output failing to build

- For a relative `$ref`, or a `$ref` to the root schema, when only the options give the base URI.
- For a `$ref` to a resource whose `id` or `$id` is only a fragment or not a string.
- For an embedded Draft 4, 6 or 7 document that is itself a `$ref`.
- For a schema with a custom meta-schema.
- For a schema with a definition already named after the URI of a referenced document or its anchor.

#### `dereference`

- Returning a schema nested too deep to use, instead of an error, when each of many definitions nests the next one.
- Leaving references beside a circular `$ref` in place.
- Repeating a `title` or `description` beside a `$ref` on nested values when the referenced schema is circular and has its own `$id`.
- Leaving a non-circular `$ref` in place when the referenced schema has its own `$id` and a definition at the pointer in that `$ref`.
- Inlining a circular schema one extra time when references to it are written differently.
- Running out of memory instead of returning an error when definitions refer to each other many times.
- Inlining a schema from another draft without its `$schema`.
- Giving output that fails to build when a Draft 4 schema refers to a `true` or `false` schema from a later draft.
- Reading a subschema by the draft of the schema around it instead of its own `$schema`.
- Overflowing the stack or hanging when definitions form a long chain of references.
- Dropping `definitions` beside a Draft 4, 6 or 7 `$ref` when the referenced schema has its own.
- Leaving references under `dependencies` in place in Draft 2019-09 and later.
- Changing where a `$dynamicRef` or `$recursiveRef` in a referenced schema leads.
- Giving output that fails to build or accepts other values when a circular `$ref` leads below a keyword beside a Draft 4, 6 or 7 `$ref`.
- Giving output that accepts other values when a circular `$ref` leads below an `id` that Draft 4 ignores, such as one under `$defs`.
- Changing where a circular `$ref` leads when a referenced schema has an anchor.
- Changing which `allOf` branch a circular reference leads to when a `$ref` is beside the `allOf`.
- Failing or inlining the wrong schema when a referenced schema has its own `$id` and holds a relative reference.
- Failing, or giving output that fails to build, when the base URI is a URN and a referenced schema has a relative `$id`.

#### Validator maps

- `validator_map_for` leaving out the root schema instead of failing when its `$ref` does not resolve.
- `ValidationOptions::build_map` ignoring the draft set with `with_draft` for the root schema.
- `Validator::draft` of an entry with its own `$schema` returning the draft of the root schema.

#### Errors

- Names rejected by `propertyNames` left unmasked in the messages of masked errors.
- Absolute keyword location and `evaluate` output of errors naming a place that does not exist when a long chain of `$ref` leads into a subschema with its own `$id`.
- Absolute keyword location and `evaluate` output of errors from a Draft 4 boolean `exclusiveMinimum` or `exclusiveMaximum` naming the limit beside it.
- Missing absolute keyword location and wrong instance path of the error for a regex match that reaches the backtrack limit.
- Absolute keyword location and `evaluate` output of `contentEncoding` errors naming `contentMediaType` in Draft 7 schemas with both.
- Empty property names dropped, and names such as `01` or `+1` listed as array indices, by `Location::iter`, `Location::segments` and `IntoIterator` for `&Location`.
- Numeric property names listed as array indices in error paths and in the schema path passed to custom keywords.

#### `#[jsonschema::validator]`

- Reading a schema with a custom meta-schema as Draft 2020-12 instead of the draft the meta-schema builds on.
- Stack overflow on recursive schemas with `unevaluatedProperties` or `unevaluatedItems`.
- Stack overflow in `Pyo3` and `Magnus` validators on an instance that contains itself.
- Stack overflow or wrong results when the root schema or a `$ref` target has its own `$id`.
- Wrong results from `unevaluatedProperties` and `unevaluatedItems` when a subschema beside them has another `$schema`.
- Wrong results from `unevaluatedProperties` and `unevaluatedItems` beside a recursive `$ref` inside `contains`, `unevaluatedProperties` or `unevaluatedItems`.
- Extra `unevaluatedProperties` error for properties that `additionalProperties: false` beside it rejects.
- Applying `not` beside a `$ref` in a Draft 7 branch of a schema with `unevaluatedProperties` or `unevaluatedItems`.
- Applying `minContains` and `maxContains` when the meta-schema leaves out the validation vocabulary.
- `evaluate` accepting values that a custom keyword with `/` or `~` in its name rejects.
- `evaluate` accepting values that `is_valid` rejects when a regex match reaches the backtrack limit.
- Ignoring `format` when `propertyNames` has a `$ref` into a schema with another `$schema`.
- `validate` returning a different first error for later instances once a regex match reaches the backtrack limit.
- Error naming `then` or `else` instead of `if` when a regex match in a recursive schema reaches the backtrack limit.
- `const`, `enum`, `uniqueItems` and numeric keywords in `Pyo3` validators giving wrong results for integers longer than `sys.get_int_max_str_digits()`.
- Slower validation of all later instances once a regex match reaches the backtrack limit.
- Values of unsupported types accepted by `minLength` and `maxLength`, and rejected as another type by `type: number`, instead of raising an error in `Pyo3` and `Magnus` validators.

#### Canonicalization

- `canonicalize` returning a `string` schema instead of `false` when a `pattern` under `not` matches every string the `pattern` beside it matches.
- `canonicalize` writing two definitions for a referenced schema that refers to itself with `#`.
- `canonicalize` returning a schema that rejects valid values for `unevaluatedProperties` or `unevaluatedItems` beside an `if` with its own `if`, `anyOf`, `oneOf` or `dependentSchemas`.
- `canonicalize` losing the draft of a schema embedded under `$defs` before Draft 2019-09.
- `canonicalize` with a registry, and `jsonschema-cli compare`, failing on an unknown `$schema`.
- `canonicalize` and `PreparedDocument::unsatisfiable` resolving references against the wrong URI when a base URI is given and the root schema has an `$id`.
- `canonicalize` returning a schema that rejects valid values for an `anyOf` of objects with a `format` it cannot check.
- `CanonicalSchema::negate` and `CanonicalSchema::subtract` returning a wrong schema for strings with a `format` that two drafts check differently, such as `hostname`.
- `CanonicalSchema::subtract` losing `contentEncoding` and `contentMediaType` between a Draft 7 schema and one of an earlier draft.

#### `canonicalize` keeping a document `Raw`

- For Draft 7 `contentMediaType` beside `contentEncoding`.
- For Draft 7 `contentEncoding` or `contentMediaType` under another draft.
- For a custom meta-schema in the registry that keeps the vocabularies of its draft.
- For a Draft 2019-09 schema with an empty `$recursiveRef`.

#### `canonicalize` keeping redundant keywords

- For a `contains` with `minContains` or `maxContains` that another `contains` of the same array implies.
- For a `pattern` that another `pattern` of the same schema implies.
- For an `anyOf` branch whose `pattern`, or `pattern` under `not`, accepts only strings another branch accepts.

#### `CanonicalSchema::covers` answering `Unknown` instead of `No`

- For a `maxContains` whose `contains` is wider than in the schema passed to `covers`.
- For a `pattern` that misses a string the other schema's `pattern` matches.
- For a schema that refers to its own root with `"$ref": "#"` or a `$dynamicRef`, compared with one that does not.

#### `CanonicalSchema::covers` answering `Unknown` instead of `Yes`

- For a `maxContains` whose `contains` is narrower than in the schema passed to `covers`, or a `minContains` whose `contains` is wider.
- For a `pattern` that matches every string the other schema's `pattern` matches.

#### `PreparedDocument::unsatisfiable`

- Leaving out subschemas that accept no value in schemas with `unevaluatedProperties`, `unevaluatedItems`, several `if`/`then` branches on one property or keywords beside a `$ref`.
- Leaving out subschemas that accept no value because of what their `$ref` leads to, when the document has a recursive definition or accepts the same values with those subschemas removed.
- Listing subschemas that accept values, when a `$dynamicRef` or `$recursiveRef` leads to different schemas depending on the references followed to reach it.
- Naming wrong or too few keywords in the reasons for schemas with `unevaluatedProperties`, `unevaluatedItems` or several `if`/`then` branches on one property.
- Naming a reference that leads back to the same subschema in the reasons instead of the keywords that conflict.
- Naming keywords in the reasons that the draft ignores.

### Performance

- `canonicalize` up to 30% faster for an `anyOf` of objects with thousands of `required` keys.
- `canonicalize` up to 5x faster, with up to 6x lower peak memory, for an object schema beside `not` with a closed object of many properties.
- `CanonicalSchema::satisfiability` up to 50x faster, with up to 140x lower peak memory, for an object schema beside `not` with a closed object of many properties.
- `CanonicalSchema::covers` and `CanonicalSchema::subtract` up to 130x faster for string `enum`s with many values.
- `PreparedDocument::unsatisfiable` up to 100x faster for long chains of definitions that only reference the next one.
- `PreparedDocument::unsatisfiable` and `PreparedDocument::unsatisfiable_branches` up to 35% faster for a `oneOf` of object branches that overlap.
- `PreparedDocument::unsatisfiable` and `PreparedDocument::unsatisfiable_branches` up to 9% faster for a `oneOf` of wide object branches that overlap.

## [0.67.0] - 2026-12-20

### Added

- **SQLite**: `jsonschema-sqlite` package on PyPI for loading the extension from Python.
- **SQLite**: `jsonschema-sqlite`, a SQLite extension for validating JSON in queries and `CHECK` constraints.
- `referencing::OpenApi` for adding an Open API document to a `Registry`, which resolves references to an `$id` or `$anchor` declared in its Schema Objects and to its `$self`.
- `canonical::CanonicalizeOptions::prepare_openapi` for canonicalizing the Schema Objects of an Open API document.
- `canonical::PreparedOpenApi::resolver` for resolving references written in a prepared Open API document.
- `ValidationOptions::build_at` for building a validator for the schema at a JSON Pointer of a resource, such as a Schema Object of an Open API document.
- `openapi` and `openapi_path` entries in `resources` of `#[jsonschema::validator]` for Open API documents.
- `pointer`, `openapi` and `openapi_path` attributes of `#[jsonschema::validator]` for generating a validator for the schema at a JSON Pointer of a document, such as a Schema Object of an Open API document.
- `canonical::CanonicalizeOptions::should_ignore_unknown_formats` for reading a `format` without a built-in check as an annotation.
- **CLI**: `--ignore-unknown-formats` for `jsonschema-cli canonicalize` and `jsonschema-cli compare`.

### Fixed

#### Keywords

- `anyOf` and `oneOf` skipping a branch whose custom `not` keyword accepts the value.
- `uniqueItems` overflowing the stack on deeply nested items.
- `minimum`, `maximum`, `exclusiveMinimum` and `exclusiveMaximum` comparing through `f64` with `arbitrary-precision` for instances or limits written with a fraction or exponent.

#### `pattern` and `patternProperties`

- Failing to build on ECMA 262 empty classes (`[]`, `[^]`) and surrogate escapes, a pair (`\uD83D\uDE00`) or a lone one (`\uD800`), which no Rust string holds and so matches nothing.
- `should_validate_formats(false)` builds of Draft 4, 6 and 7 schemas failing on a `pattern` that nothing applies.
- Failing to build on a quantified group that matches only the empty string, such as `(?:)?` or `(?:(?=a))*`.
- Failing to build or matching wrong characters when a class range ending in an escape such as `\x7A` is followed by a doubled hyphen (`[a-\x7A--a]`).
- Matching wrong characters or failing to build on a class where a removed surrogate escape is followed by `-` or `^` (`[\uD800^]`).

#### References

- `$ref` with a percent-encoded JSON Pointer, such as one through an Open API path with `{id}`, failing to build when its target references an external resource.
- `$ref` into a resource of a registry failing to build when its target is at a location no keyword leads to and references an external resource.
- Panic when building a validator for a schema with a `$ref` to an anchor of the registry resource it replaces.
- `Registry` preparation overflowing the stack on a `$ref` to a deeply nested schema outside subschema keywords.
- `Resolver::lookup_dynamic_ref` resolving references in its target against the URI a resource was added under instead of its `$id`.

#### `bundle` and `dereference`

- `bundle` embedding a second copy of a subschema with `$id` that a `$ref` points at, or failing when that `$id` is relative.
- `bundle`, `dereference` and validator maps failing on an external `$ref` in `then` or `else` without `if`.
- `bundle` leaving out a resource that only a `$dynamicRef` names.
- `bundle` embedding only the referenced subschema for a `$ref` with a fragment into another resource.
- `bundle` output failing to build when a `$ref` names a resource by a URI other than its `$id`, or points to a `true` or `false` schema or a subschema with a relative `$id` in another resource.
- `dereference` output resolving a `$ref` left in a cycle against the `$id` of an inlined subschema.
- `dereference` output moving `$anchor` or `$defs` beside a `$ref` into the resource of the referenced schema when that schema has `$id`.

#### `#[jsonschema::validator]`

- Failing to compile for a `type` list with `integer` beside a type that has no keywords in the schema, such as `{"type": ["integer", "boolean"], "minItems": 1}`.
- Failing to compile for an external `$ref` in `then` or `else` without `if`.
- Failing to compile when only `evaluate` reaches a `$recursiveRef` or `$dynamicRef`, such as one in `unevaluatedProperties` under `propertyNames`.
- Code overflowing the stack on a `$ref` cycle when an `additionalItems` that does not apply, in draft 2020-12 or without an array of `items`, holds a `$ref` that does not resolve.
- Failing to compile for `maxItems`, `maxLength` and other count keywords past `u64` or written with an exponent, such as `1e+30`.

#### Canonicalization

- `CanonicalSchema::intersect` keeping a property entry that accepts every value once a matching `patternProperties` entry is merged into it.
- `canonicalize` returning an `anyOf` instead of the `string` type for strings that exclude values with `not` beside an `enum` of those values.
- `CanonicalSchema::covers`, `intersect`, `union` and `subtract` failing on subschemas selected with `PreparedDocument::canonicalize_at` from two documents that embed a resource with the same `$id` and different contents.
- `CanonicalSchema::covers` returning `No` for an array schema with `prefixItems` and `items` that accepts every value of the other schema.

#### `CanonicalSchema::covers` answering `Unknown` instead of `No`

- For a few changes in a large schema.
- For an added `propertyNames` `pattern` or `format` that accepts plain lowercase names.
- For a `oneOf` branch that stops accepting a value another branch still accepts, or accepts once the keys it requires are added.
- For `maxContains` added or lowered, or `minContains` raised.
- For a narrowed `oneOf` branch that was equal to another branch.
- For a changed `prefixItems` entry beside `items`.

#### `CanonicalSchema::covers` answering `Unknown` instead of `Yes`

- For a change inside one branch of an `anyOf` or `oneOf` with several object branches.
- For `oneOf` branches added or removed that lie inside two branches both versions share.
- For a change in one branch of a large `anyOf` referenced from many places.

### Performance

- `json::JsonText` parsing faster for text with non-ASCII characters.
- `minLength` and `maxLength` in `#[jsonschema::validator]` validators faster.
- `canonicalize` up to 3x faster for unions of object branches, and 10-20% faster on the benchmarked API schemas.
- Lower peak memory in `canonicalize` for unions of object branches.
- `canonical::PreparedDocument::canonicalize_at` up to 25% faster for documents with many definitions.
- `canonicalize` up to 2.5x faster for large documents with many definitions.
- `CanonicalSchema::covers` up to 60x faster for schemas with a `oneOf` of many overlapping object branches.
- `validator_map_for` up to 300x faster for schemas with many `$ref`s between their subschemas.

## [0.66.1] - 2026-12-14

### Added

- **CLI**: the subschema's `title` beside each location in `jsonschema-cli compare` reports.
- **CLI**: `--output github` for `jsonschema-cli compare`, reporting each change as a GitHub Actions annotation.
- **CLI**: `--fail-on none` for `jsonschema-cli compare`, reporting changes without failing the run.

### Fixed

- `CanonicalSchema::satisfiability` returning `Unknown` for a `$ref` beside other `allOf` or `anyOf` branches.
- **CLI**: `jsonschema-cli compare` listing parts as undecided for bundled schemas whose embedded resources changed their `$id`.

### Performance

- `CanonicalSchema::satisfiability` up to 100x faster for schemas whose `$ref`s sit beside other `allOf` branches.

## [0.66.0] - 2026-12-12

### Added

- **CLI**: `jsonschema-cli compare` for detecting breaking changes between two versions of a schema.
- **CLI**: `--resource FILE` to register a schema under its own `$id`.
- **CLI**: `--offline`, `--connect-timeout`, `--timeout`, `-k` and `--cacert` for `jsonschema-cli canonicalize`.
- `CanonicalSchema::excludes_integer_valued_floats` for whether `integer` rejects a whole number written with a fraction, like `1.0`.

### Changed

- Canonicalization of object schemas with many `if`/`then` branches on one property's `const`, which ran out of intersections and kept the document `Raw`.
- Canonicalization of schemas that reference or embed a resource written in another draft, which kept the document `Raw`.
- **BREAKING**: `Containment::Unknown` to carry the reason `covers` could not decide, as an `UnknownContainmentReason` value.
- **BREAKING**: `Satisfiability::Unknown` to carry the reason `satisfiability` could not decide, as an `UnknownSatisfiabilityReason` value.

### Fixed

#### `covers` answering `Unknown`

- For a `$ref` under `additionalProperties` or `patternProperties` compared with a copy of its target.
- For a `$ref` compared with a copy of its target where the target accepts every value or the copy merges with another `anyOf` branch.
- For a `uri` format compared with `uri-reference`, and an `iri` format compared with `iri-reference`.
- For objects nested more than five levels deep through required properties, also for `satisfiability`.
- For equal schemas where one reaches a `$ref` target through a definition that is only a `$ref`.
- For `oneOf` schemas whose branches are `$ref`s.
- For a `$ref` under `propertyNames` compared with a copy of its target.
- For a narrowed recursive `anyOf` or `oneOf` whose branches are `$ref`s.
- For a narrowed recursive `oneOf` with inline branches.
- For a recursive `oneOf` with many branches.
- For schemas with a recursive `$ref`, also for `satisfiability`.
- For `patternProperties` with a pattern that matches every key, such as `.*`, compared with `additionalProperties`.
- For a `oneOf` with more than 16 alternatives that do not set `type`.
- For `type` added to a `$ref` alternative of a `oneOf` whose alternatives do not set `type`.

#### `covers` answering `Unknown` instead of `No`

- For a `$ref` under `additionalProperties` or `patternProperties` compared with a wider copy of its target.
- For a `$ref` under `propertyNames` compared with a wider copy of its target.
- For narrowed `additionalProperties` or `patternProperties` of an object under a property.
- For a difference reachable only through several `$ref`s and `anyOf` or `oneOf` branches.
- For a difference in a later value of a required property, such as its second `anyOf` or `oneOf` branch.
- For an optional property added to an object with `additionalProperties: false`.
- For an object that must hold a property only `propertyNames` or `additionalProperties: false` names, also for `satisfiability`.
- For a change nested under properties or array items of a document with large unchanged definitions.
- For a change inside one `anyOf` branch or `allOf` subschema of a document with large unchanged definitions.
- For a property added to an object with `additionalProperties: false` and eight or more other properties.
- For a raised `maxItems` or `maxProperties` of 64 or more, also for `satisfiability` of arrays and objects that long.
- For a property added to an object with `additionalProperties: false` that sits under `additionalProperties` or `patternProperties`.
- For a required property added to one of many `oneOf` alternatives that hold a recursive `$ref` under required properties.

#### Canonicalization

- `covers` returning an `IncompatibleOperands` error for two schemas that each use `$ref: "#"`.
- Stack overflow in `covers` for recursive objects with many properties.
- `subtract` keeping a difference `satisfiability` cannot decide for a `$ref` under `additionalProperties` or `patternProperties` taken from a copy of its target.
- Stack overflow in `canonicalize` for long `$ref` chains.
- `PreparedDocument::canonicalize_at` reading a schema inside an embedded resource by the draft and base URI of the document instead of the resource's own.
- Stack overflow in `CanonicalSchema::to_json_schema` for deeply nested schemas.
- Canonicalization of objects with dozens of `if`/`then` on one property, which kept the document `Raw`.
- **CLI**: `jsonschema-cli canonicalize` failing on a remote `$ref` instead of fetching it.

### Performance

- `required` with more than 16 names up to 30% faster on objects of a similar size.
- `enum`, `const` and `uniqueItems` up to 19% faster for arrays and objects.
- `validate` and `iter_errors` of `#[jsonschema::validator]` validators faster on valid instances.
- `iter_errors` faster on valid objects of schemas with `required`.
- `#[jsonschema::validator]` validators faster, and faster to compile, for objects with hundreds of properties whose names have the same length.
- Validator construction faster for Draft 2019-09 and 2020-12 schemas.
- `subtract` faster for objects whose properties are `$ref`s to many definitions.
- `covers` up to 20x faster for a small change in a document with large unchanged definitions.

## [0.65.0] - 2026-12-07

### Added

- **CLI**: Installing prebuilt binaries with `cargo binstall jsonschema-cli`.

### Fixed

- Memory leak with `$ref` cycles under `unevaluatedProperties` or `unevaluatedItems`.
- Compilation error with the `arbitrary-precision` feature and `serde_json` 1.0.155.
- Stack overflow when building a schema with a long `$ref` chain under `unevaluatedProperties` or `unevaluatedItems`.
- Schema path in the error for a regex match that cannot finish behind a `$ref` under `unevaluatedProperties`.
- Exponential time with shared `$ref` targets under `unevaluatedProperties`.
- Exponential time with shared `$ref` targets in `anyOf` under `unevaluatedProperties` or `unevaluatedItems`.
- Exponential time with chains of `$ref` targets that each apply the next one twice to the same value, as through two `allOf` branches.
- Exponential time in `#[validator]` with shared `$ref` targets under `unevaluatedProperties`.
- Exponential time in `#[validator]` for members or items no shared `$ref` target evaluates under `unevaluatedProperties` or `unevaluatedItems`.
- Quadratic build time with `$ref`s reaching one schema through many resources with `$id`.
- `pattern` and `patternProperties` rejecting the ECMA 262 escapes `\0` and `[\b]` as invalid regular expressions.
- `covers` returning `Unknown` for schemas that reach equal `$ref` targets under different names, such as one component under two base URIs.
- `covers` returning `Unknown` instead of `No` when one object restriction rules the coverage out next to a part it cannot decide.

### Performance

- `minimum`, `maximum`, `exclusiveMinimum` and `exclusiveMaximum` up to 3x faster when an integer is compared with a fractional number.

## [0.64.1] - 2026-12-02

### Fixed

- `multipleOf` results for numbers past `f64` precision or far apart in magnitude.
- `canonicalize` combining fractional `multipleOf` divisors into one that accepts different numbers.
- `canonicalize` combining `multipleOf` divisors whose common multiple is past `f64` precision.

## [0.64.0] - 2026-12-01

### Added

- `masked` and `masked_with` on `ErrorDescription`, `ErrorEntry`, `ListOutput` and `HierarchicalOutput`, writing `evaluate` output with a placeholder in place of instance values, as on `ValidationError`.
- Canonicalization of a `pattern` that cannot fit `minLength` or `maxLength`, which reduces to `false`.

### Fixed

- External `$ref`s in `then` or `else` without `if` causing validator construction to fail. [#2056](https://github.com/Stranger6667/jsonschema/issues/2056)
- `contentEncoding: base16` accepting strings with characters whose uppercase form is a hex digit, such as U+FB00 (LATIN SMALL LIGATURE FF).
- `CanonicalSchema::satisfiability` answering `Unknown` for Draft 4 schemas that need an integer.
- Build failure with `serde_json` older than 1.0.143.

## [0.63.2] - 2026-11-26

### Fixed

- **CLI**: `jsonschema-cli canonicalize --at` not finding a pasted `$ref` with percent-encoded characters, such as `#/$defs/Pet%20Store`.
- `additionalProperties: false` without `properties` or `patternProperties` reporting a false-schema error for one property instead of an `additionalProperties` error naming every unexpected property. [#2046](https://github.com/Stranger6667/jsonschema/issues/2046)

## [0.63.1] - 2026-11-23

### Added

- `ValidationOptions::known_formats`, the names of the formats with a check under a draft, built in and registered.

## [0.63.0] - 2026-11-22

### Added

- `json::JsonText`, validating JSON text without building a `serde_json::Value`, behind the `json-text` feature.
- `ValidationOptions::with_number_format`, a custom `format` check that reads numbers, written as `number(...)` in `#[validator]`.

### Fixed

- `$ref` to a bundled meta-schema of a draft other than the schema's own, such as `https://json-schema.org/draft/2020-12/schema` from a Draft 7 schema, failing to resolve.
- `$ref` to a `json-schema.org` URI with no bundled meta-schema, such as `http://json-schema.org/draft-03/schema#`, never retrieved.
- Error messages for an empty `enum` ending after "is not one of" instead of naming the empty `enum`.
- `HttpOptions::add_root_certificate` accepting a file without certificates.
- Draft 4 schemas with an empty `enum`, or one with equal members such as `[0, 0.0]`, passing the meta-schema check.
- `HttpOptions::add_root_certificate` reporting invalid PEM as an HTTP client build error instead of a certificate parse error that names the file.
- Named backreferences such as `(?<n>x)\k<n>` failing to build in `pattern`, `patternProperties` and `propertyNames`.
- Patterns with a backreference or lookaround matching `\d`, `\w`, `\s` and `.` beyond ECMA 262, and rejecting a backreference to a group that did not match.

## [0.62.0] - 2026-11-21

### Added

- `PatternOptions::syntax` with `PatternSyntax::Engine` to match `pattern` and `patternProperties` in the regex engine's own syntax, without the ECMA 262 translation. [#1895](https://github.com/Stranger6667/jsonschema/issues/1895)
- `syntax` key in `pattern_options` of `#[jsonschema::validator]`. [#1895](https://github.com/Stranger6667/jsonschema/issues/1895)
- `Resolver::lookup_dynamic_ref` to resolve a `$dynamicRef` through the dynamic scope. [#1923](https://github.com/Stranger6667/jsonschema/issues/1923)
- `minContains` and `maxContains` error kinds.
- `evaluate` on validators generated by `#[jsonschema::validator]`.

### Fixed

#### References and `$schema`

- `$ref` to a `$dynamicAnchor` resolving through the dynamic scope like `$dynamicRef`, to an outer `$dynamicAnchor` of the same name instead of the schema it names. [#1923](https://github.com/Stranger6667/jsonschema/issues/1923)
- `$dynamicRef` in a `$ref` cycle resolving as on the first pass through the cycle, ignoring a `$dynamicAnchor` that a later pass brings into the dynamic scope.
- `$recursiveRef` stopping at a resource without `$recursiveAnchor: true` in the dynamic scope instead of resolving to the outermost resource with `$recursiveAnchor: true`.
- `$dynamicRef` landing in another resource leaving the resource that holds it out of the dynamic scope.
- `async_options().with_retriever` discarding the base URI set by `with_base_uri`.
- `Validator` results depending on how references name a schema that a `$ref` cycle passes through, such as `cycle` and `#` inside it.
- `Validator` results for a schema that references itself with `#` differing from the same schema reached through a `$ref`, such as `{"not": {"$ref": "#"}}` rejecting every instance.
- A subschema's own `$schema` ignored through a `$ref` and in the meta-schema check, which could fail or pass it against the wrong draft.
- `validator_map_for` entries accepting every value for a subschema in Draft 2019-09 or later under a Draft 7 or earlier root.
- `validator_map_for` entries below the root differing from the same subschema reached through a `$ref`.
- `$recursiveRef` and `$dynamicRef` inside a subschema with its own `$id` leaving the resource that holds it out of the dynamic scope when that subschema is reached inline or through a JSON Pointer `$ref`.

#### `evaluate` output

- Schemas with both `minLength` and `maxLength` leaving out the `maxLength` unit for accepted strings, and nesting it under a failing `minLength` unit for longer ones.
- Messages for a `type` that lists several types differing from `validate`, as `is not of types (null, string)` instead of `is not of types "null", "string"`.
- `properties` or `patternProperties` beside `additionalProperties` reporting their subschemas inside the `additionalProperties` unit instead of in units of their own.
- One `required` name beside `properties` and `additionalProperties: false` reporting the name inside the `additionalProperties` unit, and only when missing.
- `additionalProperties: false` reporting one error for the whole object instead of a failing unit for each extra member.
- Two `required` names beside `properties` reporting them inside the `properties` unit, failing it, and only when missing.
- `propertyNames: false` reporting one error for the whole object instead of a failing unit for each name.
- `dependentRequired` and the array form of `dependencies` reporting missing names in a nested unit at a schema location that does not exist.
- Array-form `items` and `additionalItems` missing their annotations, and `additionalItems` reporting the extra items in one error instead of a unit for each.
- `contains` beside `minContains` or `maxContains` missing the matching items and their indices, and locating the subschema at the bound keyword instead of at `contains`.
- `then` and `else` reported inside the `if` unit instead of in units of their own.
- `oneOf` with more than one valid subschema reporting a different message than `validate`.
- `contains` annotating an instance that is not an array.
- Locating a `$ref` target at the URI its document was registered under instead of the `$id` that document declares.

#### Error locations and messages

- Evaluation paths of custom keyword errors leaving out the `$ref` the keyword was reached through.
- Evaluation paths below a subschema reached both inline and through a `$ref` taking part of their path from the other route.
- Error messages for `minContains` and `maxContains` claiming that no item is valid under the `contains` subschema.
- Evaluation paths of `propertyNames` errors leaving out a `$ref` inside `propertyNames`.
- `absolute_keyword_location` of errors for names missing under `dependentRequired` or `dependencies` pointing to a schema location that does not exist.
- `absolute_keyword_location` of errors from a resource without a base URI, such as one registered under a `json-schema:///` URI, naming the `$ref` or other keyword that reached it from a resource with one, instead of being absent.
- `propertyNames` errors reporting `propertyNames` as their absolute keyword location instead of the keyword that rejected the name.

#### Keywords

- `unevaluatedItems` in Draft 2019-09 treating items matched by `contains` as evaluated.
- `contentEncoding` going unchecked in Draft 7 beside an unsupported `contentMediaType`.
- `contentEncoding` and `contentMediaType` asserted in Draft 6, which does not define them.
- `unevaluatedProperties` and `unevaluatedItems` errors and `evaluate` output counting members as evaluated by a subschema that fails, such as a `$ref` target.
- `multipleOf` with an integer divisor above 2^53 accepting numbers too small for `f64`, such as `1e-400`, with the `arbitrary-precision` feature.
- `pattern` with a large bounded count the regex engine matches, such as `^x?.{0,404600}$`, failing with a regex engine error on the empty string when the size limit was raised to compile it.

#### `dereference`

- `dereference` dropping siblings of `$ref` in Draft 2019-09 and later when the referenced schema defines the same keyword with another value or is a boolean.
- `dereference` merging siblings of `$ref` into the referenced schema in Draft 2019-09 and later when they change what its keywords accept, such as `properties` beside `additionalProperties`.
- `dereference` keeping siblings of `$ref` that Draft 4, 6 and 7 ignore, such as `minimum` or `$id`.

#### `#[jsonschema::validator]`

- `evaluate` output reporting a passing unit for an unknown `contentEncoding` in Draft 7.
- `evaluate` output for a `$ref`, `$dynamicRef` or `$recursiveRef` landing on the schema that holds it differing from `Validator::evaluate`.
- Reporting content that decodes to invalid UTF-8 beside `contentMediaType` at the schema root instead of at `contentEncoding`.
- Errors for `unevaluatedProperties` and `unevaluatedItems` counting members as evaluated by a subschema that fails, such as an `allOf` branch.
- Accepting instances of a type that `type` leaves out when keywords for that type are beside it.
- Resolving a `$ref` reached through another `$ref` against the schema it started from instead of the resource the first one entered, so `propertyNames` accepted names and `oneOf` rejected instances that `Validator` does not.
- Leaving out the `type` error when a `const` or `enum` beside it accepts only values of that type.
- Going through a `$ref` cycle once more when its references name one schema in different ways, such as `cycle` and `#` inside it, and applying another schema in place of the one a JSON Pointer reaches through an embedded `$id` resource.
- Reporting the errors of different keywords in another order than `Validator`, including the error `validate` returns.
- Leaving out the `maxLength` error when `minLength` is above `maxLength`.
- `iter_errors` reporting the errors of a root that references itself with `$ref: "#"` beside other keywords twice, such as `{"$ref": "#", "minimum": 1}`.
- Leaving out all errors but the first of a subschema with `$recursiveAnchor` below the root of a schema that uses `$recursiveRef`, such as an `anyOf` error beside a failing `minProperties`.
- Reporting fewer errors than `Validator` from `iter_errors` and `evaluate`, or the same error more than once beside a `$ref` to the same schema, where a `$recursiveRef` or `$dynamicRef` comes back to the instance it holds, such as a schema with `$recursiveAnchor` that references itself from `allOf`.
- `is_valid` taking time exponential in the instance depth on a `$ref` cycle that reaches each nested instance more than once, in a schema with `$recursiveRef` or `$dynamicRef`.
- Reporting `propertyNames` errors with another kind and in another order than `Validator`, and leaving them out where `additionalProperties: false` beside `patternProperties` rejects the same names.
- Errors reporting other evaluation paths, absolute keyword locations and schema paths than `Validator`, such as an evaluation path without the `$ref` it went through.
- Errors reporting absolute keyword locations with the JSON Pointer from the document root instead of from the embedded `$id` resource a `$ref` pointer enters, such as `inner#/$defs/inner/minProperties` instead of `inner#/minProperties`.
- Reporting errors more than once, accepting other instances than `Validator`, or overflowing the stack on a `$ref` cycle that comes back to the instance it holds, such as a schema referencing itself from both `allOf` and `additionalProperties`.
- `unevaluatedProperties` and `unevaluatedItems` resolving references in a subschema with its own `$id` against the resource around it, and leaving that subschema out of the dynamic scope.
- Reading `resources` in the draft of the schema instead of the draft their own `$schema` names, such as the anchors a Draft 4 `id` sets.
- Reading a subschema in the draft of the schema holding it instead of the draft or meta-schema its own `$schema` names, such as an embedded resource written in Draft 7.
- Overflowing the stack on a `$ref` cycle through the same instance in a schema with `$recursiveRef` or `$dynamicRef`.
- Reporting a `false` schema error instead of the errors of the referenced schema at a `$ref` that closes a cycle, in a schema with `$recursiveRef` or `$dynamicRef`.

#### Canonicalization

- `satisfiability` answering `Unknown` for an array where only some elements are valid under both `contains` and `items`.
- `satisfiability` answering `Unknown` for an object that must break `additionalProperties`, `patternProperties` or `propertyNames`.
- `satisfiability` answering `Unknown` for a number that must miss a `multipleOf`, such as a non-integer.
- `covers` answering `Unknown`, and `subtract` keeping a difference `satisfiability` cannot decide, for a recursive `$ref` whose target contains the other's.
- Stack overflow in `canonicalize` for `unevaluatedProperties` or `unevaluatedItems` reaching itself through a `$ref`, such as one in `dependentSchemas`.
- `subtract` keeping a difference `satisfiability` cannot decide for a union of three or more object variants where one variant is narrowed.
- `canonicalize` keeping `oneOf` over references to unions of tagged objects that share no tag value, where a plain union says the same.

### Performance

#### Building validators

- Fewer allocations per subschema when building a validator.
- Faster validator builds for valid schemas, which skip collecting meta-schema errors.

#### Validation

- Linear-time `validate` and `iter_errors` for recursive schemas that reach one member through several keywords, such as `properties` and a matching `patternProperties`.
- Lower cost of collecting errors over the valid parts of an instance.
- Fewer allocations in `evaluate` for arrays, with every `items` and `additionalItems` annotation sharing one value.
- Lower cost of `evaluate` for arrays whose `items` is a single `type`, such as `{"type": "number"}`, with consecutive accepted items recorded together instead of as output units per item.
- `pattern` and `patternProperties` with alternations of anchored sequences, such as `^[1-5](?:[0-9]{2}|XX)$`, matched in one pass without a regex engine.
- `unevaluatedProperties` matching names against sequence-shaped `patternProperties`, such as `^[a-z0-9-]+$` or `^[1-5](?:[0-9]{2}|XX)$`, without a regex engine.
- `properties` and a sibling `unevaluatedProperties` checked in one pass over the object by `is_valid`.
- `pattern` and `patternProperties` with fixed-length optional groups, exactly repeated groups, a leading group of alternatives, or a run of varying length after fixed characters, such as `^[a-z][a-z0-9-_]{1,63}$`, matched without a regex engine.

#### `#[jsonschema::validator]`

- Faster expansion for schemas with many `$ref`s, without copying each referenced schema.
- Faster release builds and smaller binaries, with subschema checks no longer forced inline.
- Faster compilation of the generated code, with `validate` and `iter_errors` sharing one generated error function per subschema.
- Faster compilation of the generated code for schemas with many `$ref`s, checking each referenced schema's validity once before reporting its errors.
- Faster compilation of the generated code for schemas with many `type: array` subschemas whose `items` is the same `$ref`, reporting their errors through one shared function.
- Faster compilation of the generated code, with fewer closures in it.
- Faster release builds of the generated code for schemas with large subschemas that no `$ref` names, with the `evaluate` code of each in a function of its own.
- Linear-time validation below a `$ref` cycle that reaches one instance through two keywords, such as two `oneOf` branches, instead of validating the instance once per path to it.
- Fewer allocations when reporting errors, with the errors of one keyword sharing its schema location.

### Removed

- **BREAKING**: `ValidationErrorKind::RegexEngineFailure`.

## [0.61.2] - 2026-11-12

### Fixed

- References inside a registered resource resolving against the URI it was registered under instead of its `$id`. [#1862](https://github.com/Stranger6667/jsonschema/issues/1862)

### Performance

- Validation of deeply nested instances against recursive schemas takes time linear in their nesting depth.
- `unevaluatedProperties` next to `if`, `dependentSchemas`, `anyOf` or `oneOf` checked in one pass over the object by `is_valid`, without validating those subschemas again.
- `allOf` branches that only check `properties`, `required` or `type: object` checked in one pass over the object by `is_valid`.
- `required` beside `properties` and `additionalProperties: false` checked in the same pass over the object by `is_valid`.
- `$ref`s to a subschema another `$ref` already compiled dispatched once instead of twice.
- `unevaluatedProperties` matching property names by their first and last bytes instead of hashing them.
- `additionalProperties` that only checks `type` decided without entering the subschema for each value by `is_valid`.
- Literal-prefix patterns rejecting a property name on its first byte before comparing the rest.
- `propertyNames` reusing one buffer per thread for the names it checks instead of allocating one per object.
- `propertyNames` on the `jsonb` instance representation reusing one buffer per thread for the names it checks.
- Integer `const` and `enum` values compared directly instead of through their decimal forms with `arbitrary-precision`.

## [0.61.1] - 2026-11-10

### Added

- `PatternCache` and `ValidationOptions::with_pattern_cache` to compile each regex once across validator builds.

### Fixed

- `dereference` following `$ref` in keywords that hold data, such as `const` and `examples`. [#1858](https://github.com/Stranger6667/jsonschema/issues/1858)
- `pattern` over one character class under a large bounded count, such as `^.{0,404600}$`, failing with a regex engine error on the empty string when the size limit was raised to compile it.

### Performance

- `pattern` and `patternProperties` with a large bounded count over one character class, such as `^.{0,262144}$` or `[^\p{C}]{1,2048}`, build without unrolling the count and fit the default size limit.
- `pattern` and `patternProperties` match anchored character-class patterns such as `^[a-z0-9-]+$` without a regex engine.

## [0.61.0] - 2026-11-08

### Added

- `Evaluation::root()` and `OutputUnit` for walking evaluation output units without serializing them.

### Fixed

- `.` in `pattern` and `patternProperties` matched `\r`, U+2028 and U+2029 (it should reject every line terminator).
- `evaluate()` reported a missing single `required` name beside `additionalProperties: false` at `/additionalProperties` (it should be `/required`).
- Numeric keywords misjudging whole floats past 2^53. [#1825](https://github.com/Stranger6667/jsonschema/issues/1825)
- Building a validator with an explicit draft retrieving the schema's `$schema` URI.
- `format: "date-time"`, `"date"` and `"time"` accepting `+`, `,`, `-`, `.` or `/` where RFC 3339 requires a digit. [#1829](https://github.com/Stranger6667/jsonschema/issues/1829)
- `$ref` pointers through a numeric object key (`#/responses/200`) skipping the references under their target.
- `oneOf` / `anyOf` rejecting valid instances when a `$ref` inside a branch sits under an `$id`.
- `unevaluatedItems` treated every element as evaluated beside a non-schema `items` value (it should evaluate none).

### Performance

- Building validators up to 15% faster on schemas that repeat the same `$ref`, from resolving each reference once.
- Building registries up to 30% faster and validators up to 3% faster, from a cheaper walk over schema documents.
- Building validators up to 25% faster on schemas that declare a base URI, from building absolute keyword locations on first use.
- Building validators up to 3% faster, from cheaper compilation cache keys.
- `oneOf` / `anyOf` up to 7x faster when branches fix a property with `const` or `enum`.
- `oneOf` / `anyOf` skip branches that exclude the instance's value with `not` over `enum` or `const`.
- `properties` up to 40% faster on objects with a few more keys than it declares.
- `minLength` / `maxLength` skip counting code points when the byte length decides.
- `pattern` starting with lookaheads (`^(?=...)(?=...)...`) up to 2x faster.
- `properties` and `additionalProperties` up to 13% faster on schemas declaring 15 or more properties.
- `properties` up to 12% faster on objects with keys it does not declare.
- Validation up to 40% faster with `serde_json`'s `preserve_order` feature.
- `unevaluatedProperties` up to 10% faster on schemas that combine it with `patternProperties` or applicators.
- `required` up to 40% faster when it lists every property of an object closed by `additionalProperties: false`.
- `properties`, `anyOf` and other applicators faster on subschemas that only check a non-numeric `type`, directly or through `$ref`.
- Building validators that reference `file://` schemas is 10x or more faster, from reading each file in one call instead of one system call per byte.
- `evaluate()` up to 20% faster on instances with many errors, from fewer allocations per error.
- `evaluate()` up to 20% faster, from rendering instance locations only when the output reads them.
- `is_valid()` and `validate()` up to 14% faster on small instances, from a cheaper per-call validation context.

## [0.60.2] - 2026-10-26

### Fixed

- Stack overflow when building validators for `unevaluated*` schemas with `$ref` cycles across `$id` resources.

## [0.60.1] - 2026-10-23

### Fixed

- Panic on numbers past `f64` in `const`, `enum`, `minimum`, `maximum`, `exclusiveMinimum`, `exclusiveMaximum` and `type: integer` when another crate in the build enables `serde_json/arbitrary_precision` while the `arbitrary-precision` feature is off. [#1790](https://github.com/Stranger6667/jsonschema/issues/1790)
- `#[jsonschema::validator]` panicking during expansion, or generating code that panics, on schema numbers past `f64` when another crate in the build enables `serde_json/arbitrary_precision` while the `arbitrary-precision` feature is off. Such numbers are compile errors, as without that `serde_json` feature. [#1790](https://github.com/Stranger6667/jsonschema/issues/1790)
- `const`, `enum` and `uniqueItems` treating objects with the same members in a different key order as unequal when another crate in the build enables `serde_json/preserve_order`. [#1791](https://github.com/Stranger6667/jsonschema/issues/1791)
- Wrong results in `type: integer`, `const`, `enum`, `uniqueItems`, `multipleOf`, `minimum`, `maximum`, `exclusiveMinimum` and `exclusiveMaximum` for numbers with exponents past one million, such as `1e-2000000`, with the `arbitrary-precision` feature.
- `#[jsonschema::validator]` rejecting `multipleOf` with a positive divisor below the smallest `f64`, such as `1e-400`, with the `arbitrary-precision` feature.

### Performance

- Validation of numbers with many digits or large exponents in `const`, `enum`, `uniqueItems`, `type: integer`, `multipleOf`, `minimum`, `maximum`, `exclusiveMinimum` and `exclusiveMaximum` with the `arbitrary-precision` feature taking time growing faster than the square of the digit count, instead of at most the square.
- Validation of numbers with more than ten thousand digits, written or implied by their exponent, with the `arbitrary-precision` feature taking time linear in their written length instead of quadratic in their digit count.

## [0.60.0] - 2026-10-22

### Changed

- `ValidationErrorKind::Enum` and `ValidationErrorKind::Constant` holding their values as `Arc<Value>` shared with the validator, instead of a copy per error. [#1777](https://github.com/Stranger6667/jsonschema/issues/1777)

### Performance

- Validation with unfinished regex matches running each such match once instead of once per run, and comparing errors across runs in linear time instead of quadratic. [#1784](https://github.com/Stranger6667/jsonschema/issues/1784)
- `items` and `additionalProperties` looking up a single-keyword subschema once per array or object instead of once per value.
- `is_valid` and `validate` reading fewer cache lines per subschema, by keeping error locations apart from validators.
- `is_valid` on recursive schemas caching only `$ref` results that took many steps to compute, instead of every one.
- Error evaluation paths taking memory linear in the `$ref` nesting depth, not quadratic. [#1778](https://github.com/Stranger6667/jsonschema/issues/1778)

## [0.59.0] - 2026-10-16

### Added

- **CLI**: `-` as a path reads the schema or an instance from stdin.
- **CLI**: `-V` as the version flag; `-v` stays as an alias.

### Changed

- **CLI**: Exit status `3` for errors that prevent a verdict and `2` for usage errors, so `1` always means an invalid instance or schema.
- **CLI**: Errors print to stderr instead of stdout.
- **CLI**: `--version` prints `jsonschema-cli <VERSION>` instead of `Version: <VERSION>`.

### Fixed

- **CLI**: Panic when stdout is closed early, as in `jsonschema-cli validate ... | head`.
- **CLI**: Missing file path in the error for an unreadable instance in text output.
- **CLI**: `jsonschema-cli bundle`, `jsonschema-cli dereference` and `jsonschema-cli canonicalize` truncating the `--output` file when the write fails partway.
- **CLI**: `jsonschema-cli validate --help` describing `--offline` in terms of `--resource`, which `validate` does not accept.
- **CLI**: Error and warning messages suggesting `jsonschema` commands instead of the installed `jsonschema-cli` binary.
- Canonicalizing several subschemas of one prepared document, where a `$ref` in a later output could point at another subschema.
- `canonicalize` leaving `unevaluatedProperties` or `unevaluatedItems` beside `anyOf` or `oneOf` raw.
- `canonicalize` giving a different form for a `oneOf` depending on the order of its branches.
- `canonicalize` output changing when canonicalized again, for a `not` over a `$ref` it cannot fully negate.
- `canonicalize` output changing when canonicalized again, for a `oneOf` whose branches reduce to the same `$ref`.
- `canonicalize` leaving an `anyOf` over many overlapping objects raw.
- `canonicalize` leaving `dependencies` or `dependentRequired` raw when their keys form a long chain or cycle.
- `canonicalize` treating `-0` as a value distinct from `0` under `arbitrary-precision`.
- Regex matches the engine cannot finish, such as on reaching the backtrack limit, counted as non-matches, letting `not` or `patternProperties` accept invalid instances. [#1715](https://github.com/Stranger6667/jsonschema/issues/1715)
- `canonicalize` treating regex matches the engine cannot finish as non-matches.

### Performance

- `canonicalize` giving up sooner on an `allOf` over unions too wide to model.

## [0.58.6] - 2026-10-06

### Fixed

- `\s` in `pattern` missing most Unicode space separators and U+2028.
- ECMA regex character class literals being interpreted as Rust set operators.

## [0.58.5] - 2026-10-02

### Fixed

- `canonicalize` keeping a reference to a cycle of bare references under `not` or `oneOf` instead of treating it as accepting every value.

## [0.58.4] - 2026-10-01

### Fixed

- `Validator::draft` returning the default draft instead of the one `$schema` declares.
- `unevaluatedProperties` and `unevaluatedItems` beside a `$recursiveRef` ignoring what the reference target evaluates.
- `unevaluatedProperties` ignoring the configured regex engine and its limits for `patternProperties`.
- Absolute keyword location and `schemaLocation` of keywords a `$ref` JSON Pointer reaches through a subschema with its own `$id`.
- `type`, `minItems` and `maxItems` ignored beside `items` when the applicator vocabulary is disabled.
- Absolute keyword location and `schemaLocation` of keywords inside a nested `$id` resource counting from the document root.
- `required` beside `properties` ignored when the applicator vocabulary is disabled, and `required`, `minContains` and `maxContains` applied when the validation vocabulary is disabled.
- Absolute keyword location and evaluation output of `type` errors in a `type`-only `items` subschema pointing at `items` instead of the failing element's `type`.
- Absolute keyword location of `patternProperties` annotations missing its JSON Pointer fragment.
- Evaluation output of `type: array` beside schema-form `items` omitting passing `type`, `minItems` and `maxItems` units and nesting failing ones under `items`.
- Evaluation output `schemaLocation` and absolute keyword location of `$ref`, `$dynamicRef` and `$recursiveRef` nodes not pointing at the reference target.
- Evaluation output `schemaLocation` URIs not percent-encoding their fragment, such as a space in a property name.
- Absolute keyword location of errors and annotations from a whole subschema, such as `false`, missing its JSON Pointer fragment.
- Absolute keyword location of `required`, `minContains` and `maxContains` errors pointing at a sibling keyword.
- Evaluation annotations from `$ref` siblings in Draft 4, 6 and 7 schemas.
- Masked `additionalItems` messages counting allowed items instead of extra ones, and "1 items" in masked `unevaluatedItems` messages.
- `$dynamicRef` and `$recursiveRef` resolving in the dynamic scope of another path to the same schema, depending on property order.
- `unevaluatedProperties` and `unevaluatedItems` ignoring what `then` or `else` evaluates when `if` is `true` or `false`.
- Stack overflow when building validators for long `$ref` chains.
- `format: "regex"` and meta-schema validation rejecting escaped punctuation such as `\-` in patterns.
- Build errors for an invalid `patternProperties` regex reporting the subschema instead of the pattern and its location.

## [0.58.3] - 2026-09-30

### Fixed

- Keywords of a subschema declaring a Draft 2019-09+ `$schema` under a Draft 4, 6 or 7 root being ignored.
- Evaluation annotations including those from subschemas of a failing schema (a failing schema produces no annotations).
- Embedded resources declaring their own `$schema` being checked against the root's meta-schema.

## [0.58.2] - 2026-09-28

### Fixed

- `$dynamicRef` targets in another document resolving relative references and reporting absolute keyword locations against the referencing document.
- `$ref` to an `$anchor` or fragment `$id` validating against another anchor in the same document. [#1668](https://github.com/Stranger6667/jsonschema/issues/1668)
- `schema_path` of errors under a `$ref` or `$dynamicRef` to a named schema pointing at the resource root instead of that schema.

## [0.58.1] - 2026-09-26

### Fixed

- Crash in `Pyo3` validators when an `Enum` member's `value` override emptied a list or dict holding the instance being read.

### Performance

- `uri` and `uri-reference` formats check the syntax directly instead of parsing each value into a URI.
- `Enum` members read their stored value directly instead of calling the `value` property in `Pyo3` validators.

## [0.58.0] - 2026-09-25

### Added

- `backend = Pyo3` on `#[jsonschema::validator]`, generating a validator that reads Python objects in place.
- `backend = Magnus` on `#[jsonschema::validator]`, generating a validator that reads Ruby objects in place.
- `jsonschema::meta::pyo3`, the bundled meta-schema validators for a schema held as a Python object.
- `jsonschema::meta::magnus`, the bundled meta-schema validators for a schema held as a Ruby object.
- `methods = { ... }` on `#[jsonschema::validator]`, selecting which of `is_valid`, `validate`, and `iter_errors` are generated.
- `json::Jsonb`, validating a Postgres `jsonb` value in place, behind the `jsonb` feature.

### Performance

- `oneOf` and `anyOf` whose branches each require a property fixed to a distinct string validate only the branch matching the instance's value.
- Generated `validate` checks `required` in the same pass over an object as `properties`, instead of looking up each required name.

### Fixed

- A `oneOf` over `$ref` branches beside a sibling none of them admits, which canonicalized to an `allOf` instead of `false`.
- `multipleOf` incorrectly accepted `1e-400` and other magnitudes below the smallest `f64` subnormal with `arbitrary-precision` (they are not zero).
- Numeric keywords panicked on a custom representation holding a number past `f64` without `arbitrary-precision`.

## [0.57.0] - 2026-09-22

### Added

- `PreparedDocument::unsatisfiable`, naming the keywords that leave each unsatisfiable subschema empty and where they are.

### Changed

- `PreparedDocument::unsatisfiable_pointers` is replaced by `PreparedDocument::unsatisfiable`.

### Fixed

- The instance path of a schema build error, which was empty instead of naming the keyword location that failed to compile.
- `PreparedDocument::unsatisfiable_pointers` passed over a subschema that admits no value only once its references resolve, such as an `allOf` over two `$ref`s.

### Performance

- Canonicalizing several subschemas of one prepared document parses each definition body once for the document instead of once per call.

## [0.56.0] - 2026-09-10

### Added

- `canonical::RawReason`, what stopped a run from modeling a document, and `canonical::RawView`, carrying it beside the document and a pointer to the subschema the run stopped on.
- `ValidationOptions::is_known_format`, whether a `format` of that name is checked under a draft.

### Changed

- **BREAKING**: `canonical::CanonicalView::Raw` carries a `canonical::RawView` in place of the document alone.
- Canonicalization of a `oneOf` whose branches share a region too wide to expand, which spent the document's whole intersection allowance on that choice and kept the document `Raw`.

### Performance

- Preparing or building a schema that names no base URI parses the default one once for the process instead of once per schema.
- Canonicalizing several subschemas of one prepared document compiles each pattern once for the document instead of once per call.
- Canonicalization reads the facets no checker covers once per node instead of once per containment query.

## [0.55.1] - 2026-09-08

### Changed

- Canonicalization of an `anyOf` over an `allOf` through a `$ref` to a union, which left that union nested inside the outer one.
- Canonicalization of an `anyOf` whose branch narrowing runs out of intersections, which left `true` as a branch inside the union.

## [0.55.0] - 2026-09-06

### Changed

- **BREAKING**: `canonical::ObjectViolationView` gained the `PatternValueFails` variant, which negation records for a `patternProperties` entry.
- Canonicalization of `not` over `patternProperties`, which kept the entry under `not` instead of recording the demand a key breaks.
- Canonicalization of `unevaluated*` beside a conditional reaching no key or index the node already evaluates, which spent a case on it.
- Canonicalization of a conditional split outgrowing its per-node case budget, which kept documents like the Open API 3.2 meta-schema `Raw`.
- Canonicalization of an `anyOf` over objects sharing a `properties` key under `patternProperties`, which settled only on a second pass.
- Canonicalization of `not` over an `allOf` folded through a reference, which settled only on a second pass.
- Canonicalization of a `multipleOf` divisor past `f64` precision, which was not taken to divide itself.
- Canonicalization of an `anyOf` over a value beside a window pinned to it, which settled only on a second pass.
- Canonicalization of `minProperties: 1` beside a `not` that already demands a key, which settled only on a second pass.

### Fixed

- `absolute_keyword_location` naming the sibling keyword whose validator carries the check: `maxLength` beside `minLength`, `minItems`, `maxItems` or `type` beside `items`, and a two-name `required` beside `properties`. [#1579](https://github.com/Stranger6667/jsonschema/issues/1579)
- `schemaLocation` in `evaluate` output naming `minLength` for a `maxLength` failure. [#1579](https://github.com/Stranger6667/jsonschema/issues/1579)

## [0.54.0] - 2026-09-06

### Added

- `backend = SerdeJson` on `#[jsonschema::validator]`, generating a validator that reads `serde_json::Value`.
- `PreparedDocument::unsatisfiable_pointers`, listing every subschema no value satisfies.

### Changed

- Canonicalization of `unevaluated*` beside `dependentSchemas` or `if`/`then`/`else`, which kept the document `Raw`.
- Canonicalization of `not` over `patternProperties`, which kept the document `Raw`.

### Performance

- `validate` and `iter_errors` check each assertion keyword with the `is_valid` path and build an error only for a failing one.
- `evaluate` holds its output tree in one allocation instead of one per node.
- A `pattern` of `^\S*$` scans bytes instead of decoding every character.
- `validate` on `properties` beside a two-name `required` confirms both names in the pass that checks the properties, instead of looking each up first.
- A string `enum` compares an option's length and first and last eight bytes before its full text.
- A JSON Pointer segment is scanned for `~` and `/` eight bytes at a time before it is copied.
- Canonicalization cloning leaves per intersection and the definition map per settled target.

### Fixed

- `type: array` with `items` and `minItems`/`maxItems` checking the built-in length bound even when a custom keyword overrides `minItems` or `maxItems`, so the bound was evaluated twice.
- A custom keyword overriding `type`, `required` or `maxLength` not replacing the built-in check for that keyword.
- A custom keyword overriding `items`, `minLength`, `properties` or `additionalProperties` leaving its sibling keywords unchecked.
- `#[jsonschema::validator]` generated code that named `serde_json` directly, so it needed the consumer crate to depend on `serde_json` too.
- Canonicalization of `not` over an object with `properties`, `patternProperties` and `additionalProperties`, which applied `additionalProperties` to the keys listed in `properties`.

## [0.53.0] - 2026-09-02

### Added

- `Location::segments`, iterating the segments without collecting them.
- `CanonicalizeOptions::prepare`, canonicalizing any number of a document's subschemas by JSON Pointer, with the document indexed once.
- **CLI**: the `--at POINTER` flag of `jsonschema canonicalize`, canonicalizing only the subschema at that pointer without breaking its references into the rest of the document.
- **CLI**: `jsonschema canonicalize` reads YAML schemas (`.yaml`/`.yml`) as well as JSON.
- `canonical::{ArrayView, IntegerView, NumberView, ObjectView, StringView, TypedGroupView}`, the payload types of `CanonicalView`, so consumers can name them in signatures.

### Fixed

- `jsonschema-value` failing to build with `default-features = false`.
- `jsonschema-value` failing to build for `wasm32-unknown-unknown`, which needs `getrandom`'s `wasm_js` backend.
- Draft 4 `type: integer` accepting numbers written with an exponent, like `1e2`.
- Draft 4 `type: integer` answering differently for the same number across representations.
- `uniqueItems` accepting `0` alongside `-0.0` in arrays of more than 15 items.

### Performance

- Canonicalizing an `allOf` of object schemas walks their property maps once instead of looking every key up.
- `properties` and `required` compare short names without `memcmp`.
- Building a schema is up to 5% faster, from cheaper cache sharing and resolving each `$ref` target once.
- Building a schema with an `$id` is up to 15% faster, from encoding each absolute location once.
- `required` scans small objects once instead of looking up each key.
- `enum` listing strings or integers, with or without `null`, matches against a set instead of comparing each candidate.
- `evaluate` is up to 33% faster, from rendering each node's locations once.
- **CLI**: 1.4-1.5x faster on large schemas, from reading files before parsing them.
- Draft 4 `type: integer` with `arbitrary-precision` no longer allocates a string per number.
- `type: integer`, and `type` sets containing it, are up to 54x faster on float-heavy instances with `arbitrary-precision`.
- Draft 4 `type: integer` is up to 20x faster for the `Pyo3` and `Magnus` representations.

## [0.52.1] - 2026-08-30

### Fixed

- `multipleOf` rejecting valid values like `1070468.14` for `0.01` without `arbitrary-precision`.

### Performance

- `minLength` and `maxLength` together now scan the string once.
- `multipleOf` with a fractional divisor is 8-16x faster.
- `unevaluatedProperties` is up to 2.9x faster.
- `evaluate` is up to 27% faster on reference-heavy schemas.

## [0.52.0] - 2026-08-26

### Added

- `Evaluation::is_valid`.
- `Location::is_empty`.
- `Display` for `ErrorEntry`.
- `ValidationOptions::offline` and `canonical::CanonicalizeOptions::offline`, refusing to fetch references outside the registry.
- `idna` Cargo feature, enabled by default, gating the `idn-hostname` and `idn-email` formats. [#1313](https://github.com/Stranger6667/jsonschema/issues/1313)
- **CLI**: the `--offline` flag of `jsonschema validate`, `jsonschema bundle` and `jsonschema dereference`.

### Changed

- `ValidationErrors`' `Display` gained the instance path of each error.
- **BREAKING**: With `default-features = false`, the `idn-hostname` and `idn-email` formats now require the new `idna` feature. Without it they are unknown formats, which are accepted by default, or rejected at build time under `should_ignore_unknown_formats(false)`. Add `idna` to the feature list to keep the previous behavior.

### Fixed

- Canonicalization not idempotent where a `patternProperties` `$ref` matches a key `properties` names.
- `is_valid` disagreeing with `validate`, `iter_errors`, and `evaluate` on a schema that reaches its own `$ref` twice, one of them under `not`.
- `format: email` and `format: idn-email` rejecting an empty quoted string as the local part (it should be accepted).
- `format: email` and `format: idn-email` rejecting an address literal whose `IPv6:` tag is not written in that exact case (the tag is case-insensitive).
- `format: email` accepting a non-ASCII character in the local part (it should be rejected).
- `ValidationOptions::with_draft` gating keywords on the vocabularies of the `$schema` it overrides, so the validator accepted every instance.

### Performance

- `iter_errors` collects into a single buffer instead of allocating and re-boxing an iterator at every schema node.

## [0.51.0] - 2026-08-23

### Added

- `ValidationOptions::with_vocabulary` and the `vocabularies` attribute on `jsonschema::validator`, declaring support for a vocabulary this crate does not implement.
- The `--vocabulary` flag of `jsonschema validate`.

### Changed

- `Vocabulary` gained the `FormatAssertion` variant, which its Draft 2020-12 URI parses to instead of `Vocabulary::Custom`, and is marked `non_exhaustive`.

### Fixed

- The `uniqueItems` length ceiling not reading an `items` or `contains` schema written as a `$ref`.
- The Draft 2020-12 Format-Assertion vocabulary read as an annotation, so a meta-schema requiring it accepted values its `format` rejects.
- An unrecognized `format` accepted under a meta-schema requiring the Format-Assertion vocabulary (it should be rejected).
- A meta-schema requiring a vocabulary this crate does not implement accepted (it should be rejected).
- The Draft 2019-09 Format vocabulary declared `true` read as an annotation, so a meta-schema requiring it accepted values its `format` rejects.
- The bundled `https://json-schema.org/draft/2020-12/meta/format-assertion` meta-schema not declaring its vocabulary, so a schema written against it annotated `format` instead of asserting it.
- A meta-schema without `$id` keeping its `$vocabulary` unread, so a schema written against it got every Draft 2020-12 vocabulary.
- A schema naming a bundled vocabulary meta-schema as its `$schema` rejected as an unknown meta-schema (it should build).
- The `regex` format reading the Rust regex dialect (it should read the ECMA-262 dialect in Unicode mode).
- The `uri-template` format rejecting an apostrophe in a literal (it should accept it, per RFC 6570 errata 6937).
- The `duration` format accepting weeks combined with a time part, such as `P1WT1H` (it should reject it).
- Stack overflow compiling `unevaluatedProperties` or `unevaluatedItems` beside a `$ref` that cycles back to the node, written as `#`, through its `$id`, or through a chain of definitions.

### Performance

- Building `unevaluatedProperties` or `unevaluatedItems` over a deep `allOf` or `$ref` chain costs its depth instead of its square.

## [0.50.1] - 2026-08-22

### Changed

- `CanonicalSchema::satisfiability` answers `Yes` for a string whose `pattern` or `format` a matching value can be built from.
- `CanonicalSchema::satisfiability` answers `No` where a `format` takes no string of the length the schema asks for.

### Fixed

- `CanonicalSchema::negate` taking apart a union that reads a definition through its own `if`, so a schema and its negation shared a value.
- `CanonicalSchema::subtract` dropping a Draft 4 array member an element demand partly takes.
- `CanonicalSchema::covers` answering `Yes` where a Draft 4 element demand refuses a member.
- A string schema whose `maxLength` is `0` keeping a `pattern`, `format`, or content facet unread, so the same constraints written in one object and written as an `allOf` reached different canonical forms.

### Performance

- `not` over a wide object schema costs its branch count instead of its square.
- `not` over an object schema is linear in its property count, not quadratic.
- `not` over an object schema with `additionalProperties: false` no longer costs cubic time in its property count.

## [0.50.0] - 2026-08-20

### Added

- `CanonicalSchema::union` and `CanonicalSchema::subtract`.
- `CanonicalizationError::UnsupportedResult`, reported where the canonical form does not support a set operation's result.
- `OperandMismatch::DocumentRoots`, reported where both operands read `#` and it names a different document on each side.
- **CLI**: `jsonschema validate -i INSTANCE` without a `SCHEMA` argument validates each instance against the schema named in its own `$schema` property. [#1470](https://github.com/Stranger6667/jsonschema/issues/1470)

### Changed

- `CanonicalSchema::is_satisfiable` is now `CanonicalSchema::satisfiability`, answering `Yes`, `No`, or `Unknown` - `Yes` wherever a value can be exhibited, not only for the forms listing their members.
- `CanonicalSchema::covers` decides through the difference as well: `No` where the argument keeps values the receiver rejects, `Yes` where nothing is left over.
- `CanonicalSchema::is_subset_of` is now `CanonicalSchema::covers`, answering `Yes`, `No`, or `Unknown` for whether the receiver admits every value the argument admits.
- `CanonicalSchema::negate` returns `Result` rather than `Option`.
- `CanonicalizationError::UnmodeledOperand` is now `CanonicalizationError::UnsupportedOperand`, and means only that an operand is a `Raw` pass-through.
- A conjunction over a `$ref` folds through the body it names, so canonicalizing a document and combining its parts with the set operations reach one form; a document holding a reference cycle keeps the form it had.

### Fixed

- Combining nodes of two different documents repointing a `$ref` to `#` at the combined result instead of the document it was written in, including one named by a definition the result keeps.
- Intersecting a `$ref` whose target is `true` or `false`, which panicked.
- A key constraint left un-narrowed once a run is out of intersections, which panicked on the next read of it.
- `CanonicalSchema::covers` answering `Unknown` for a schema against itself, where that schema is a `$ref`.
- `CanonicalSchema::union` keeping a `$ref` beside the schema it names, where the other three operations read through it.
- `CanonicalSchema::covers` and `CanonicalSchema::subtract` cancelling two nodes written the same way whose `#` names a different document.
- Two results accepting the same values comparing unequal over the part of their documents neither reads.
- `additionalProperties` reaching a key the pattern map matches when a finite key constraint closes the map, which dropped values both operands accept.
- A recursive definition stopping every other pointer in the document from being read through.
- One `$defs` entry read past a wider schema written out at every use, rather than kept as the pointer it was.
- Set operations rejecting one document canonicalized twice, and a pruned result rejected against the document it came from, where the maps resolve every shared reference the same way.
- Set operations comparing a `$ref` as a pointer instead of reading through it, so a schema written with a `$ref` did not cancel against the same schema written out.
- `CanonicalSchema::subtract` asking for a complement where the difference is one of the operands or empty, declining on schemas it can subtract.
- Set operations keeping `$defs` entries the result no longer references, which then showed up in the emitted schema.
- `CanonicalSchema::union` declining over an approximated intersection, where the union itself is exact.
- Resolving a reference against a base URI that carries a fragment, which happens when a Draft 4-7 `$id` contains one. [#1473](https://github.com/Stranger6667/jsonschema/issues/1473)
- `unevaluatedProperties` and `unevaluatedItems` ignoring an `$id` on a subschema they walk through, so a relative `$ref` inside it resolved against the enclosing resource.

### Performance

- **CLI**: ~25% less CPU per run from compile-time meta-schema validators.

## [0.49.9] - 2026-08-09

### Added

- Canonicalization of a `oneOf` whose branches name object targets a required constant tells apart, which degrades to a union.

### Changed

- `CanonicalSchema::to_json_schema` on a definition emits only the definitions that one names, not the whole document's.

### Fixed

- Canonicalization running without end on a conjunction over unions; past a ceiling on the meets it takes, the document stays unmodeled.

## [0.49.8] - 2026-08-08

### Performance

- Up to 380x faster canonicalization of a `oneOf` whose overlapping branches carry many properties, which no longer removes shared regions the exactly-one spelling discards.

### Fixed

- Draft detection treating the version-less `http://json-schema.org/schema` meta-schema URI as a custom dialect, where it names the current draft.
- A `patternProperties` entry matching every key leaving `additionalProperties: false` spelled as a key constraint, where it forbids nothing.
- `unevaluatedProperties`/`unevaluatedItems` set to `true` forcing the whole document to stay unmodeled beside an unresolved applicator, where the keyword rejects nothing regardless of the evaluated set.
- `unevaluatedProperties`/`unevaluatedItems` beside a `$ref` forcing the whole document to stay unmodeled, where the reference's own evaluated properties or items are known once it is resolved.

## [0.49.7] - 2026-08-07

### Added

- `CanonicalizeOptions::with_retriever` to fetch external resources absent from the registry.
- `CanonicalizeOptions::with_base_uri` to resolve relative references in the root schema.
- Canonicalization of a `oneOf` whose branches name disjoint targets, which degrades to a union.
- Canonicalization of a vacuous `patternProperties` entry beside schema-valued `additionalProperties`, where matching keys escape its value constraint.
- Canonicalization of a Draft 4 closed pattern map with a reference nested under a property.
- Canonicalization of Draft 4 closed pattern maps that meet through an applicator.
- The complement of a reference back to a target already being negated, which stays symbolic instead of declining.
- `CanonicalSchema::definition` resolving `#` to the document the handle was read against.

### Performance

- Up to 150x faster canonicalization of `not` over a union of many branches.
- 2% faster emission of canonical schemas, which no longer formats copied string values.
- 5% faster emission of canonical schemas, which no longer formats object keys while copying them.
- Up to 12% faster canonicalization of schemas that repeatedly intersect the same branches.
- 13% faster canonicalization of a non-dynamic OpenAPI document, which no longer scans every schema object for dynamic references.
- Faster canonicalization of schemas with local `$defs` references, which avoid decoding unescaped definition names.
- 23% faster canonicalization of an object whose keys a finite property-name set spells.
- 3% faster intersection of schemas where one side constrains nothing.
- Up to 31x faster canonicalization of a `oneOf` whose many branches overlap.
- Up to 14x faster canonicalization of a union whose object branches share no values.
- 7% faster canonicalization of schemas that reach the same pair of nodes repeatedly.
- 5% faster canonicalization of objects, whose property maps no longer reach the allocator.
- Up to 8% faster canonicalization of schemas that reach `true` and `false` subschemas repeatedly.
- 2% faster canonicalization of schemas that assert known string formats.

### Fixed

- `CanonicalSchema::definition` and `CanonicalSchema::definitions` handing out a target that names the document root without that document, where `#` points at the target instead.
- An `items` tail beyond an array's length ceiling surviving canonicalization, where it governs no element.
- `CanonicalSchema::to_json_schema` leaving the document root out of a node emitted below it, where `#` points at that node instead.

## [0.49.6] - 2026-08-06

### Added

- Canonicalization of a negated `uniqueItems`, where the complement demands a repeated element under the length floor two elements imply.
- Canonicalization of a negated array tuple, where each position's complement stands under the length that reaches it.
- Canonicalization of `contains` demands sharing no value, where their counts add up into a length floor.
- `CanonicalSchema::negate` through references, where the complement of the resolved target takes the reference's place.
- Canonicalization of negated `propertyNames` and `additionalProperties`, where the complement spells the violating-key demand instead of a `not` residual.
- Canonicalization of negated `additionalProperties` under Draft 4, where the violating-key demand spells the closed property map.
- Canonicalization of `not` a reference, where the complement of the resolved target takes the pointer's place.
- Canonicalization of a negated `oneOf`, where the complement spells the values no branch admits beside the values two branches share.
- Canonicalization of negated `items` under Draft 4, where the violating-element demand spells the barred element schema.

### Changed

- `ArrayView` reports distinctness in three states, so an array demanding a repeated element reads apart from one demanding distinct elements.

### Fixed

- `CanonicalSchema::negate` keeping a root self-reference in the complement, where it points at the complement instead of the source.
- An `additionalItems` that tails no tuple keeping the whole document unmodeled under Draft 2020-12.

## [0.49.5] - 2026-08-05

### Added

- Canonicalization of `not` an integer schema under Draft 4, which the number leaf carries as barred integers.
- Canonicalization of `not` a `multipleOf`, which numeric leaves carry as barred divisors.
- Canonicalization of `not` an integer schema, where a barred divisor of one spells the non-integer numbers.
- Canonicalization of `not` a `pattern`, which string leaves carry as barred patterns.
- Canonicalization of `not` a typed value set under Draft 4, such as `{"type": "integer", "enum": [1, 2]}`.
- `CanonicalSchema::is_subset_of`, whether the other schema admits every value this one admits.
- Canonicalization of a reference cycle carrying no assertion, which admits every value.

### Fixed

- `CanonicalSchema::is_subset_of` failing to prove a union of array branches a subset of itself.
- `CanonicalSchema::intersect` admitting values one side rejects when its `additionalProperties` governs the keys the other side's `patternProperties` match.
- A satisfiable `multipleOf` schema collapsing to the empty set when `f64` rounds its bounds together.
- Two spellings of one number canonicalizing to different texts under `arbitrary-precision` when the fraction exceeds the expansion cap.
- Numeric bounds and `multipleOf` comparing values through a lossy `f64` conversion under `arbitrary-precision`, such as `1e-400` passing `{"maximum": 0}`.
- A union branch left unabsorbed when a sibling complement shed a conjunct from another branch.
- A union keeping an integer branch beside a number branch that admits every value of it.

## [0.49.4] - 2026-08-04

### Added

- Canonicalization of `not` a string format, which the string leaf carries as barred formats.
- Canonicalization of `not` an existential demand, which an array fails exactly when no element matches.
- Canonicalization of `not` a string value set, which the string leaf carries as excluded values.
- Canonicalization of `unevaluatedItems` beside `contains`, where the elements it matches are evaluated and the tail admits either.
- Canonicalization of `unevaluated*` beside `anyOf` or `oneOf`, where every branch evaluating the same keys or indexes pins what is left over.
- Canonicalization of `not` an array element schema, which an array fails exactly when one element violates it.
- `CanonicalSchema::intersect`, the values both schemas admit.
- `CanonicalSchema::negate`, the values a schema rejects.
- `CanonicalSchema::definition`, one reference target by URI.

### Fixed

- An integer past `i64` admitted by a fractional bound `f64` rounds it onto, such as `-10000000000000000000000000` under `{"maximum": -10000000000000000000000000.1}`.
- An integer past `2^53` admitted by a bound `f64` rounds onto it, such as `9007199254740992` under `{"minimum": 9007199254740993}`.
- A `contains` subschema beside both `minContains` and `maxContains` overwriting a sibling keyword of the same name, such as `items`.

### Performance

- `CanonicalSchema` hashing and equality cost the node instead of the whole document.

## [0.49.3] - 2026-08-02

### Added

- Canonicalization of a recursive schema with no finite witness, which now folds to `false`.
- Canonicalization of `$dynamicRef` and `$recursiveRef`, which resolve through the dynamic scope and stay symbolic like any other reference. A dangling `$dynamicRef` errors rather than staying `Raw`.
- Canonicalization of `minContains` under `uniqueItems`, where a demand asking for more matches than its own schema has distinct values now folds to `false`.
- Canonicalization of a Draft 4 `patternProperties` coverage closed by `additionalProperties: false`, spelled as the closed map it was parsed from.
- Canonicalization of a `oneOf` whose branches repeat, where a repeated branch can never contribute exactly one match.
- Canonicalization of a `$ref` whose target is an empty schema, which now folds to `false`.
- Canonicalization of `unevaluatedItems` beside `allOf`, where every branch must pass and so the indexes they evaluate are known without the instance.
- Canonicalization of `unevaluatedProperties` beside `allOf`, where every branch must pass and so what they evaluate is known without the instance.
- Canonicalization of a Draft 4 `type` list holding `integer` beside other types with `enum`, which previously modeled only when spelled as an `allOf`.
- Canonicalization of `patternProperties` patterns matching finitely many keys, such as `^a$` and `^(a|b)$`.
- Canonicalization of `unevaluatedProperties` and `unevaluatedItems` when no in-place applicator sits beside them.

### Fixed

- `additionalItems` values that are not schemas silently ignored beside an array-form `items` (they should fail the build like `additionalProperties`).
- `additionalItems` beside a boolean `items` rejecting every instance, such as `{"additionalItems": false, "items": false}`.
- `additionalItems` beside a non-array `items` value failing schema compilation with an error blaming `additionalItems` (the keyword should be ignored).
- Draft 4 rejecting a size bound at or past `2^64`, such as `{"maxItems": 18446744073709551616}`.
- An integer past the `f64` range admitted by a fractional bound it exceeds, such as `1e400` under `{"exclusiveMaximum": 0.1}`.
- A `$ref` at the root of an `$id`-bearing subresource dropped as a self-reference when its pointer matched the one that reached that subresource.
- Canonicalization reusing one definition's body for a same-named definition in another resource, when the name spells a canonical URI.
- `unevaluatedItems` counting `prefixItems` as evaluating elements before Draft 2020-12, where it is not a keyword.

### Performance

- Up to 70% faster `evaluate` by building each location in a single allocation instead of two, reusing the instance location a node already built, and caching evaluation paths across instance nodes.

## [0.49.2] - 2026-07-28

### Performance

- Faster serialization of canonicalized schemas.
- Faster macro code generation for subschemas with many keywords.
- Up to 70x faster canonicalization of `multipleOf` beside numeric bounds far from zero.

## [0.49.1] - 2026-07-25

### Fixed

- `jsonschema-value`: Ruby builds on x64-mingw-ucrt.

## [0.49.0] - 2026-07-25

### Added

- Generic JSON input: `options_for` builds a validator over any instance representation implementing `json::Json`, so instances validate without conversion to `serde_json::Value`. [#239](https://github.com/Stranger6667/jsonschema/issues/239)
- `meta::validate_for` and `meta::is_valid_for` for checking a schema document held in any representation implementing `json::Json` against its meta-schema.
- **EXPERIMENTAL**: Schema canonicalization via `jsonschema::canonicalize`. It reduces a reasonable subset of JSON Schemas to their normal forms.

### Fixed

- `multipleOf` incorrectly accepted integers past `u64` that are not multiples of the divisor.

## [0.48.5] - 2026-07-22

### Fixed

- Packaging issue again.

## [0.48.4] - 2026-07-22

### Fixed

- Packaging issue.

## [0.48.3] - 2026-07-22

### Changed

- **INTERNAL**. Extract common JSON Schema semantic into a separate `jsonschema-value` crate.

### Performance

- Avoid map lookups in some `properties` validators.
- Faster validation of `{"type": "array", "items": {...}}` schemas.

## [0.48.2] - 2026-07-21

### Performance

- Faster validator compilation by pre-sizing internal caches.

## [0.48.1] - 2026-07-17

### Fixed

- Missing `required` errors in `evaluate()` output for schemas with `properties` and a two-entry `required` array. [#1220](https://github.com/Stranger6667/jsonschema/issues/1220)
- `contentEncoding` errors for invalid UTF-8 after decoding incorrectly had empty `instance_path` and `schema_path`.

### Performance

- Faster code generation for `#[jsonschema::validator]` (~5% across benchmarked schemas), via aliasing repeated paths in the emitted code.

## [0.48.0] - 2026-07-16

### Added

- `iter_errors` for `#[jsonschema::validator]`-generated validators.

### Fixed

- Per-branch context on generated `anyOf` and `oneOf` validation errors, matching runtime validators.
- `$recursiveRef` in generated validators incorrectly resolved to the innermost `$recursiveAnchor` (it should resolve to the outermost one).
- Integer instances just outside the `i64`/`u64` range incorrectly compared against numeric bounds through lossy `f64` rounding under `arbitrary-precision` (e.g. `{"minimum": -9223372036854775808}` accepted `-9223372036854775809`).

### Changed

- One canonical number spelling from `canonical::json::to_string` under `arbitrary-precision` (`"1e-2"` becomes `"0.01"`, `"1.50"` becomes `"1.5"`) and correctly-rounded float parsing (`serde_json`'s `float_roundtrip`).

### Performance

- Faster `multipleOf` validation for integer instances with integer divisors, via integer arithmetic instead of floating-point modulo.

## [0.47.0] - 2026-07-08

### Added

- `#[jsonschema::validator]` attribute macro (behind the `macros` feature) that compiles a JSON Schema into `is_valid` and `validate` implementations at build time.
- `Keyword::iter_errors` for reporting multiple validation errors from a single custom keyword. [#1071](https://github.com/Stranger6667/jsonschema/discussions/1071)

### Changed

- Bump MSRV to `1.85.0`.

### Performance

- Faster meta-schema validation and schema compilation with the `macros` feature, via compile-time meta-schema validators.

### Fixed

- `type` under `items` asserted with the Validation vocabulary disabled.
- Disabled vocabularies ignored for `$ref` targets without their own `$schema` (e.g. `$defs` entries).

## [0.46.10] - 2026-07-05

### Fixed

- Stack overflow with a self-referential `$dynamicRef` combined with `unevaluatedProperties` or `unevaluatedItems`.
- Incorrect `unevaluatedProperties` and `unevaluatedItems` results when a meta-schema disables the Applicator vocabulary.

## [0.46.9] - 2026-07-02

### Fixed

- `multipleOf` incorrectly rounds integer instances above 2^53 to `f64` before the divisibility check on builds without the `arbitrary-precision` feature.
- Stack overflow while preparing a registry containing deeply nested schema documents.

## [0.46.8] - 2026-07-01

### Fixed

- `idn-email` format rejected non-ASCII characters in quoted local parts (e.g. `"δοκιμή"@example.com`).

## [0.46.7] - 2026-06-30

### Fixed

- `idn-hostname` format accepted A-labels that decode to a disallowed code point (e.g. `xn--7a`).

## [0.46.6] - 2026-06-24

### Added

- `IntoRegistryResource` for `Arc<Value>`. [#1129](https://github.com/Stranger6667/jsonschema/issues/1129)

### Fixed

- `prefixItems` incorrectly recognised as a known keyword in Draft 2019-09 and earlier (it is 2020-12 only).
- `pattern` validation errors displayed the internally translated regex instead of the original schema pattern. [#1149](https://github.com/Stranger6667/jsonschema/issues/1149)

## [0.46.5] - 2026-05-13

### Fixed

- Percent-encoded characters in `$ref` URI fragments (e.g. `#/$defs/Request%20class`) are now decoded when stored as `schema_path`.

## [0.46.4] - 2026-05-01

### Fixed

- Panic in the regex engine when matching against patterns with very large `{0,N}` quantifiers.

## [0.46.3] - 2026-04-28

### Fixed

- Memory not reclaimed when a `Validator` for a schema with recursive `$ref` or `$dynamicRef` is dropped. [#1125](https://github.com/Stranger6667/jsonschema/issues/1125)
- Compilation failure on `wasm32-wasip1` and `wasm32-unknown-emscripten` targets.

## [0.46.2] - 2026-04-20

### Fixed

- `required` not enforced when `additionalProperties` is a schema object and `required` lists exactly 2 keys.

## [0.46.1] - 2026-04-18

### Fixed

- `required` not enforced when `properties` has 15 or more entries and `required` lists exactly 2 keys.

## [0.46.0] - 2026-04-10

### Added

- `ValidatorMap` for validating instances against subschemas identified by URI-fragment JSON pointer. [#1075](https://github.com/Stranger6667/jsonschema/pull/1075)
- **CLI**: Accept multiple values after `-i`/`--instance` (e.g. `jsonschema validate schema.json -i *.json`). [#1085](https://github.com/Stranger6667/jsonschema/issues/1085)
- `dereference` function to recursively inline `$ref` references. [#422](https://github.com/Stranger6667/jsonschema/issues/422)
- **CLI**: `jsonschema dereference` subcommand to dereference a schema from the command line.

### Breaking Changes

- Registry construction now uses an explicit prepare step, and `with_registry` now borrows the prepared registry. `ValidationOptions::with_resource` and `ValidationOptions::with_resources` were removed in favor of building a `Registry` first. See the [Migration Guide](MIGRATION.md) for the details.

### Performance

- Avoid registry clones and document clones during validator construction. This improves real-world schema compilation by roughly 10-20% in internal benchmarks.

## [0.45.1] - 2026-04-06

### Fixed

- Incorrect handling of `multipleOf` validation for negative numeric instances.
- Incorrect handling of `duration` format when hours and seconds appear without minutes, or years and days without months.

## [0.45.0] - 2026-03-08

### Added

- `bundle(schema)` / `async_bundle(schema)` / `ValidationOptions::bundle`: produce a Compound Schema Document with external `$ref` targets embedded in a draft-appropriate container (`definitions` for Draft 4/6/7, `$defs` for Draft 2019-09/2020-12) while preserving `$ref` values. [#791](https://github.com/Stranger6667/jsonschema/issues/791).
- **CLI**: `jsonschema validate` and `jsonschema bundle` subcommands. Flat invocation (`jsonschema schema.json -i …`) is deprecated — use `jsonschema validate` instead. [#791](https://github.com/Stranger6667/jsonschema/issues/791).
- `ValidationError::absolute_keyword_location()` to get the absolute keyword location URI of the schema node that produced the error. [#737](https://github.com/Stranger6667/jsonschema/issues/737).

### Changed

- `ValidationError::into_parts()` now returns `ValidationErrorParts` instead of a tuple.

## [0.44.1] - 2026-03-03

### Fixed

- `hostname` format now applies legacy RFC 1034 semantics in Draft 4/6 and keeps IDNA A-label validation in Draft 7+.

## [0.44.0] - 2026-03-02

### Added

- `canonical::json::to_string(value)` for canonical JSON serialization (stable key ordering and numeric normalization), useful for deduplicating equivalent JSON Schemas.

### Fixed

- Do not produce annotations for non-string instances from `contentMediaType`, `contentEncoding`, and `contentSchema` keywords.

## [0.43.0] - 2026-02-28

### Performance

- Optimize `pattern` and `patternProperties` for `^(a|b|c)$` alternations via linear array scan.
- Optimize `^\S*$` patterns by replacing regex with a direct ECMA-262 whitespace check.

### Fixed

- `anyOf`, `format`, `unevaluatedProperties`, and `unevaluatedItems` now correctly collect annotations per spec.

## [0.42.2] - 2026-02-26

### Fixed

- SWAR digit parser accepted bytes `:`–`?` (0x3A–0x3F) as valid digits during `date`, `time`, and `date-time` format validation, potentially allowing malformed values to pass.

### Performance

- Extend `pattern` prefix optimization to handle escaped slashes (`^\/`) and exact-match patterns (`^\$ref$`).
- Specialize `enum` for cases when all variants are strings.

## [0.42.1] - 2026-02-17

### Performance

- Reduce dynamic dispatch overhead for non-recursive `$ref` resolution.
- Cache ECMA regex transformations during `format: "regex"` validation.

## [0.42.0] - 2026-02-14

### Added

- `JsonType::as_str` method for zero-allocation type name access.
- `ValidationErrorKind::keyword` is now public.
- `tls-ring` feature flag to opt into using `ring` as the TLS crypto provider instead of the default `aws-lc-rs`. [#997](https://github.com/Stranger6667/jsonschema/pull/997)
- **CLI**: Support YAML (`.yaml`/`.yml`) instance files in text output mode. [#988](https://github.com/Stranger6667/jsonschema/pull/988)

### Changed

- **BREAKING**: Default TLS crypto provider switched back to `aws-lc-rs`. Users who need `ring` can opt in via the `tls-ring` feature flag. This resolves potential conflicts with other libraries using `aws-lc-rs`. [#997](https://github.com/Stranger6667/jsonschema/pull/997)

### Fixed

- Panic when validating `$ref` targets that resolve to boolean schemas.

### Performance

- Cache formatted schema locations with `OnceLock` to avoid repeated formatting during `evaluate()`.

## [0.41.0] - 2026-02-04

### Performance

- Replace regex-based `uri-template` format validation with a hand-rolled RFC 6570 parser.
- Specialize `items` keyword for simple type schemas (`{"type": "string"}`, `{"type": "number"}`, etc.) to eliminate dynamic dispatch overhead.
- Precompute regex matches on known properties.
- Faster `unevaluatedProperties` validation via O(1) property lookup and short-circuit `oneOf` evaluation.
- Use HashMap for large set of properties.
- Lower HashMap threshold from 40 to 15 properties for faster property lookups.

## [0.40.2] - 2026-01-30

### Changed

- Exclude internal `tracker` field from `ValidationError` Debug output.
- Switch HTTP client TLS crypto backend from `aws-lc-rs` to `ring` to simplify building from source on some Linux distributions. [#957](https://github.com/Stranger6667/jsonschema/issues/957)

### Fixed

- `type: integer` validation in Draft 4 now correctly accepts large integers outside the i64/u64 range when `arbitrary-precision` feature is enabled.

## [0.40.1] - 2026-01-30

### Changed

- `ValidationErrorKind::Custom` now includes a `keyword` field containing the custom keyword name.

### Performance

- Faster validation via cost-based keyword ordering.
- Faster `patternProperties` for simple prefix patterns (e.g., `^x-`).

## [0.40.0] - 2026-01-18

### Added

- `HttpOptions` and `ValidationOptions::with_http_options()` for configuring HTTP client behavior (timeouts, TLS verification, custom CA certificates) when fetching external schemas.
- **CLI**: `--timeout`, `--connect-timeout`, `--insecure`, and `--cacert` flags for HTTP configuration.

## [0.39.0] - 2026-01-16

### Added

- `ValidationError::evaluation_path()` for the dynamic path including `$ref` traversals.

### Changed

- **BREAKING**: Simplified custom keyword API - `Keyword::validate` no longer receives path parameters, and `ValidationError::custom` only takes a message.

### Fixed

- `schemaLocation` in evaluation output now excludes `$ref`/`$dynamicRef`/`$recursiveRef` per JSON Schema spec.

### Performance

- `evaluate()`: 4.5-30x faster on complex schemas, 12-89% faster overall.
- Recursive schemas with `oneOf`/`anyOf`: ~4000x faster via memoization. [#930](https://github.com/Stranger6667/jsonschema/issues/930)

## [0.38.1] - 2025-12-25

### Fixed

- `multipleOf` validation for integer values between `2^53` and `i64::MAX` with `arbitrary-precision` feature.

## [0.38.0] - 2025-12-24

### Added

- `EmailOptions` for configuring `email` format validation. [#903](https://github.com/Stranger6667/jsonschema/pull/903)

### Fixed

- Use-after-free in async `$ref` resolution when multiple refs target the same external URL with different fragments. [#906](https://github.com/Stranger6667/jsonschema/issues/906)
- `multipleOf` validation for large u64 values beyond `i64::MAX` with `arbitrary-precision` feature.
- `Validator` not being `Send + Sync` on WASM targets. [#915](https://github.com/Stranger6667/jsonschema/issues/915)

## [0.37.4] - 2025-11-30

### Fixed

- Stack overflow during validation of schemas with circular `$ref` chains (e.g., `a` -> `b` -> `a`).
- Local `$ref` resolution within fragment-extracted external resources. [#892](https://github.com/Stranger6667/jsonschema/issues/892)

### Removed

- Deprecated `PrimitiveType` & `PrimitiveTypesBitMap`.

## [0.37.3] - 2025-11-28

### Fixed

- External resources not discovered within subresources of local `$ref` targets. [#892](https://github.com/Stranger6667/jsonschema/issues/892)

## [0.37.2] - 2025-11-27

### Added

- `JsonTypeSet::len()` and `JsonTypeSet::remove()` helpers for managing type sets.

### Fixed

- External resources not discovered through chained local `$ref` references. [#892](https://github.com/Stranger6667/jsonschema/issues/892)

## [0.37.1] - 2025-11-19

### Fixed

- Stack overflow on empty `$ref` value. [#886](https://github.com/Stranger6667/jsonschema/issues/886)

## [0.37.0] - 2025-11-19

### Added

- `evaluate()` top-level function for convenient access to structured validation output.
- **CLI**: Schema-only validation now also validates all referenced schemas. [#804](https://github.com/Stranger6667/jsonschema/issues/804)
- Support for additional `contentEncoding` values per RFC 4648: `base64url`, `base32`, `base32hex`, and `base16`. These encodings are now validated alongside the existing `base64` support in Draft 6 and 7. [#26](https://github.com/Stranger6667/jsonschema/issues/26)
- `validator.iter_errors(instance).into_errors()`. It returns a `ValidationErrors` type that collects validation errors and implements `std::error::Error`. [#451](https://github.com/Stranger6667/jsonschema/issues/451)

### Changed

- **BREAKING**: `ValidationError` fields are private; use `instance()`, `kind()`, `instance_path()`, and `schema_path()` instead of accessing struct fields directly.
- **BREAKING**: `ErrorIterator` is now a newtype wrapper instead of `Box<dyn ValidationErrorIterator>`.

### Performance

- `validate` and other APIs returning `Result<_, ValidationError>` are 5–10% faster in some workloads due to the smaller error handle.
- `evaluate`: Avoiding deep clones of unmatched keyword values (e.g., `title`, `description`, `examples`) on every schema node evaluation by using `Arc` internally. Can be multiple times faster for schemas with large annotations.

## [0.36.0] - 2025-11-18

### Added

- **CLI**: Structured `--output flag|list|hierarchical` modes now stream newline-delimited JSON records with schema/instance metadata plus JSON Schema Output v1 payloads (default `text` output remains human-readable).
- **CLI**: `--errors-only` flag to suppress successful validation output and only show failures.
- **CLI**: When invoked with only a schema file (no instances), validates the schema against its meta-schema. [#804](https://github.com/Stranger6667/jsonschema/issues/804)
- New `Validator::evaluate()` API exposes JSON Schema Output v1 (flag/list/hierarchical) reports along with iterator helpers for annotations and errors.
- `meta::validator_for()` function to build validators for meta-schema validation with full `Validator` API access.
- `Validator` now implements `Clone`. [#809](https://github.com/Stranger6667/jsonschema/issues/809)

### Removed

- `Validator::apply()`, `Output`, and `BasicOutput` types have been removed in favor of the richer `evaluate()` API.

## [0.35.0] - 2025-11-16

### Added

- Support for custom meta-schemas. Schemas with custom `$schema` URIs can now be used by registering their meta-schemas in the `Registry` via `jsonschema::options().with_registry()`. [#664](https://github.com/Stranger6667/jsonschema/issues/664)
- `arbitrary-precision` feature for exact numeric validation of large integers and decimals beyond standard floating-point limits. [#103](https://github.com/Stranger6667/jsonschema/issues/103)
- Support for HTTPS `$schema` URIs for drafts 04, 06, and 07 (e.g., `https://json-schema.org/draft-07/schema`). [#802](https://github.com/Stranger6667/jsonschema/issues/802)

### Changed

- **BREAKING**: `meta::is_valid` now panics for unknown `$schema` values instead of defaulting to Draft 2020-12. `meta::validate` returns an error for unknown `$schema` values. Use `meta::options().with_registry()` to validate schemas against custom meta-schemas.
- **BREAKING**: `Resource::from_contents` no longer returns `Result` and always succeeds, since draft detection no longer fails for unknown `$schema` values.

### Removed

- **BREAKING**: `meta::try_is_valid` and `meta::try_validate`. Use `meta::is_valid` and `meta::validate` instead.
- **BREAKING**: `primitive_type` module (deprecated since 0.30.0). Use `jsonschema::types` instead.

### Performance

- `required`: short-circuit when the instance object has fewer properties than required keys.

## [0.34.0] - 2025-11-14

### Changed

- **BREAKING**: `BasicOutput` and `Annotations` no longer have lifetime parameters. Update type annotations from `BasicOutput<'a>` to `BasicOutput` and `Annotations<'a>` to `Annotations`.
- `referencing`: URI caching now avoids hash collisions and reduces lock contention.
- Update `fluent-uri` to `0.4.1`.
- Bump MSRV to `1.83.0`.
- Drop the `Send + Sync` bounds from `Retrieve`/`AsyncRetrieve` on `wasm32`.
- Use the new `draftX::meta::validator()` helper so meta-schema validators lazy-init on `wasm32` while native targets keep borrowing the cached `jsonschema::meta::MetaValidator`.

### Fixed

- Hostname and IDN hostname formats now decode `xn--` labels, reject leading combining marks/uppercase prefixes, and enforce the latest JSON Schema punycode context rules.
- Restore `wasm32-unknown-unknown` support. [#785](https://github.com/Stranger6667/jsonschema/issues/785)

### Performance

- `apply` now reuses cached schema locations, URI fragments, and buffers for up to ~2.5x faster validation.
- Recursive and regular `$ref` compilation deduplicates validator nodes, which decreases the memory usage and improves performance.
- Validator compilation restores the regex cache for faster builds on regex-heavy schemas and precomputes absolute schema locations, trading a bit of compile time for faster `apply` on location-heavy workloads.
- Large schema compilation is significantly faster. [#755](https://github.com/Stranger6667/jsonschema/issues/755)
- `unevaluatedProperties` validation is 25-35% faster through optimized property marking and early-exit paths.
- `unevaluatedProperties` memory usage drastically reduced by eliminating redundant registry clones during compilation.
- `unevaluatedItems` validation is ~10% faster through early-exit optimizations and eliminating redundant validations in combinators.

### Removed

- **BREAKING**: `Validator::config` to reduce the memory footprint.
- **BREAKING**: Public `DRAFT4_META_VALIDATOR`, `DRAFT6_META_VALIDATOR`, `DRAFT7_META_VALIDATOR`, `DRAFT201909_META_VALIDATOR`, and `DRAFT202012_META_VALIDATOR` statics. Use `draftX::meta::validator()` helper functions instead (e.g., `draft7::meta::validator()`).

## [0.33.0] - 2025-08-24

### Fixed

- **BREAKING**: `instance_path` segments are now unescaped when iterating. `LocationSegment::Property` now holds `Cow<'_, str>` and `LocationSegment` is no longer `Copy`. [#788](https://github.com/Stranger6667/jsonschema/issues/788)

## [0.32.1] - 2025-08-03

### Changed

- Bump `fancy-regex` to `0.16`.

## [0.32.0] - 2025-07-29

### Added

- Added missing `context` field to `ValidationErrorKind::OneOfMultipleValid`.

### Changed

- Improved error message for `enum`.

## [0.31.0] - 2025-07-28

### Added

- **CLI**: flag `-d, --draft <4|6|7|2019|2020>` to enforce a specific JSON Schema draft.
- **CLI**: flags `--assert-format` and `--no-assert-format` to toggle validation of `format` keywords.
- Added `context` for `ValidationErrorKind::AnyOf` and `ValidationErrorKind::OneOfNotValid` which contains errors for all subschemas, each inside a separate vector with an index matching subschema ID.

### Fixed

- Improve the precision of `multipleOf` for float values.

### Changed

- Bump `fancy-regex` to `0.15`.

## [0.30.0] - 2025-04-16

### Added

- `JsonType` and `JsonTypeSet`.
- `ValidationOptions::with_base_uri` that allows for specifying a base URI for all relative references in the schema.
- Configuration options for the underlying regex engine used by `pattern` and `patternProperties` keywords.

### Changed

- Better error messages for relative `$ref` without base URI.

### Fixed

- **CLI**: Inability to load relative file `$ref`. [#725](https://github.com/Stranger6667/jsonschema/issues/725)

### Removed

- Internal cache for regular expressions.

### Deprecated

- `PrimitiveType` and `PrimitiveTypesBitMap`.

## [0.29.1] - 2025-03-27

### Added

- `Hash`, `PartialOrd`, `Ord` and `serde::Serialize` for `Location`.
- Make `Location::join` public.

## [0.29.0] - 2025-02-08

### Breaking Changes

- All builder methods on `ValidationOptions` now take ownership of `self` instead of `&mut self`.
  This change enables better support for non-blocking retrieval of external resources during the process of building a validator.
  Update your code to chain the builder methods instead of reusing the options instance:

  ```rust
  // Before (0.28.x)
  let mut options = jsonschema::options();
  options.with_draft(Draft::Draft202012);
  options.with_format("custom", my_format);
  let validator = options.build(&schema)?;

  // After (0.29.0)
  let validator = jsonschema::options()
      .with_draft(Draft::Draft202012)
      .with_format("custom", my_format)
      .build(&schema)?;

- The `Retrieve` trait's `retrieve` method now accepts URI references as `&Uri<String>` instead of `&Uri<&str>`.
  This aligns with the async version and simplifies internal URI handling. The behavior and available methods remain the same, this is purely a type-level change.

  ```rust
  // Before
  fn retrieve(&self, uri: &Uri<&str>) -> Result<Value, Box<dyn std::error::Error + Send + Sync>>

  // After
  fn retrieve(&self, uri: &Uri<String>) -> Result<Value, Box<dyn std::error::Error + Send + Sync>>
  ```

- Simplified `Registry` creation API:
  - Removed `RegistryOptions::try_new` and `RegistryOptions::try_from_resources` in favor of `Registry::build`
  - Removed `Registry::try_with_resource_and_retriever` - use `Registry::options().retriever()` instead
  - Registry creation is now consistently done through the builder pattern

  ```rust
  // Before (0.28.x)
  let registry = Registry::options()
      .draft(Draft::Draft7)
      .try_new(
          "http://example.com/schema",
          resource
      )?;

  let registry = Registry::options()
      .draft(Draft::Draft7)
      .try_from_resources([
          ("http://example.com/schema", resource)
      ].into_iter())?;
    
  let registry = Registry.try_with_resource_and_retriever(
      "http://example.com/schema",
      resource,
      retriever
  )?;

  // After (0.29.0)
  let registry = Registry::options()
      .draft(Draft::Draft7)
      .build([
          ("http://example.com/schema", resource)
      ])?;

  let registry = Registry::options()
      .draft(Draft::Draft7)
      .build([
          ("http://example.com/schema", resource)
      ])?;

  let registry = Registry::options()
      .retriever(retriever)
      .build(resources)?;

### Added

- Support non-blocking retrieval for external resources during schema resolution via the new `resolve-async` feature. [#385](https://github.com/Stranger6667/jsonschema/issues/385)
- Re-export `referencing::Registry` as `jsonschema::Registry`.
- `ValidationOptions::with_registry` that allows for providing a predefined `referencing::Registry`. [#682](https://github.com/Stranger6667/jsonschema/issues/682)

### Performance

- Significantly improved validator compilation speed by using pointer-based references to schema fragments instead of cloning them during traversal.
- Faster anchors & sub-resources lookups during validator compilation.

## [0.28.3] - 2025-01-24

### Fixed

- Panic when schema registry base URI contains an unencoded fragment.

### Performance

- Fewer JSON pointer lookups.

## [0.28.2] - 2025-01-22

### Fixed

- Resolving external references that nested inside local references. [#671](https://github.com/Stranger6667/jsonschema/issues/671)
- Resolving relative references with fragments against base URIs that also contain fragments. [#666](https://github.com/Stranger6667/jsonschema/issues/666)

### Performance

- Faster JSON pointer resolution.

## [0.28.1] - 2024-12-31

### Fixed

- Handle fragment references within `$id`-anchored subschemas. [#640](https://github.com/Stranger6667/jsonschema/issues/640)

## [0.28.0] - 2024-12-29

### Added

- Implement `IntoIterator` for `Location` to iterate over `LocationSegment`.
- Implement `FromIter` for `Location` to build a `Location` from an iterator of `LocationSegment`.
- `ValidationError::to_owned` method for converting errors into owned versions.
- Meta-schema validation support. [#442](https://github.com/Stranger6667/jsonschema/issues/442)

## [0.27.1] - 2024-12-24

### Added

- Implement `ExactSizeIterator` for `PrimitiveTypesBitMapIterator`.

## [0.27.0] - 2024-12-23

### Added

- Added `masked()` and `masked_with()` methods to `ValidationError` to support hiding sensitive data in error messages. [#434](https://github.com/Stranger6667/jsonschema/issues/434)

### Changed

- Improved error message for unknown formats.
- Bump MSRV to `1.71.1`.

## [0.26.2] - 2024-12-16

### Documentation

- Fix documentation for `validate`

## [0.26.1] - 2024-10-29

### Fixed

- Return "Unknown specification" error on `https`-prefixed `$schema` for Draft 4, 5, 6. [#629](https://github.com/Stranger6667/jsonschema/issues/629)

## [0.26.0] - 2024-10-26

**Important:** This release contains breaking changes. See the [Migration Guide](MIGRATION.md) for details on transitioning to the new API.

### Added

- `Validator::iter_errors` that iterates over all validation errors.

### Changed

- **BREAKING**: Remove unused `ValidationErrorKind::JSONParse`, `ValidationErrorKind::InvalidReference`, `ValidationErrorKind::Schema`, `ValidationErrorKind::FileNotFound` and `ValidationErrorKind::Utf8`.
- **BREAKING**: `Validator::validate` now returns the first error instead of an iterator in the `Err` variant. 

### Performance

- Optimize error formatting in some cases.

## [0.25.1] - 2024-10-25

### Fixed

- Re-export `referencing::Error` as `ReferencingError`. [#614](https://github.com/Stranger6667/jsonschema/issues/614)

## [0.25.0] - 2024-10-24

**Important:** This release removes deprecated old APIs. See the [Migration Guide](MIGRATION.md) for details on transitioning to the new API.

### Changed

- **BREAKING**: Default to Draft 2020-12.

### Removed

- Deprecated `draft201909`, `draft202012`, and `cli` features.
- Deprecated `CompilationOptions`, `JSONSchema`, `PathChunkRef`, `JsonPointerNode`, and `SchemaResolverError` aliases.
- Deprecated `jsonschema::compile`, `Validator::compile`, `ValidationOptions::compile`, `ValidationOptions::with_resolver`, `ValidationOptions::with_meta_schemas`, `ValidationOptions::with_document` functions.
- Deprecated `SchemaResolver` trait.

## [0.24.3] - 2024-10-24

### Fixed

- Infinite recursion when using mutually recursive `$ref` in `unevaluatedProperties`.

## [0.24.2] - 2024-10-24

### Fixed

- Infinite recursion in some cases. [#146](https://github.com/Stranger6667/jsonschema/issues/146)
- `$ref` interaction with `$recursiveAnchor` in Draft 2019-09.
- `unevaluatedProperties` with `$recursiveRef` & `$dynamicRef`.

## [0.24.1] - 2024-10-21

### Fixed

- Incomplete external reference resolution.

## [0.24.0] - 2024-10-20

### Added

- Support `$ref`, `$recursiveRef`, and `$dynamicRef` in `unevaluatedItems`. [#287](https://github.com/Stranger6667/jsonschema/issues/287)
- Support for `$vocabulary`. [#263](https://github.com/Stranger6667/jsonschema/issues/263)

### Changed

- Ignore `prefixItems` under Draft 2019-09 as it was introduced in Draft 2020-12.

### Fixed

- Numbers with zero fraction incorrectly handled in `uniqueItems`.

### Performance

- Speedup `apply`.

## [0.23.0] - 2024-10-12

### Added

- Partial support for `unevaluatedItems`, excluding references.

### Changed

- Improve error messages on WASM. [#568](https://github.com/Stranger6667/jsonschema/issues/568)
- Improve error messages on URI resolving and parsing.
- **BREAKING**: Replace `JsonPointer` in favor of `Location`.

### Deprecated

- `PathChunkRef` in favor of `LocationSegment`.
- `JsonPointerNode` in favor of `LazyLocation`.

### Fixed

- Resolving file references on Windows. [#441](https://github.com/Stranger6667/jsonschema/issues/441)
- Missing annotations from by-reference applicators. [#403](https://github.com/Stranger6667/jsonschema/issues/403)
- Relative keyword locations missing by-reference applicators (such as `$ref` or `$dynamicRef`).

### Performance

- Faster building of a validator.
- Speedup `hostname` & `idn-hostname` formats validation.
- Speedup `apply`.

### Removed

- `JsonPointerNode::to_vec` without a replacement.

## [0.22.3] - 2024-10-05

### Performance

- Speedup resolving.

## [0.22.2] - 2024-10-04

### Fixed

- ECMAScript 262 regex support.

### Performance

- Speedup `json-pointer` and `relative-json-pointer` formats validation.

## [0.22.1] - 2024-10-03

### Fixed

- Removed `dbg!` macro.

## [0.22.0] - 2024-10-03

### Changed

- Extend email validation. [#471](https://github.com/Stranger6667/jsonschema/issues/471)
- **BREAKING**: Custom retrievers now receive `&Uri<&str>` instead of `&UriRef<&str>`
- Bump `once_cell` to `1.20`.
- Bump `regex` to `1.11`.

### Fixed

- `time` format validation (leap seconds and second fractions).
- `duration` format validation.
- Panic on root `$id` without base. [#547](https://github.com/Stranger6667/jsonschema/issues/547)
- `hostname` format validation (double dot).
- `idn-hostname` format validation. [#101](https://github.com/Stranger6667/jsonschema/issues/101)

### Performance

- Faster building of a validator.
- Speedup `hostname`, `date`, `time`, `date-time`, and `duration` formats validation.
- Cache regular expressions for `pattern`. [#417](https://github.com/Stranger6667/jsonschema/issues/417)

## [0.21.0] - 2024-09-29

**Important:** This release brings a complete rework of reference resolving which deprecates some older APIs.
While backward compatibility is maintained for now, users are encouraged to update their code. See the [Migration Guide](MIGRATION.md) for details on transitioning to the new API.

### Added

- `$anchor` support.
- `$recursiveRef` & `$recursiveAnchor` support in Draft 2019-09.
- `$dynamicRef` & `$dynamicAnchor` support in Draft 2020-12.

### Changed

- **BREAKING**: Treat `$ref` as URI, not URL, and additionally normalize them. [#454](https://github.com/Stranger6667/jsonschema/issues/454)
- **BREAKING**: Resolve all non-recursive references eagerly.
- **BREAKING**: Disallow use of fragments in `$id`. [#264](https://github.com/Stranger6667/jsonschema/issues/264)

### Deprecated

- `SchemaResolver` trait and `SchemaResolverError` in favor of a simpler `Retrieve` that works with `Box<dyn std::error::Error>`. 
  In turn, it also deprecates `ValidationOptions::with_resolver` in favor of `ValidationOptions::with_retriever`
- `ValidationOptions::with_document` in favor of `ValidationOptions::with_resource`.

### Fixed

- Infinite recursion in `unevaluatedProperties`. [#420](https://github.com/Stranger6667/jsonschema/issues/420)
- Cross-draft validation from newer to older ones.
- Changing base URI in folder.
- Location-independent identifier in remote resource.
- Missing some format validation for Draft 2020-12.
- Incomplete `iri` & `iri-reference` validation.

### Performance

- Faster validation for `uri`, `iri`, `uri-reference`, and `iri-reference` formats.

## [0.20.0] - 2024-09-18

**Important:** This release includes several deprecations and renames. While backward compatibility is maintained for now, users are encouraged to update their code. See the [Migration Guide](MIGRATION.md) for details on transitioning to the new API.

### Added

- New draft-specific modules for easier version-targeted validation:
  - `jsonschema::draft4`
  - `jsonschema::draft6`
  - `jsonschema::draft7`
  - `jsonschema::draft201909`
  - `jsonschema::draft202012`
  Each module provides `new()`, `is_valid()`, and `options()` functions.
- `jsonschema::options()` function as a shortcut for `jsonschema::Validator::options()`, that allows for customization of the validation process.

### Changed

- Make `Debug` implementation for `SchemaNode` opaque.
- Make `jsonschema::validator_for` and related functions return `ValidationError<'static>` in their `Err` variant.
  This change makes possible to use the `?` operator to return errors from functions where the input schema is defined.

### Deprecated

- Rename `CompilationOptions` to `ValidationOptions` for clarity.
- Rename `JSONSchema` to `Validator` for clarity. [#424](https://github.com/Stranger6667/jsonschema/issues/424)
- Rename `JSONPointer` to `JsonPointer` for consistency with naming conventions. [#424](https://github.com/Stranger6667/jsonschema/issues/424)
- Rename `jsonschema::compile` to `jsonschema::validator_for`.
- Rename `CompilationOptions::compile` to `ValidationOptions::build`.

Old names are retained for backward compatibility but will be removed in a future release.

### Fixed

- Location-independent references in remote schemas on drafts 4, 6, and 7.

## [0.19.1] - 2024-09-15

### Fixed

- `ipv4` format validation. [#512](https://github.com/Stranger6667/jsonschema/issues/512)

## [0.19.0] - 2024-09-14

### Added

- `jsonschema::compile` shortcut.

### Changed

- Bump MSRV to `1.70`.

### Fixed

- `uuid` format validation.
- Combination of `unevaluatedProperties` with `allOf` and `oneOf`. [#496](https://github.com/Stranger6667/jsonschema/issues/496)

### Deprecated

- `cli` feature in favor of a separate `jsonschema-cli` crate.
- `draft201909` and `draft202012` features. The relevant functionality is now enabled by default.

### Performance

- `uuid` validation via `uuid-simd`.

## [0.18.3] - 2024-09-12

### Fixed

- Changing base URI when `$ref` is present in drafts 7 and earlier.
- Removed `dbg!` macro.

## [0.18.2] - 2024-09-11

### Fixed

- Ignoring `$schema` in resolved references.
- Support integer-valued numbers for `maxItems`, `maxLength`, `maxProperties`, `maxContains`, `minItems`, `minLength`, `minProperties`, `minContains`.

### Deprecated

- `with_meta_schemas()` method. Meta schemas are included by default.

## [0.18.1] - 2024-08-24

### Added

- `ErrorDescription::into_inner` to retrieve the inner `String` value.

## [0.18.0] - 2024-05-07

### Added

- Custom keywords support. [#379](https://github.com/Stranger6667/jsonschema/issues/379)
- Expose `JsonPointerNode` that can be converted into `JSONPointer`.
  This is needed for the upcoming custom validators support.

### Changed

- Bump `base64` to `0.22`.
- Bump `clap` to `4.5`.
- Bump `fancy-regex` to `0.13`.
- Bump `fraction` to `0.15`.
- Bump `memchr` to `2.7`.
- Bump `once_cell` to `1.19`.
- Bump `percent-encoding` to `2.3`.
- Bump `regex` to `1.10`.
- Bump `url` to `2.5`.
- Build CLI only if the `cli` feature is enabled.
- **BREAKING**: Extend `CompilationOptions` to support more ways to define custom format checkers (for example in Python bindings).
  In turn it changes `ValidationErrorKind::Format` to contain a `String` instead of a `&'static str`.

### Fixed

- Incorrect `schema_path` when multiple errors coming from the `$ref` keyword [#426](https://github.com/Stranger6667/jsonschema/issues/426)

### Performance

- Optimize building `JSONPointer` for validation errors by allocating the exact amount of memory needed.
- Avoid cloning path segments during validation.

## [0.17.1] - 2023-07-05

### Changed

- Improved error messages for `oneOf` / `anyOf` keywords. [#429](https://github.com/Stranger6667/jsonschema/issues/429)

### Fixed

- Improper handling of subschema validation in `unevaluatedProperties`. [#421](https://github.com/Stranger6667/jsonschema/issues/421)

## [0.17.0] - 2023-03-16

### Changed

- Bump `base64` to `0.21`.
- Bump `fancy-regex` to `0.11`.
- Bump `fraction` to `0.13`.
- Bump `iso8601` to `0.6`.
- Replace `lazy_static` with `once_cell`.
- Add support for `unevaluatedProperties`. (gated by the `draft201909`/`draft202012` feature flags). [#288](https://github.com/Stranger6667/jsonschema/issues/288)
- When using the draft 2019-09 or draft 2020-12 specification, `$ref` is now evaluated alongside
  other keywords. [#378](https://github.com/Stranger6667/jsonschema/issues/378)

## [0.16.1] - 2022-10-20

### Added

- Add a compilation option (`should_ignore_unknown_formats()`) that allows treating unknown formats as compilation errors.

## [0.16.0] - 2022-04-21

### Fixed

- Library compilation with no default features. [#356](https://github.com/Stranger6667/jsonschema/issues/356)
- Compilation with `resolve-file` only. [#358](https://github.com/Stranger6667/jsonschema/issues/358)

### Changed

- **BREAKING**: Revert changes from [#353](https://github.com/Stranger6667/jsonschema/issues/353) and [#343](https://github.com/Stranger6667/jsonschema/issues/343), as they caused compilation issues.

## [0.15.2] - 2022-04-10

### Fixed

- Allow HTTP(S) schema resolving with `rustls`. [#353](https://github.com/Stranger6667/jsonschema/issues/353)

## [0.15.1] - 2022-04-02

### Fixed

- Enable `reqwest/native-tls` by default to avoid validation errors caused by `reqwest` missing a TLS backend. [#343](https://github.com/Stranger6667/jsonschema/issues/343)

## [0.15.0] - 2022-01-31

### Added

- The `SchemaResolver` trait to support resolving external schema references. [#246](https://github.com/Stranger6667/jsonschema/issues/246)
- `resolve-file` feature to resolve external schema files via `std::fs`. [#76](https://github.com/Stranger6667/jsonschema/issues/76)

### Changed

- The `reqwest` feature was changed to `resolve-http`. [#341](https://github.com/Stranger6667/jsonschema/pull/341)

### Performance

- CLI: Use `serde::from_reader` instead of `serde::from_str`.

## [0.14.0] - 2022-01-23

### Changed

- Bump `itoa` to `1.0`. [#337](https://github.com/Stranger6667/jsonschema/issues/337)

### Performance

- Optimize the loop implementation used for uniqueness check on short arrays.
- Simplify `equal_arrays` helper.
- Shortcut for `false` schemas.
- Reduce the number of generated LLVM lines.
- Do less work when resolving fragments.
- Avoid cloning the value when resolving empty fragments.
- Optimize searching by pointer in JSON documents.

## [0.13.3] - 2021-12-08

### Changed

- Make `BasicOutput.is_valid` public.

### Fixed

- False positives in some cases when calling `JSONSchema.apply` on schemas with `additionalProperties`, `patternProperties`, and `properties` combined.
- False negatives in some cases when calling `JSONSchema.apply` on schemas with `if` and `then` (without `else`) keywords. [#318](https://github.com/Stranger6667/jsonschema/pull/318)
- Panic in `JSONSchema.apply` on some schemas with `prefixItems` and `items`. It panicked if `items` is an object and the length of `prefixItems` is greater than the length of the input array.

### Performance

- Remove unused private field in `JSONSchema`, that lead to improvement in the compilation performance.
- Optimize the `multipleOf` implementation, which now can short-circuit in some cases.
- Add special cases for arrays with 2 and 3 items in the `uniqueItems` keyword implementation.
- Remove the `schema` argument from all methods of the `Validate` trait.

## [0.13.2] - 2021-11-04

### Added

- Support for `prefixItems` keyword. [#303](https://github.com/Stranger6667/jsonschema/pull/303)
- Expose methods to examine `OutputUnit`.

## [0.13.1] - 2021-10-28

### Fixed

- Missing `derive` from `serde`.

## [0.13.0] - 2021-10-28

### Added

- `uuid` format validator. [#266](https://github.com/Stranger6667/jsonschema/issues/266)
- `duration` format validator. [#265](https://github.com/Stranger6667/jsonschema/issues/265)
- Collect annotations whilst evaluating schemas. [#262](https://github.com/Stranger6667/jsonschema/issues/262)
- Option to turn off processing of the `format` keyword. [#261](https://github.com/Stranger6667/jsonschema/issues/261)
- `basic` & `flag` output formatting styles. [#100](https://github.com/Stranger6667/jsonschema/issues/100)
- Support for `dependentRequired` & `dependentSchemas` keywords. [#286](https://github.com/Stranger6667/jsonschema/issues/286)
- Forward `reqwest` features.

### Changed

- **INTERNAL**. A new `Draft201909` variant for the `Draft` enum that is available only under the `draft201909` feature. This feature is considered private and should not be used outside of the testing context.
  It allows us to add features from the 2019-09 Draft without exposing them in the public API. Therefore, support for this draft can be added incrementally.
- The `Draft` enum is now marked as `non_exhaustive`.
- `ValidationError::schema` was removed and the calls replaced by proper errors.

### Performance

- Reduce the size of `PrimitiveTypesBitMapIterator` from 3 to 2 bytes. [#282](https://github.com/Stranger6667/jsonschema/issues/282)
- Use the `bytecount` crate for `maxLength` & `minLength` keywords, and for the `hostname` format.

## [0.12.2] - 2021-10-21

### Fixed

- Display the original value in errors from `minimum`, `maximum`, `exclusiveMinimum`, `exclusiveMaximum`. [#215](https://github.com/Stranger6667/jsonschema/issues/215)
- Switch from `chrono` to `time==0.3.3` due to [RUSTSEC-2020-0159](https://rustsec.org/advisories/RUSTSEC-2020-0159.html) in older `time` versions that `chrono` depends on.

## [0.12.1] - 2021-07-29

### Fixed

- Allow using empty arrays or arrays with non-unique elements for the `enum` keyword in schemas. [#258](https://github.com/Stranger6667/jsonschema/issues/258)
- Panic on incomplete escape sequences in regex patterns. [#253](https://github.com/Stranger6667/jsonschema/issues/253)

## [0.12.0] - 2021-07-24

### Added

- Support for custom `format` validators. [#158](https://github.com/Stranger6667/jsonschema/issues/158)

### Changed

- Validators now implement `Display` instead of `ToString`.
- `JSONSchema` now owns its data. [#145](https://github.com/Stranger6667/jsonschema/issues/145)

## [0.11.0] - 2021-06-19

### Added

- Report schema paths in validation errors - `ValidationError.schema_path`. [#199](https://github.com/Stranger6667/jsonschema/issues/199)

### Fixed

- Incorrect encoding of `/` and `~` characters in `fmt::Display` implementation for `JSONPointer`. [#233](https://github.com/Stranger6667/jsonschema/issues/233)

## [0.10.0] - 2021-06-17

### Added

- **BREAKING**: Meta-schema validation for input schemas. By default, all input schemas are validated with their respective meta-schemas
  and instead of `CompilationError` there will be the usual `ValidationError`. [#198](https://github.com/Stranger6667/jsonschema/issues/198)

### Removed

- `CompilationError`. Use `ValidationError` instead.

## [0.9.1] - 2021-06-17

### Fixed

- The `format` validator incorrectly rejecting supported regex patterns. [#230](https://github.com/Stranger6667/jsonschema/issues/230)

## [0.9.0] - 2021-05-07

### Added

- Support for look-around patterns. [#183](https://github.com/Stranger6667/jsonschema/issues/183)

### Fixed

- Extend the `email` format validation. Relevant test case from the JSONSchema test suite - `email.json`.

## [0.8.3] - 2021-05-05

### Added

- `paths::JSONPointer` implements `IntoIterator` over `paths::PathChunk`.

### Fixed

- Skipped validation on an unsupported regular expression in `patternProperties`. [#213](https://github.com/Stranger6667/jsonschema/issues/213)
- Missing `array` type in error messages for `type` validators containing multiple values. [#216](https://github.com/Stranger6667/jsonschema/issues/216)

## [0.8.2] - 2021-05-03

### Performance

- Avoid some repetitive `String` allocations during validation.
- Reduce the number of `RwLock.read()` calls in `$ref` validators.
- Shortcut in the `uniqueItems` validator for short arrays.
- `additionalProperties`. Use vectors instead of `AHashMap` if the number of properties is small.
- Special handling for single-item `required` validators.
- Special handling for single-item `enum` validators.
- Special handling for single-item `allOf` validators.
- Special handling for single-item `patternProperties` validators without defined `additionalProperties`.

### Fixed

- Floating point overflow in the `multipleOf` validator. Relevant test case from the JSONSchema test suite - `float_overflow.json`.

## [0.8.1] - 2021-04-30

### Performance

- Avoid `String` allocation in `JSONPointer.into_vec`.
- Replace heap-allocated `InstancePath` with stack-only linked list.

## [0.8.0] - 2021-04-27

### Changed

- The `propertyNames` validator now contains the parent object in its `instance` attribute instead of individual properties as strings.
- Improved error message for the `additionalProperties` validator. After - `Additional properties are not allowed ('faz' was unexpected)`, before - `False schema does not allow '"faz"'`.
- The `additionalProperties` validator emits a single error for all unexpected properties instead of separate errors for each unexpected property.
- **Breaking**: `ValidationError.instance_path` is now a separate struct, that can be transformed to `Vec<String>` or JSON Pointer of type `String`.

### Fixed

- All `instance_path` attributes are pointing to the proper location.

## [0.7.0] - 2021-04-27

### Added

- `ValidationError.instance_path` that shows the path to the erroneous part of the input instance.
  It has the `Vec<String>` type and contains components of the relevant JSON pointer.

### Changed

- Make fields of `ValidationError` public. It allows the end-user to customize errors formatting.

### Fixed

- Reject IPv4 addresses with leading zeroes. As per the new test case in the JSONSchema test suite. [More info](https://sick.codes/universal-netmask-npm-package-used-by-270000-projects-vulnerable-to-octal-input-data-server-side-request-forgery-remote-file-inclusion-local-file-inclusion-and-more-cve-2021-28918/)
- Do not look for sub-schemas inside `const` and `enum` keywords. Fixes an issue checked by [these tests](https://github.com/json-schema-org/JSON-Schema-Test-Suite/pull/471)
- Check all properties in the `required` keyword implementation. [#190](https://github.com/Stranger6667/jsonschema/issues/190)

### Removed

- Not used `ValidationErrorKind::Unexpected`.

## [0.6.1] - 2021-03-26

### Fixed

- Incorrect handling of `\w` and `\W` character groups in `pattern` keywords. [#180](https://github.com/Stranger6667/jsonschema/issues/180)
- Incorrect handling of strings that contain escaped character groups (like `\\w`) in `pattern` keywords.

## [0.6.0] - 2021-02-03

### Fixed

- Missing validation errors after the 1st one in `additionalProperties` validators.

### Performance

- Do not use `rayon` in `items` keyword as it gives significant overhead for a general case.
- Avoid partially overlapping work in `additionalProperties` / `properties` / `patternProperties` validators. [#173](https://github.com/Stranger6667/jsonschema/issues/173)

## [0.5.0] - 2021-01-29

### Added

- Cache for documents loaded via the `$ref` keyword. [#75](https://github.com/Stranger6667/jsonschema/issues/75)
- Meta schemas for JSON Schema drafts 4, 6, and 7. [#28](https://github.com/Stranger6667/jsonschema/issues/28)

### Fixed

- Not necessary network requests for schemas with `$id` values with trailing `#` symbol. [#163](https://github.com/Stranger6667/jsonschema/issues/163)

### Performance

- Enum validation for input values that have a type that is not present among the enum variants. [#80](https://github.com/Stranger6667/jsonschema/issues/80)

### Removed

- `-V`/`--validator` options from the CLI. They were no-op and never worked.

## [0.4.3] - 2020-12-11

### Documentation

- Make examples in README.md runnable.

## [0.4.2] - 2020-12-11

### Changed

- Move `paste` to dev dependencies.

### Fixed

- Number comparison for `enum` and `const` keywords. [#149](https://github.com/Stranger6667/jsonschema/issues/149)
- Do not accept `date` strings with single-digit month and day values. [#151](https://github.com/Stranger6667/jsonschema/issues/151)

### Performance

- Some performance related changes were rolled back, due to increased complexity.

## [0.4.1] - 2020-12-09

### Fixed

- Integers not recognized as numbers when the `type` keyword is a list of multiple values. [#147](https://github.com/Stranger6667/jsonschema/issues/147)

## [0.4.0] - 2020-11-09

### Added

- Command Line Interface. [#102](https://github.com/Stranger6667/jsonschema/issues/102)
- `ToString` trait implementation for validators.
- Define `JSONSchema::options` to customise `JSONSchema` compilation [#131](https://github.com/Stranger6667/jsonschema/issues/131)
- Allow user-defined `contentEncoding` and `contentMediaType` keywords

### Fixed

- ECMAScript regex support
- Formats should be associated to Draft versions (ie. `idn-hostname` is not defined on draft 4 and draft 6)

## [0.3.1] - 2020-06-21

### Changed

- Enable Link-Time Optimizations and set `codegen-units` to 1. [#104](https://github.com/Stranger6667/jsonschema/issues/104)

### Fixed

- `items` allows the presence of boolean schemas. [#115](https://github.com/Stranger6667/jsonschema/pull/115)

## [0.3.0] - 2020-06-08

### Added

- JSONSchema Draft 4 support (except one optional case). [#34](https://github.com/Stranger6667/jsonschema/pull/34)
- CI builds. [#35](https://github.com/Stranger6667/jsonschema/pull/35) and [#36](https://github.com/Stranger6667/jsonschema/pull/36)
- Implement specialized `is_valid` methods for all keywords.
- Use `rayon` in `items` keyword validation.
- Various `clippy` lints. [#66](https://github.com/Stranger6667/jsonschema/pull/66)
- `Debug` implementation for `JSONSchema` and  `Resolver`. [#97](https://github.com/Stranger6667/jsonschema/pull/97)
- `Default` implementation for `Draft`.

### Changed

- Do not pin dependencies. [#90](https://github.com/Stranger6667/jsonschema/pull/90)
- Use `to_string` instead of `format!`. [#85](https://github.com/Stranger6667/jsonschema/pull/85)
- Cache compiled validators in `$ref` keyword. [#83](https://github.com/Stranger6667/jsonschema/pull/83)
- Use bitmap for validation of multiple types in `type` keyword implementation. [#78](https://github.com/Stranger6667/jsonschema/pull/78)
- Return errors instead of unwrap in various locations. [#73](https://github.com/Stranger6667/jsonschema/pull/73)
- Improve debug representation of validators. [#70](https://github.com/Stranger6667/jsonschema/pull/70)
- Reduce the number of `match` statements during compilation functions resolving.
- Use `expect` instead of `unwrap` for known cases when it is known that the code won't panic.
- Add specialized validators for all `format` cases.
- Reuse `DEFAULT_SCOPE` during reference resolving.
- Replace some `Value::as_*` calls with `if let`.
- Inline all `compile` functions.
- Optimize `format` keyword compilation by using static strings.
- Optimize compilation of `true`, `false` and `$ref` validators.
- Reuse parsed `DEFAULT_ROOT_URL` in `JSONSchema::compile`.
- Avoid string allocation during `scope` parsing in `JSONSchema::compile`.
- Refactor benchmark suite
- Use `BTreeSet` in `additionalProperties` keyword during compilation to reduce the amount of copied data. [#91](https://github.com/Stranger6667/jsonschema/pull/91)

### Fixed

- Wrong implementation of `is_valid` for `additionalProperties: false` keyword case. [#61](https://github.com/Stranger6667/jsonschema/pull/61)
- Possible panic due to type conversion in some numeric validators. [#72](https://github.com/Stranger6667/jsonschema/pull/72)
- Precision loss in `minimum`, `maximum`, `exclusiveMinimum` and `exclusiveMaximum` validators. [#84](https://github.com/Stranger6667/jsonschema/issues/84)

## [0.2.0] - 2020-03-30

### Added

- Implement `is_valid` for various validators.
- Implement `Error` and `Display` for `CompilationError`

### Changed

- Debug representation & error messages in various validators.
- Make `ErrorIterator` `Sync` and `Send`.

### Fixed

- Return `CompilationError` on invalid input schemas instead of panic.

## 0.1.0 - 2020-03-29

- Initial public release

[Unreleased]: https://github.com/Stranger6667/jsonschema/compare/rust-v0.68.0...HEAD
[0.68.0]: https://github.com/Stranger6667/jsonschema/compare/rust-v0.67.0...rust-v0.68.0
[0.67.0]: https://github.com/Stranger6667/jsonschema/compare/rust-v0.66.1...rust-v0.67.0
[0.66.1]: https://github.com/Stranger6667/jsonschema/compare/rust-v0.66.0...rust-v0.66.1
[0.66.0]: https://github.com/Stranger6667/jsonschema/compare/rust-v0.65.0...rust-v0.66.0
[0.65.0]: https://github.com/Stranger6667/jsonschema/compare/rust-v0.64.1...rust-v0.65.0
[0.64.1]: https://github.com/Stranger6667/jsonschema/compare/rust-v0.64.0...rust-v0.64.1
[0.64.0]: https://github.com/Stranger6667/jsonschema/compare/rust-v0.63.2...rust-v0.64.0
[0.63.2]: https://github.com/Stranger6667/jsonschema/compare/rust-v0.63.1...rust-v0.63.2
[0.63.1]: https://github.com/Stranger6667/jsonschema/compare/rust-v0.63.0...rust-v0.63.1
[0.63.0]: https://github.com/Stranger6667/jsonschema/compare/rust-v0.62.0...rust-v0.63.0
[0.62.0]: https://github.com/Stranger6667/jsonschema/compare/rust-v0.61.2...rust-v0.62.0
[0.61.2]: https://github.com/Stranger6667/jsonschema/compare/rust-v0.61.1...rust-v0.61.2
[0.61.1]: https://github.com/Stranger6667/jsonschema/compare/rust-v0.61.0...rust-v0.61.1
[0.61.0]: https://github.com/Stranger6667/jsonschema/compare/rust-v0.60.2...rust-v0.61.0
[0.60.2]: https://github.com/Stranger6667/jsonschema/compare/rust-v0.60.1...rust-v0.60.2
[0.60.1]: https://github.com/Stranger6667/jsonschema/compare/rust-v0.60.0...rust-v0.60.1
[0.60.0]: https://github.com/Stranger6667/jsonschema/compare/rust-v0.59.0...rust-v0.60.0
[0.59.0]: https://github.com/Stranger6667/jsonschema/compare/rust-v0.58.6...rust-v0.59.0
[0.58.6]: https://github.com/Stranger6667/jsonschema/compare/rust-v0.58.5...rust-v0.58.6
[0.58.5]: https://github.com/Stranger6667/jsonschema/compare/rust-v0.58.4...rust-v0.58.5
[0.58.4]: https://github.com/Stranger6667/jsonschema/compare/rust-v0.58.3...rust-v0.58.4
[0.58.3]: https://github.com/Stranger6667/jsonschema/compare/rust-v0.58.2...rust-v0.58.3
[0.58.2]: https://github.com/Stranger6667/jsonschema/compare/rust-v0.58.1...rust-v0.58.2
[0.58.1]: https://github.com/Stranger6667/jsonschema/compare/rust-v0.58.0...rust-v0.58.1
[0.58.0]: https://github.com/Stranger6667/jsonschema/compare/rust-v0.57.0...rust-v0.58.0
[0.57.0]: https://github.com/Stranger6667/jsonschema/compare/rust-v0.56.0...rust-v0.57.0
[0.56.0]: https://github.com/Stranger6667/jsonschema/compare/rust-v0.55.1...rust-v0.56.0
[0.55.1]: https://github.com/Stranger6667/jsonschema/compare/rust-v0.55.0...rust-v0.55.1
[0.55.0]: https://github.com/Stranger6667/jsonschema/compare/rust-v0.54.0...rust-v0.55.0
[0.54.0]: https://github.com/Stranger6667/jsonschema/compare/rust-v0.53.0...rust-v0.54.0
[0.53.0]: https://github.com/Stranger6667/jsonschema/compare/rust-v0.52.1...rust-v0.53.0
[0.52.1]: https://github.com/Stranger6667/jsonschema/compare/rust-v0.52.0...rust-v0.52.1
[0.52.0]: https://github.com/Stranger6667/jsonschema/compare/rust-v0.51.0...rust-v0.52.0
[0.51.0]: https://github.com/Stranger6667/jsonschema/compare/rust-v0.50.1...rust-v0.51.0
[0.50.1]: https://github.com/Stranger6667/jsonschema/compare/rust-v0.50.0...rust-v0.50.1
[0.50.0]: https://github.com/Stranger6667/jsonschema/compare/rust-v0.49.9...rust-v0.50.0
[0.49.9]: https://github.com/Stranger6667/jsonschema/compare/rust-v0.49.8...rust-v0.49.9
[0.49.8]: https://github.com/Stranger6667/jsonschema/compare/rust-v0.49.7...rust-v0.49.8
[0.49.7]: https://github.com/Stranger6667/jsonschema/compare/rust-v0.49.6...rust-v0.49.7
[0.49.6]: https://github.com/Stranger6667/jsonschema/compare/rust-v0.49.5...rust-v0.49.6
[0.49.5]: https://github.com/Stranger6667/jsonschema/compare/rust-v0.49.4...rust-v0.49.5
[0.49.4]: https://github.com/Stranger6667/jsonschema/compare/rust-v0.49.3...rust-v0.49.4
[0.49.3]: https://github.com/Stranger6667/jsonschema/compare/rust-v0.49.2...rust-v0.49.3
[0.49.2]: https://github.com/Stranger6667/jsonschema/compare/rust-v0.49.1...rust-v0.49.2
[0.49.1]: https://github.com/Stranger6667/jsonschema/compare/rust-v0.49.0...rust-v0.49.1
[0.49.0]: https://github.com/Stranger6667/jsonschema/compare/rust-v0.48.5...rust-v0.49.0
[0.48.5]: https://github.com/Stranger6667/jsonschema/compare/rust-v0.48.4...rust-v0.48.5
[0.48.4]: https://github.com/Stranger6667/jsonschema/compare/rust-v0.48.3...rust-v0.48.4
[0.48.3]: https://github.com/Stranger6667/jsonschema/compare/rust-v0.48.2...rust-v0.48.3
[0.48.2]: https://github.com/Stranger6667/jsonschema/compare/rust-v0.48.1...rust-v0.48.2
[0.48.1]: https://github.com/Stranger6667/jsonschema/compare/rust-v0.48.0...rust-v0.48.1
[0.48.0]: https://github.com/Stranger6667/jsonschema/compare/rust-v0.47.0...rust-v0.48.0
[0.47.0]: https://github.com/Stranger6667/jsonschema/compare/rust-v0.46.10...rust-v0.47.0
[0.46.10]: https://github.com/Stranger6667/jsonschema/compare/rust-v0.46.9...rust-v0.46.10
[0.46.9]: https://github.com/Stranger6667/jsonschema/compare/rust-v0.46.8...rust-v0.46.9
[0.46.8]: https://github.com/Stranger6667/jsonschema/compare/rust-v0.46.7...rust-v0.46.8
[0.46.7]: https://github.com/Stranger6667/jsonschema/compare/rust-v0.46.6...rust-v0.46.7
[0.46.6]: https://github.com/Stranger6667/jsonschema/compare/rust-v0.46.5...rust-v0.46.6
[0.46.5]: https://github.com/Stranger6667/jsonschema/compare/rust-v0.46.4...rust-v0.46.5
[0.46.4]: https://github.com/Stranger6667/jsonschema/compare/rust-v0.46.3...rust-v0.46.4
[0.46.3]: https://github.com/Stranger6667/jsonschema/compare/rust-v0.46.2...rust-v0.46.3
[0.46.2]: https://github.com/Stranger6667/jsonschema/compare/rust-v0.46.1...rust-v0.46.2
[0.46.1]: https://github.com/Stranger6667/jsonschema/compare/rust-v0.46.0...rust-v0.46.1
[0.46.0]: https://github.com/Stranger6667/jsonschema/compare/rust-v0.45.1...rust-v0.46.0
[0.45.1]: https://github.com/Stranger6667/jsonschema/compare/rust-v0.45.0...rust-v0.45.1
[0.45.0]: https://github.com/Stranger6667/jsonschema/compare/rust-v0.44.1...rust-v0.45.0
[0.44.1]: https://github.com/Stranger6667/jsonschema/compare/rust-v0.44.0...rust-v0.44.1
[0.44.0]: https://github.com/Stranger6667/jsonschema/compare/rust-v0.43.0...rust-v0.44.0
[0.43.0]: https://github.com/Stranger6667/jsonschema/compare/rust-v0.42.2...rust-v0.43.0
[0.42.2]: https://github.com/Stranger6667/jsonschema/compare/rust-v0.42.1...rust-v0.42.2
[0.42.1]: https://github.com/Stranger6667/jsonschema/compare/rust-v0.42.0...rust-v0.42.1
[0.42.0]: https://github.com/Stranger6667/jsonschema/compare/rust-v0.41.0...rust-v0.42.0
[0.41.0]: https://github.com/Stranger6667/jsonschema/compare/rust-v0.40.2...rust-v0.41.0
[0.40.2]: https://github.com/Stranger6667/jsonschema/compare/rust-v0.40.1...rust-v0.40.2
[0.40.1]: https://github.com/Stranger6667/jsonschema/compare/rust-v0.40.0...rust-v0.40.1
[0.40.0]: https://github.com/Stranger6667/jsonschema/compare/rust-v0.39.0...rust-v0.40.0
[0.39.0]: https://github.com/Stranger6667/jsonschema/compare/rust-v0.38.1...rust-v0.39.0
[0.38.1]: https://github.com/Stranger6667/jsonschema/compare/rust-v0.38.0...rust-v0.38.1
[0.38.0]: https://github.com/Stranger6667/jsonschema/compare/rust-v0.37.4...rust-v0.38.0
[0.37.4]: https://github.com/Stranger6667/jsonschema/compare/rust-v0.37.3...rust-v0.37.4
[0.37.3]: https://github.com/Stranger6667/jsonschema/compare/rust-v0.37.2...rust-v0.37.3
[0.37.2]: https://github.com/Stranger6667/jsonschema/compare/rust-v0.37.1...rust-v0.37.2
[0.37.1]: https://github.com/Stranger6667/jsonschema/compare/rust-v0.37.0...rust-v0.37.1
[0.37.0]: https://github.com/Stranger6667/jsonschema/compare/rust-v0.36.0...rust-v0.37.0
[0.36.0]: https://github.com/Stranger6667/jsonschema/compare/rust-v0.35.0...rust-v0.36.0
[0.35.0]: https://github.com/Stranger6667/jsonschema/compare/rust-v0.34.0...rust-v0.35.0
[0.34.0]: https://github.com/Stranger6667/jsonschema/compare/rust-v0.33.0...rust-v0.34.0
[0.33.0]: https://github.com/Stranger6667/jsonschema/compare/rust-v0.32.1...rust-v0.33.0
[0.32.1]: https://github.com/Stranger6667/jsonschema/compare/rust-v0.32.0...rust-v0.32.1
[0.32.0]: https://github.com/Stranger6667/jsonschema/compare/rust-v0.31.0...rust-v0.32.0
[0.31.0]: https://github.com/Stranger6667/jsonschema/compare/rust-v0.30.0...rust-v0.31.0
[0.30.0]: https://github.com/Stranger6667/jsonschema/compare/rust-v0.29.1...rust-v0.30.0
[0.29.1]: https://github.com/Stranger6667/jsonschema/compare/rust-v0.29.0...rust-v0.29.1
[0.29.0]: https://github.com/Stranger6667/jsonschema/compare/rust-v0.28.3...rust-v0.29.0
[0.28.3]: https://github.com/Stranger6667/jsonschema/compare/rust-v0.28.2...rust-v0.28.3
[0.28.2]: https://github.com/Stranger6667/jsonschema/compare/rust-v0.28.1...rust-v0.28.2
[0.28.1]: https://github.com/Stranger6667/jsonschema/compare/rust-v0.28.0...rust-v0.28.1
[0.28.0]: https://github.com/Stranger6667/jsonschema/compare/rust-v0.27.1...rust-v0.28.0
[0.27.1]: https://github.com/Stranger6667/jsonschema/compare/rust-v0.27.0...rust-v0.27.1
[0.27.0]: https://github.com/Stranger6667/jsonschema/compare/rust-v0.26.2...rust-v0.27.0
[0.26.2]: https://github.com/Stranger6667/jsonschema/compare/rust-v0.26.1...rust-v0.26.2
[0.26.1]: https://github.com/Stranger6667/jsonschema/compare/rust-v0.26.0...rust-v0.26.1
[0.26.0]: https://github.com/Stranger6667/jsonschema/compare/rust-v0.25.1...rust-v0.26.0
[0.25.1]: https://github.com/Stranger6667/jsonschema/compare/rust-v0.25.0...rust-v0.25.1
[0.25.0]: https://github.com/Stranger6667/jsonschema/compare/rust-v0.24.3...rust-v0.25.0
[0.24.3]: https://github.com/Stranger6667/jsonschema/compare/rust-v0.24.2...rust-v0.24.3
[0.24.2]: https://github.com/Stranger6667/jsonschema/compare/rust-v0.24.1...rust-v0.24.2
[0.24.1]: https://github.com/Stranger6667/jsonschema/compare/rust-v0.24.0...rust-v0.24.1
[0.24.0]: https://github.com/Stranger6667/jsonschema/compare/rust-v0.23.0...rust-v0.24.0
[0.23.0]: https://github.com/Stranger6667/jsonschema/compare/rust-v0.22.3...rust-v0.23.0
[0.22.3]: https://github.com/Stranger6667/jsonschema/compare/rust-v0.22.2...rust-v0.22.3
[0.22.2]: https://github.com/Stranger6667/jsonschema/compare/rust-v0.22.1...rust-v0.22.2
[0.22.1]: https://github.com/Stranger6667/jsonschema/compare/rust-v0.22.0...rust-v0.22.1
[0.22.0]: https://github.com/Stranger6667/jsonschema/compare/rust-v0.21.0...rust-v0.22.0
[0.21.0]: https://github.com/Stranger6667/jsonschema/compare/rust-v0.20.0...rust-v0.21.0
[0.20.0]: https://github.com/Stranger6667/jsonschema/compare/rust-v0.19.1...rust-v0.20.0
[0.19.1]: https://github.com/Stranger6667/jsonschema/compare/rust-v0.19.0...rust-v0.19.1
[0.19.0]: https://github.com/Stranger6667/jsonschema/compare/rust-v0.18.3...rust-v0.19.0
[0.18.3]: https://github.com/Stranger6667/jsonschema/compare/rust-v0.18.2...rust-v0.18.3
[0.18.2]: https://github.com/Stranger6667/jsonschema/compare/rust-v0.18.1...rust-v0.18.2
[0.18.1]: https://github.com/Stranger6667/jsonschema/compare/rust-v0.18.0...rust-v0.18.1
[0.18.0]: https://github.com/Stranger6667/jsonschema/compare/rust-v0.17.1...rust-v0.18.0
[0.17.1]: https://github.com/Stranger6667/jsonschema/compare/rust-v0.17.0...rust-v0.17.1
[0.17.0]: https://github.com/Stranger6667/jsonschema/compare/rust-v0.16.1...rust-v0.17.0
[0.16.1]: https://github.com/Stranger6667/jsonschema/compare/rust-v0.16.0...rust-v0.16.1
[0.16.0]: https://github.com/Stranger6667/jsonschema/compare/rust-v0.15.2...rust-v0.16.0
[0.15.2]: https://github.com/Stranger6667/jsonschema/compare/rust-v0.15.1...rust-v0.15.2
[0.15.1]: https://github.com/Stranger6667/jsonschema/compare/rust-v0.15.0...rust-v0.15.1
[0.15.0]: https://github.com/Stranger6667/jsonschema/compare/rust-v0.14.0...rust-v0.15.0
[0.14.0]: https://github.com/Stranger6667/jsonschema/compare/rust-v0.13.3...rust-v0.14.0
[0.13.3]: https://github.com/Stranger6667/jsonschema/compare/rust-v0.13.2...rust-v0.13.3
[0.13.2]: https://github.com/Stranger6667/jsonschema/compare/rust-v0.13.1...rust-v0.13.2
[0.13.1]: https://github.com/Stranger6667/jsonschema/compare/rust-v0.13.0...rust-v0.13.1
[0.13.0]: https://github.com/Stranger6667/jsonschema/compare/rust-v0.12.2...rust-v0.13.0
[0.12.2]: https://github.com/Stranger6667/jsonschema/compare/rust-v0.12.1...rust-v0.12.2
[0.12.1]: https://github.com/Stranger6667/jsonschema/compare/rust-v0.12.0...rust-v0.12.1
[0.12.0]: https://github.com/Stranger6667/jsonschema/compare/rust-v0.11.0...rust-v0.12.0
[0.11.0]: https://github.com/Stranger6667/jsonschema/compare/rust-v0.10.0...rust-v0.11.0
[0.10.0]: https://github.com/Stranger6667/jsonschema/compare/rust-v0.9.1...rust-v0.10.0
[0.9.1]: https://github.com/Stranger6667/jsonschema/compare/rust-v0.9.0...rust-v0.9.1
[0.9.0]: https://github.com/Stranger6667/jsonschema/compare/rust-v0.8.3...rust-v0.9.0
[0.8.3]: https://github.com/Stranger6667/jsonschema/compare/rust-v0.8.2...rust-v0.8.3
[0.8.2]: https://github.com/Stranger6667/jsonschema/compare/rust-v0.8.1...rust-v0.8.2
[0.8.1]: https://github.com/Stranger6667/jsonschema/compare/rust-v0.8.0...rust-v0.8.1
[0.8.0]: https://github.com/Stranger6667/jsonschema/compare/rust-v0.7.0...rust-v0.8.0
[0.7.0]: https://github.com/Stranger6667/jsonschema/compare/rust-v0.6.1...rust-v0.7.0
[0.6.1]: https://github.com/Stranger6667/jsonschema/compare/rust-v0.6.0...rust-v0.6.1
[0.6.0]: https://github.com/Stranger6667/jsonschema/compare/rust-v0.5.0...rust-v0.6.0
[0.5.0]: https://github.com/Stranger6667/jsonschema/compare/rust-v0.4.3...rust-v0.5.0
[0.4.3]: https://github.com/Stranger6667/jsonschema/compare/rust-v0.4.2...rust-v0.4.3
[0.4.2]: https://github.com/Stranger6667/jsonschema/compare/rust-v0.4.1...rust-v0.4.2
[0.4.1]: https://github.com/Stranger6667/jsonschema/compare/rust-v0.4.0...rust-v0.4.1
[0.4.0]: https://github.com/Stranger6667/jsonschema/compare/2bf8ccb78070cc10d1006789923a102e07da499d...rust-v0.4.0
[0.3.1]: https://github.com/Stranger6667/jsonschema/compare/v0.3.0...2bf8ccb78070cc10d1006789923a102e07da499d
[0.3.0]: https://github.com/Stranger6667/jsonschema/compare/v0.2.0...v0.3.0
[0.2.0]: https://github.com/Stranger6667/jsonschema/compare/v0.1.0...v0.2.0
