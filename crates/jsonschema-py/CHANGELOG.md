# Changelog

## [Unreleased]

### Performance

#### Building a validator

- Building a validator up to 7% faster, most for schemas with many keywords.
- Building a validator up to 2% faster for schemas with `enum`.
- Building a validator for a `pattern` with many control character escapes, such as `\cA`, in time proportional to its length instead of the square of that length.
- Building a validator up to 3x faster for schemas with `unevaluatedProperties` or `unevaluatedItems` and definitions that refer to each other in a loop.
- Building a validator up to 8% faster for small schemas.

#### `Registry`

- Building a `Registry` in time proportional to the number of its documents instead of the square of that number.
- Building a validator with a shared `Registry` in time independent of the number of documents in it.
- Building a `Registry` of many documents about 17% faster.

#### Validation

- `evaluate` up to 17x faster, with less memory, for `contains` that rejects most items and for `if` that rejects the instance.
- First `is_valid` call for `allOf` in time proportional to the number of properties its branches declare instead of the square of that number.
- `uniqueItems` in time proportional to the number of items instead of its square for numbers that round to the same double.
- Validation up to 10x faster for recursive schemas where many definitions check the same string or number.
- `multipleOf` with a fractional divisor up to 70x faster.
- `const`, `enum` and numeric bounds with fractions up to 10x faster.
- `iter_errors` up to 8% faster when it reports many errors.
- `JsonTextValidator` up to 18x faster on objects checked against `required` with more than 16 names.
- `JsonTextValidator.iter_errors` in time proportional to the number of errors inside a large array or object instead of its square.

#### Canonicalization

- `canonicalize()` up to 8x faster for `anyOf` with many separate ranges of numbers, string lengths or array lengths.
- `CanonicalSchema.covers()` up to 2x faster for strings with several `pattern`s in a `oneOf` of objects, such as password rules.
- `CanonicalSchema.intersect()` and `CanonicalSchema.subtract()` up to 800x faster for an object with many properties and a `not` over many required keys.
- `CanonicalSchema.union()` up to 140x faster for an object with many properties and a `not` over many required keys.
- `canonicalize()` up to 5% faster for schemas with many recursive `$ref`s.
- `canonicalize()` with up to 3x lower peak memory use for schemas with thousands of nested or listed `allOf` branches.
- `canonicalize()` up to 9x faster for long chains of `$ref`s between schemas that each have `unevaluatedProperties` or `unevaluatedItems`.
- `canonicalize()` up to 14x faster for `anyOf` of objects that share many properties.
- `CanonicalSchema.subtract()` up to 14% faster for schemas with recursive `$ref`s.

### Changed

- `canonical.schema.clone` to copy the `dict` and `list` values inside a `tuple`.

### Fixed

#### Keywords

- `validate` naming only the first of several unexpected properties in the error for `additionalProperties: false`.
- `hostname` rejecting Punycode labels with an uppercase or mixed-case `xn--` prefix, such as `Xn--bcher-kva.example`, in Draft 7 and later.
- Schemas with a non-string in a `required` of two names behind a reference building without an error when `properties` is also present.
- Schemas with a non-schema `items`, an empty `allOf`, `anyOf`, `oneOf` or `type`, or a `multipleOf` of zero or less behind a reference building without an error.
- Built-in `properties` and `patternProperties` applied beside `additionalProperties` when a custom keyword replaces them.
- `hostname` accepting Punycode labels that decode to a label with `--` in the 3rd and 4th positions, such as `xn--aa---o47jg78q`, in Draft 7 and later.
- Valid `pattern` with a lookaround, an unescaped `]` and a control character escape, such as `(?=])\cA`, rejected as an invalid regular expression.
- Valid objects rejected when a `required` behind a `$ref` lists the same name twice.

#### Numbers

- Size keywords such as `maxLength` failing to build for a value past the range of a double, such as `1e400`.

#### Recursive schemas and instances

- Panic during validation for schemas with `unevaluatedProperties` and recursive references under `patternProperties`.
- Wrong results and exponential validation time for recursive schemas on a `dict` or `list` that contains itself.
- Stack overflow during validation for schemas with `unevaluatedProperties` that refer back to themselves through `not` inside `if`.
- Stack overflow when building a validator for schemas with long chains of definitions under `unevaluatedProperties` or `unevaluatedItems`.

#### Exponential time and high memory use

- Exponential validation time for nested arrays and objects when the schema of each level has `unevaluatedProperties` or `unevaluatedItems`.
- Slow validation and high memory use for deeply nested schemas that each have `unevaluatedProperties` or `unevaluatedItems`.
- Exponential validation time for nested arrays that `unevaluatedItems` rejects when its subschema has `unevaluatedItems` too.
- Exponential time when building a validator for schemas with many `$id` documents that refer to each other.
- Exponential validation time and memory use for schemas with `unevaluatedProperties` where many `$ref`s lead to the same definition with `patternProperties`.
- Exponential time and memory use in canonicalization for some schemas where many `$ref`s lead to the same definition.
- Exponential time in `CanonicalSchema.satisfiability()` and slow `canonicalize()` for schemas with many levels of definitions that combine `additionalProperties` and `not`.
- Memory use growing with the square of the depth when building a validator for nested `not`.
- Slow build and high memory use for schemas where many definitions with `unevaluatedProperties` or `unevaluatedItems` refer to each other.
- Memory use growing with the square of the number of `allOf`, `anyOf` or `oneOf` branches when building a validator for branches with the same `$ref`.
- Memory leak for some schemas with `$ref` cycles at the end of long chains of definitions under `unevaluatedProperties` or `unevaluatedItems`.
- Exponential validation time for nested schemas that each check the same value with `unevaluatedProperties` or `unevaluatedItems`.
- Exponential validation time for schemas where many `$ref`s lead to the same definition.

#### Python values

- `NaN` and infinite `float` in a schema read as `null`.
- Crash on a schema with an `Enum` member whose `value` is the member itself.
- Crash on a schema given as JSON text with a lone surrogate.
- Items and properties skipped without an error when a custom keyword or format changes the size of the `list` or `dict` being read.
- Subclasses of `list` rejected in schemas and in `canonical.json.to_string`.
- `canonical.json.to_string` failing for a `Decimal` with an integer value longer than `sys.get_int_max_str_digits()`.
- `Enum` members with a string value ignored as names in `formats` and `keywords`.
- `validator_cls_for` ignoring `$schema` given as an `Enum` member.

#### Callbacks and retrieval

- `KeyboardInterrupt` and `SystemExit` raised in a custom keyword, a retriever or an `Enum` member's `value` reported as a validation or retrieval error.
- Custom `retriever`, passed directly or in a `Registry`, ignored when `http_options` is passed too.
- Exception raised by the `iter_errors` property of a custom keyword ignored.
- `PanicException` when building a validator with a very large timeout in `HttpOptions`.

#### References

- `$ref` failing to resolve when the base URI has a fragment.
- `$ref` failing to resolve a JSON Pointer whose leading `/` is percent-encoded as `%2F`.
- `dereference` output failing to build when a keyword that a circular `$ref` overrides in Draft 4, 6 or 7 refers to a schema that is only in another such keyword.

#### Custom meta-schemas

- Custom meta-schema in `jsonSchemaDialect` of an Open API document having no effect.
- Schema Objects of an Open API document read as Draft 2020-12 when their custom `$schema` builds on another draft.
- Vocabularies of a custom `$schema` ignored for a `$ref` to a location below an unknown keyword.
- `Unknown vocabulary` error for Draft 4, 6 and 7 schemas when their custom meta-schema has a `$vocabulary`, which these drafts do not define.
- Schemas read as Draft 2020-12 when their custom meta-schema has no `$schema` and the registry gives it another draft.
- Retrieval of the meta-schema for `$schema` that names a known draft by another URI, such as `https://json-schema.org/draft-07/schema`.
- `meta.is_valid` and `meta.validate` failing or rejecting valid schemas when `$schema` names a meta-schema embedded in the checked schema.
- `meta.is_valid` and `meta.validate` rejecting valid subschemas whose custom meta-schema has to be retrieved, in a schema that has a custom meta-schema itself.
- `meta.is_valid` and `meta.validate` with a registry failing for `$schema` that names a part of a draft, such as `https://json-schema.org/draft/2020-12/meta/validation`.

#### `evaluate`

- `$comment` and `$vocabulary` reported as annotations by `evaluate`.
- Wrong `evaluate` annotations for `items`, `prefixItems` and `additionalItems` that apply to no item.

#### Missing output units or annotations in `evaluate`

- For `uniqueItems: false`.
- For an unknown `format` when formats are validated.
- For numbers with a registered number format when formats are not validated.
- For `contentEncoding` and `contentMediaType` in Draft 7.
- For keywords that the draft or the vocabularies in use do not define.

#### Canonicalization

- `canonicalize()` and `CanonicalSchema.intersect()` output changing when canonicalized again, for unions of objects whose properties are `$ref`s.
- Stack overflow in `CanonicalSchema.intersect()`, `union()`, `subtract()` and `negate()` for some recursive schemas.
- Stack overflow in `canonicalize()` for `unevaluatedProperties` or `unevaluatedItems` beside a long chain of `$ref`s.
- `CanonicalSchema.satisfiability()` answering `EXAMPLE_NOT_FOUND` instead of `NO` for a `$ref` to a recursive definition beside a `type` that the definition does not accept.
- `CanonicalSchema.satisfiability()` answering `EXAMPLE_NOT_FOUND` instead of `YES` for some arrays with both `uniqueItems` and `contains`.
- Two branches per property instead of one in `canonicalize()` output for a `not` over an object with 60 or more required `$ref` properties.
- `canonicalize()` writing out a `$ref` beside a `not` that excludes none of its values.
- `canonicalize()` keeping the keywords of a schema that accepts no value because its root and a definition require each other.
- `CanonicalSchema.satisfiability()` answering `EXAMPLE_NOT_FOUND` and `CanonicalSchema.covers()` answering `UNKNOWN` for some schemas with `not`, including the difference of two recursive schemas.
- Definite `CanonicalSchema.covers()` and `subtract()` results that depend on a `format` without a checker.
- `canonical.find_always_valid` listing `additionalItems` in Draft 2020-12, which ignores it.
- `canonicalize()` leaving a whole document unsimplified when merging a recursive definition takes it off its reference cycle.
- Wrong `CanonicalSchema.covers()` and `canonicalize()` results for some `oneOf`s of overlapping objects and Draft 4 `integer`s.
- `canonicalize()` leaving a whole document unsimplified when a recursive definition accepts every value or none through a `$ref` beside it in `allOf`.
- Panic in `CanonicalSchema.covers` for some schemas with nested `not` and `$ref`s.

#### `canonicalize()` keeping a document `Raw`

- For `$recursiveRef`, `$recursiveAnchor`, `$dynamicRef` and `$dynamicAnchor` in drafts that ignore them.
- For a `$ref` and a `$dynamicRef` that name one `$dynamicAnchor` but lead to different schemas.
- For a `not`, `oneOf` or `if` that cannot be rewritten without it, such as `{"not": {"const": [1]}}`.
- For `unevaluatedProperties` and `unevaluatedItems` with a schema without keywords, such as `{}`, beside `dependencies`, `$dynamicRef` or `$recursiveRef`.
- For `unevaluatedProperties` and `unevaluatedItems` beside many `$ref`s that lead to the same definition.

#### `canonical.find_unsatisfiable`

- Leaving out subschemas that accept no value because a recursive definition requires itself.
- Leaving out subschemas that accept no value because a recursive definition requires itself through a `$ref` beside it in `allOf`.
- Leaving out a `$ref` beside a `$dynamicRef` or `$recursiveRef` when no value satisfies both.
- Leaving out a `not` directly under another `not`.
- Leaving out subschemas of a schema that has no canonical form and changes nothing where it is.
- Listing `contentSchema` beside a `$ref`, `unevaluatedProperties` or `unevaluatedItems`, and `additionalItems` there without an array in `items`.
- Naming keywords and subschemas in the reasons that accept every value, such as `uniqueItems: false`.
- Naming keywords in the reasons, and in those of `canonical.find_unsatisfiable_branches`, for a type that another keyword rules out, such as `maxItems` beside `type: object`.
- Naming keywords in the reasons because of an `unevaluatedProperties` or `unevaluatedItems` that the draft ignores.
- Leaving `type` out of the reasons for number keywords beside `type: integer`.

#### `CanonicalSchema.covers()` answering `UNKNOWN` instead of `NO`

- For a `not` over a `oneOf` of objects with several required keys.
- For a schema that refers to itself under many properties.
- For a `oneOf` of objects and strings with many `pattern`s.
- For `patternProperties` whose patterns match different keys.
- For a `$ref` combined with other keywords in a recursive schema.
- For a `oneOf` of objects that forbid some properties.

## [0.68.0] - 2026-12-27

### Added

- `canonical.StringView.encoded_contents` for the media types a string must have once decoded from its `contentEncoding`.
- `formats` argument in `canonicalize`, `canonical.find_unsatisfiable` and other canonicalization functions, for the custom checks of a validator.
- `canonical.find_always_valid` for finding the subschemas and keywords of a document that accept every value.
- `canonical.find_unsatisfiable_branches` for why each branch of an `anyOf` or `oneOf` accepts no value.
- `registry` argument in `validator_cls_for`.

### Changed

- The class that `validator_cls_for` returns for a custom meta-schema to the class of the draft it builds on. Pass the meta-schema in `registry`; without it, the call raises `ReferencingError`.

### Fixed

- Missing `contains` annotation in Draft 2020-12 for valid arrays without a matching item.
- `JsonTextValidator` reserving up to 8 times as much memory as a large instance takes.

#### Keywords

- `anyOf` and `oneOf` giving wrong results when a branch has another `$schema` than the schema around it.
- `evaluate` leaving out `if` and the annotations of its subschema when the schema has neither `then` nor `else`.
- Schemas with an unresolvable `$ref` or an invalid `pattern` under `if` building without an error when they have neither `then` nor `else`.
- `contains` errors located at `maxContains` when no item of the array matches.
- `unevaluatedProperties` and `unevaluatedItems` treating members as evaluated by keywords that the draft of a subschema ignores, such as `properties` beside `$ref` in Draft 7.
- Custom keywords named `then`, `else`, `minContains`, `maxContains`, `contentMediaType`, `contentEncoding`, or Draft 4 `exclusiveMinimum` and `exclusiveMaximum`, not replacing the built-in ones.
- `pattern` and `patternProperties` treating non-ASCII letters as word characters at `\b` and `\B` with the `regex` engine.
- `patternProperties` annotation repeating a name that several patterns match.
- `const`, `enum`, `uniqueItems` and numeric keywords giving wrong results for integers longer than `sys.get_int_max_str_digits()`.
- Values of unsupported Python types accepted by `minLength` and `maxLength`, and rejected as another type by `type: number`, instead of raising an error.
- Schemas with a value of the wrong type for `uniqueItems`, `propertyNames`, `contentMediaType`, `contentEncoding` or Draft 4 `exclusiveMinimum` and `exclusiveMaximum` building without an error when only a `$ref` reaches them.
- Missing expected type and wrong schema location in the error for `properties` that is not an object when `additionalProperties` is beside it and only a `$ref` reaches them.
- `propertyNames: false` reporting one `falseSchema` error for the whole object instead of a `propertyNames` error for each name.
- `evaluate` leaving out `additionalProperties`, `items`, `additionalItems` and `propertyNames` when their subschema is `true`.
- `evaluate` leaving out the annotations of `unevaluatedProperties` and `unevaluatedItems`, and both keywords when their subschema is `true`.

