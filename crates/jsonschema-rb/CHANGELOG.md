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
- `JsonTextValidator` up to 18x faster on objects checked against `required` with more than 16 names.
- `JsonTextValidator#each_error` in time proportional to the number of errors inside a large array or object instead of its square.

#### Canonicalization

- `JSONSchema.canonicalize` up to 8x faster for `anyOf` with many separate ranges of numbers, string lengths or array lengths.
- `CanonicalSchema#covers` up to 2x faster for strings with several `pattern`s in a `oneOf` of objects, such as password rules.
- `CanonicalSchema#intersect` and `CanonicalSchema#subtract` up to 800x faster for an object with many properties and a `not` over many required keys.
- `CanonicalSchema#union` up to 140x faster for an object with many properties and a `not` over many required keys.
- `JSONSchema.canonicalize` up to 5% faster for schemas with many recursive `$ref`s.
- `JSONSchema.canonicalize` with up to 3x lower peak memory use for schemas with thousands of nested or listed `allOf` branches.
- `JSONSchema.canonicalize` up to 9x faster for long chains of `$ref`s between schemas that each have `unevaluatedProperties` or `unevaluatedItems`.
- `JSONSchema.canonicalize` up to 14x faster for `anyOf` of objects that share many properties.
- `CanonicalSchema#subtract` up to 14% faster for schemas with recursive `$ref`s.

### Fixed

#### Keywords

- `validate!` naming only the first of several unexpected properties in the error for `additionalProperties: false`.
- Valid objects rejected when a `required` behind a `$ref` lists the same name twice.
- Process crash on Ruby 3.2 when a schema names an empty property, such as `""` in `dependencies` or `required`.
- `hostname` rejecting Punycode labels with an uppercase or mixed-case `xn--` prefix, such as `Xn--bcher-kva.example`, in Draft 7 and later.
- Schemas with a non-string in a `required` of two names behind a reference building without an error when `properties` is also present.
- Schemas with a non-schema `items`, an empty `allOf`, `anyOf`, `oneOf` or `type`, or a `multipleOf` of zero or less behind a reference building without an error.
- Built-in `properties` and `patternProperties` applied beside `additionalProperties` when a custom keyword replaces them.
- `hostname` accepting Punycode labels that decode to a label with `--` in the 3rd and 4th positions, such as `xn--aa---o47jg78q`, in Draft 7 and later.
- Valid `pattern` with a lookaround, an unescaped `]` and a control character escape, such as `(?=])\cA`, rejected as an invalid regular expression.

#### Numbers

- Size keywords such as `maxLength` failing to build for a value past the range of a double, such as `1e400`.

#### Recursive schemas and instances

- Panic during validation for schemas with `unevaluatedProperties` and recursive references under `patternProperties`.
- Wrong results and exponential validation time for recursive schemas on a `Hash` or `Array` that contains itself.
- Stack overflow during validation for schemas with `unevaluatedProperties` that refer back to themselves through `not` inside `if`.
- Stack overflow when building a validator for schemas with long chains of definitions under `unevaluatedProperties` or `unevaluatedItems`.

#### Exponential time and high memory use

- Exponential validation time for nested arrays that `unevaluatedItems` rejects when its subschema has `unevaluatedItems` too.
- Exponential time when building a validator for schemas with many `$id` documents that refer to each other.
- Exponential validation time and memory use for schemas with `unevaluatedProperties` where many `$ref`s lead to the same definition with `patternProperties`.
- Exponential time and memory use in canonicalization for some schemas where many `$ref`s lead to the same definition.
- Exponential time in `CanonicalSchema#satisfiability` and slow `JSONSchema.canonicalize` for schemas with many levels of definitions that combine `additionalProperties` and `not`.
- Memory use growing with the square of the depth when building a validator for nested `not`.
- Slow build and high memory use for schemas where many definitions with `unevaluatedProperties` or `unevaluatedItems` refer to each other.
- Memory use growing with the square of the number of `allOf`, `anyOf` or `oneOf` branches when building a validator for branches with the same `$ref`.
- Memory leak for some schemas with `$ref` cycles at the end of long chains of definitions under `unevaluatedProperties` or `unevaluatedItems`.
- Slow validation and high memory use for deeply nested schemas that each have `unevaluatedProperties` or `unevaluatedItems`.
- Exponential validation time for nested arrays and objects when the schema of each level has `unevaluatedProperties` or `unevaluatedItems`.
- Exponential validation time for nested schemas that each check the same value with `unevaluatedProperties` or `unevaluatedItems`.
- Exponential validation time for schemas where many `$ref`s lead to the same definition.

#### Ruby values

- Values of unsupported types and hash keys that are not strings or symbols ignored by `const`, `enum` and `uniqueItems`.
- Strings in other encodings than UTF-8 read as UTF-8.
- `ArgumentError` for arrays and hashes nested exactly to the depth limit.
- `JSONSchema.validator_cls_for` ignoring `$schema` given as a `Symbol`.

#### References

- `dereference` output failing to build when a keyword that a circular `$ref` overrides in Draft 4, 6 or 7 refers to a schema that is only in another such keyword.
- `$ref` failing to resolve when the base URI has a fragment.
- `$ref` failing to resolve a JSON Pointer whose leading `/` is percent-encoded as `%2F`.

#### Custom meta-schemas

- Custom meta-schema in `jsonSchemaDialect` of an Open API document having no effect.
- Schema Objects of an Open API document read as Draft 2020-12 when their custom `$schema` builds on another draft.
- Vocabularies of a custom `$schema` ignored for a `$ref` to a location below an unknown keyword.
- `Unknown vocabulary` error for Draft 4, 6 and 7 schemas when their custom meta-schema has a `$vocabulary`, which these drafts do not define.
- Schemas read as Draft 2020-12 when their custom meta-schema has no `$schema` and the registry gives it another draft.
- Retrieval of the meta-schema for `$schema` that names a known draft by another URI, such as `https://json-schema.org/draft-07/schema`.
- `JSONSchema::Meta.valid?` and `JSONSchema::Meta.validate!` failing or rejecting valid schemas when `$schema` names a meta-schema embedded in the checked schema.
- `JSONSchema::Meta.valid?` and `JSONSchema::Meta.validate!` rejecting valid subschemas whose custom meta-schema has to be retrieved, in a schema that has a custom meta-schema itself.
- `JSONSchema::Meta.valid?` and `JSONSchema::Meta.validate!` with a registry failing for `$schema` that names a part of a draft, such as `https://json-schema.org/draft/2020-12/meta/validation`.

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

- `CanonicalSchema#satisfiability` answering `:example_not_found` instead of `:no` for a `$ref` to a recursive definition beside a `type` that the definition does not accept.
- `CanonicalSchema#satisfiability` answering `:example_not_found` instead of `:yes` for some arrays with both `uniqueItems` and `contains`.
- Stack overflow in `CanonicalSchema#intersect`, `#union`, `#subtract` and `#negate` for some recursive schemas.
- Stack overflow in `JSONSchema.canonicalize` for `unevaluatedProperties` or `unevaluatedItems` beside a long chain of `$ref`s.
- `JSONSchema.canonicalize` keeping the keywords of a schema that accepts no value because its root and a definition require each other.
- `CanonicalSchema#satisfiability` answering `:example_not_found` and `CanonicalSchema#covers` answering `:unknown` for some schemas with `not`, including the difference of two recursive schemas.
- Two branches per property instead of one in `JSONSchema.canonicalize` output for a `not` over an object with 60 or more required `$ref` properties.
- `JSONSchema.canonicalize` writing out a `$ref` beside a `not` that excludes none of its values.
- Definite `CanonicalSchema#covers` and `subtract` results that depend on a `format` without a checker.
- `JSONSchema::Canonical.find_always_valid` listing `additionalItems` in Draft 2020-12, which ignores it.
- `JSONSchema.canonicalize` leaving a whole document unsimplified when merging a recursive definition takes it off its reference cycle.
- Wrong `CanonicalSchema#covers` and `JSONSchema.canonicalize` results for some `oneOf`s of overlapping objects and Draft 4 `integer`s.
- `JSONSchema.canonicalize` leaving a whole document unsimplified when a recursive definition accepts every value or none through a `$ref` beside it in `allOf`.
- `JSONSchema.canonicalize` and `CanonicalSchema#intersect` output changing when canonicalized again, for unions of objects whose properties are `$ref`s.
- Panic in `CanonicalSchema#covers` for some schemas with nested `not` and `$ref`s.

#### `JSONSchema.canonicalize` keeping a document `Raw`

- For `$recursiveRef`, `$recursiveAnchor`, `$dynamicRef` and `$dynamicAnchor` in drafts that ignore them.
- For a `$ref` and a `$dynamicRef` that name one `$dynamicAnchor` but lead to different schemas.
- For a `not`, `oneOf` or `if` that cannot be rewritten without it, such as `{"not": {"const": [1]}}`.
- For `unevaluatedProperties` and `unevaluatedItems` with a schema without keywords, such as `{}`, beside `dependencies`, `$dynamicRef` or `$recursiveRef`.
- For `unevaluatedProperties` and `unevaluatedItems` beside many `$ref`s that lead to the same definition.

#### `JSONSchema::Canonical.find_unsatisfiable`

- Leaving out subschemas that accept no value because a recursive definition requires itself.
- Leaving out subschemas that accept no value because a recursive definition requires itself through a `$ref` beside it in `allOf`.
- Leaving out a `$ref` beside a `$dynamicRef` or `$recursiveRef` when no value satisfies both.
- Leaving out a `not` directly under another `not`.
- Leaving out subschemas of a schema that has no canonical form and changes nothing where it is.
- Listing `contentSchema` beside a `$ref`, `unevaluatedProperties` or `unevaluatedItems`, and `additionalItems` there without an array in `items`.
- Naming keywords and subschemas in the reasons that accept every value, such as `uniqueItems: false`.
- Naming keywords in the reasons, and in those of `JSONSchema::Canonical.find_unsatisfiable_branches`, for a type that another keyword rules out, such as `maxItems` beside `type: object`.
- Naming keywords in the reasons because of an `unevaluatedProperties` or `unevaluatedItems` that the draft ignores.
- Leaving `type` out of the reasons for number keywords beside `type: integer`.

#### `CanonicalSchema#covers` answering `:unknown` instead of `:no`

- For a `not` over a `oneOf` of objects with several required keys.
- For a schema that refers to itself under many properties.
- For a `oneOf` of objects and strings with many `pattern`s.
- For `patternProperties` whose patterns match different keys.
- For a `$ref` combined with other keywords in a recursive schema.
- For a `oneOf` of objects that forbid some properties.

## [0.68.0] - 2026-12-27

### Added

- `JSONSchema::Canonical::StringView#encoded_contents` for the media types a string must have once decoded from its `contentEncoding`.
- `formats` argument in `JSONSchema.canonicalize`, `JSONSchema::Canonical.find_unsatisfiable` and other canonicalization functions, for the custom checks of a validator.
- `JSONSchema::Canonical.find_always_valid` for finding the subschemas and keywords of a document that accept every value.
- `JSONSchema::Canonical.find_unsatisfiable_branches` for why each branch of an `anyOf` or `oneOf` accepts no value.
- `registry` argument in `JSONSchema.validator_cls_for`.

### Changed

- The class that `JSONSchema.validator_cls_for` returns for a custom meta-schema to the class of the draft it builds on. Pass the meta-schema in `registry`; without it, the call raises `ReferencingError`.

### Fixed

- Missing `contains` annotation in Draft 2020-12 for valid arrays without a matching item.
- `JsonTextValidator` reserving up to 8 times as much memory as a large instance takes.
- Running out of memory on a `BigDecimal` with a huge exponent in an instance or a schema.

#### Keywords

- `anyOf` and `oneOf` giving wrong results when a branch has another `$schema` than the schema around it.
- `evaluate` leaving out `if` and the annotations of its subschema when the schema has neither `then` nor `else`.
- Schemas with an unresolvable `$ref` or an invalid `pattern` under `if` building without an error when they have neither `then` nor `else`.
- `contains` errors located at `maxContains` when no item of the array matches.
- `unevaluatedProperties` and `unevaluatedItems` treating members as evaluated by keywords that the draft of a subschema ignores, such as `properties` beside `$ref` in Draft 7.
- Custom keywords named `then`, `else`, `minContains`, `maxContains`, `contentMediaType`, `contentEncoding`, or Draft 4 `exclusiveMinimum` and `exclusiveMaximum`, not replacing the built-in ones.
- `pattern` and `patternProperties` treating non-ASCII letters as word characters at `\b` and `\B` with the `regex` engine.
- `patternProperties` annotation repeating a name that several patterns match.
- Values of unsupported Ruby types accepted by `minLength` and `maxLength`, and rejected as another type by `type: number`, instead of raising an error.
- Schemas with a value of the wrong type for `uniqueItems`, `propertyNames`, `contentMediaType`, `contentEncoding` or Draft 4 `exclusiveMinimum` and `exclusiveMaximum` building without an error when only a `$ref` reaches them.
- Missing expected type and wrong schema location in the error for `properties` that is not an object when `additionalProperties` is beside it and only a `$ref` reaches them.
- `propertyNames: false` reporting one `falseSchema` error for the whole object instead of a `propertyNames` error for each name.
- `evaluate` leaving out `additionalProperties`, `items`, `additionalItems` and `propertyNames` when their subschema is `true`.
- `evaluate` leaving out the annotations of `unevaluatedProperties` and `unevaluatedItems`, and both keywords when their subschema is `true`.

#### Recursive schemas and instances

- Validation hanging or running out of memory when an instance contains itself more than once.
- Stack overflow in the meta-schema check of a schema that contains itself.
- `valid?` accepting an instance that `validate!` rejects, and `validate!` and `each_error` reporting wrong errors, when schemas refer to each other on one instance, such as through `allOf` or `oneOf`.
- `valid?`, `validate!` and `each_error` taking exponential time on a valid instance when schemas refer to each other through `allOf`.
- `unevaluatedProperties` and `unevaluatedItems` rejecting a valid instance when two schemas refer to each other or an instance contains itself.
- `anyOf` and `oneOf` taking exponential time to build when schemas refer to each other through `allOf`.
- `each_error` and `evaluate` repeating the errors of a schema whose `$recursiveRef` leads to itself.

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
- `JSONSchema.validator_cls_for` ignoring a Symbol `:$schema` key.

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
- `Registry#resolver` failing to look up local references when its base URI ends with `#`.
- `JSONSchema.validator_at` and `JSONSchema::Meta` finding the wrong resource, or none, when given the URI of a resource with a relative `$id`.

#### `$ref` failing to build

- When its target references an external resource and is under a keyword that holds no subschemas, such as `components`, in an object with its own `$id`.
- When its target is under a keyword that holds no subschemas, and a reference inside the target or another `$ref` into the same document names an `$anchor` or `$id` in it.
- When it leads into a retrieved document whose `$id` differs from its URI, and the target references another external resource.
- In a Draft 4, 6 or 7 schema whose `id` or `$id` is a URI with a fragment.
- When its target is in `dependencies` in Draft 2020-12.

#### Retrieval

- `$ref` failing with `error sending request` when the server closes a connection kept from an earlier request.
- `timeout` in `JSONSchema::HttpOptions` restarting for the response body instead of covering the whole request.
- Other Ruby threads blocked while `JSONSchema::Meta.valid?` and `JSONSchema::Meta.validate!` fetch a custom meta-schema.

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

#### `JSONSchema.validator_map_for`

- Leaving out the root schema instead of failing when its `$ref` does not resolve.
- Naming the wrong draft in `inspect` of the validator for a subschema with its own `$schema`.

#### Errors