#### Recursive schemas and instances

- Validation hanging or running out of memory when an instance contains itself more than once.
- Stack overflow in the meta-schema check of a schema that contains itself.
- `is_valid()` accepting an instance that `validate()` rejects, and `validate()` and `iter_errors()` reporting wrong errors, when schemas refer to each other on one instance, such as through `allOf` or `oneOf`.
- `is_valid()`, `validate()` and `iter_errors()` taking exponential time on a valid instance when schemas refer to each other through `allOf`.
- `unevaluatedProperties` and `unevaluatedItems` rejecting a valid instance when two schemas refer to each other or an instance contains itself.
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
- `Registry.resolver()` failing to look up local references when its base URI ends with `#`.
- `validator_at` and the `meta` module finding the wrong resource, or none, when given the URI of a resource with a relative `$id`.

#### `$ref` failing to build

- When its target references an external resource and is under a keyword that holds no subschemas, such as `components`, in an object with its own `$id`.
- When its target is under a keyword that holds no subschemas, and a reference inside the target or another `$ref` into the same document names an `$anchor` or `$id` in it.
- When it leads into a retrieved document whose `$id` differs from its URI, and the target references another external resource.
- In a Draft 4, 6 or 7 schema whose `id` or `$id` is a URI with a fragment.
- When its target is in `dependencies` in Draft 2020-12.

#### Retrieval

- `$ref` failing with `error sending request` when the server closes a connection kept from an earlier request.
- `timeout` in `HttpOptions` restarting for the response body instead of covering the whole request.
- `offline=True` fetching external references when `http_options` is set.
- Other Python threads blocked while `meta.is_valid` and `meta.validate` fetch a custom meta-schema.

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

#### `validator_map_for`

- Leaving out the root schema instead of failing when its `$ref` does not resolve.
- Returning the validator class of the wrong draft for a subschema with its own `$schema`.

#### Errors

- Names rejected by `propertyNames` left unmasked in the messages of masked errors.
- Absolute keyword location and `evaluate` output of errors naming a place that does not exist when a long chain of `$ref` leads into a subschema with its own `$id`.
- Absolute keyword location and `evaluate` output of errors from a Draft 4 boolean `exclusiveMinimum` or `exclusiveMaximum` naming the limit beside it.
- Missing absolute keyword location and wrong instance path of the error for a regex match that reaches the backtrack limit.
- Absolute keyword location and `evaluate` output of `contentEncoding` errors naming `contentMediaType` in Draft 7 schemas with both.
- Empty property names dropped, and names such as `01` or `+1` listed as array indices, in `instance_path`, `schema_path` and `evaluation_path` of `ValidationError` and in the schema path passed to custom keywords.
- Numeric property names listed as array indices in error paths and in the schema path passed to custom keywords.
- Wrong or missing `__cause__` on custom keyword errors that follow a failed `anyOf` or `oneOf`, or are listed in the `context` of another error.
- Reads of freed memory, or missing errors for values of an unsupported type, when a custom keyword, format or `Enum` value switches greenlets.

#### Canonicalization

- `canonicalize()` returning a `string` schema instead of `false` when a `pattern` under `not` matches every string the `pattern` beside it matches.
- `canonicalize()` writing two definitions for a referenced schema that refers to itself with `#`.
- `canonicalize()` returning a schema that rejects valid values for `unevaluatedProperties` or `unevaluatedItems` beside an `if` with its own `if`, `anyOf`, `oneOf` or `dependentSchemas`.
- `canonicalize()` losing the draft of a schema embedded under `$defs` before Draft 2019-09.
- `canonicalize()` failing on an unknown `$schema` when a registry is given.
- `canonicalize()` and `canonical.find_unsatisfiable` resolving references against the wrong URI when a base URI is given and the root schema has an `$id`.
- `canonicalize()` returning a schema that rejects valid values for an `anyOf` of objects with a `format` it cannot check.
- `CanonicalSchema.negate()` and `CanonicalSchema.subtract()` returning a wrong schema for strings with a `format` that two drafts check differently, such as `hostname`.
- `CanonicalSchema.subtract()` losing `contentEncoding` and `contentMediaType` between a Draft 7 schema and one of an earlier draft.

#### `canonicalize()` keeping a document `Raw`

- For Draft 7 `contentMediaType` beside `contentEncoding`.
- For Draft 7 `contentEncoding` or `contentMediaType` under another draft.
- For a custom meta-schema in the registry that keeps the vocabularies of its draft.
- For a Draft 2019-09 schema with an empty `$recursiveRef`.

#### `canonicalize()` keeping redundant keywords

- For a `contains` with `minContains` or `maxContains` that another `contains` of the same array implies.
- For a `pattern` that another `pattern` of the same schema implies.
- For an `anyOf` branch whose `pattern`, or `pattern` under `not`, accepts only strings another branch accepts.

#### `CanonicalSchema.covers()` answering `UNKNOWN` instead of `NO`

- For a `maxContains` whose `contains` is wider than in the schema passed to `covers`.
- For a `pattern` that misses a string the other schema's `pattern` matches.
- For a schema that refers to its own root with `"$ref": "#"` or a `$dynamicRef`, compared with one that does not.

#### `CanonicalSchema.covers()` answering `UNKNOWN` instead of `YES`

- For a `maxContains` whose `contains` is narrower than in the schema passed to `covers`, or a `minContains` whose `contains` is wider.
- For a `pattern` that matches every string the other schema's `pattern` matches.

#### `canonical.find_unsatisfiable`

- Leaving out subschemas that accept no value in schemas with `unevaluatedProperties`, `unevaluatedItems`, several `if`/`then` branches on one property or keywords beside a `$ref`.
- Leaving out subschemas that accept no value because of what their `$ref` leads to, when the document has a recursive definition or accepts the same values with those subschemas removed.
- Listing subschemas that accept values, when a `$dynamicRef` or `$recursiveRef` leads to different schemas depending on the references followed to reach it.
- Naming wrong or too few keywords in the reasons for schemas with `unevaluatedProperties`, `unevaluatedItems` or several `if`/`then` branches on one property.
- Naming a reference that leads back to the same subschema in the reasons instead of the keywords that conflict.
- Naming keywords in the reasons that the draft ignores.

### Performance

- `iter_errors` up to 1.5x faster for instances with many errors.
- `canonicalize()` up to 30% faster for an `anyOf` of objects with thousands of `required` keys.
- `canonicalize` up to 5x faster, with up to 6x lower peak memory, for an object schema beside `not` with a closed object of many properties.
- `CanonicalSchema.satisfiability()` up to 50x faster, with up to 140x lower peak memory, for an object schema beside `not` with a closed object of many properties.
- `CanonicalSchema.covers()` and `CanonicalSchema.subtract()` up to 130x faster for string `enum`s with many values.
- `canonical.find_unsatisfiable` up to 100x faster for long chains of definitions that only reference the next one.
- `canonical.find_unsatisfiable` and `canonical.find_unsatisfiable_branches` up to 35% faster for a `oneOf` of object branches that overlap.
- `canonical.find_unsatisfiable` and `canonical.find_unsatisfiable_branches` up to 9% faster for a `oneOf` of wide object branches that overlap.

## [0.67.0] - 2026-12-20

### Added

- `validator_at` for building a validator for the schema at a JSON Pointer of a resource, such as a Schema Object of an Open API document.
- `openapi` argument of `Registry` for Open API documents, which resolves references to an `$id` or `$anchor` declared in their Schema Objects and to their `$self`.
- `ignore_unknown_formats` argument of `canonicalize` and `canonical.find_unsatisfiable` for reading a `format` without a built-in check as an annotation.

### Fixed

#### Keywords

- `anyOf` and `oneOf` skipping a branch whose custom `not` keyword accepts the value.
- `minimum`, `maximum`, `exclusiveMinimum` and `exclusiveMaximum` comparing through `f64` with `arbitrary-precision` for instances or limits written with a fraction or exponent.

#### `pattern` and `patternProperties`

- Failing to build on ECMA 262 empty classes (`[]`, `[^]`) and surrogate escapes, a pair (`\uD83D\uDE00`) or a lone one (`\uD800`), which no Rust string holds and so matches nothing.
- `validate_formats=False` builds of Draft 4, 6 and 7 schemas failing on a `pattern` that nothing applies.
- Failing to build on a quantified group that matches only the empty string, such as `(?:)?` or `(?:(?=a))*`.
- Failing to build or matching wrong characters when a class range ending in an escape such as `\x7A` is followed by a doubled hyphen (`[a-\x7A--a]`).
- Matching wrong characters or failing to build on a class where a removed surrogate escape is followed by `-` or `^` (`[\uD800^]`).

#### References

- `$ref` with a percent-encoded JSON Pointer, such as one through an Open API path with `{id}`, failing to build when its target references an external resource.
- `$ref` into a resource of a registry failing to build when its target is at a location no keyword leads to and references an external resource.
- Panic when building a validator for a schema with a `$ref` to an anchor of the registry resource it replaces.
- `Resolver.lookup_dynamic_ref` resolving references in its target against the URI a resource was added under instead of its `$id`.

#### `bundle` and `dereference`

- `bundle` embedding a second copy of a subschema with `$id` that a `$ref` points at, or failing when that `$id` is relative.
- `bundle`, `dereference` and validator maps failing on an external `$ref` in `then` or `else` without `if`.
- `bundle` leaving out a resource that only a `$dynamicRef` names.
- `bundle` embedding only the referenced subschema for a `$ref` with a fragment into another resource.
- `bundle` output failing to build when a `$ref` names a resource by a URI other than its `$id`, or points to a `true` or `false` schema or a subschema with a relative `$id` in another resource.
- `dereference` output resolving a `$ref` left in a cycle against the `$id` of an inlined subschema.
- `dereference` output moving `$anchor` or `$defs` beside a `$ref` into the resource of the referenced schema when that schema has `$id`.

#### Canonicalization

- `CanonicalSchema.intersect` keeping a property entry that accepts every value once a matching `patternProperties` entry is merged into it.
- `canonicalize()` returning an `anyOf` instead of the `string` type for strings that exclude values with `not` beside an `enum` of those values.
- `CanonicalSchema.covers()` returning `NO` for an array schema with `prefixItems` and `items` that accepts every value of the other schema.

#### `CanonicalSchema.covers()` answering `UNKNOWN` instead of `NO`

- For a few changes in a large schema.
- For an added `propertyNames` `pattern` or `format` that accepts plain lowercase names.
- For a `oneOf` branch that stops accepting a value another branch still accepts, or accepts once the keys it requires are added.
- For `maxContains` added or lowered, or `minContains` raised.
- For a narrowed `oneOf` branch that was equal to another branch.
- For a changed `prefixItems` entry beside `items`.

#### `CanonicalSchema.covers()` answering `UNKNOWN` instead of `YES`

- For a change inside one branch of an `anyOf` or `oneOf` with several object branches.
- For `oneOf` branches added or removed that lie inside two branches both versions share.
- For a change in one branch of a large `anyOf` referenced from many places.

### Performance

- `JsonTextValidator` faster on instances with non-ASCII characters.
- `uniqueItems` up to 2x faster on short lists of strings.
- `canonicalize()` up to 3x faster for unions of object branches, and 10-20% faster on the benchmarked API schemas.
- Lower peak memory in `canonicalize()` for unions of object branches.
- `canonicalize()` up to 2.5x faster for large documents with many definitions.
- `CanonicalSchema.covers()` up to 60x faster for schemas with a `oneOf` of many overlapping object branches.
- `validator_map_for` up to 300x faster for schemas with many `$ref`s between their subschemas.

## [0.66.1] - 2026-12-14

### Fixed

- `CanonicalSchema.satisfiability()` returning `UNKNOWN` for a `$ref` beside other `allOf` or `anyOf` branches.

### Performance

- `CanonicalSchema.satisfiability()` up to 100x faster for schemas whose `$ref`s sit beside other `allOf` branches.

## [0.66.0] - 2026-12-12

### Added

- `CanonicalSchema.excludes_integer_valued_floats` for whether `integer` rejects a whole number written with a fraction, like `1.0`.

### Changed

- Canonicalization of object schemas with many `if`/`then` branches on one property's `const`, which ran out of intersections and kept the document `Raw`.
- Canonicalization of schemas that reference or embed a resource written in another draft, which kept the document `Raw`.
- **BREAKING**: `CanonicalSchema.covers()` to answer with an `UnknownContainmentReason` member, the reason it could not decide, in place of `Containment.UNKNOWN`.
- **BREAKING**: `CanonicalSchema.satisfiability()` to answer with an `UnknownSatisfiabilityReason` member, the reason it could not decide, in place of `Satisfiability.UNKNOWN`.

### Fixed

#### `CanonicalSchema.covers()` answering `UNKNOWN`

- For a `$ref` under `additionalProperties` or `patternProperties` compared with a copy of its target.
- For a `$ref` compared with a copy of its target where the target accepts every value or the copy merges with another `anyOf` branch.
- For a `uri` format compared with `uri-reference`, and an `iri` format compared with `iri-reference`.
- For objects nested more than five levels deep through required properties, also for `CanonicalSchema.satisfiability()`.
- For equal schemas where one reaches a `$ref` target through a definition that is only a `$ref`.
- For `oneOf` schemas whose branches are `$ref`s.
- For a `$ref` under `propertyNames` compared with a copy of its target.
- For a narrowed recursive `anyOf` or `oneOf` whose branches are `$ref`s.
- For a narrowed recursive `oneOf` with inline branches.
- For a recursive `oneOf` with many branches.
- For schemas with a recursive `$ref`, also for `CanonicalSchema.satisfiability()`.
- For `patternProperties` with a pattern that matches every key, such as `.*`, compared with `additionalProperties`.
- For a `oneOf` with more than 16 alternatives that do not set `type`.
- For `type` added to a `$ref` alternative of a `oneOf` whose alternatives do not set `type`.