- Names rejected by `propertyNames` left unmasked in the messages of masked errors.
- Absolute keyword location and `evaluate` output of errors naming a place that does not exist when a long chain of `$ref` leads into a subschema with its own `$id`.
- Absolute keyword location and `evaluate` output of errors from a Draft 4 boolean `exclusiveMinimum` or `exclusiveMaximum` naming the limit beside it.
- Missing absolute keyword location and wrong instance path of the error for a regex match that reaches the backtrack limit.
- Absolute keyword location and `evaluate` output of `contentEncoding` errors naming `contentMediaType` in Draft 7 schemas with both.
- Empty property names dropped, and names such as `01` or `+1` listed as array indices, in `instance_path`, `schema_path` and `evaluation_path` of `JSONSchema::ValidationError` and in the schema path passed to custom keywords.
- Numeric property names listed as array indices in error paths and in the schema path passed to custom keywords.
- Wrong or missing `cause` on custom keyword errors that follow a failed `anyOf` or `oneOf`, or when several `each_error` enumerators are read alternately.
- Errors for values of an unsupported type missing, or raised by another call, when an `each_error` enumerator is left unfinished.
- Wrong `cause` on validation errors, or a crash, when garbage collection runs while custom keywords report several errors.
- Crash when garbage collection runs while reading the `kind` of a `type` error with several expected types.

#### Interrupted calls

- `throw`, `exit`, `Interrupt` and `Timeout.timeout` in a custom keyword becoming a validation failure, and a `throw` crashing a later call.
- `throw`, `exit`, `Interrupt` and `Timeout.timeout` in a retriever becoming a retrieval error, or being ignored while a `$schema` is retrieved.
- `Interrupt`, `Timeout.timeout`, `Thread#raise` and `Thread#kill` taking effect only after the server answers, and leaking memory, when no `retriever` is given.

#### Canonicalization

- `JSONSchema.canonicalize` returning a `string` schema instead of `false` when a `pattern` under `not` matches every string the `pattern` beside it matches.
- `JSONSchema.canonicalize` writing two definitions for a referenced schema that refers to itself with `#`.
- `JSONSchema.canonicalize` returning a schema that rejects valid values for `unevaluatedProperties` or `unevaluatedItems` beside an `if` with its own `if`, `anyOf`, `oneOf` or `dependentSchemas`.
- `JSONSchema.canonicalize` losing the draft of a schema embedded under `$defs` before Draft 2019-09.
- `JSONSchema.canonicalize` failing on an unknown `$schema` when a registry is given.
- `JSONSchema.canonicalize` and `JSONSchema::Canonical.find_unsatisfiable` resolving references against the wrong URI when a base URI is given and the root schema has an `$id`.
- `JSONSchema.canonicalize` returning a schema that rejects valid values for an `anyOf` of objects with a `format` it cannot check.
- `CanonicalSchema#negate` and `CanonicalSchema#subtract` returning a wrong schema for strings with a `format` that two drafts check differently, such as `hostname`.
- `CanonicalSchema#subtract` losing `contentEncoding` and `contentMediaType` between a Draft 7 schema and one of an earlier draft.
- Wrong output or an error from `JSONSchema::Canonical::JSON.to_string` when garbage collection runs during the call.

#### `JSONSchema.canonicalize` keeping a document `Raw`

- For Draft 7 `contentMediaType` beside `contentEncoding`.
- For Draft 7 `contentEncoding` or `contentMediaType` under another draft.
- For a custom meta-schema in the registry that keeps the vocabularies of its draft.
- For a Draft 2019-09 schema with an empty `$recursiveRef`.

#### `JSONSchema.canonicalize` keeping redundant keywords

- For a `contains` with `minContains` or `maxContains` that another `contains` of the same array implies.
- For a `pattern` that another `pattern` of the same schema implies.
- For an `anyOf` branch whose `pattern`, or `pattern` under `not`, accepts only strings another branch accepts.

#### `CanonicalSchema#covers` answering `:unknown` instead of `:no`

- For a `maxContains` whose `contains` is wider than in the schema passed to `covers`.
- For a `pattern` that misses a string the other schema's `pattern` matches.
- For a schema that refers to its own root with `"$ref": "#"` or a `$dynamicRef`, compared with one that does not.

#### `CanonicalSchema#covers` answering `:unknown` instead of `:yes`

- For a `maxContains` whose `contains` is narrower than in the schema passed to `covers`, or a `minContains` whose `contains` is wider.
- For a `pattern` that matches every string the other schema's `pattern` matches.

#### `JSONSchema::Canonical.find_unsatisfiable`

- Leaving out subschemas that accept no value in schemas with `unevaluatedProperties`, `unevaluatedItems`, several `if`/`then` branches on one property or keywords beside a `$ref`.
- Leaving out subschemas that accept no value because of what their `$ref` leads to, when the document has a recursive definition or accepts the same values with those subschemas removed.
- Listing subschemas that accept values, when a `$dynamicRef` or `$recursiveRef` leads to different schemas depending on the references followed to reach it.
- Naming wrong or too few keywords in the reasons for schemas with `unevaluatedProperties`, `unevaluatedItems` or several `if`/`then` branches on one property.
- Naming a reference that leads back to the same subschema in the reasons instead of the keywords that conflict.
- Naming keywords in the reasons that the draft ignores.

### Performance

- `JSONSchema.canonicalize` up to 30% faster for an `anyOf` of objects with thousands of `required` keys.
- `JSONSchema.canonicalize` up to 5x faster, with up to 6x lower peak memory, for an object schema beside `not` with a closed object of many properties.
- `CanonicalSchema#satisfiability` up to 50x faster, with up to 140x lower peak memory, for an object schema beside `not` with a closed object of many properties.
- `CanonicalSchema#covers` and `CanonicalSchema#subtract` up to 130x faster for string `enum`s with many values.
- `JSONSchema::Canonical.find_unsatisfiable` up to 100x faster for long chains of definitions that only reference the next one.
- `JSONSchema::Canonical.find_unsatisfiable` and `JSONSchema::Canonical.find_unsatisfiable_branches` up to 35% faster for a `oneOf` of object branches that overlap.
- `JSONSchema::Canonical.find_unsatisfiable` and `JSONSchema::Canonical.find_unsatisfiable_branches` up to 9% faster for a `oneOf` of wide object branches that overlap.

## [0.67.0] - 2026-12-20

### Added

- `JSONSchema.validator_at` for building a validator for the schema at a JSON Pointer of a resource, such as a Schema Object of an Open API document.
- `openapi:` argument of `Registry.new` for Open API documents, which resolves references to an `$id` or `$anchor` declared in their Schema Objects and to their `$self`.
- `ignore_unknown_formats:` argument of `JSONSchema.canonicalize` and `JSONSchema::Canonical.find_unsatisfiable` for reading a `format` without a built-in check as an annotation.

### Fixed

#### Keywords

- `anyOf` and `oneOf` skipping a branch whose custom `not` keyword accepts the value.
- `minimum`, `maximum`, `exclusiveMinimum` and `exclusiveMaximum` comparing through `f64` with `arbitrary-precision` for instances or limits written with a fraction or exponent.

#### `pattern` and `patternProperties`

- Failing to build on ECMA 262 empty classes (`[]`, `[^]`) and surrogate escapes, a pair (`\uD83D\uDE00`) or a lone one (`\uD800`), which no Rust string holds and so matches nothing.
- `validate_formats: false` builds of Draft 4, 6 and 7 schemas failing on a `pattern` that nothing applies.
- Failing to build on a quantified group that matches only the empty string, such as `(?:)?` or `(?:(?=a))*`.
- Failing to build or matching wrong characters when a class range ending in an escape such as `\x7A` is followed by a doubled hyphen (`[a-\x7A--a]`).
- Matching wrong characters or failing to build on a class where a removed surrogate escape is followed by `-` or `^` (`[\uD800^]`).

#### References

- `$ref` with a percent-encoded JSON Pointer, such as one through an Open API path with `{id}`, failing to build when its target references an external resource.
- `$ref` into a resource of a registry failing to build when its target is at a location no keyword leads to and references an external resource.
- Panic when building a validator for a schema with a `$ref` to an anchor of the registry resource it replaces.
- `Resolver#lookup_dynamic_ref` resolving references in its target against the URI a resource was added under instead of its `$id`.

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
- `JSONSchema.canonicalize` returning an `anyOf` instead of the `string` type for strings that exclude values with `not` beside an `enum` of those values.
- `CanonicalSchema#covers` returning `:no` for an array schema with `prefixItems` and `items` that accepts every value of the other schema.

#### `CanonicalSchema#covers` answering `:unknown` instead of `:no`

- For a few changes in a large schema.
- For an added `propertyNames` `pattern` or `format` that accepts plain lowercase names.
- For a `oneOf` branch that stops accepting a value another branch still accepts, or accepts once the keys it requires are added.
- For `maxContains` added or lowered, or `minContains` raised.
- For a narrowed `oneOf` branch that was equal to another branch.
- For a changed `prefixItems` entry beside `items`.

#### `CanonicalSchema#covers` answering `:unknown` instead of `:yes`

- For a change inside one branch of an `anyOf` or `oneOf` with several object branches.
- For `oneOf` branches added or removed that lie inside two branches both versions share.
- For a change in one branch of a large `anyOf` referenced from many places.

### Performance

- `JsonTextValidator` faster on instances with non-ASCII characters.
- `JSONSchema.canonicalize` up to 3x faster for unions of object branches, and 10-20% faster on the benchmarked API schemas.
- Lower peak memory in `JSONSchema.canonicalize` for unions of object branches.
- `JSONSchema.canonicalize` up to 2.5x faster for large documents with many definitions.
- `CanonicalSchema#covers` up to 60x faster for schemas with a `oneOf` of many overlapping object branches.
- `JSONSchema.validator_map_for` up to 300x faster for schemas with many `$ref`s between their subschemas.

## [0.66.1] - 2026-12-14

### Fixed

- `CanonicalSchema#satisfiability` returning `:unknown` for a `$ref` beside other `allOf` or `anyOf` branches.

### Performance

- `CanonicalSchema#satisfiability` up to 100x faster for schemas whose `$ref`s sit beside other `allOf` branches.

## [0.66.0] - 2026-12-12

### Added

- `CanonicalSchema#excludes_integer_valued_floats?` for whether `integer` rejects a whole number written with a fraction, like `1.0`.

### Changed

- Canonicalization of object schemas with many `if`/`then` branches on one property's `const`, which ran out of intersections and kept the document `Raw`.
- Canonicalization of schemas that reference or embed a resource written in another draft, which kept the document `Raw`.
- **BREAKING**: `CanonicalSchema#covers` to answer with the reason it could not decide, one of `Canonical::UnknownContainmentReason::ALL`, in place of `:unknown`.
- **BREAKING**: `CanonicalSchema#satisfiability` to answer with the reason it could not decide, one of `Canonical::UnknownSatisfiabilityReason::ALL`, in place of `:unknown`.

### Fixed

#### `CanonicalSchema#covers` answering `:unknown`

- For a `$ref` under `additionalProperties` or `patternProperties` compared with a copy of its target.
- For a `$ref` compared with a copy of its target where the target accepts every value or the copy merges with another `anyOf` branch.
- For a `uri` format compared with `uri-reference`, and an `iri` format compared with `iri-reference`.
- For objects nested more than five levels deep through required properties, also for `CanonicalSchema#satisfiability`.
- For equal schemas where one reaches a `$ref` target through a definition that is only a `$ref`.
- For `oneOf` schemas whose branches are `$ref`s.
- For a `$ref` under `propertyNames` compared with a copy of its target.
- For a narrowed recursive `anyOf` or `oneOf` whose branches are `$ref`s.
- For a narrowed recursive `oneOf` with inline branches.
- For a recursive `oneOf` with many branches.
- For schemas with a recursive `$ref`, also for `CanonicalSchema#satisfiability`.
- For `patternProperties` with a pattern that matches every key, such as `.*`, compared with `additionalProperties`.
- For a `oneOf` with more than 16 alternatives that do not set `type`.
- For `type` added to a `$ref` alternative of a `oneOf` whose alternatives do not set `type`.

#### `CanonicalSchema#covers` answering `:unknown` instead of `:no`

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

- `CanonicalSchema#covers` raising an error for two schemas that each use `$ref: "#"`.
- Stack overflow in `CanonicalSchema#covers` for recursive objects with many properties.
- `CanonicalSchema#subtract` keeping a difference `CanonicalSchema#satisfiability` cannot decide for a `$ref` under `additionalProperties` or `patternProperties` taken from a copy of its target.
- Stack overflow in `canonicalize` for long `$ref` chains.
- Stack overflow in `CanonicalSchema#to_json_schema` for deeply nested schemas.
- Canonicalization of objects with dozens of `if`/`then` on one property, which kept the document `Raw`.

### Performance

- `each_error` faster on valid objects of schemas with `required`.
- Validator construction faster for Draft 2019-09 and 2020-12 schemas.
- `CanonicalSchema#subtract` faster for objects whose properties are `$ref`s to many definitions.
- `CanonicalSchema#covers` up to 20x faster for a small change in a document with large unchanged definitions.

## [0.65.0] - 2026-12-07

### Fixed

- Memory leak with `$ref` cycles under `unevaluatedProperties` or `unevaluatedItems`.
- Gem installation failure with `serde_json` 1.0.155.
- Stack overflow when building a schema with a long `$ref` chain under `unevaluatedProperties` or `unevaluatedItems`.
- Schema path in the error for a regex match that cannot finish behind a `$ref` under `unevaluatedProperties`.
- Exponential time with shared `$ref` targets under `unevaluatedProperties`.
- Exponential time with shared `$ref` targets in `anyOf` under `unevaluatedProperties` or `unevaluatedItems`.
- Quadratic build time with `$ref`s reaching one schema through many resources with `$id`.
- `pattern` and `patternProperties` rejecting the ECMA 262 escapes `\0` and `[\b]` as invalid regular expressions.
- `CanonicalSchema#covers` returning `:unknown` for schemas that reach equal `$ref` targets under different names, such as one component under two base URIs.
- `CanonicalSchema#covers` returning `:unknown` instead of `:no` when one object restriction rules the coverage out next to a part it cannot decide.
- Exponential time with chains of `$ref` targets that each apply the next one twice to the same value, as through two `allOf` branches.

### Performance

- `minimum`, `maximum`, `exclusiveMinimum` and `exclusiveMaximum` up to 3x faster when an integer is compared with a fractional number.

## [0.64.1] - 2026-12-02

### Fixed

- `multipleOf` results for numbers past `f64` precision or far apart in magnitude.

## [0.64.0] - 2026-12-01

### Added

- `mask:` hiding instance values in `Evaluation` outputs, and on `JSONSchema.evaluate`.
- Canonicalization of a `pattern` that cannot fit `minLength` or `maxLength`, which reduces to `false`.

### Fixed