#### `CanonicalSchema.covers()` answering `UNKNOWN` instead of `NO`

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

- `CanonicalSchema.covers()` raising an error for two schemas that each use `$ref: "#"`.
- Stack overflow in `CanonicalSchema.covers()` for recursive objects with many properties.
- `CanonicalSchema.subtract()` keeping a difference `CanonicalSchema.satisfiability()` cannot decide for a `$ref` under `additionalProperties` or `patternProperties` taken from a copy of its target.
- Stack overflow in `canonicalize` for long `$ref` chains.
- Stack overflow in `CanonicalSchema.to_json_schema()` for deeply nested schemas.
- Canonicalization of objects with dozens of `if`/`then` on one property, which kept the document `Raw`.

### Performance

- `iter_errors` faster on valid objects of schemas with `required`.
- Validator construction faster for Draft 2019-09 and 2020-12 schemas.
- `CanonicalSchema.subtract()` faster for objects whose properties are `$ref`s to many definitions.
- `CanonicalSchema.covers()` up to 20x faster for a small change in a document with large unchanged definitions.

## [0.65.0] - 2026-12-07

### Added

- Pre-built wheels for PyPy 3.12.
- Pre-built wheels for free-threaded CPython on Linux `i686`, `armv7l`, `ppc64le`, `s390x` and `riscv64`, on `musllinux` `i686` and on Windows `x86`.
- Pre-built wheels for PyPy on Linux `i686`, `armv7l`, `ppc64le`, `s390x` and `riscv64`, and on `musllinux` `x86_64`, `aarch64` and `i686`.

### Fixed

- Memory leak with `$ref` cycles under `unevaluatedProperties` or `unevaluatedItems`.
- Build failure from the source distribution with `serde_json` 1.0.155.
- Stack overflow when building a schema with a long `$ref` chain under `unevaluatedProperties` or `unevaluatedItems`.
- Schema path in the error for a regex match that cannot finish behind a `$ref` under `unevaluatedProperties`.
- Exponential time with shared `$ref` targets under `unevaluatedProperties`.
- Exponential time with shared `$ref` targets in `anyOf` under `unevaluatedProperties` or `unevaluatedItems`.
- Quadratic build time with `$ref`s reaching one schema through many resources with `$id`.
- `pattern` and `patternProperties` rejecting the ECMA 262 escapes `\0` and `[\b]` as invalid regular expressions.
- `CanonicalSchema.covers()` returning `UNKNOWN` for schemas that reach equal `$ref` targets under different names, such as one component under two base URIs.
- `CanonicalSchema.covers()` returning `UNKNOWN` instead of `NO` when one object restriction rules the coverage out next to a part it cannot decide.
- Exponential time with chains of `$ref` targets that each apply the next one twice to the same value, as through two `allOf` branches.

### Performance

- `minimum`, `maximum`, `exclusiveMinimum` and `exclusiveMaximum` up to 3x faster when an integer is compared with a fractional number.

## [0.64.1] - 2026-12-02

### Fixed

- `multipleOf` results for numbers past `f64` precision or far apart in magnitude.

## [0.64.0] - 2026-12-01

### Added

- `mask` hiding instance values in `Evaluation` outputs, and `mask=` on `evaluate`.
- Pre-built wheels for Linux on `armv7l`, `ppc64le`, `s390x` and `riscv64`.
- Pre-built wheels for `musllinux` on `armv7l` and `i686`.
- Pre-built wheels for PyPy on macOS `arm64`.
- Canonicalization of a `pattern` that cannot fit `minLength` or `maxLength`, which reduces to `false`.

### Fixed