- External `$ref`s in `then` or `else` without `if` causing validator construction to fail. [#2056](https://github.com/Stranger6667/jsonschema/issues/2056)
- `contentEncoding: base16` accepting strings with characters whose uppercase form is a hex digit, such as U+FB00 (LATIN SMALL LIGATURE FF).
- `CanonicalSchema#satisfiability` answering `:unknown` for Draft 4 schemas that need an integer.

## [0.63.2] - 2026-11-26

### Fixed

- `additionalProperties: false` without `properties` or `patternProperties` reporting a false-schema error for one property instead of an `additionalProperties` error naming every unexpected property. [#2046](https://github.com/Stranger6667/jsonschema/issues/2046)

## [0.63.1] - 2026-11-23

### Added

- `JSONSchema.known_formats`, the names of the formats with a check under a draft, built in and registered.

## [0.63.0] - 2026-11-22

### Added

- `JsonTextValidator`, validating instances given as JSON text without building Ruby objects for them.
- `JSONSchema.number_format`, a custom `format` check that reads numbers.

### Fixed

- `$ref` to a bundled meta-schema of a draft other than the schema's own, such as `https://json-schema.org/draft/2020-12/schema` from a Draft 7 schema, failing to resolve.
- `$ref` to a `json-schema.org` URI with no bundled meta-schema, such as `http://json-schema.org/draft-03/schema#`, never retrieved.
- Error messages for an empty `enum` ending after "is not one of" instead of naming the empty `enum`.
- `HttpOptions.new(ca_cert: ...)` accepting a file without certificates.
- Draft 4 schemas with an empty `enum`, or one with equal members such as `[0, 0.0]`, passing the meta-schema check.
- `HttpOptions.new(ca_cert: ...)` reporting invalid PEM as an HTTP client build error instead of a certificate parse error that names the file.
- Custom keyword `iter_errors` returning a non-exception producing a message prefixed with `RuntimeError: ` and no `cause`.
- Named backreferences such as `(?<n>x)\k<n>` failing to build in `pattern`, `patternProperties` and `propertyNames`.
- Patterns with a backreference or lookaround matching `\d`, `\w`, `\s` and `.` beyond ECMA 262, and rejecting a backreference to a group that did not match.

## [0.62.0] - 2026-11-21

### Added

- `syntax: :engine` on `RegexOptions` and `FancyRegexOptions` to match `pattern` and `patternProperties` in the regex engine's own syntax, without the ECMA 262 translation. [#1895](https://github.com/Stranger6667/jsonschema/issues/1895)
- `Resolver#lookup_dynamic_ref` to resolve a `$dynamicRef` through the dynamic scope. [#1923](https://github.com/Stranger6667/jsonschema/issues/1923)
- `minContains` and `maxContains` error kinds.

### Changed

- Non-string keys of a root `Hash` raising only when validation reads them, like keys of nested ones, instead of on every call.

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
- `multipleOf` with an integer divisor above 2^53 accepting numbers too small for `Float`, such as `BigDecimal("1e-400")`.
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
- `Hash` instances with up to 16 members read without copying them into a Ruby array on the first walk, and the copy kept for repeated walks read and written in place.
- `Hash` member snapshots built in place and filled without a GC write barrier per member.
- `pattern` and `patternProperties` with alternations of anchored sequences, such as `^[1-5](?:[0-9]{2}|XX)$`, matched in one pass without a regex engine.
- `unevaluatedProperties` matching names against sequence-shaped `patternProperties`, such as `^[a-z0-9-]+$` or `^[1-5](?:[0-9]{2}|XX)$`, without a regex engine.
- `properties` and a sibling `unevaluatedProperties` checked in one pass over the object by `is_valid`.
- `pattern` and `patternProperties` with fixed-length optional groups, exactly repeated groups, a leading group of alternatives, or a run of varying length after fixed characters, such as `^[a-z][a-z0-9-_]{1,63}$`, matched without a regex engine.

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
- Integer `const` and `enum` values compared directly instead of through their decimal forms.
- `propertyNames` validating each `String` key itself instead of a new string built from its text.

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
- `validate!` raising `ValidationError` with an emptied `instance` for a value JSON cannot hold, where `each_error` and `evaluate` raise `EncodingError` or `TypeError`.

### Performance

- Gems built from source up to 12% faster, from compiling the extension with link-time optimization.
- Building validators up to 15% faster on schemas that repeat the same `$ref`, from resolving each reference once.
- `Evaluation#list` up to 1.8x and `Evaluation#hierarchical` up to 3x faster, from building output units directly as Ruby objects.
- Building registries up to 30% faster and validators up to 3% faster, from a cheaper walk over schema documents.
- Building validators up to 25% faster on schemas that declare a base URI, from building absolute keyword locations on first use.
- Building validators up to 3% faster, from cheaper compilation cache keys.
- Validation errors on large values up to 40% faster, from returning the validated object as `ValidationError#instance` instead of a copy.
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

## [0.60.2] - 2026-10-27

### Fixed

- Stack overflow when building validators for `unevaluated*` schemas with `$ref` cycles across `$id` resources.

## [0.60.1] - 2026-10-24

### Fixed

- Wrong results in `type: integer`, `const`, `enum`, `uniqueItems`, `multipleOf`, `minimum`, `maximum`, `exclusiveMinimum` and `exclusiveMaximum` for numbers with exponents past one million, such as `1e-2000000`.

### Performance

- Validation of numbers with many digits or large exponents in `const`, `enum`, `uniqueItems`, `type: integer`, `multipleOf`, `minimum`, `maximum`, `exclusiveMinimum` and `exclusiveMaximum` taking time growing faster than the square of the digit count, instead of at most the square.
- Validation of numbers with more than ten thousand digits, written or implied by their exponent, taking time linear in their written length instead of quadratic in their digit count.

## [0.60.0] - 2026-10-22

### Performance

- Validation with unfinished regex matches running each such match once instead of once per run, and comparing errors across runs in linear time instead of quadratic. [#1784](https://github.com/Stranger6667/jsonschema/issues/1784)
- `items` and `additionalProperties` looking up a single-keyword subschema once per array or object instead of once per value.
- `is_valid` and `validate` reading fewer cache lines per subschema, by keeping error locations apart from validators.
- `is_valid` on recursive schemas caching only `$ref` results that took many steps to compute, instead of every one.
- Error evaluation paths taking memory linear in the `$ref` nesting depth, not quadratic. [#1778](https://github.com/Stranger6667/jsonschema/issues/1778)

## [0.59.0] - 2026-10-16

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

- ECMA regex character class literals being interpreted as Rust set operators.
- Installing the source gem.
- `\s` in `pattern` missing most Unicode space separators and U+2028.

## [0.58.5] - 2026-10-02

### Fixed

- `canonicalize` keeping a reference to a cycle of bare references under `not` or `oneOf` instead of treating it as accepting every value.
- Validator construction holding the GVL while it retrieves external resources over HTTP or from files.

## [0.58.4] - 2026-10-01

### Fixed

- `inspect` of a `validator_for` validator naming the default draft instead of the one `$schema` declares.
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

### Performance

- `uri` and `uri-reference` formats check the syntax directly instead of parsing each value into a URI.

## [0.58.0] - 2026-09-25

### Performance

- `oneOf` and `anyOf` whose branches each require a property fixed to a distinct string validate only the branch matching the instance's value.
- `Meta.valid?` and `Meta.validate!` check a schema against the bundled drafts without converting it first, 2 to 5x faster on the benchmarked schemas.

### Fixed

- `Canonical.find_unsatisfiable` missing a `oneOf` over `$ref` branches beside a sibling none of them admits.
- A value with no JSON form nested under `type: null` failing validation silently (it should raise `TypeError`).

## [0.57.0] - 2026-09-22

### Added

- `Canonical.find_unsatisfiable`, naming every subschema of a document that admits no value, and the keywords that leave it empty.

### Fixed

- The instance path of a schema build error, which was empty instead of naming the keyword location that failed to compile.

## [0.56.0] - 2026-09-10

### Added

- `JSONSchema::Canonical::RawReason`, what stopped a run from modeling a document, and `RawView#reason` and `RawView#pointer`, carrying it beside the subschema the run stopped on.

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

- `JSONSchema::Canonical::PatternValueFailsView`, which `ObjectView#violations` records for a `patternProperties` entry.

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
- Canonicalization cloning leaves per intersection and the definition map per settled target.

### Changed

- Canonicalization of `unevaluated*` beside `dependentSchemas` or `if`/`then`/`else`, which kept the document `Raw`.
- Canonicalization of `not` over `patternProperties`, which kept the document `Raw`.

### Fixed

- Canonicalization of `not` over an object with `properties`, `patternProperties` and `additionalProperties`, which applied `additionalProperties` to the keys listed in `properties`.

## [0.53.0] - 2026-09-02

### Fixed

- Draft 4 `type: integer` matching a `Float` or not depending on its formatting; a `Float` is never a draft 4 integer.
- `uniqueItems` accepting `0` alongside `-0.0` in arrays of more than 15 items.

### Performance

- Canonicalizing an `allOf` of object schemas walks their property maps once instead of looking every key up.
- `properties` and `required` compare short names without `memcmp`.
- Draft 4 `type: integer` is up to 6x faster on float-heavy instances.
- `evaluate` renders each node's locations once instead of rebuilding them.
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

- The `offline:` keyword argument, refusing to fetch references outside `registry:`.

### Fixed

- Canonicalization not idempotent where a `patternProperties` `$ref` matches a key `properties` names.
- The `draft:` keyword argument and the `Draft201909Validator` / `Draft202012Validator` classes gating keywords on the vocabularies of the `$schema` they override, so the validator accepted every instance.
- `valid?` disagreeing with `validate!`, `each_error`, and `evaluate` on a schema that reaches its own `$ref` twice, one of them under `not`.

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

### Changed

- `CanonicalSchema#satisfiability` answers `:yes` for a string whose `pattern` or `format` a matching value can be built from.
- `CanonicalSchema#satisfiability` answers `:no` where a `format` takes no string of the length the schema asks for.

### Fixed

- `CanonicalSchema#negate` taking apart a union that reads a definition through its own `if`, so a schema and its negation shared a value.
- `CanonicalSchema#subtract` dropping a Draft 4 array member an element demand partly takes.
- `CanonicalSchema#covers` answering `Yes` where a Draft 4 element demand refuses a member.
- A string schema whose `maxLength` is `0` keeping a `pattern`, `format`, or content facet unread, so the same constraints written in one object and written as an `allOf` reached different canonical forms.

### Performance

- `not` over a wide object schema costs its branch count instead of its square.
- `not` over an object schema is linear in its property count, not quadratic.
- `not` over an object schema with `additionalProperties: false` no longer costs cubic time in its property count.

## [0.50.0] - 2026-08-20

### Added

- `CanonicalSchema#union` and `CanonicalSchema#subtract`.
- `JSONSchema::Canonical::UnsupportedResult`, raised where the canonical form does not support a set operation's result.
- `JSONSchema::Canonical::IncompatibleOperands` where both operands read `#` and it names a different document on each side.
- `JSONSchema::Canonical::Containment`, `Satisfiability`, `Distinctness` and `Kind`: named constants for the symbols `covers`, `satisfiability`, `kind` and `ArrayView#distinctness` return, each with an `ALL` list.

### Changed

- `CanonicalSchema#satisfiable?` is now `CanonicalSchema#satisfiability`, answering `:yes`, `:no`, or `:unknown` - `:yes` wherever a value can be exhibited, not only for the forms listing their members.
- `CanonicalSchema#covers` decides through the difference as well: `:no` where the argument keeps values the receiver rejects, `:yes` where nothing is left over.
- `CanonicalSchema#is_subset_of` is now `CanonicalSchema#covers`, answering `:yes`, `:no`, or `:unknown` for whether the receiver admits every value the argument admits.
- `CanonicalSchema#negate` raises where it used to return `nil`.
- `JSONSchema::Canonical::UnmodeledOperand` is now `JSONSchema::Canonical::UnsupportedOperand`, and means only that an operand is a `Raw` pass-through.

### Fixed

- Combining nodes of two different documents repointing a `$ref` to `#` at the combined result instead of the document it was written in, including one named by a definition the result keeps.
- Intersecting a `$ref` whose target is `true` or `false`, which crashed the interpreter.
- A key constraint left un-narrowed once a run is out of intersections, which crashed the interpreter on the next read of it.
- `CanonicalSchema#covers` answering `:unknown` for a schema against itself, where that schema is a `$ref`.
- `CanonicalSchema#union` keeping a `$ref` beside the schema it names, where the other three operations read through it.
- `CanonicalSchema#covers` and `CanonicalSchema#subtract` cancelling two nodes written the same way whose `#` names a different document.
- Two results accepting the same values comparing unequal over the part of their documents neither reads.
- `additionalProperties` reaching a key the pattern map matches when a finite key constraint closes the map, which dropped values both operands accept.
- A recursive definition stopping every other pointer in the document from being read through.
- One `$defs` entry read past a wider schema written out at every use, rather than kept as the pointer it was.
- Set operations rejecting one document canonicalized twice, and a pruned result rejected against the document it came from, where the maps resolve every shared reference the same way.
- Set operations comparing a `$ref` as a pointer instead of reading through it, so a schema written with a `$ref` did not cancel against the same schema written out.
- `CanonicalSchema#subtract` asking for a complement where the difference is one of the operands or empty, declining on schemas it can subtract.
- Set operations keeping `$defs` entries the result no longer references, which then showed up in the emitted schema.
- `CanonicalSchema#union` declining over an approximated intersection, where the union itself is exact.

## [0.49.9] - 2026-08-10

### Added

- Canonicalization of a `oneOf` whose branches name object targets a required constant tells apart, which degrades to a union.

### Changed

- `CanonicalSchema#to_json_schema` on a definition emits only the definitions that one names, not the whole document's.

### Fixed

- Canonicalization running without end on a conjunction over unions; past a ceiling on the meets it takes, the document stays unmodeled.

## [0.49.8] - 2026-08-08

### Performance

- Up to 380x faster canonicalization of a `oneOf` whose overlapping branches carry many properties, which no longer removes shared regions the exactly-one spelling discards.

### Fixed

- Draft detection treating the version-less `http://json-schema.org/schema` meta-schema URI as a custom dialect, where it names the current draft.
- A `patternProperties` entry matching every key leaving `additionalProperties: false` spelled as a key constraint, where it forbids nothing.

## [0.49.7] - 2026-08-08

### Added

- `retriever`, `registry`, and `base_uri` keyword arguments to `JSONSchema.canonicalize`.
- Canonicalization of a `oneOf` whose branches name disjoint targets, which degrades to a union.
- Canonicalization of a vacuous `patternProperties` entry beside schema-valued `additionalProperties`, where matching keys escape its value constraint.
- Canonicalization of a Draft 4 closed pattern map with a reference nested under a property.
- Canonicalization of Draft 4 closed pattern maps that meet through an applicator.
- The complement of a reference back to a target already being negated, which stays symbolic instead of declining.
- `CanonicalSchema#definition` resolving `#` to the document the schema was read against.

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

- `CanonicalSchema#definition` and `CanonicalSchema#definitions` handing out a target that names the document root without that document, where `#` points at the target instead.
- An `items` tail beyond an array's length ceiling surviving canonicalization, where it governs no element.
- `CanonicalSchema#to_json_schema` leaving the document root out of a node emitted below it, where `#` points at that node instead.

## [0.49.6] - 2026-08-06

### Added

- Canonicalization of a negated `uniqueItems`, where the complement demands a repeated element under the length floor two elements imply.
- Canonicalization of a negated array tuple, where each position's complement stands under the length that reaches it.
- Canonicalization of `contains` demands sharing no value, where their counts add up into a length floor.
- `CanonicalSchema#negate` through references, where the complement of the resolved target takes the reference's place.
- Canonicalization of negated `propertyNames` and `additionalProperties`, where the complement spells the violating-key demand instead of a `not` residual.
- Canonicalization of negated `additionalProperties` under Draft 4, where the violating-key demand spells the closed property map.
- Canonicalization of `not` a reference, where the complement of the resolved target takes the pointer's place.
- Canonicalization of a negated `oneOf`, where the complement spells the values no branch admits beside the values two branches share.
- Canonicalization of negated `items` under Draft 4, where the violating-element demand spells the barred element schema.

### Changed

- `ArrayView` reports distinctness in three states, so an array demanding a repeated element reads apart from one demanding distinct elements.

### Fixed

- `CanonicalSchema#negate` keeping a root self-reference in the complement, where it points at the complement instead of the source.
- An `additionalItems` that tails no tuple keeping the whole document unmodeled under Draft 2020-12.

## [0.49.5] - 2026-08-05

### Added

- Canonicalization of `not` an integer schema under Draft 4, which the number leaf carries as barred integers.
- Canonicalization of `not` a `multipleOf`, which numeric leaves carry as barred divisors.
- Canonicalization of `not` an integer schema, where a barred divisor of one spells the non-integer numbers.
- Canonicalization of `not` a `pattern`, which string leaves carry as barred patterns.
- Canonicalization of `not` a typed value set under Draft 4, such as `{"type": "integer", "enum": [1, 2]}`.
- `CanonicalSchema#is_subset_of`, whether the other schema admits every value this one admits.
- Canonicalization of a reference cycle carrying no assertion, which admits every value.

### Fixed

- `CanonicalSchema#is_subset_of` failing to prove a union of array branches a subset of itself.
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
- `CanonicalSchema#intersect`, the values both schemas admit.
- `CanonicalSchema#negate`, the values a schema rejects.
- `CanonicalSchema#definition`, one reference target by URI.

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

### Performance

- Faster serialization of canonicalized schemas.

## [0.49.1] - 2026-07-25

### Fixed

- `JSONSchema.canonicalize` rejecting `pattern_options` (it should take the same regex configuration as validators).
- `InvalidPattern` failures raising the base `CanonicalizationError` (they should raise `JSONSchema::Canonical::InvalidPattern`).

## [0.49.0] - 2026-07-25

### Added

- **EXPERIMENTAL**: Schema canonicalization via `jsonschema::canonicalize`. It reduces a reasonable subset of JSON Schemas to their normal forms.
- Validation of recursive Ruby objects.

### Changed

- Invalid UTF-8, unsupported types, and nesting past the depth limit are reported only where a keyword reads the value.
- A hash keyed by both `:name` and `"name"` counts two properties (it previously collapsed them into one).

### Fixed

- `multipleOf` incorrectly accepted integers past `u64` that are not multiples of the divisor.

### Performance

- Up to 3x faster validation by working on Ruby objects directly instead of converting them to `serde_json`. [#239](https://github.com/Stranger6667/jsonschema/issues/239)

## [0.48.5] - 2026-07-22

### Performance

- Avoid map lookups in some `properties` validators.
- Faster validation of `{"type": "array", "items": {...}}` schemas.

## [0.48.2] - 2026-07-21

### Fixed

- `Canonical::JSON.to_string` incorrectly emitting exponent form for small `Float` values (e.g. `1e-7` instead of `0.0000001`).

### Performance

- Faster validator compilation by pre-sizing internal caches.

## [0.48.1] - 2026-07-17

### Fixed

- Missing `required` errors in `evaluate` output for schemas with `properties` and a two-entry `required` array. [#1220](https://github.com/Stranger6667/jsonschema/issues/1220)
- `contentEncoding` errors for invalid UTF-8 after decoding incorrectly had empty `instance_path` and `schema_path`.

## [0.48.0] - 2026-07-16

### Fixed

- `JSONSchema::Meta.valid?` and `JSONSchema::Meta.validate!` incorrectly accepted some Draft 2019-09 schemas that the meta-schema rejects.
- Integers just outside the `i64`/`u64` range incorrectly compared against numeric bounds through lossy `f64` rounding (e.g. `{"minimum" => -9223372036854775808}` accepted `-9223372036854775809`).

### Performance

- Faster `multipleOf` validation for integer instances with integer divisors, via integer arithmetic instead of floating-point modulo.

## [0.47.0] - 2026-07-08

### Added

- Optional `iter_errors(instance)` method on custom keyword validators for reporting multiple errors from a single keyword. [#1071](https://github.com/Stranger6667/jsonschema/discussions/1071)

### Performance

- Faster validator construction, via compile-time meta-schema validators.

### Fixed

- `type` under `items` asserted with the Validation vocabulary disabled.
- Disabled vocabularies ignored for `$ref` targets without their own `$schema` (e.g. `$defs` entries).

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

## [0.46.5] - 2026-05-13

### Fixed

- Percent-encoded characters in `$ref` URI fragments (e.g. `#/$defs/Request%20class`) are now decoded when stored as `schema_path`.

## [0.46.4] - 2026-05-02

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

### Performance

- Avoid registry clones and document clones during validator construction. This improves real-world schema compilation by roughly 10-20% in internal benchmarks.

## [0.45.1] - 2026-04-06

### Fixed

- Incorrect handling of `multipleOf` validation for negative numeric instances.
- Incorrect handling of `duration` format when hours and seconds appear without minutes, or years and days without months.

## [0.45.0] - 2026-03-08

### Added

- `JSONSchema.bundle(schema, ...)`: produce a Compound Schema Document with all external `$ref` targets embedded in a draft-appropriate container (`definitions` for Draft 4/6/7, `$defs` for Draft 2019-09/2020-12; [Appendix B](https://json-schema.org/draft/2020-12/json-schema-core#appendix-B)). [#791](https://github.com/Stranger6667/jsonschema/issues/791).
- `ValidationError#absolute_keyword_location` to get the absolute keyword location URI of the schema node that produced the error.

## [0.44.1] - 2026-03-03

### Fixed

- `hostname` format now applies legacy RFC 1034 semantics in Draft 4/6 and keeps IDNA A-label validation in Draft 7+.

## [0.44.0] - 2026-03-02

### Added

- `Canonical::JSON.to_string(object)` for canonical JSON serialization (stable key ordering and numeric normalization), useful for deduplicating equivalent JSON Schemas.

### Fixed

- Do not produce annotations for non-string instances from `contentMediaType`, `contentEncoding`, and `contentSchema` keywords.

## [0.43.0] - 2026-02-28

### Added

- `validator_cls_for(schema)` function to detect and return the appropriate validator class for a schema.

### Fixed

- `anyOf`, `format`, `unevaluatedProperties`, and `unevaluatedItems` now correctly collect annotations per spec.

### Performance

- Optimize `pattern` and `patternProperties` for `^(a|b|c)$` alternations via linear array scan.
- Optimize `^\S*$` patterns by replacing regex with a direct ECMA-262 whitespace check.

## [0.42.2] - 2026-02-26

### Changed

- Custom keyword validation exceptions are now chained to the resulting `ValidationError` via `cause`, preserving the original exception class and message.

### Fixed

- SWAR digit parser accepted bytes `:`–`?` (0x3A–0x3F) as valid digits during `date`, `time`, and `date-time` format validation, potentially allowing malformed values to pass.

### Performance

- Extend `pattern` prefix optimization to handle escaped slashes (`^\/`) and exact-match patterns (`^\$ref$`).
- Specialize `enum` for cases when all variants are strings.

## [0.42.1] - 2026-02-17

### Performance

- Reduce dynamic dispatch overhead for non-recursive `$ref` resolution.
- Cache ECMA regex transformations during `format: "regex"` validation.

## 0.42.0 - 2026-02-15

- Initial public release

[Unreleased]: https://github.com/Stranger6667/jsonschema/compare/ruby-v0.68.0...HEAD
[0.68.0]: https://github.com/Stranger6667/jsonschema/compare/ruby-v0.67.0...ruby-v0.68.0
[0.67.0]: https://github.com/Stranger6667/jsonschema/compare/ruby-v0.66.1...ruby-v0.67.0
[0.66.1]: https://github.com/Stranger6667/jsonschema/compare/ruby-v0.66.0...ruby-v0.66.1
[0.66.0]: https://github.com/Stranger6667/jsonschema/compare/ruby-v0.65.0...ruby-v0.66.0
[0.65.0]: https://github.com/Stranger6667/jsonschema/compare/ruby-v0.64.1...ruby-v0.65.0
[0.64.1]: https://github.com/Stranger6667/jsonschema/compare/ruby-v0.64.0...ruby-v0.64.1
[0.64.0]: https://github.com/Stranger6667/jsonschema/compare/ruby-v0.63.2...ruby-v0.64.0
[0.63.2]: https://github.com/Stranger6667/jsonschema/compare/ruby-v0.63.1...ruby-v0.63.2
[0.63.1]: https://github.com/Stranger6667/jsonschema/compare/ruby-v0.63.0...ruby-v0.63.1
[0.63.0]: https://github.com/Stranger6667/jsonschema/compare/ruby-v0.62.0...ruby-v0.63.0
[0.62.0]: https://github.com/Stranger6667/jsonschema/compare/ruby-v0.61.2...ruby-v0.62.0
[0.61.2]: https://github.com/Stranger6667/jsonschema/compare/ruby-v0.61.1...ruby-v0.61.2
[0.61.1]: https://github.com/Stranger6667/jsonschema/compare/ruby-v0.61.0...ruby-v0.61.1
[0.61.0]: https://github.com/Stranger6667/jsonschema/compare/ruby-v0.60.2...ruby-v0.61.0
[0.60.2]: https://github.com/Stranger6667/jsonschema/compare/ruby-v0.60.1...ruby-v0.60.2
[0.60.1]: https://github.com/Stranger6667/jsonschema/compare/ruby-v0.60.0...ruby-v0.60.1
[0.60.0]: https://github.com/Stranger6667/jsonschema/compare/ruby-v0.59.0...ruby-v0.60.0
[0.59.0]: https://github.com/Stranger6667/jsonschema/compare/ruby-v0.58.6...ruby-v0.59.0
[0.58.6]: https://github.com/Stranger6667/jsonschema/compare/ruby-v0.58.5...ruby-v0.58.6
[0.58.5]: https://github.com/Stranger6667/jsonschema/compare/ruby-v0.58.4...ruby-v0.58.5
[0.58.4]: https://github.com/Stranger6667/jsonschema/compare/ruby-v0.58.3...ruby-v0.58.4
[0.58.3]: https://github.com/Stranger6667/jsonschema/compare/ruby-v0.58.2...ruby-v0.58.3
[0.58.2]: https://github.com/Stranger6667/jsonschema/compare/ruby-v0.58.1...ruby-v0.58.2
[0.58.1]: https://github.com/Stranger6667/jsonschema/compare/ruby-v0.58.0...ruby-v0.58.1
[0.58.0]: https://github.com/Stranger6667/jsonschema/compare/ruby-v0.57.0...ruby-v0.58.0
[0.57.0]: https://github.com/Stranger6667/jsonschema/compare/ruby-v0.56.0...ruby-v0.57.0
[0.56.0]: https://github.com/Stranger6667/jsonschema/compare/ruby-v0.55.1...ruby-v0.56.0
[0.55.1]: https://github.com/Stranger6667/jsonschema/compare/ruby-v0.55.0...ruby-v0.55.1
[0.55.0]: https://github.com/Stranger6667/jsonschema/compare/ruby-v0.54.0...ruby-v0.55.0
[0.54.0]: https://github.com/Stranger6667/jsonschema/compare/ruby-v0.53.0...ruby-v0.54.0
[0.53.0]: https://github.com/Stranger6667/jsonschema/compare/ruby-v0.52.1...ruby-v0.53.0
[0.52.1]: https://github.com/Stranger6667/jsonschema/compare/ruby-v0.52.0...ruby-v0.52.1
[0.52.0]: https://github.com/Stranger6667/jsonschema/compare/ruby-v0.51.0...ruby-v0.52.0
[0.51.0]: https://github.com/Stranger6667/jsonschema/compare/ruby-v0.50.1...ruby-v0.51.0
[0.50.1]: https://github.com/Stranger6667/jsonschema/compare/ruby-v0.50.0...ruby-v0.50.1
[0.50.0]: https://github.com/Stranger6667/jsonschema/compare/ruby-v0.49.9...ruby-v0.50.0
[0.49.9]: https://github.com/Stranger6667/jsonschema/compare/ruby-v0.49.8...ruby-v0.49.9
[0.49.8]: https://github.com/Stranger6667/jsonschema/compare/ruby-v0.49.7...ruby-v0.49.8
[0.49.7]: https://github.com/Stranger6667/jsonschema/compare/ruby-v0.49.6...ruby-v0.49.7
[0.49.6]: https://github.com/Stranger6667/jsonschema/compare/ruby-v0.49.5...ruby-v0.49.6
[0.49.5]: https://github.com/Stranger6667/jsonschema/compare/ruby-v0.49.4...ruby-v0.49.5
[0.49.4]: https://github.com/Stranger6667/jsonschema/compare/ruby-v0.49.3...ruby-v0.49.4
[0.49.3]: https://github.com/Stranger6667/jsonschema/compare/ruby-v0.49.2...ruby-v0.49.3
[0.49.2]: https://github.com/Stranger6667/jsonschema/compare/ruby-v0.49.1...ruby-v0.49.2
[0.49.1]: https://github.com/Stranger6667/jsonschema/compare/ruby-v0.49.0...ruby-v0.49.1
[0.49.0]: https://github.com/Stranger6667/jsonschema/compare/ruby-v0.48.5...ruby-v0.49.0
[0.48.5]: https://github.com/Stranger6667/jsonschema/compare/ruby-v0.48.2...ruby-v0.48.5
[0.48.2]: https://github.com/Stranger6667/jsonschema/compare/ruby-v0.48.1...ruby-v0.48.2
[0.48.1]: https://github.com/Stranger6667/jsonschema/compare/ruby-v0.48.0...ruby-v0.48.1
[0.48.0]: https://github.com/Stranger6667/jsonschema/compare/ruby-v0.47.0...ruby-v0.48.0
[0.47.0]: https://github.com/Stranger6667/jsonschema/compare/ruby-v0.46.10...ruby-v0.47.0
[0.46.10]: https://github.com/Stranger6667/jsonschema/compare/ruby-v0.46.9...ruby-v0.46.10
[0.46.9]: https://github.com/Stranger6667/jsonschema/compare/ruby-v0.46.8...ruby-v0.46.9
[0.46.8]: https://github.com/Stranger6667/jsonschema/compare/ruby-v0.46.7...ruby-v0.46.8
[0.46.7]: https://github.com/Stranger6667/jsonschema/compare/ruby-v0.46.6...ruby-v0.46.7
[0.46.6]: https://github.com/Stranger6667/jsonschema/compare/ruby-v0.46.5...ruby-v0.46.6
[0.46.5]: https://github.com/Stranger6667/jsonschema/compare/ruby-v0.46.4...ruby-v0.46.5
[0.46.4]: https://github.com/Stranger6667/jsonschema/compare/ruby-v0.46.3...ruby-v0.46.4
[0.46.3]: https://github.com/Stranger6667/jsonschema/compare/ruby-v0.46.2...ruby-v0.46.3
[0.46.2]: https://github.com/Stranger6667/jsonschema/compare/ruby-v0.46.1...ruby-v0.46.2
[0.46.1]: https://github.com/Stranger6667/jsonschema/compare/ruby-v0.46.0...ruby-v0.46.1
[0.46.0]: https://github.com/Stranger6667/jsonschema/compare/ruby-v0.45.1...ruby-v0.46.0
[0.45.1]: https://github.com/Stranger6667/jsonschema/compare/ruby-v0.45.0...ruby-v0.45.1
[0.45.0]: https://github.com/Stranger6667/jsonschema/compare/ruby-v0.44.1...ruby-v0.45.0
[0.44.1]: https://github.com/Stranger6667/jsonschema/compare/ruby-v0.44.0...ruby-v0.44.1
[0.44.0]: https://github.com/Stranger6667/jsonschema/compare/ruby-v0.43.0...ruby-v0.44.0
[0.43.0]: https://github.com/Stranger6667/jsonschema/compare/ruby-v0.42.2...ruby-v0.43.0
[0.42.2]: https://github.com/Stranger6667/jsonschema/compare/ruby-v0.42.1...ruby-v0.42.2
[0.42.1]: https://github.com/Stranger6667/jsonschema/compare/ruby-v0.42.0...ruby-v0.42.1