- External `$ref`s in `then` or `else` without `if` causing validator construction to fail. [#2056](https://github.com/Stranger6667/jsonschema/issues/2056)
- `contentEncoding: base16` accepting strings with characters whose uppercase form is a hex digit, such as U+FB00 (LATIN SMALL LIGATURE FF).
- `CanonicalSchema.satisfiability()` answering `UNKNOWN` for Draft 4 schemas that need an integer.

## [0.63.2] - 2026-11-26

### Fixed

- `additionalProperties: false` without `properties` or `patternProperties` reporting a false-schema error for one property instead of an `additionalProperties` error naming every unexpected property. [#2046](https://github.com/Stranger6667/jsonschema/issues/2046)

## [0.63.1] - 2026-11-23

### Added

- `known_formats`, the names of the formats with a check under a draft, built in and registered.

## [0.63.0] - 2026-11-22

### Added

- `JsonTextValidator`, validating instances given as JSON text in `str` or `bytes` without building Python objects for them.
- `number_format`, a custom `format` check that reads numbers.

### Fixed

- `$ref` to a bundled meta-schema of a draft other than the schema's own, such as `https://json-schema.org/draft/2020-12/schema` from a Draft 7 schema, failing to resolve.
- `$ref` to a `json-schema.org` URI with no bundled meta-schema, such as `http://json-schema.org/draft-03/schema#`, never retrieved.
- Error messages for an empty `enum` ending after "is not one of" instead of naming the empty `enum`.
- `HttpOptions(ca_cert=...)` accepting a file without certificates.
- Draft 4 schemas with an empty `enum`, or one with equal members such as `[0, 0.0]`, passing the meta-schema check.
- `HttpOptions(ca_cert=...)` reporting invalid PEM as an HTTP client build error instead of a certificate parse error that names the file.
- Named backreferences such as `(?<n>x)\k<n>` failing to build in `pattern`, `patternProperties` and `propertyNames`.
- Patterns with a backreference or lookaround matching `\d`, `\w`, `\s` and `.` beyond ECMA 262, and rejecting a backreference to a group that did not match.

## [0.62.0] - 2026-11-21

### Added

- `syntax="engine"` on `RegexOptions` and `FancyRegexOptions` to match `pattern` and `patternProperties` in the regex engine's own syntax, without the ECMA 262 translation. [#1895](https://github.com/Stranger6667/jsonschema/issues/1895)
- `Resolver.lookup_dynamic_ref` to resolve a `$dynamicRef` through the dynamic scope. [#1923](https://github.com/Stranger6667/jsonschema/issues/1923)
- `minContains` and `maxContains` error kinds.

### Changed

- Non-`str` keys of a root `dict` raising only when validation reads them, like keys of nested ones, instead of on every call.

### Fixed

#### References and `$schema`

- `$ref` to a `$dynamicAnchor` resolving through the dynamic scope like `$dynamicRef`, to an outer `$dynamicAnchor` of the same name instead of the schema it names. [#1923](https://github.com/Stranger6667/jsonschema/issues/1923)
- `$dynamicRef` in a `$ref` cycle resolving as on the first pass through the cycle, ignoring a `$dynamicAnchor` that a later pass brings into the dynamic scope.
- `$recursiveRef` stopping at a resource without `$recursiveAnchor: true` in the dynamic scope instead of resolving to the outermost resource with `$recursiveAnchor: true`.
- `$dynamicRef` landing in another resource leaving the resource that holds it out of the dynamic scope.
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
- `multipleOf` with an integer divisor above 2^53 accepting numbers too small for `float`, such as `Decimal("1e-400")`.
- `pattern` with a large bounded count the regex engine matches, such as `^x?.{0,404600}$`, failing with a regex engine error on the empty string when the size limit was raised to compile it.

#### `dereference`

- `dereference` dropping siblings of `$ref` in Draft 2019-09 and later when the referenced schema defines the same keyword with another value or is a boolean.
- `dereference` merging siblings of `$ref` into the referenced schema in Draft 2019-09 and later when they change what its keywords accept, such as `properties` beside `additionalProperties`.
- `dereference` keeping siblings of `$ref` that Draft 4, 6 and 7 ignore, such as `minimum` or `$id`.

### Performance

#### Building validators

- Fewer allocations per subschema when building a validator.
- Faster validator builds for valid schemas, which skip collecting meta-schema errors.

#### Validation

- Lower cost of collecting errors over the valid parts of an instance.
- Fewer allocations in `evaluate` for arrays, with every `items` and `additionalItems` annotation sharing one value.
- Lower cost of `evaluate` for arrays whose `items` is a single `type`, such as `{"type": "number"}`, with consecutive accepted items recorded together instead of as output units per item.
- Lower fixed cost of each validation call.
- `pattern` and `patternProperties` with alternations of anchored sequences, such as `^[1-5](?:[0-9]{2}|XX)$`, matched in one pass without a regex engine.
- `unevaluatedProperties` matching names against sequence-shaped `patternProperties`, such as `^[a-z0-9-]+$` or `^[1-5](?:[0-9]{2}|XX)$`, without a regex engine.
- `properties` and a sibling `unevaluatedProperties` checked in one pass over the object by `is_valid`.
- `properties` looking up each declared name in a `dict` that has more members than names, instead of walking its members.
- `pattern` and `patternProperties` with fixed-length optional groups, exactly repeated groups, a leading group of alternatives, or a run of varying length after fixed characters, such as `^[a-z][a-z0-9-_]{1,63}$`, matched without a regex engine.

### Removed

- **BREAKING**: `ValidationErrorKind.RegexEngineFailure`.

## [0.61.2] - 2026-11-12

### Fixed

- References inside a registered resource resolving against the URI it was registered under instead of its `$id`. [#1862](https://github.com/Stranger6667/jsonschema/issues/1862)

### Performance

- Validation of deeply nested instances against recursive schemas takes time linear in their nesting depth.
- `unevaluatedProperties` next to `if`, `dependentSchemas`, `anyOf` or `oneOf` checked in one pass over the object by `is_valid`, without validating those subschemas again.
- Validation of Python instances checks the common value types inline.
- `propertyNames` validating each `str` key itself instead of a new string built from its text.
- `allOf` branches that only check `properties`, `required` or `type: object` checked in one pass over the object by `is_valid`.
- `required` beside `properties` and `additionalProperties: false` checked in the same pass over the object by `is_valid`.
- `$ref`s to a subschema another `$ref` already compiled dispatched once instead of twice.
- `unevaluatedProperties` matching property names by their first and last bytes instead of hashing them.
- `additionalProperties` that only checks `type` decided without entering the subschema for each value by `is_valid`.
- Literal-prefix patterns rejecting a property name on its first byte before comparing the rest.
- Integer `const` and `enum` values compared directly instead of through their decimal forms.
- Root dictionary keys checked with one type comparison each before validation.
- Dictionary lookups leaving the exception state untouched unless a key comparison raises.

## [0.61.1] - 2026-11-10

### Fixed

- `dereference` following `$ref` in keywords that hold data, such as `const` and `examples`. [#1858](https://github.com/Stranger6667/jsonschema/issues/1858)
- `pattern` over one character class under a large bounded count, such as `^.{0,404600}$`, failing with a regex engine error on the empty string when the size limit was raised to compile it.

### Performance

- `pattern` and `patternProperties` with a large bounded count over one character class, such as `^.{0,262144}$` or `[^\p{C}]{1,2048}`, build without unrolling the count and fit the default size limit.
- `pattern` and `patternProperties` match anchored character-class patterns such as `^[a-z0-9-]+$` without a regex engine.

## [0.61.0] - 2026-11-08

### Fixed

- `.` in `pattern` and `patternProperties` matched `\r`, U+2028 and U+2029 (it should reject every line terminator).
- `evaluate()` reported a missing single `required` name beside `additionalProperties: false` at `/additionalProperties` (it should be `/required`).
- Numeric keywords misjudging whole floats past 2^53. [#1825](https://github.com/Stranger6667/jsonschema/issues/1825)
- Building a validator with an explicit draft retrieving the schema's `$schema` URI.
- `format: "date-time"`, `"date"` and `"time"` accepting `+`, `,`, `-`, `.` or `/` where RFC 3339 requires a digit. [#1829](https://github.com/Stranger6667/jsonschema/issues/1829)
- Numeric keywords misjudging instances against whole floats past 2^53 in the schema. [#1825](https://github.com/Stranger6667/jsonschema/issues/1825)
- `$ref` pointers through a numeric object key (`#/responses/200`) skipping the references under their target.
- `oneOf` / `anyOf` rejecting valid instances when a `$ref` inside a branch sits under an `$id`.
- `unevaluatedItems` treated every element as evaluated beside a non-schema `items` value (it should evaluate none).

### Performance

- Building validators up to 15% faster on schemas that repeat the same `$ref`, from resolving each reference once.
- `Evaluation.list()` up to 4x and `Evaluation.hierarchical()` up to 6x faster, from building output units directly as Python objects.
- Building registries up to 30% faster and validators up to 3% faster, from a cheaper walk over schema documents.
- Building validators up to 25% faster on schemas that declare a base URI, from building absolute keyword locations on first use.
- Building validators up to 3% faster, from cheaper compilation cache keys.
- Validation errors on large values up to 40% faster, from returning the validated object as `ValidationError.instance` instead of a copy.
- `oneOf` / `anyOf` up to 7x faster when branches fix a property with `const` or `enum`.
- `oneOf` / `anyOf` skip branches that exclude the instance's value with `not` over `enum` or `const`.
- `properties` up to 40% faster on objects with a few more keys than it declares.
- `minLength` / `maxLength` skip counting code points when the byte length decides.
- `pattern` starting with lookaheads (`^(?=...)(?=...)...`) up to 2x faster.
- `properties` and `additionalProperties` up to 13% faster on schemas declaring 15 or more properties.
- `properties` up to 12% faster on objects with keys it does not declare.
- `unevaluatedProperties` up to 10% faster on schemas that combine it with `patternProperties` or applicators.
- `required` up to 40% faster when it lists every property of an object closed by `additionalProperties: false`.
- `properties`, `anyOf` and other applicators faster on subschemas that only check a non-numeric `type`, directly or through `$ref`.
- `evaluate()` up to 20% faster on instances with many errors, from fewer allocations per error.
- `evaluate()` up to 20% faster, from rendering instance locations only when the output reads them.
- `is_valid()` and `validate()` up to 14% faster on small instances, from a cheaper per-call validation context.

## [0.60.3] - 2026-10-27

## [0.60.2] - 2026-10-27

### Fixed

- Stack overflow when building validators for `unevaluated*` schemas with `$ref` cycles across `$id` resources.

## [0.60.1] - 2026-10-23

### Fixed

- Wrong results in `type: integer`, `const`, `enum`, `uniqueItems`, `multipleOf`, `minimum`, `maximum`, `exclusiveMinimum` and `exclusiveMaximum` for numbers with exponents past one million, such as `1e-2000000`.

### Performance

- Validation of numbers with many digits or large exponents in `const`, `enum`, `uniqueItems`, `type: integer`, `multipleOf`, `minimum`, `maximum`, `exclusiveMinimum` and `exclusiveMaximum` taking time growing faster than the square of the digit count, instead of at most the square.
- Validation of numbers with more than ten thousand digits, written or implied by their exponent, taking time linear in their written length instead of quadratic in their digit count.

## [0.60.0] - 2026-10-22

### Added

- Support for Python 3.15.

### Changed

- Update `pyo3` to `0.30`.
- `canonicalize` and `canonical.find_unsatisfiable` take `schema` positionally only, like `bundle` and `dereference`.

### Fixed

- Type stubs rejecting valid usage: `dict | bool` schemas, `ReferencingError` in `except`, `match` on error kinds.
- `import jsonschema_rs.canonical.json` and `import jsonschema_rs.canonical.schema` raising `ModuleNotFoundError`.
- `inspect.signature` of validator and `Evaluation` methods missing `self`.
- `ValidationErrorKind` reporting `builtins` as its module.
- `validator_for` returning instances that fail `isinstance` checks against `Validator` and draft classes.

### Performance

- Validation with unfinished regex matches running each such match once instead of once per run, and comparing errors across runs in linear time instead of quadratic. [#1784](https://github.com/Stranger6667/jsonschema/issues/1784)
- `items` and `additionalProperties` looking up a single-keyword subschema once per array or object instead of once per value.
- `is_valid` and `validate` reading fewer cache lines per subschema, by keeping error locations apart from validators.
- `is_valid` on recursive schemas caching only `$ref` results that took many steps to compute, instead of every one.
- Error evaluation paths taking memory linear in the `$ref` nesting depth, not quadratic. [#1778](https://github.com/Stranger6667/jsonschema/issues/1778)

## [0.59.0] - 2026-10-16

### Changed

- macOS `arm64` wheel replaces the `universal2` wheel.

### Fixed

- Canonicalizing several subschemas of one prepared document, where a `$ref` in a later output could point at another subschema.
- `canonicalize` leaving `unevaluatedProperties` or `unevaluatedItems` beside `anyOf` or `oneOf` raw.
- `canonicalize` giving a different form for a `oneOf` depending on the order of its branches.
- `canonicalize` output changing when canonicalized again, for a `not` over a `$ref` it cannot fully negate.
- `canonicalize` output changing when canonicalized again, for a `oneOf` whose branches reduce to the same `$ref`.
- `canonicalize` leaving an `anyOf` over many overlapping objects raw.
- `canonicalize` leaving `dependencies` or `dependentRequired` raw when their keys form a long chain or cycle.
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
- Validator construction holding the GIL while it retrieves external resources over HTTP or from files.

## [0.58.4] - 2026-10-01

### Fixed

- `repr` of a `validator_for` validator naming the default draft instead of the one `$schema` declares.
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

- Crash in `canonical.json.to_string` on free-threaded Python when another thread resized a list or dict. [#1664](https://github.com/Stranger6667/jsonschema/issues/1664)
- Crash when an `Enum` member's `value` override, a custom keyword or a custom format emptied a list or dict holding the instance being read, during validation, schema conversion or `canonical.json.to_string`.

### Performance

- `uri` and `uri-reference` formats check the syntax directly instead of parsing each value into a URI.
- `Enum` members read their stored value directly instead of calling the `value` property.

## [0.58.0] - 2026-09-25

### Performance

- `oneOf` and `anyOf` whose branches each require a property fixed to a distinct string validate only the branch matching the instance's value.
- `meta.is_valid` and `meta.validate` check a schema against the bundled drafts without converting it first, about 2x faster on the benchmarked schemas.

### Fixed

- Crash on free-threaded Python when another thread resized a list or dict during validation.
- `find_unsatisfiable` missing a `oneOf` over `$ref` branches beside a sibling none of them admits.

## [0.57.1] - 2026-09-22

### Fixed

- Packaging issue.

## [0.57.0] - 2026-09-22

### Added

- `canonical.find_unsatisfiable`, naming every subschema of a document that admits no value, and the keywords that leave it empty.
- Pre-built wheels for Windows on `arm64`.

### Fixed

- The instance path of a schema build error, which was empty instead of naming the keyword location that failed to compile.

## [0.56.0] - 2026-09-10

### Added

- `canonical.RawReason`, what stopped a run from modeling a document, and `RawView.reason` and `RawView.pointer`, carrying it beside the subschema the run stopped on.

### Changed

- Canonicalization of a `oneOf` whose branches share a region too wide to expand, which spent the document's whole intersection allowance on that choice and kept the document `Raw`.

### Performance

- Preparing or building a schema that names no base URI parses the default one once for the process instead of once per schema.
- Canonicalization reads the facets no checker covers once per node instead of once per containment query.

## [0.55.1] - 2026-09-08

### Changed

- Canonicalization of an `anyOf` over an `allOf` through a `$ref` to a union, which left that union nested inside the outer one.
- Canonicalization of an `anyOf` whose branch narrowing runs out of intersections, which left `true` as a branch inside the union.

## [0.55.0] - 2026-09-06

### Added

- `canonical.PatternValueFailsView`, which `ObjectView.violations` records for a `patternProperties` entry.

### Changed

- Canonicalization of `not` over `patternProperties`, which kept the entry under `not` instead of recording the demand a key breaks.
- Canonicalization of an `anyOf` over objects sharing a `properties` key under `patternProperties`, which settled only on a second pass.
- Canonicalization of `not` over an `allOf` folded through a reference, which settled only on a second pass.
- Canonicalization of a `multipleOf` divisor past `f64` precision, which was not taken to divide itself.
- Canonicalization of an `anyOf` over a value beside a window pinned to it, which settled only on a second pass.
- Canonicalization of `minProperties: 1` beside a `not` that already demands a key, which settled only on a second pass.

### Fixed

- `absolute_keyword_location` naming the sibling keyword whose validator carries the check: `maxLength` beside `minLength`, `minItems`, `maxItems` or `type` beside `items`, and a two-name `required` beside `properties`. [#1579](https://github.com/Stranger6667/jsonschema/issues/1579)
- `schemaLocation` in `evaluate` output naming `minLength` for a `maxLength` failure. [#1579](https://github.com/Stranger6667/jsonschema/issues/1579)

## [0.54.0] - 2026-09-06

### Performance

- `validate` and `iter_errors` check each assertion keyword with the `is_valid` path and build an error only for a failing one.
- `evaluate` holds its output tree in one allocation instead of one per node.
- A `pattern` of `^\S*$` scans bytes instead of decoding every character.
- `validate` on `properties` beside a two-name `required` confirms both names in the pass that checks the properties, instead of looking each up first.
- A string `enum` compares an option's length and first and last eight bytes before its full text.
- A JSON Pointer segment is scanned for `~` and `/` eight bytes at a time before it is copied.
- Faster validating objects against object-heavy schemas.
- Canonicalization cloning leaves per intersection and the definition map per settled target.

### Changed

- Canonicalization of `unevaluated*` beside `dependentSchemas` or `if`/`then`/`else`, which kept the document `Raw`.
- Canonicalization of `not` over `patternProperties`, which kept the document `Raw`.

### Fixed

- Canonicalization of `not` over an object with `properties`, `patternProperties` and `additionalProperties`, which applied `additionalProperties` to the keys listed in `properties`.

## [0.53.0] - 2026-09-02

### Fixed

- Draft 4 `type: integer` matching a `float` or not depending on its `repr`; a `float` is never a draft 4 integer.
- Draft 4 `type: integer` accepting `Decimal("1E+2")`.
- `uniqueItems` accepting `0` alongside `-0.0` in arrays of more than 15 items.

### Performance

- Canonicalizing an `allOf` of object schemas walks their property maps once instead of looking every key up.
- `properties` and `required` compare short names without `memcmp`.
- `type: integer`, and `type` sets containing it, are up to 67x faster on float-heavy instances.
- Draft 4 `type: integer` is up to 20x faster on float-heavy instances.
- Raising `ValidationError` is up to 38% faster.
- `evaluate` is up to 30% faster, from rendering each node's locations once.
- Building a schema resolves each `$ref` target once instead of per reference site.
- Building a schema with an `$id` encodes each absolute location once instead of re-validating it.
- `enum` listing strings or integers, with or without `null`, matches against a set instead of comparing each candidate.

## [0.52.1] - 2026-08-30

### Performance

- `minLength` and `maxLength` together now scan the string once.
- `unevaluatedProperties` is up to 2.9x faster.
- `evaluate` is up to 27% faster on reference-heavy schemas.

## [0.52.0] - 2026-08-27

### Added

- The `offline` argument, refusing to fetch references outside `registry`.

### Fixed

- Canonicalization not idempotent where a `patternProperties` `$ref` matches a key `properties` names.
- Type stubs omitting `ValidationError.absolute_keyword_location`.
- The `draft` argument and the `Draft201909Validator` / `Draft202012Validator` classes gating keywords on the vocabularies of the `$schema` they override, so the validator accepted every instance.
- `is_valid` disagreeing with `validate`, `iter_errors`, and `evaluate` on a schema that reaches its own `$ref` twice, one of them under `not`.

## [0.51.0] - 2026-08-23

### Added

- `vocabularies` option, declaring support for a vocabulary this library does not implement.

### Fixed

- The `uniqueItems` length ceiling not reading an `items` or `contains` schema written as a `$ref`.
- The Draft 2020-12 Format-Assertion vocabulary read as an annotation, so a meta-schema requiring it accepted values its `format` rejects.
- An unrecognized `format` accepted under a meta-schema requiring the Format-Assertion vocabulary (it should be rejected).
- A meta-schema requiring a vocabulary this library does not implement accepted (it should be rejected).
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

### Added

- `str()` on `Containment`, `Satisfiability`, `Distinctness` and `CanonicalKind` members reads as the label.

### Changed

- `CanonicalSchema.satisfiability()` answers `YES` for a string whose `pattern` or `format` a matching value can be built from.
- `CanonicalSchema.satisfiability()` answers `NO` where a `format` takes no string of the length the schema asks for.

### Fixed

- `CanonicalSchema.negate()` taking apart a union that reads a definition through its own `if`, so a schema and its negation shared a value.
- `CanonicalSchema.subtract()` dropping a Draft 4 array member an element demand partly takes.
- `CanonicalSchema.covers()` answering `Yes` where a Draft 4 element demand refuses a member.
- A string schema whose `maxLength` is `0` keeping a `pattern`, `format`, or content facet unread, so the same constraints written in one object and written as an `allOf` reached different canonical forms.

### Performance

- `not` over a wide object schema costs its branch count instead of its square.
- `not` over an object schema is linear in its property count, not quadratic.
- `not` over an object schema with `additionalProperties: false` no longer costs cubic time in its property count.

## [0.50.0] - 2026-08-20

### Added

- `CanonicalSchema.union` and `CanonicalSchema.subtract`.
- `canonical.UnsupportedResult`, raised where the canonical form does not support a set operation's result.
- `canonical.IncompatibleOperands` where both operands read `#` and it names a different document on each side.
- `canonical.Containment`, `canonical.Satisfiability`, `canonical.Distinctness` and `canonical.CanonicalKind`: the possible answers of `covers()`, `satisfiability()`, `kind` and `ArrayView.distinctness`.

### Changed

- `CanonicalSchema.is_satisfiable()` is now `CanonicalSchema.satisfiability()`, answering with the `canonical.Satisfiability` members `YES`, `NO` or `UNKNOWN` - `YES` wherever a value can be exhibited, not only for the forms listing their members.
- `CanonicalSchema.covers()` decides through the difference as well: `NO` where the argument keeps values the receiver rejects, `YES` where nothing is left over.
- `CanonicalSchema.is_subset_of()` is now `CanonicalSchema.covers()`, answering with the `canonical.Containment` members `YES`, `NO` or `UNKNOWN` for whether the receiver admits every value the argument admits.
- `CanonicalSchema.kind` and `ArrayView.distinctness` answer with the `canonical.CanonicalKind` and `canonical.Distinctness` members instead of strings.
- `CanonicalSchema.negate()` raises where it used to return `None`.
- `canonical.UnmodeledOperand` is now `canonical.UnsupportedOperand`, and means only that an operand is a `Raw` pass-through.

### Fixed

- Combining nodes of two different documents repointing a `$ref` to `#` at the combined result instead of the document it was written in, including one named by a definition the result keeps.
- Intersecting a `$ref` whose target is `true` or `false`, which crashed the interpreter.
- A key constraint left un-narrowed once a run is out of intersections, which crashed the interpreter on the next read of it.
- `CanonicalSchema.covers()` answering `UNKNOWN` for a schema against itself, where that schema is a `$ref`.
- `CanonicalSchema.union()` keeping a `$ref` beside the schema it names, where the other three operations read through it.
- `CanonicalSchema.covers()` and `CanonicalSchema.subtract()` cancelling two nodes written the same way whose `#` names a different document.
- Two results accepting the same values comparing unequal over the part of their documents neither reads.
- `additionalProperties` reaching a key the pattern map matches when a finite key constraint closes the map, which dropped values both operands accept.
- A recursive definition stopping every other pointer in the document from being read through.
- One `$defs` entry read past a wider schema written out at every use, rather than kept as the pointer it was.
- Set operations rejecting one document canonicalized twice, and a pruned result rejected against the document it came from, where the maps resolve every shared reference the same way.
- Set operations comparing a `$ref` as a pointer instead of reading through it, so a schema written with a `$ref` did not cancel against the same schema written out.
- `CanonicalSchema.subtract()` asking for a complement where the difference is one of the operands or empty, declining on schemas it can subtract.
- Set operations keeping `$defs` entries the result no longer references, which then showed up in the emitted schema.
- `CanonicalSchema.union()` declining over an approximated intersection, where the union itself is exact.

## [0.49.9] - 2026-08-10

### Added

- Canonicalization of a `oneOf` whose branches name object targets a required constant tells apart, which degrades to a union.

### Changed

- `CanonicalSchema.to_json_schema` on a definition emits only the definitions that one names, not the whole document's.

### Fixed

- Canonicalization running without end on a conjunction over unions; past a ceiling on the meets it takes, the document stays unmodeled.

## [0.49.8] - 2026-08-08

### Performance

- Up to 380x faster canonicalization of a `oneOf` whose overlapping branches carry many properties, which no longer removes shared regions the exactly-one spelling discards.

### Fixed

- Draft detection treating the version-less `http://json-schema.org/schema` meta-schema URI as a custom dialect, where it names the current draft.
- A `patternProperties` entry matching every key leaving `additionalProperties: false` spelled as a key constraint, where it forbids nothing.

## [0.49.7] - 2026-08-07

### Added

- `retriever`, `registry`, and `base_uri` arguments to `canonicalize`.
- Canonicalization of a `oneOf` whose branches name disjoint targets, which degrades to a union.
- Canonicalization of a vacuous `patternProperties` entry beside schema-valued `additionalProperties`, where matching keys escape its value constraint.
- Canonicalization of a Draft 4 closed pattern map with a reference nested under a property.
- Canonicalization of Draft 4 closed pattern maps that meet through an applicator.
- The complement of a reference back to a target already being negated, which stays symbolic instead of declining.
- `CanonicalSchema.definition` resolving `#` to the document the schema was read against.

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

- `CanonicalSchema.definition` and `CanonicalSchema.definitions` handing out a target that names the document root without that document, where `#` points at the target instead.
- An `items` tail beyond an array's length ceiling surviving canonicalization, where it governs no element.
- `CanonicalSchema.to_json_schema` leaving the document root out of a node emitted below it, where `#` points at that node instead.

## [0.49.6] - 2026-08-06

### Added

- Canonicalization of a negated `uniqueItems`, where the complement demands a repeated element under the length floor two elements imply.
- Canonicalization of a negated array tuple, where each position's complement stands under the length that reaches it.
- Canonicalization of `contains` demands sharing no value, where their counts add up into a length floor.
- `CanonicalSchema.negate` through references, where the complement of the resolved target takes the reference's place.
- Canonicalization of negated `propertyNames` and `additionalProperties`, where the complement spells the violating-key demand instead of a `not` residual.
- Canonicalization of negated `additionalProperties` under Draft 4, where the violating-key demand spells the closed property map.
- Canonicalization of `not` a reference, where the complement of the resolved target takes the pointer's place.
- Canonicalization of a negated `oneOf`, where the complement spells the values no branch admits beside the values two branches share.
- Canonicalization of negated `items` under Draft 4, where the violating-element demand spells the barred element schema.

### Changed

- `ArrayView` reports distinctness in three states, so an array demanding a repeated element reads apart from one demanding distinct elements.

### Fixed

- `CanonicalSchema.negate` keeping a root self-reference in the complement, where it points at the complement instead of the source.
- An `additionalItems` that tails no tuple keeping the whole document unmodeled under Draft 2020-12.

## [0.49.5] - 2026-08-05

### Added

- Canonicalization of `not` an integer schema under Draft 4, which the number leaf carries as barred integers.
- Canonicalization of `not` a `multipleOf`, which numeric leaves carry as barred divisors.
- Canonicalization of `not` an integer schema, where a barred divisor of one spells the non-integer numbers.
- Canonicalization of `not` a `pattern`, which string leaves carry as barred patterns.
- Canonicalization of `not` a typed value set under Draft 4, such as `{"type": "integer", "enum": [1, 2]}`.
- `CanonicalSchema.is_subset_of`, whether the other schema admits every value this one admits.
- Canonicalization of a reference cycle carrying no assertion, which admits every value.

### Fixed

- `CanonicalSchema.is_subset_of` failing to prove a union of array branches a subset of itself.
- Two spellings of one number canonicalizing to different texts when the fraction exceeds the expansion cap.
- Numeric bounds and `multipleOf` comparing values through a lossy `f64` conversion, such as `1e-400` passing `{"maximum": 0}`.

## [0.49.4] - 2026-08-04

### Added

- Canonicalization of `not` a string format, which the string leaf carries as barred formats.
- Canonicalization of `not` an existential demand, which an array fails exactly when no element matches.
- Canonicalization of `not` a string value set, which the string leaf carries as excluded values.
- Canonicalization of `unevaluatedItems` beside `contains`, where the elements it matches are evaluated and the tail admits either.
- Canonicalization of `unevaluated*` beside `anyOf` or `oneOf`, where every branch evaluating the same keys or indexes pins what is left over.
- Canonicalization of `not` an array element schema, which an array fails exactly when one element violates it.
- `CanonicalSchema.intersect`, the values both schemas admit.
- `CanonicalSchema.negate`, the values a schema rejects.
- `CanonicalSchema.definition`, one reference target by URI.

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
- Draft 4 rejecting a size bound at or past `2^64`, such as `{"maxItems": 18446744073709551616}`.
- An integer past the `f64` range admitted by a fractional bound it exceeds, such as `1e400` under `{"exclusiveMaximum": 0.1}`.
- A `$ref` at the root of an `$id`-bearing subresource dropped as a self-reference when its pointer matched the one that reached that subresource.
- Canonicalization reusing one definition's body for a same-named definition in another resource, when the name spells a canonical URI.
- `unevaluatedItems` counting `prefixItems` as evaluating elements before Draft 2020-12, where it is not a keyword.

### Performance

- Up to 70% faster `evaluate`.

## [0.49.2] - 2026-07-28

### Fixed

- Canonical numeric bounds no `float` can hold are exposed as `decimal.Decimal` instead of a rounded, wider bound.

### Performance

- Faster serialization of canonicalized schemas.
- Up to 70x faster `canonicalize` for `multipleOf` beside numeric bounds far from zero.

## [0.49.1] - 2026-07-25

### Fixed

- `canonicalize` rejecting `pattern_options` (it should take the same regex configuration as validators).

## [0.49.0] - 2026-07-25

### Added

- Validation of recursive Python objects. [#945](https://github.com/Stranger6667/jsonschema/issues/945)
- **EXPERIMENTAL**: Schema canonicalization via `jsonschema::canonicalize`. It reduces a reasonable subset of JSON Schemas to their normal forms.

### Fixed

- `multipleOf` incorrectly accepted integers past `u64` that are not multiples of the divisor.
- `list` subclasses incorrectly rejected as unsupported types.
- Segmentation fault on enum members whose `value` resolves back to the member.

### Performance

- Up to 5x faster validation by working on Python objects directly instead of converting them to `serde_json`. [#239](https://github.com/Stranger6667/jsonschema/issues/239)
- Up to 2x faster `meta.is_valid` / `meta.validate` by working on Python objects directly instead of converting them to `serde_json`.

## [0.48.5] - 2026-07-22

### Performance

- Avoid map lookups in some `properties` validators.
- Faster validation of `{"type": "array", "items": {...}}` schemas.

## [0.48.2] - 2026-07-21

### Fixed

- `canonical.json.to_string` incorrectly keeping the input spelling of fractional `Decimal` values (e.g. `Decimal("1.50")` and `Decimal("1.5")` producing different strings).
- `canonical.json.to_string` incorrectly emitting exponent form for small floats (e.g. `1e-7` instead of `0.0000001`).

### Performance

- Faster validator compilation by pre-sizing internal caches.

## [0.48.1] - 2026-07-17

### Fixed

- Missing `required` errors in `evaluate()` output for schemas with `properties` and a two-entry `required` array. [#1220](https://github.com/Stranger6667/jsonschema/issues/1220)
- `contentEncoding` errors for invalid UTF-8 after decoding incorrectly had empty `instance_path` and `schema_path`.

## [0.48.0] - 2026-07-16

### Fixed

- `meta.is_valid` and `meta.validate` incorrectly accepted some Draft 2019-09 schemas that the meta-schema rejects.
- Integers just outside the `i64`/`u64` range incorrectly compared against numeric bounds through lossy `f64` rounding (e.g. `{"minimum": -9223372036854775808}` accepted `-9223372036854775809`).

### Performance

- Faster `multipleOf` validation for integer instances with integer divisors, via integer arithmetic instead of floating-point modulo.

## [0.47.0] - 2026-07-08

### Added

- Free-threaded wheels for Python 3.15 (`3.15t`).
- Optional `iter_errors(instance)` method on custom keyword validators for reporting multiple errors from a single keyword. [#1071](https://github.com/Stranger6667/jsonschema/discussions/1071)

### Changed

- Update `pyo3` to `0.29`.
- Clearer import error on free-threaded Python when older pip installs the abi3 wheel. [#1131](https://github.com/Stranger6667/jsonschema/issues/1131)

### Performance

- Faster validator construction, via compile-time meta-schema validators.

### Fixed

- `type` under `items` asserted with the Validation vocabulary disabled.
- Disabled vocabularies ignored for `$ref` targets without their own `$schema` (e.g. `$defs` entries).

### Removed

- Support for Python 3.13t following the `pyo3` update.

## [0.46.10] - 2026-07-05

### Fixed

- Stack overflow with a self-referential `$dynamicRef` combined with `unevaluatedProperties` or `unevaluatedItems`.
- Incorrect `unevaluatedProperties` and `unevaluatedItems` results when a meta-schema disables the Applicator vocabulary.

## [0.46.9] - 2026-07-02

### Fixed

- Stack overflow while preparing a registry containing deeply nested schema documents.

## [0.46.8] - 2026-07-01

### Fixed

- `idn-email` format rejected non-ASCII characters in quoted local parts (e.g. `"δοκιμή"@example.com`).

## [0.46.7] - 2026-06-30

### Fixed

- `idn-hostname` format accepted A-labels that decode to a disallowed code point (e.g. `xn--7a`).

## [0.46.6] - 2026-06-24

### Fixed

- `prefixItems` incorrectly recognised as a known keyword in Draft 2019-09 and earlier (it is 2020-12 only).
- `pattern` validation errors displayed the internally translated regex instead of the original schema pattern. [#1149](https://github.com/Stranger6667/jsonschema/issues/1149)
- Reuse registry retrievers when only `registry` is passed.
- Reference leak when serializing large integers on Python 3.12+.

## [0.46.5] - 2026-05-13

### Fixed

- Percent-encoded characters in `$ref` URI fragments (e.g. `#/$defs/Request%20class`) are now decoded when stored as `schema_path`.

## [0.46.4] - 2026-05-01

### Fixed

- Panic in the regex engine when matching against patterns with very large `{0,N}` quantifiers.

## [0.46.3] - 2026-04-28

### Fixed

- Memory not reclaimed when a validator for a schema with recursive `$ref` or `$dynamicRef` is dropped. [#1125](https://github.com/Stranger6667/jsonschema/issues/1125)

## [0.46.2] - 2026-04-20

### Fixed

- `required` not enforced when `additionalProperties` is a schema object and `required` lists exactly 2 keys.

## [0.46.1] - 2026-04-18

### Fixed

- `required` not enforced when `properties` has 15 or more entries and `required` lists exactly 2 keys.

## [0.46.0] - 2026-04-10

### Added

- Accept JSON strings in `validator_cls_for`.
- `Resolver` and `Resolved` types for programmatic schema resolution.
- `dereference` function to recursively inline `$ref` references. [#422](https://github.com/Stranger6667/jsonschema/issues/422)
- `ValidatorMap` for validating instances against subschemas identified by URI-fragment JSON pointer. [#1075](https://github.com/Stranger6667/jsonschema/pull/1075)

### Fixed

- Compilation error on `wasm32` targets. [#1093](https://github.com/Stranger6667/jsonschema/issues/1093)

### Performance

- Avoid registry clones and document clones during validator construction. This improves real-world schema compilation by roughly 10-20% in internal benchmarks.

## [0.45.1] - 2026-04-06

### Fixed

- Incorrect handling of `multipleOf` validation for negative numeric instances.
- Incorrect handling of `duration` format when hours and seconds appear without minutes, or years and days without months.

## [0.45.0] - 2026-03-08

### Added

- `bundle(schema, ...)`: produce a Compound Schema Document with all external `$ref` targets embedded in a draft-appropriate container (`definitions` for Draft 4/6/7, `$defs` for Draft 2019-09/2020-12; [Appendix B](https://json-schema.org/draft/2020-12/json-schema-core#appendix-B)). [#791](https://github.com/Stranger6667/jsonschema/issues/791).
- `ValidationError.absolute_keyword_location` to get the absolute keyword location URI of the schema node that produced the error.

## [0.44.1] - 2026-03-03

### Fixed

- `hostname` format now applies legacy RFC 1034 semantics in Draft 4/6 and keeps IDNA A-label validation in Draft 7+.

## [0.44.0] - 2026-03-02

### Added

- `canonical.json.to_string(object)` for canonical JSON serialization (stable key ordering and numeric normalization), useful for deduplicating equivalent JSON Schemas.

### Fixed

- Do not produce annotations for non-string instances from `contentMediaType`, `contentEncoding`, and `contentSchema` keywords.
- Crash when serializing strings with invalid UTF-8 (e.g., lone surrogates) during schema/instance conversion.
- Crash when serializing dicts keyed by `str` enums whose `value` lookup raises an exception.
- Crash when serializing enum instances whose `value` lookup raises an exception.
- Reference leak when serializing enum instances repeatedly.

## [0.43.0] - 2026-02-28

### Added

- `validator_cls_for(schema)` function to detect and return the appropriate validator class for a schema.

### Fixed

- `anyOf`, `format`, `unevaluatedProperties`, and `unevaluatedItems` now correctly collect annotations per spec.

### Performance

- Optimize `pattern` and `patternProperties` for `^(a|b|c)$` alternations via linear array scan.
- Optimize `^\S*$` patterns by replacing regex with a direct ECMA-262 whitespace check.

## [0.42.2] - 2026-02-26

### Fixed

- SWAR digit parser accepted bytes `:`–`?` (0x3A–0x3F) as valid digits during `date`, `time`, and `date-time` format validation, potentially allowing malformed values to pass.

### Changed

- Custom keyword validation exceptions are now chained to the resulting `ValidationError` via `__cause__`, preserving the original exception type and message.

### Performance

- Extend `pattern` prefix optimization to handle escaped slashes (`^\/`) and exact-match patterns (`^\$ref$`).
- Specialize `enum` for cases when all variants are strings.

## [0.42.1] - 2026-02-17

### Performance

- Reduce dynamic dispatch overhead for non-recursive `$ref` resolution.
- Cache ECMA regex transformations during `format: "regex"` validation.

### Packaging

- Exclude `rust-toolchain.toml` from wheels. [#1012](https://github.com/Stranger6667/jsonschema/issues/1012)

## [0.42.0] - 2026-02-14

### Fixed

- Panic when validating `$ref` targets that resolve to boolean schemas.

### Performance

- Use FFI `PyList_New` + `PyList_SetItem` for array conversion to avoid reallocations.
- Cache `ValidationError`, `ReferencingError`, and `decimal.Decimal` types to avoid repeated module imports.
- Cache formatted schema locations to avoid repeated formatting during `evaluate()`.
- Use `as_str` instead of `to_string` for type names in validation errors to avoid allocations.

## [0.41.0] - 2026-02-04

### Changed

- Update `pyo3` to `0.28`.
- Remove unused `pythonize` dependency.

### Performance

- Replace regex-based `uri-template` format validation with a hand-rolled RFC 6570 parser.
- Specialize `items` keyword for simple type schemas (`{"type": "string"}`, `{"type": "number"}`, etc.) to eliminate dynamic dispatch overhead.
- Precompute regex matches on known properties.
- Faster `unevaluatedProperties` validation via O(1) property lookup and short-circuit `oneOf` evaluation.
- Use HashMap for large set of properties.
- Lower HashMap threshold from 40 to 15 properties for faster property lookups.

## [0.40.4] - 2026-01-31

### Added

- Pre-built wheels for free-threaded Python (3.13t, 3.14t) on Linux, macOS, and Windows.

## [0.40.3] - 2026-01-31

### Added

- Pre-built wheels for `musllinux` (Alpine Linux) on `x86_64` and `aarch64`.

## [0.40.2] - 2026-01-30

### Changed

- Switch HTTP client TLS crypto backend from `aws-lc-rs` to `ring` to fix import errors when building from source on some Linux distributions. [#957](https://github.com/Stranger6667/jsonschema/issues/957)

### Fixed

- `Draft4Validator` now correctly validates large Python integers outside the i64/u64 range (e.g., `-9223372036854775809`, `18446744073709551616`) as valid for `type: integer`.

## [0.40.1] - 2026-01-30

### Added

- `ValidationErrorKind.name` property returning the keyword name (e.g., `"minimum"`, `"divisibleBy"`).
- `ValidationErrorKind.value` property returning the constraint value.
- `ValidationErrorKind.as_dict()` method returning error details as a dictionary.

### Performance

- Faster validation via cost-based keyword ordering.
- Faster `patternProperties` for simple prefix patterns (e.g., `^x-`).

## [0.40.0] - 2026-01-18

### Added

- Custom keyword validators via the `keywords` parameter for extending JSON Schema with domain-specific validation rules.
- `HttpOptions` for configuring HTTP client behavior (timeouts, TLS verification, custom CA certificates) when fetching external schemas.

## [0.39.0] - 2026-01-16

### Added

- `ValidationError.evaluation_path` attribute for the dynamic path including `$ref` traversals.

### Fixed

- `schemaLocation` in evaluation output now excludes `$ref`/`$dynamicRef`/`$recursiveRef` per JSON Schema spec.

### Performance

- `evaluate()`: 4.5-30x faster on complex schemas, 12-89% faster overall.
- Recursive schemas with `oneOf`/`anyOf`: ~4000x faster via memoization. [#930](https://github.com/Stranger6667/jsonschema/issues/930)

## [0.38.1] - 2025-12-25

### Fixed

- `multipleOf` validation for integer values between `2^53` and `i64::MAX`.

## [0.38.0] - 2025-12-24

### Added

- `EmailOptions` for configuring `email` format validation.

### Fixed

- `multipleOf` validation for large integers beyond `i64::MAX`.
- Incorrect `mask` parameter in `evaluate` docstring.

### Removed

- `with_meta_schemas` parameter from type stubs (was removed from the API long ago).

## [0.37.4] - 2025-11-30

### Fixed

- Stack overflow during validation of schemas with circular `$ref` chains (e.g., `a` -> `b` -> `a`).
- Local `$ref` resolution within fragment-extracted external resources. [#892](https://github.com/Stranger6667/jsonschema/issues/892)

## [0.37.3] - 2025-11-28

### Fixed

- External resources not discovered within subresources of local `$ref` targets. [#892](https://github.com/Stranger6667/jsonschema/issues/892)

## [0.37.2] - 2025-11-27

### Fixed

- External resources not discovered through chained local `$ref` references. [#892](https://github.com/Stranger6667/jsonschema/issues/892)

## [0.37.1] - 2025-11-19

### Fixed

- Stack overflow on empty `$ref` value. [#886](https://github.com/Stranger6667/jsonschema/issues/886)

## [0.37.0] - 2025-11-19

### Added

- Support for `decimal.Decimal` type in both schemas and instances. [#319](https://github.com/Stranger6667/jsonschema/issues/319)
- Support for additional `contentEncoding` values per RFC 4648: `base64url`, `base32`, `base32hex`, and `base16`. These encodings are now validated alongside the existing `base64` support in Draft 6 and 7. [#26](https://github.com/Stranger6667/jsonschema/issues/26)

### Performance

- `jsonschema_rs.validate()` and `Validator.validate()` run 5–10% faster in some workloads.
- `evaluate()`: Avoiding deep clones of unmatched keyword values (e.g., `title`, `description`, `examples`) on every schema node evaluation. Can be multiple times faster for schemas with large annotations. 

## [0.36.0] - 2025-11-18

### Added

- `jsonschema_rs.evaluate()`, `Validator.evaluate()`, and the `Evaluation` type for retrieving JSON Schema Output v1 (flag/list/hierarchical) formats along with annotations and errors.
- `Validator` type alias for union of all validator types (`Draft4Validator | Draft6Validator | Draft7Validator | Draft201909Validator | Draft202012Validator`).
- `__eq__` and `__hash__` methods to `ValidationError` and `ReferencingError`.
- `__repr__` method stubs to all validator classes, `Evaluation`, `Registry`, and regex options classes.
- Docstrings to functions in type stubs (`is_valid`, `validate`, `iter_errors`, `evaluate`, `validator_for`).

### Fixed

- Missing `verbose_message` attribute in `ValidationError` type stub.
- Missing `context` field in `ValidationErrorKind.OneOfMultipleValid` type stub.
- Incorrect type for `ValidationErrorKind.MultipleOf.multiple_of` - now correctly typed as `int | float | Decimal` to support arbitrary precision numbers.

## [0.35.0] - 2025-11-16

### Added

- Support for custom meta-schemas. Schemas with custom `$schema` URIs can now be used by registering their meta-schemas via the `registry` parameter in `validator_for()`. [#664](https://github.com/Stranger6667/jsonschema/issues/664)
- `registry` parameter to `meta.is_valid()` and `meta.validate()` for validating schemas against custom meta-schemas.
- Type stubs for the `meta` module.
- PyPy 3.11 support. [#309](https://github.com/Stranger6667/jsonschema/issues/309)
- Support for arbitrary-precision numbers, including large integers and high-precision decimals that exceed standard floating-point limits. [#103](https://github.com/Stranger6667/jsonschema/issues/103)
- Support for HTTPS `$schema` URIs for drafts 04, 06, and 07 (e.g., `https://json-schema.org/draft-07/schema`). [#802](https://github.com/Stranger6667/jsonschema/issues/802)

### Changed

- **BREAKING**: `meta.is_valid()` and `meta.validate()` now raise `ReferencingError` for unknown `$schema` values instead of defaulting to Draft 2020-12. Use the `registry` parameter to validate against custom meta-schemas.
- Migrated to abi3 so a single wheel per platform works on all supported 3.10+ interpreters.

### Removed

- Support for Python 3.8 & 3.9.

### Performance

- `required`: short-circuit when the instance object has fewer properties than required keys.
- Arbitrary precision support is always enabled. Performance impact is negligible for most schemas, with ~2x slowdown only for number-heavy instances (e.g., GeoJSON).

## [0.34.0] - 2025-11-14

### Added

- Python 3.14 support.

### Changed

- Update `pyo3` to `0.27`.

### Fixed

- Hostname and IDN hostname formats now decode `xn--` labels, reject leading combining marks/uppercase prefixes, and enforce the latest JSON Schema punycode context rules.

### Performance

- Recursive and regular `$ref` compilation deduplicates validator nodes, which decreases the memory usage and improves performance.
- Validator compilation restores the regex cache for faster builds on regex-heavy schemas and precomputes absolute schema locations, trading a bit of compile time for faster `apply` on location-heavy workloads.
- Large schema compilation is significantly faster. [#755](https://github.com/Stranger6667/jsonschema/issues/755)
- `unevaluatedProperties` validation is 25-35% faster through optimized property marking and early-exit paths.
- `unevaluatedProperties` memory usage drastically reduced by eliminating redundant registry clones during compilation.
- `unevaluatedItems` validation is ~10% faster through early-exit optimizations and eliminating redundant validations in combinators.

## [0.33.0] - 2025-08-24

### Fixed

- `instance_path` segments are now unescaped when iterating. [#788](https://github.com/Stranger6667/jsonschema/issues/788)

## [0.32.1] - 2025-08-03

### Changed

- Bump `fancy-regex` to `0.16`.

## [0.32.0] - 2025-07-29

### Added

- Added missing `context` field to `ValidationErrorKind.OneOfMultipleValid`.

### Changed

- Improved error message for `enum`.

## [0.31.0] - 2025-07-28

### Added

- Added support for old and new style string enums in object keys.
- Added `context` for `ValidationErrorKind.AnyOf` and `ValidationErrorKind.OneOfNotValid` which contains errors for all subschemas, each inside a separate list with an index matching subschema ID.

### Changed

- Update `pyo3` to `0.25`.

### Fixed

- Improve the precision of `multipleOf` for float values.

## [0.30.0] - 2025-04-16

### Added

- `base_uri` keyword argument that allows for specifying a base URI for all relative references in the schema.
- Configuration options for the underlying regex engine used by `pattern` and `patternProperties` keywords.

### Changed

- Better error messages for relative `$ref` without base URI.
- Update `pyo3` to `0.24`.

### Fixed

- Added Registry to type declarations.

### Removed

- Internal cache for regular expressions.

## [0.29.1] - 2025-02-08

### Packaging

- Fix missing source distribution.

## [0.29.0] - 2025-02-08

### Added

- Added `Registry` class for schema reuse and reference resolution.

### Performance

- Significantly improved validator compilation speed by using pointer-based references to schema fragments instead of cloning them during traversal.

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

- Meta-schema validation support. [#442](https://github.com/Stranger6667/jsonschema/issues/442)

## [0.27.1] - 2024-12-24

### Added

- Extend `ValidationErrorKind` with error-specific context data.
- Missing type annotations for `retriever` & `mask` arguments.

## [0.27.0] - 2024-12-23

### Added

- Custom retrievers for external references. [#372](https://github.com/Stranger6667/jsonschema/issues/372)
- Added the `mask` argument to validators for hiding sensitive data in error messages. [#434](https://github.com/Stranger6667/jsonschema/issues/434)
- Added `ValidationError.kind` and `ValidationError.instance` attributes. [#650](https://github.com/Stranger6667/jsonschema/issues/650)

### Changed

- Improved error message for unknown formats.
- Update `pyo3` to `0.23`.

## [0.26.1] - 2024-10-29

### Fixed

- Return "Unknown specification" error on `https`-prefixed `$schema` for Draft 4, 5, 6. [#629](https://github.com/Stranger6667/jsonschema/issues/629)

### Performance

- Speedup Python -> Rust data serialization.
- Speedup building error messages.

## [0.26.0] - 2024-10-26

### Performance

- Optimize error formatting in some cases.
- Speedup Python -> Rust data serialization.
- Significant improvement for the `validate` function.

## [0.25.1] - 2024-10-25

### Changed

- Schema representation inside `__repr__`.

### Fixed

- Panic on initializing a validator. [#618](https://github.com/Stranger6667/jsonschema/issues/618)

## [0.25.0] - 2024-10-24

**Important:** This release removes deprecated old APIs. See the [Migration Guide](MIGRATION.md) for details on transitioning to the new API.

### Changed

- **BREAKING**: Default to Draft 2020-12.

### Removed

- Deprecated `JSONSchema` class.
- Deprecated `with_meta_schemas` argument in multiple functions.

## [0.24.3] - 2024-10-24

### Fixed

- Infinite recursion when using mutually recursive `$ref` in `unevaluatedProperties`.

## [0.24.2] - 2024-10-24

### Fixed

- Infinite recursion in some cases. [#146](https://github.com/Stranger6667/jsonschema/issues/146)
- `$ref` interaction with `$recursiveAnchor` in Draft 2019-09.
- `unevaluatedProperties` with `$recursiveRef` & `$dynamicRef`.

## [0.24.1] - 2024-10-22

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

## [0.23.0] - 2024-10-12

### Added

- Partial support for `unevaluatedItems`, excluding references.
- `validate_formats` argument to all validator classes and validation functions. This allows overriding the draft-specific default behavior for format validation.
- `ignore_unknown_formats` argument to all validator classes and validation functions. When set to `False`, unrecognized formats will be reported as validation errors instead of being silently ignored.
- Python 3.13 support.

### Changed

- Improve error messages on URI resolving and parsing.

### Fixed

- Resolving file references on Windows. [#441](https://github.com/Stranger6667/jsonschema/issues/441)

### Performance

- Faster building of a validator.
- Speedup `hostname` & `idn-hostname` formats validation.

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

### Fixed

- `time` format validation (leap seconds and second fractions).
- `duration` format validation.
- Panic on root `$id` without base. [#547](https://github.com/Stranger6667/jsonschema/issues/547)
- `hostname` format validation (double dot).
- `idn-hostname` format validation. [#101](https://github.com/Stranger6667/jsonschema/issues/101)

### Performance

- Faster building of a validator.
- `hostname`, `date`, `time`, `date-time`, and `duration` formats validation.
- Cache regular expressions for `pattern`. [#417](https://github.com/Stranger6667/jsonschema/issues/417)

## [0.21.0] - 2024-09-30

### Added

- `$anchor` support.
- `$recursiveRef` & `$recursiveAnchor` support in Draft 2019-09.
- `$dynamicRef` & `$dynamicAnchor` support in Draft 2020-12.

### Changed

- **BREAKING**: Treat `$ref` as URI, not URL, and additionally normalize them. [#454](https://github.com/Stranger6667/jsonschema/issues/454)
- **BREAKING**: Resolve all non-recursive references eagerly.
- **BREAKING**: Disallow use of fragments in `$id`. [#264](https://github.com/Stranger6667/jsonschema/issues/264)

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

### Added

- New draft-specific validator classes: `Draft4Validator`, `Draft6Validator`, `Draft7Validator`, `Draft201909Validator`, and `Draft202012Validator`.
- `validator_for` function for automatic draft detection.

### Changed

- The `JSONSchema` class has been renamed to `Validator`. The old name is retained for backward compatibility but will be removed in a future release.

### Deprecated

- The `JSONSchema` class is deprecated. Use the `validator_for` function or draft-specific validators instead.
  You can use `validator_for` instead of `JSONSchema.from_str`.
- Constants `jsonschema_rs.DRAFT4`, `jsonschema_rs.DRAFT6`, `jsonschema_rs.DRAFT7`, `jsonschema_rs.DRAFT201909`, and `jsonschema_rs.DRAFT202012` are deprecated in favor of draft-specific validator classes.

### Fixed

- Location-independent references in remote schemas on drafts 4, 6, and 7.

## [0.19.1] - 2024-09-15

### Fixed

- `ipv4` format validation. [#512](https://github.com/Stranger6667/jsonschema/issues/512)

## [0.19.0] - 2024-09-14

### Fixed

- `uuid` format validation.
- Combination of `unevaluatedProperties` with `allOf` and `oneOf`. [#496](https://github.com/Stranger6667/jsonschema/issues/496)

### Performance

- `uuid` validation.

### Removed

- Support for Python 3.7.

## [0.18.3] - 2024-09-12

### Fixed

- Changing base URI when `$ref` is present in drafts 7 and earlier.

## [0.18.2] - 2024-09-11

### Fixed

- Ignoring ``$schema`` in resolved references.
- Support integer-valued numbers for `maxItems`, `maxLength`, `maxProperties`, `maxContains`, `minItems`, `minLength`, `minProperties`, `minContains`.

### Deprecated

- `with_meta_schemas` argument. Meta schemas are included by default.

## [0.18.1] - 2024-08-24

### Changed

- Update `pyo3` to `0.22`.

## [0.18.0] - 2024-05-07

### Added

- Defining custom format checkers. [#245](https://github.com/Stranger6667/jsonschema/issues/245)

### Changed

- Update `pyo3` to `0.21`.

### Fixed

- Incorrect `schema_path` when multiple errors coming from the `$ref` keyword [#426](https://github.com/Stranger6667/jsonschema/issues/426)

## [0.17.3] - 2024-03-22

### Added

- Support subclasses of Python `dict`s [#427](https://github.com/Stranger6667/jsonschema/issues/427)

## [0.17.2] - 2024-03-03

### Added

- Support for Python 3.12 [#439](https://github.com/Stranger6667/jsonschema/issues/439)

### Changed

- Expose drafts 2019-09 and 2020-12 to Python
- Update `pyo3` to `0.20`.

## [0.17.1] - 2023-07-05

### Changed

- Update `pyo3` to `0.19`.
- Improved error messages for `oneOf` / `anyOf` keywords. [#429](https://github.com/Stranger6667/jsonschema/issues/429)

## [0.16.3] - 2023-02-01

### Added

- Build wheels for Linux(glibc) x86_64/i686, Windows x64/x86, and macOS x86_64/aarch64.

### Changed

- Update `pyo3` to `0.18`.

## [0.16.2] - 2023-01-14

### Added

- Support for Python 3.11

## [0.16.1] - 2022-10-20

### Changed

- Raise `ValueError` on validating dicts with non-string keys. [#386](https://github.com/Stranger6667/jsonschema/issues/386)
- Update `pyo3` to `0.17`.

## [0.16.0] - 2022-05-12

### Added

- Python 3.10 support

### Fixed

- Installation error due to `pyo3-built` incompatibility
- Memory leak in `iter_errors`. [#325](https://github.com/Stranger6667/jsonschema/issues/325)

### Changed

- Update `pyo3` to `0.16`.

### Removed

- Support for Python 3.6

## [0.14.0] - 2022-01-31

### Added

- Support for resolving external schema files. [#76](https://github.com/Stranger6667/jsonschema/issues/76)

### Changed

- Update `pyo3` to `0.15`.

## [0.13.1] - 2021-11-10

### Added

- Convert `Enum` into raw values before validating.

## [0.13.0] - 2021-11-04

### Added

- `JSONSchema.from_str` method that accepts a string to construct a compiled schema.
  Useful if you have a schema as string, because you don't have to call `json.loads` on your side - parsing will happen on the Rust side.

### Fixed

- Set `jsonschema_rs.JSONSchema.__module__` to `jsonschema_rs`.
- Convert tuples into lists for validation to fix `ValueError: Unsupported type: 'tuple'`.

### Performance

- Minor performance improvements.

## [0.12.3] - 2021-10-22

### Added

- `iter_errors` to iterate all errors. [#236](https://github.com/Stranger6667/jsonschema/issues/236)

## [0.12.2] - 2021-10-21

### Fixed

- Display the original value in errors from `minimum`, `maximum`, `exclusiveMinimum`, `exclusiveMaximum`. [#215](https://github.com/Stranger6667/jsonschema/issues/215)
- Switch from `chrono` to `time==0.3.3` due to [RUSTSEC-2020-0159](https://rustsec.org/advisories/RUSTSEC-2020-0159.html) in older `time` versions that `chrono` depends on.

## [0.12.1] - 2021-07-29

### Fixed

- Allow using empty arrays or arrays with non-unique elements for the `enum` keyword in schemas. [#258](https://github.com/Stranger6667/jsonschema/issues/258)
- Inaccurate schema path in validation error messages. [#257](https://github.com/Stranger6667/jsonschema/issues/257)
- Panic on incomplete escape sequences in regex patterns. [#253](https://github.com/Stranger6667/jsonschema/issues/253)

## [0.12.0] - 2021-07-24

### Changed

- Pre-compute `JSONSchema` representation.

## [0.11.1] - 2021-07-06

### Added

- Additional attributes to `ValidationError`. They are `message`, `schema_path` and `instance_path`. [#197](https://github.com/Stranger6667/jsonschema/issues/197)

### Changed

- Update `pyo3` to `0.14.1`.

## [0.11.0] - 2021-06-19

### Added

- Report schema paths in validation errors. At the moment, it only displayed in the `ValidationError` message. [#199](https://github.com/Stranger6667/jsonschema/issues/199)

## [0.10.0] - 2021-06-17

### Added

- Meta-schema validation for input schemas. [#198](https://github.com/Stranger6667/jsonschema/issues/198)

## [0.9.1] - 2021-06-17

### Fixed

- The `format` validator incorrectly rejecting supported regex patterns. [#230](https://github.com/Stranger6667/jsonschema/issues/230)

## [0.9.0] - 2021-05-07

### Added

- Support for look-around patterns. [#183](https://github.com/Stranger6667/jsonschema/issues/183)

### Fixed

- Extend the `email` format validation. Relevant test case from the JSONSchema test suite - `email.json`.

## [0.8.0] - 2021-05-05

### Changed

- Error messages show paths to the erroneous part of the input instance. [#144](https://github.com/Stranger6667/jsonschema/issues/144)

### Fixed

- Skipped validation on an unsupported regular expression in `patternProperties`. [#213](https://github.com/Stranger6667/jsonschema/issues/213)
- Missing `array` type in error messages for `type` validators containing multiple values. [#216](https://github.com/Stranger6667/jsonschema/issues/216)

## [0.6.2] - 2021-05-03

## Changed

- Update `PyO3` to `0.13.x`.
- Improved error message for the `additionalProperties` validator. After - `Additional properties are not allowed ('faz' was unexpected)`, before - `False schema does not allow '"faz"'`.
- The `additionalProperties` validator emits a single error for all unexpected properties instead of separate errors for each unexpected property.

### Fixed

- Floating point overflow in the `multipleOf` validator. Relevant test case from the JSONSchema test suite - `float_overflow.json`

### Performance

- Various performance improvements from the underlying Rust crate.

## [0.6.1] - 2021-03-26

### Fixed

- Incorrect handling of `\w` and `\W` character groups in `pattern` keywords. [#180](https://github.com/Stranger6667/jsonschema/issues/180)
- Incorrect handling of strings that contain escaped character groups (like `\\w`) in `pattern` keywords.

## [0.6.0] - 2021-02-03

### Added

- `with_meta_schemas` argument for `is_valid` and update docstrings.
- `validate` function.

### Performance

- General performance improvements for subsets of `items` and `additionalProperties` validators.
- Defer schema & instance loading until they are used. It improves performance for cases when the user passes an nvalid draft version.

## [0.5.1] - 2021-01-29

### Changed

- Exclude unnecessary files from source code distribution.

## [0.5.0] - 2021-01-29

### Added

- Cache for documents loaded via the `$ref` keyword. [#75](https://github.com/Stranger6667/jsonschema/issues/75)
- Meta schemas for JSON Schema drafts 4, 6, and 7. [#28](https://github.com/Stranger6667/jsonschema/issues/28)

### Fixed

- Not necessary network requests for schemas with `$id` values with trailing `#` symbol. [#163](https://github.com/Stranger6667/jsonschema/issues/163)
- Source code distribution. It was missing the source code for the underlying Rust crate and were leading to
  a build error during `pip install jsonschema_rs` on platforms that we don't have wheels for.
  [#159](https://github.com/Stranger6667/jsonschema/issues/159)

### Performance

- Enum validation for input values that have a type that is not present among the enum variants. [#80](https://github.com/Stranger6667/jsonschema/issues/80)

## [0.4.3] - 2020-12-15

### Changed

- Exclude the `cli` dependency from the `jsonschema` crate & update dependencies in `Cargo.lock`.

## [0.4.2] - 2020-12-11

### Fixed

- Number comparison for `enum` and `const` keywords. [#149](https://github.com/Stranger6667/jsonschema/issues/149)
- Do not accept `date` strings with single-digit month and day values. [#151](https://github.com/Stranger6667/jsonschema/issues/151)

## [0.4.1] - 2020-12-09

### Fixed

- Integers not recognized as numbers when the `type` keyword is a list of multiple values. [#147](https://github.com/Stranger6667/jsonschema/issues/147)

## [0.4.0] - 2020-11-09

### Added

- Python 3.9 support.

### Changed

- Remove not needed `__init__.py` file. It improves performance for compiled schemas. [#121](https://github.com/Stranger6667/jsonschema/issues/121)
- Update `PyO3` to `0.12`. [#125](https://github.com/Stranger6667/jsonschema/issues/125)
- Use stable Rust.
- Set module documentation only once.

### Fixed

- ECMAScript regex support
- Formats should be associated to Draft versions (ie. `idn-hostname` is not defined on draft 4 and draft 6)
- Handle errors during conversion to `Value` instead of using `unwrap` in `JSONSchema::is_valid` and `JSONSchema::validate`. [#127](https://github.com/Stranger6667/jsonschema/issues/127)

### Removed

- Python 3.5 support.

## [0.3.3] - 2020-06-22

### Fixed

- `items` allows the presence of boolean schemas. [#115](https://github.com/Stranger6667/jsonschema/pull/115)

## [0.3.2] - 2020-06-13

### Fixed

- Packaging issue.

## [0.3.1] - 2020-06-12

### Added

- Added `jsonschema_rs.__build__` which contains useful build information. [#111](https://github.com/Stranger6667/jsonschema/pulls/111)
- Wheels for Mac OS and Windows. [#110](https://github.com/Stranger6667/jsonschema/issues/110)

### Changed

- Linux wheels are `manylinux2014` compatible. Previously they were `manylinux2010` compatible. [#111](https://github.com/Stranger6667/jsonschema/pulls/111)

## [0.3.0] - 2020-06-11

### Fixed

- Copying not needed compiled files to the wheel distribution files. [#109](https://github.com/Stranger6667/jsonschema/issues/109)

## [0.2.0] - 2020-06-11

### Added

- `JSONSchema.validate` method that raises `ValidationError` for invalid input. [#105](https://github.com/Stranger6667/jsonschema/issues/105)

### Changed

- Public functions docstrings to support PyCharm skeletons generation. Functions signatures now have proper signatures (but untyped) in PyCharm. [#107](https://github.com/Stranger6667/jsonschema/issues/107)
- Enable Link-Time Optimizations and set `codegen-units` to 1. [#104](https://github.com/Stranger6667/jsonschema/issues/104)

## 0.1.0 - 2020-06-09
- Initial public release

[Unreleased]: https://github.com/Stranger6667/jsonschema/compare/python-v0.68.0...HEAD
[0.68.0]: https://github.com/Stranger6667/jsonschema/compare/python-v0.67.0...python-v0.68.0
[0.67.0]: https://github.com/Stranger6667/jsonschema/compare/python-v0.66.1...python-v0.67.0
[0.66.1]: https://github.com/Stranger6667/jsonschema/compare/python-v0.66.0...python-v0.66.1
[0.66.0]: https://github.com/Stranger6667/jsonschema/compare/python-v0.65.0...python-v0.66.0
[0.65.0]: https://github.com/Stranger6667/jsonschema/compare/python-v0.64.1...python-v0.65.0
[0.64.1]: https://github.com/Stranger6667/jsonschema/compare/python-v0.64.0...python-v0.64.1
[0.64.0]: https://github.com/Stranger6667/jsonschema/compare/python-v0.63.2...python-v0.64.0
[0.63.2]: https://github.com/Stranger6667/jsonschema/compare/python-v0.63.1...python-v0.63.2
[0.63.1]: https://github.com/Stranger6667/jsonschema/compare/python-v0.63.0...python-v0.63.1
[0.63.0]: https://github.com/Stranger6667/jsonschema/compare/python-v0.62.0...python-v0.63.0
[0.62.0]: https://github.com/Stranger6667/jsonschema/compare/python-v0.61.2...python-v0.62.0
[0.61.2]: https://github.com/Stranger6667/jsonschema/compare/python-v0.61.1...python-v0.61.2
[0.61.1]: https://github.com/Stranger6667/jsonschema/compare/python-v0.61.0...python-v0.61.1
[0.61.0]: https://github.com/Stranger6667/jsonschema/compare/python-v0.60.3...python-v0.61.0
[0.60.3]: https://github.com/Stranger6667/jsonschema/compare/python-v0.60.2...python-v0.60.3
[0.60.2]: https://github.com/Stranger6667/jsonschema/compare/python-v0.60.1...python-v0.60.2
[0.60.1]: https://github.com/Stranger6667/jsonschema/compare/python-v0.60.0...python-v0.60.1
[0.60.0]: https://github.com/Stranger6667/jsonschema/compare/python-v0.59.0...python-v0.60.0
[0.59.0]: https://github.com/Stranger6667/jsonschema/compare/python-v0.58.6...python-v0.59.0
[0.58.6]: https://github.com/Stranger6667/jsonschema/compare/python-v0.58.5...python-v0.58.6
[0.58.5]: https://github.com/Stranger6667/jsonschema/compare/python-v0.58.4...python-v0.58.5
[0.58.4]: https://github.com/Stranger6667/jsonschema/compare/python-v0.58.3...python-v0.58.4
[0.58.3]: https://github.com/Stranger6667/jsonschema/compare/python-v0.58.2...python-v0.58.3
[0.58.2]: https://github.com/Stranger6667/jsonschema/compare/python-v0.58.1...python-v0.58.2
[0.58.1]: https://github.com/Stranger6667/jsonschema/compare/python-v0.58.0...python-v0.58.1
[0.58.0]: https://github.com/Stranger6667/jsonschema/compare/python-v0.57.1...python-v0.58.0
[0.57.1]: https://github.com/Stranger6667/jsonschema/compare/python-v0.57.0...python-v0.57.1
[0.57.0]: https://github.com/Stranger6667/jsonschema/compare/python-v0.56.0...python-v0.57.0
[0.56.0]: https://github.com/Stranger6667/jsonschema/compare/python-v0.55.1...python-v0.56.0
[0.55.1]: https://github.com/Stranger6667/jsonschema/compare/python-v0.55.0...python-v0.55.1
[0.55.0]: https://github.com/Stranger6667/jsonschema/compare/python-v0.54.0...python-v0.55.0
[0.54.0]: https://github.com/Stranger6667/jsonschema/compare/python-v0.53.0...python-v0.54.0
[0.53.0]: https://github.com/Stranger6667/jsonschema/compare/python-v0.52.1...python-v0.53.0
[0.52.1]: https://github.com/Stranger6667/jsonschema/compare/python-v0.52.0...python-v0.52.1
[0.52.0]: https://github.com/Stranger6667/jsonschema/compare/python-v0.51.0...python-v0.52.0
[0.51.0]: https://github.com/Stranger6667/jsonschema/compare/python-v0.50.1...python-v0.51.0
[0.50.1]: https://github.com/Stranger6667/jsonschema/compare/python-v0.50.0...python-v0.50.1
[0.50.0]: https://github.com/Stranger6667/jsonschema/compare/python-v0.49.9...python-v0.50.0
[0.49.9]: https://github.com/Stranger6667/jsonschema/compare/python-v0.49.8...python-v0.49.9
[0.49.8]: https://github.com/Stranger6667/jsonschema/compare/python-v0.49.7...python-v0.49.8
[0.49.7]: https://github.com/Stranger6667/jsonschema/compare/python-v0.49.6...python-v0.49.7
[0.49.6]: https://github.com/Stranger6667/jsonschema/compare/python-v0.49.5...python-v0.49.6
[0.49.5]: https://github.com/Stranger6667/jsonschema/compare/python-v0.49.4...python-v0.49.5
[0.49.4]: https://github.com/Stranger6667/jsonschema/compare/python-v0.49.3...python-v0.49.4
[0.49.3]: https://github.com/Stranger6667/jsonschema/compare/python-v0.49.2...python-v0.49.3
[0.49.2]: https://github.com/Stranger6667/jsonschema/compare/python-v0.49.1...python-v0.49.2
[0.49.1]: https://github.com/Stranger6667/jsonschema/compare/python-v0.49.0...python-v0.49.1
[0.49.0]: https://github.com/Stranger6667/jsonschema/compare/python-v0.48.5...python-v0.49.0
[0.48.5]: https://github.com/Stranger6667/jsonschema/compare/python-v0.48.2...python-v0.48.5
[0.48.2]: https://github.com/Stranger6667/jsonschema/compare/python-v0.48.1...python-v0.48.2
[0.48.1]: https://github.com/Stranger6667/jsonschema/compare/python-v0.48.0...python-v0.48.1
[0.48.0]: https://github.com/Stranger6667/jsonschema/compare/python-v0.47.0...python-v0.48.0
[0.47.0]: https://github.com/Stranger6667/jsonschema/compare/python-v0.46.10...python-v0.47.0
[0.46.10]: https://github.com/Stranger6667/jsonschema/compare/python-v0.46.9...python-v0.46.10
[0.46.9]: https://github.com/Stranger6667/jsonschema/compare/python-v0.46.8...python-v0.46.9
[0.46.8]: https://github.com/Stranger6667/jsonschema/compare/python-v0.46.7...python-v0.46.8
[0.46.7]: https://github.com/Stranger6667/jsonschema/compare/python-v0.46.6...python-v0.46.7
[0.46.6]: https://github.com/Stranger6667/jsonschema/compare/python-v0.46.5...python-v0.46.6
[0.46.5]: https://github.com/Stranger6667/jsonschema/compare/python-v0.46.4...python-v0.46.5
[0.46.4]: https://github.com/Stranger6667/jsonschema/compare/python-v0.46.3...python-v0.46.4
[0.46.3]: https://github.com/Stranger6667/jsonschema/compare/python-v0.46.2...python-v0.46.3
[0.46.2]: https://github.com/Stranger6667/jsonschema/compare/python-v0.46.1...python-v0.46.2
[0.46.1]: https://github.com/Stranger6667/jsonschema/compare/python-v0.46.0...python-v0.46.1
[0.46.0]: https://github.com/Stranger6667/jsonschema/compare/python-v0.45.1...python-v0.46.0
[0.45.1]: https://github.com/Stranger6667/jsonschema/compare/python-v0.45.0...python-v0.45.1
[0.45.0]: https://github.com/Stranger6667/jsonschema/compare/python-v0.44.1...python-v0.45.0
[0.44.1]: https://github.com/Stranger6667/jsonschema/compare/python-v0.44.0...python-v0.44.1
[0.44.0]: https://github.com/Stranger6667/jsonschema/compare/python-v0.43.0...python-v0.44.0
[0.43.0]: https://github.com/Stranger6667/jsonschema/compare/python-v0.42.2...python-v0.43.0
[0.42.2]: https://github.com/Stranger6667/jsonschema/compare/python-v0.42.1...python-v0.42.2
[0.42.1]: https://github.com/Stranger6667/jsonschema/compare/python-v0.42.0...python-v0.42.1
[0.42.0]: https://github.com/Stranger6667/jsonschema/compare/python-v0.41.0...python-v0.42.0
[0.41.0]: https://github.com/Stranger6667/jsonschema/compare/python-v0.40.4...python-v0.41.0
[0.40.4]: https://github.com/Stranger6667/jsonschema/compare/python-v0.40.3...python-v0.40.4
[0.40.3]: https://github.com/Stranger6667/jsonschema/compare/python-v0.40.2...python-v0.40.3
[0.40.2]: https://github.com/Stranger6667/jsonschema/compare/python-v0.40.1...python-v0.40.2
[0.40.1]: https://github.com/Stranger6667/jsonschema/compare/python-v0.40.0...python-v0.40.1
[0.40.0]: https://github.com/Stranger6667/jsonschema/compare/python-v0.39.0...python-v0.40.0
[0.39.0]: https://github.com/Stranger6667/jsonschema/compare/python-v0.38.1...python-v0.39.0
[0.38.1]: https://github.com/Stranger6667/jsonschema/compare/python-v0.38.0...python-v0.38.1
[0.38.0]: https://github.com/Stranger6667/jsonschema/compare/python-v0.37.4...python-v0.38.0
[0.37.4]: https://github.com/Stranger6667/jsonschema/compare/python-v0.37.3...python-v0.37.4
[0.37.3]: https://github.com/Stranger6667/jsonschema/compare/python-v0.37.2...python-v0.37.3
[0.37.2]: https://github.com/Stranger6667/jsonschema/compare/python-v0.37.1...python-v0.37.2
[0.37.1]: https://github.com/Stranger6667/jsonschema/compare/python-v0.37.0...python-v0.37.1
[0.37.0]: https://github.com/Stranger6667/jsonschema/compare/python-v0.36.0...python-v0.37.0
[0.36.0]: https://github.com/Stranger6667/jsonschema/compare/python-v0.35.0...python-v0.36.0
[0.35.0]: https://github.com/Stranger6667/jsonschema/compare/python-v0.34.0...python-v0.35.0
[0.34.0]: https://github.com/Stranger6667/jsonschema/compare/python-v0.33.0...python-v0.34.0
[0.33.0]: https://github.com/Stranger6667/jsonschema/compare/python-v0.32.1...python-v0.33.0
[0.32.1]: https://github.com/Stranger6667/jsonschema/compare/python-v0.32.0...python-v0.32.1
[0.32.0]: https://github.com/Stranger6667/jsonschema/compare/python-v0.31.0...python-v0.32.0
[0.31.0]: https://github.com/Stranger6667/jsonschema/compare/python-v0.30.0...python-v0.31.0
[0.30.0]: https://github.com/Stranger6667/jsonschema/compare/python-v0.29.1...python-v0.30.0
[0.29.1]: https://github.com/Stranger6667/jsonschema/compare/python-v0.29.0...python-v0.29.1
[0.29.0]: https://github.com/Stranger6667/jsonschema/compare/python-v0.28.3...python-v0.29.0
[0.28.3]: https://github.com/Stranger6667/jsonschema/compare/python-v0.28.2...python-v0.28.3
[0.28.2]: https://github.com/Stranger6667/jsonschema/compare/python-v0.28.1...python-v0.28.2
[0.28.1]: https://github.com/Stranger6667/jsonschema/compare/python-v0.28.0...python-v0.28.1
[0.28.0]: https://github.com/Stranger6667/jsonschema/compare/python-v0.27.1...python-v0.28.0
[0.27.1]: https://github.com/Stranger6667/jsonschema/compare/python-v0.27.0...python-v0.27.1
[0.27.0]: https://github.com/Stranger6667/jsonschema/compare/python-v0.26.1...python-v0.27.0
[0.26.1]: https://github.com/Stranger6667/jsonschema/compare/python-v0.26.0...python-v0.26.1
[0.26.0]: https://github.com/Stranger6667/jsonschema/compare/python-v0.25.1...python-v0.26.0
[0.25.1]: https://github.com/Stranger6667/jsonschema/compare/python-v0.25.0...python-v0.25.1
[0.25.0]: https://github.com/Stranger6667/jsonschema/compare/python-v0.24.3...python-v0.25.0
[0.24.3]: https://github.com/Stranger6667/jsonschema/compare/python-v0.24.2...python-v0.24.3
[0.24.2]: https://github.com/Stranger6667/jsonschema/compare/python-v0.24.1...python-v0.24.2
[0.24.1]: https://github.com/Stranger6667/jsonschema/compare/python-v0.24.0...python-v0.24.1
[0.24.0]: https://github.com/Stranger6667/jsonschema/compare/python-v0.23.0...python-v0.24.0
[0.23.0]: https://github.com/Stranger6667/jsonschema/compare/python-v0.22.3...python-v0.23.0
[0.22.3]: https://github.com/Stranger6667/jsonschema/compare/python-v0.22.2...python-v0.22.3
[0.22.2]: https://github.com/Stranger6667/jsonschema/compare/python-v0.22.1...python-v0.22.2
[0.22.1]: https://github.com/Stranger6667/jsonschema/compare/python-v0.22.0...python-v0.22.1
[0.22.0]: https://github.com/Stranger6667/jsonschema/compare/python-v0.21.0...python-v0.22.0
[0.21.0]: https://github.com/Stranger6667/jsonschema/compare/python-v0.20.0...python-v0.21.0
[0.20.0]: https://github.com/Stranger6667/jsonschema/compare/python-v0.19.1...python-v0.20.0
[0.19.1]: https://github.com/Stranger6667/jsonschema/compare/python-v0.19.0...python-v0.19.1
[0.19.0]: https://github.com/Stranger6667/jsonschema/compare/python-v0.18.3...python-v0.19.0
[0.18.3]: https://github.com/Stranger6667/jsonschema/compare/python-v0.18.2...python-v0.18.3
[0.18.2]: https://github.com/Stranger6667/jsonschema/compare/python-v0.18.1...python-v0.18.2
[0.18.1]: https://github.com/Stranger6667/jsonschema/compare/python-v0.18.0...python-v0.18.1
[0.18.0]: https://github.com/Stranger6667/jsonschema/compare/python-v0.17.3...python-v0.18.0
[0.17.3]: https://github.com/Stranger6667/jsonschema/compare/python-v0.17.2...python-v0.17.3
[0.17.2]: https://github.com/Stranger6667/jsonschema/compare/python-v0.17.1...python-v0.17.2
[0.17.1]: https://github.com/Stranger6667/jsonschema/compare/python-v0.16.3...python-v0.17.1
[0.16.3]: https://github.com/Stranger6667/jsonschema/compare/python-v0.16.2...python-v0.16.3
[0.16.2]: https://github.com/Stranger6667/jsonschema/compare/python-v0.16.1...python-v0.16.2
[0.16.1]: https://github.com/Stranger6667/jsonschema/compare/python-v0.16.0...python-v0.16.1
[0.16.0]: https://github.com/Stranger6667/jsonschema/compare/python-v0.14.0...python-v0.16.0
[0.14.0]: https://github.com/Stranger6667/jsonschema/compare/python-v0.13.1...python-v0.14.0
[0.13.1]: https://github.com/Stranger6667/jsonschema/compare/python-v0.13.0...python-v0.13.1
[0.13.0]: https://github.com/Stranger6667/jsonschema/compare/python-v0.12.1...python-v0.13.0
[0.12.1]: https://github.com/Stranger6667/jsonschema/compare/python-v0.12.0...python-v0.12.1
[0.12.0]: https://github.com/Stranger6667/jsonschema/compare/python-v0.11.1...python-v0.12.0
[0.11.1]: https://github.com/Stranger6667/jsonschema/compare/python-v0.11.0...python-v0.11.1
[0.11.0]: https://github.com/Stranger6667/jsonschema/compare/python-v0.10.0...python-v0.11.0
[0.10.0]: https://github.com/Stranger6667/jsonschema/compare/python-v0.9.1...python-v0.10.0
[0.9.1]: https://github.com/Stranger6667/jsonschema/compare/python-v0.9.0...python-v0.9.1
[0.9.0]: https://github.com/Stranger6667/jsonschema/compare/python-v0.8.0...python-v0.9.0
[0.8.0]: https://github.com/Stranger6667/jsonschema/compare/python-v0.6.2...python-v0.8.0
[0.6.2]: https://github.com/Stranger6667/jsonschema/compare/python-v0.6.1...python-v0.6.2
[0.6.1]: https://github.com/Stranger6667/jsonschema/compare/python-v0.6.0...python-v0.6.1
[0.6.0]: https://github.com/Stranger6667/jsonschema/compare/python-v0.5.1...python-v0.6.0
[0.5.1]: https://github.com/Stranger6667/jsonschema/compare/python-v0.5.0...python-v0.5.1
[0.5.0]: https://github.com/Stranger6667/jsonschema/compare/python-v0.4.3...python-v0.5.0
[0.4.3]: https://github.com/Stranger6667/jsonschema/compare/python-v0.4.2...python-v0.4.3
[0.4.2]: https://github.com/Stranger6667/jsonschema/compare/python-v0.4.1...python-v0.4.2
[0.4.1]: https://github.com/Stranger6667/jsonschema/compare/python-v0.4.0...python-v0.4.1
[0.4.0]: https://github.com/Stranger6667/jsonschema/compare/python-v0.3.3...python-v0.4.0
[0.3.3]: https://github.com/Stranger6667/jsonschema/compare/python-v0.3.2...python-v0.3.3
[0.3.2]: https://github.com/Stranger6667/jsonschema/compare/python-v0.3.1...python-v0.3.2
[0.3.1]: https://github.com/Stranger6667/jsonschema/compare/python-v0.3.0...python-v0.3.1
[0.3.0]: https://github.com/Stranger6667/jsonschema/compare/python-v0.2.0...python-v0.3.0
[0.2.0]: https://github.com/Stranger6667/jsonschema/compare/python-v0.1.0...python-v0.2.0
