#![allow(clippy::unnecessary_wraps)]
// Runtime helpers stay `pub` for the macros-gated `__private` re-exports; without `macros` they are crate-internal.
#![cfg_attr(not(feature = "macros"), allow(unreachable_pub))]
//! A high-performance JSON Schema validator for Rust.
//!
//! - 📚 Support for popular JSON Schema drafts
//! - 🔧 Custom keywords and format validators
//! - ⚡ [Compile-time validators](#compile-time-validator-macro), also for
//!   [Python](#python-extension-modules) and [Ruby](#ruby-extension-modules) extension modules
//! - 🌐 Blocking & non-blocking remote reference fetching (network/file)
//! - 🎨 Structured Output v1 reports (flag/list/hierarchical)
//! - ✨ Meta-schema validation for schema documents
//! - 🧮 Schema canonicalization (experimental; see the [`canonical`] module)
//! - 🧩 Validation of custom in-memory JSON representations
//! - 🚀 WebAssembly support
//!
//! ## Supported drafts
//!
//! - ![Draft 2020-12](https://img.shields.io/endpoint?url=https%3A%2F%2Fbowtie.report%2Fbadges%2Frust-jsonschema%2Fcompliance%2Fdraft2020-12.json)
//! - ![Draft 2019-09](https://img.shields.io/endpoint?url=https%3A%2F%2Fbowtie.report%2Fbadges%2Frust-jsonschema%2Fcompliance%2Fdraft2019-09.json)
//! - ![Draft 7](https://img.shields.io/endpoint?url=https%3A%2F%2Fbowtie.report%2Fbadges%2Frust-jsonschema%2Fcompliance%2Fdraft7.json)
//! - ![Draft 6](https://img.shields.io/endpoint?url=https%3A%2F%2Fbowtie.report%2Fbadges%2Frust-jsonschema%2Fcompliance%2Fdraft6.json)
//! - ![Draft 4](https://img.shields.io/endpoint?url=https%3A%2F%2Fbowtie.report%2Fbadges%2Frust-jsonschema%2Fcompliance%2Fdraft4.json)
//!
//! # Validation
//!
//! The `jsonschema` crate offers two main approaches to validation: one-off validation and reusable validators.
//! When external references are involved, the validator can be constructed using either blocking or non-blocking I/O.
//!
//!
//! For simple use cases where you need to validate an instance against a schema once, use [`is_valid`] or [`validate`] functions:
//!
//! ```rust
//! use serde_json::json;
//!
//! let schema = json!({"type": "string"});
//! let instance = json!("Hello, world!");
//!
//! assert!(jsonschema::is_valid(&schema, &instance));
//! assert!(jsonschema::validate(&schema, &instance).is_ok());
//! ```
//!
//! Build a validator once to validate many instances; with external references, build it
//! blocking or non-blocking:
//!
//! ```rust
//! # fn main() -> Result<(), Box<dyn std::error::Error>> {
//! use serde_json::json;
//!
//! let schema = json!({"type": "string"});
//! // Blocking construction - will fetch external references synchronously
//! let validator = jsonschema::validator_for(&schema)?;
//! // Non-blocking construction - will fetch external references asynchronously
//! # #[cfg(feature = "resolve-async")]
//! # async fn async_example() -> Result<(), Box<dyn std::error::Error>> {
//! # let schema = json!({"type": "string"});
//! let validator = jsonschema::async_validator_for(&schema).await?;
//! # Ok(())
//! # }
//!
//!  // Once constructed, validation is always synchronous as it works with in-memory data
//! assert!(validator.is_valid(&json!("Hello, world!")));
//! assert!(!validator.is_valid(&json!(42)));
//! assert!(validator.validate(&json!(42)).is_err());
//!
//! // Iterate over all errors
//! let instance = json!(42);
//! for error in validator.iter_errors(&instance) {
//!     eprintln!("Error: {}", error);
//!     eprintln!("Location: {}", error.instance_path());
//! }
//! # Ok(())
//! # }
//! ```
//!
//! ### Note on `format` keyword
//!
//! Drafts 4, 6 and 7 check `format` by default; 2019-09 and 2020-12 only annotate. To check it in
//! any draft:
//!
//! ```rust
//! # fn main() -> Result<(), Box<dyn std::error::Error>> {
//! # use serde_json::json;
//! #
//! # let schema = json!({"type": "string"});
//! let validator = jsonschema::draft202012::options()
//!     .should_validate_formats(true)
//!     .build(&schema)?;
//! # Ok(())
//! # }
//! ```
//!
//! The validator then checks every known `format`, using the chosen draft's definitions.
//!
//! `idn-hostname` and `idn-email` need the `idna` feature, which is on by default. Without it they
//! are treated as unknown formats.
//!
//! # Reading errors
//!
//! [`ErrorIterator::into_errors`] collects the whole set into a [`ValidationErrors`], which
//! implements `Display` and [`std::error::Error`], so reporting every failure takes no formatting
//! loop of its own:
//!
//! ```rust
//! # fn main() -> Result<(), Box<dyn std::error::Error>> {
//! use serde_json::json;
//!
//! let validator = jsonschema::validator_for(&json!({
//!     "type": "object",
//!     "properties": {"n": {"minimum": 5}},
//!     "required": ["name"]
//! }))?;
//! let instance = json!({"n": 1});
//! let errors = validator.iter_errors(&instance).into_errors();
//!
//! assert_eq!(errors.len(), 2);
//! // Validation errors:
//! // 01: "name" is a required property
//! // 02: /n: 1 is less than the minimum of 5
//! println!("{errors}");
//! # Ok(())
//! # }
//! ```
//!
//! [`ValidationError::kind`] holds the failed keyword's operands, so a caller does not need to
//! re-read the schema to describe what was expected:
//!
//! ```rust
//! # fn main() -> Result<(), Box<dyn std::error::Error>> {
//! use serde_json::json;
//! use jsonschema::error::ValidationErrorKind;
//!
//! let validator = jsonschema::validator_for(&json!({"minimum": 5}))?;
//! let instance = json!(1);
//! let error = validator.validate(&instance).expect_err("must be invalid");
//!
//! match error.kind() {
//!     ValidationErrorKind::Minimum { limit } => assert_eq!(limit, &json!(5)),
//!     other => panic!("unexpected kind: {other:?}"),
//! }
//! # Ok(())
//! # }
//! ```
//!
//! [`ValidationError::absolute_keyword_location`] gives the resolvable URI of the keyword that
//! produced the error, and [`ValidationError::masked`] hides the instance value in the message.
//!
//! # Compile-Time Validator Macro
//!
//! The `validator` attribute macro (`macros` feature) compiles a schema at build time into a
//! validator that runs faster than a runtime `Validator`; prefer it when the schema is known at
//! build time.
//!
//! ```ignore
//! // Inline schema
//! #[jsonschema::validator(schema = r#"{"maxLength": 5}"#)]
//! struct Short;
//!
//! // Or load it from a file:
//! // #[jsonschema::validator(path = "schema.json")]
//!
//! let instance = serde_json::json!("value");
//! assert!(Short::is_valid(&instance));
//! assert!(Short::validate(&instance).is_ok());
//! assert!(Short::evaluate(&instance).is_valid());
//! ```
//!
//! Supported macro attributes; each mirrors the matching [`ValidationOptions`] builder method,
//! which documents its behavior and defaults:
//!
//! - schema source (exactly one required): `path = "..."` (file) or `schema = r#"..."#` (inline);
//!   `openapi_path` and `openapi` in their place take an Open API document, see [`OpenApi`]
//! - `pointer = "/components/schemas/User"`, the JSON Pointer of the schema to validate against
//!   in the source -> [`ValidationOptions::build_at`]
//! - `backend = SerdeJson|Pyo3|Magnus` (default: `SerdeJson`), the representation the generated
//!   validator reads; `Pyo3` needs the `pyo3` feature (see
//!   [Python Extension Modules](#python-extension-modules)) and `Magnus` the `magnus` feature (see
//!   [Ruby Extension Modules](#ruby-extension-modules))
//! - `draft = Draft202012` (or another variant) -> [`ValidationOptions::with_draft`]
//! - `base_uri = "..."` -> [`ValidationOptions::with_base_uri`]
//! - `resources = { "<uri>" => { schema = r#"..."# } | { path = "..." } }`; `openapi` and
//!   `openapi_path` in place of `schema` and `path` add an Open API document, see [`OpenApi`]
//! - `vocabularies = ["<uri>"]` -> [`ValidationOptions::with_vocabulary`]
//! - `validate_formats = true|false` -> [`ValidationOptions::should_validate_formats`]
//! - `ignore_unknown_formats = true|false` -> [`ValidationOptions::should_ignore_unknown_formats`]
//! - `formats = { "name" => crate::path::to::fn, "other" => number(crate::path::to::fn) }` ->
//!   [`ValidationOptions::with_format`], and [`ValidationOptions::with_number_format`] for
//!   `number(...)`
//! - `keywords = { "name" => crate::path::to::factory }` -> [`ValidationOptions::with_keyword`]
//! - `content_media_types = { "type" => crate::path::to::fn }` -> [`ValidationOptions::with_content_media_type`]
//! - `content_encodings = { "name" => { check = ..., convert = ... } }` -> [`ValidationOptions::with_content_encoding`]
//! - `pattern_options = { ... }` -> [`PatternOptions`]
//! - `email_options = { ... }` -> [`EmailOptions`]
//! - `methods = { is_valid = true|false, validate = ..., iter_errors = ..., evaluate = ... }`,
//!   which methods to generate (all default to `true`; at least one must stay enabled)
//!
//! ## Python Extension Modules
//!
//! With `backend = Pyo3`, the generated validator reads Python objects in place, for extension
//! modules that know their schemas at build time. The methods take `&Bound<'_, PyAny>` and return
//! `PyResult<...>`, which is an error when the instance holds a value with no JSON counterpart,
//! such as a `set`:
//!
//! ```ignore
//! use pyo3::prelude::*;
//!
//! #[jsonschema::validator(path = "event.json", backend = Pyo3)]
//! struct Event;
//!
//! #[pyfunction]
//! fn is_valid_event(instance: &Bound<'_, PyAny>) -> PyResult<bool> {
//!     Event::is_valid(instance)
//! }
//! ```
//!
//! A `keywords` factory for this backend returns `Box<dyn for<'i> Keyword<'i, json::Pyo3>>`. A
//! complete extension with its build and test commands lives in
//! [`examples/pyo3-extension`](https://github.com/Stranger6667/jsonschema/tree/master/examples/pyo3-extension).
//!
//! Building the extension with `PyO3`'s `abi3` features limits it to the stable Python API, where
//! list and tuple elements are read through function calls; a build per Python version reads them
//! in place, which is faster on array-heavy instances.
//!
//! ## Ruby Extension Modules
//!
//! With `backend = Magnus`, the generated validator reads Ruby objects in place, for extension
//! modules that know their schemas at build time. The methods take `&magnus::Value` and return
//! `Result<..., magnus::Error>`, which is an error when the instance holds a value with no JSON
//! counterpart, such as a `Regexp`. They must run on a thread holding the GVL, as any Ruby call:
//!
//! ```ignore
//! use magnus::{function, Error, Ruby, Value};
//!
//! #[jsonschema::validator(path = "event.json", backend = Magnus)]
//! struct Event;
//!
//! fn valid_event(instance: Value) -> Result<bool, Error> {
//!     Event::is_valid(&instance)
//! }
//!
//! #[magnus::init]
//! fn init(ruby: &Ruby) -> Result<(), Error> {
//!     ruby.define_global_function("valid_event?", function!(valid_event, 1));
//!     Ok(())
//! }
//! ```
//!
//! A `keywords` factory for this backend returns `Box<dyn for<'i> Keyword<'i, json::Magnus>>`. A
//! complete extension with its build and test commands lives in
//! [`examples/magnus-extension`](https://github.com/Stranger6667/jsonschema/tree/master/examples/magnus-extension).
//!
//! ## Limitations
//!
//! - A `keywords` entry cannot take a built-in keyword's name: the macro rejects it, while
//!   [`ValidationOptions::with_keyword`] replaces the built-in.
//!
//! # Structured Output
//!
//! The `evaluate()` method provides access to structured validation output formats defined by
//! [JSON Schema Output v1](https://github.com/json-schema-org/json-schema-spec/blob/main/specs/output/jsonschema-validation-output-machines.md).
//!
//! ```rust
//! # fn main() -> Result<(), Box<dyn std::error::Error>> {
//! use serde_json::json;
//!
//! let schema = json!({
//!     "type": "object",
//!     "properties": {
//!         "name": {"type": "string"},
//!         "age": {"type": "number", "minimum": 0}
//!     },
//!     "required": ["name"]
//! });
//!
//! let validator = jsonschema::validator_for(&schema)?;
//! let instance = json!({"name": "Alice", "age": 30});
//!
//! // Evaluate the instance
//! let evaluation = validator.evaluate(&instance);
//!
//! // Flag format: Simple boolean validity
//! let flag = evaluation.flag();
//! assert!(flag.valid);
//!
//! // List format: Flat list of all evaluation steps
//! let list_output = serde_json::to_value(evaluation.list())?;
//! println!("List output: {}", serde_json::to_string_pretty(&list_output)?);
//!
//! // Hierarchical format: Nested tree structure
//! let hierarchical_output = serde_json::to_value(evaluation.hierarchical())?;
//! println!(
//!     "Hierarchical output: {}",
//!     serde_json::to_string_pretty(&hierarchical_output)?
//! );
//!
//! // Iterate over annotations collected during validation
//! for annotation in evaluation.iter_annotations() {
//!     println!("Annotation at {}: {:?}",
//!         annotation.instance_location,
//!         annotation.annotations
//!     );
//! }
//!
//! // Iterate over errors (if any)
//! for error in evaluation.iter_errors() {
//!     println!("Error: {}", error.error);
//! }
//! # Ok(())
//! # }
//! ```
//!
//! [`Evaluation::list`] shows the full list output for an example schema.
//!
//! ## Output Formats
//!
//! ### Flag Format
//!
//! The simplest format, containing only a boolean validity indicator:
//!
//! ```rust
//! # fn main() -> Result<(), Box<dyn std::error::Error>> {
//! # use serde_json::json;
//! # let schema = json!({"type": "string"});
//! # let validator = jsonschema::validator_for(&schema)?;
//! let evaluation = validator.evaluate(&json!("hello"));
//! let flag = evaluation.flag();
//!
//! let output = serde_json::to_value(flag)?;
//! // Output: {"valid": true}
//! # Ok(())
//! # }
//! ```
//!
//! ### List Format
//!
//! A flat list of all evaluation units, where each unit describes a validation step:
//!
//! ```rust
//! # fn main() -> Result<(), Box<dyn std::error::Error>> {
//! # use serde_json::json;
//! let schema = json!({
//!     "allOf": [
//!         {"type": "number"},
//!         {"minimum": 0}
//!     ]
//! });
//! let validator = jsonschema::validator_for(&schema)?;
//! let evaluation = validator.evaluate(&json!(42));
//!
//! let list = evaluation.list();
//! let output = serde_json::to_value(list)?;
//! // Output includes all evaluation steps in a flat array
//! # Ok(())
//! # }
//! ```
//!
//! ### Hierarchical Format
//!
//! A nested tree structure that mirrors the schema's logical structure:
//!
//! ```rust
//! # fn main() -> Result<(), Box<dyn std::error::Error>> {
//! # use serde_json::json;
//! let schema = json!({
//!     "allOf": [
//!         {"type": "number"},
//!         {"minimum": 0}
//!     ]
//! });
//! let validator = jsonschema::validator_for(&schema)?;
//! let evaluation = validator.evaluate(&json!(42));
//!
//! let hierarchical = evaluation.hierarchical();
//! let output = serde_json::to_value(hierarchical)?;
//! // Output has nested "details" arrays for sub-schema evaluations
//! # Ok(())
//! # }
//! ```
//!
//! # Meta-Schema Validation
//!
//! [`meta`] checks a schema document against its meta-schema:
//!
//! ```rust
//! use serde_json::json;
//!
//! let schema = json!({
//!     "type": "object",
//!     "properties": {
//!         "name": {"type": "string"},
//!         "age": {"type": "integer", "minimum": 0}
//!     }
//! });
//!
//! // Validate schema with automatic draft detection
//! assert!(jsonschema::meta::is_valid(&schema));
//! assert!(jsonschema::meta::validate(&schema).is_ok());
//!
//! // Invalid schema example
//! let invalid_schema = json!({
//!     "type": "invalid_type",  // must be one of the valid JSON Schema types
//!     "minimum": "not_a_number"
//! });
//! assert!(!jsonschema::meta::is_valid(&invalid_schema));
//! assert!(jsonschema::meta::validate(&invalid_schema).is_err());
//! ```
//!
//! # Configuration
//!
//! ## Draft-specific Modules
//!
//! The library offers modules for specific JSON Schema draft versions:
//!
//! - [`draft4`]
//! - [`draft6`]
//! - [`draft7`]
//! - [`draft201909`]
//! - [`draft202012`]
//!
//! Each module provides:
//! - A `new` function to create a validator
//! - An `is_valid` function for validation with a boolean result
//! - An `validate` function for getting the first validation error
//! - An `options` function to create a draft-specific configuration builder
//! - A `meta` module for draft-specific meta-schema validation
//!
//! ```rust
//! # fn main() -> Result<(), Box<dyn std::error::Error>> {
//! use serde_json::json;
//!
//! let schema = json!({"type": "string"});
//!
//! // Instance validation
//! let validator = jsonschema::draft7::new(&schema)?;
//! assert!(validator.is_valid(&json!("Hello")));
//!
//! // Meta-schema validation
//! assert!(jsonschema::draft7::meta::is_valid(&schema));
//! # Ok(())
//! # }
//! ```
//!
//! Each draft module also has one-off `is_valid` and `validate`:
//!
//! ```rust
//! use serde_json::json;
//!
//! let schema = json!({"type": "number", "minimum": 0});
//! let instance = json!(42);
//!
//! assert!(jsonschema::draft202012::is_valid(&schema, &instance));
//! assert!(jsonschema::draft202012::validate(&schema, &instance).is_ok());
//! ```
//!
//! For more advanced configuration, you can use the draft-specific `options` function:
//!
//! ```rust
//! # fn main() -> Result<(), Box<dyn std::error::Error>> {
//! use serde_json::json;
//!
//! let schema = json!({"type": "string", "format": "ends-with-42"});
//! let validator = jsonschema::draft202012::options()
//!     .with_format("ends-with-42", |s| s.ends_with("42"))
//!     .should_validate_formats(true)
//!     .build(&schema)?;
//!
//! assert!(validator.is_valid(&json!("Hello 42")));
//! assert!(!validator.is_valid(&json!("No!")));
//! # Ok(())
//! # }
//! ```
//!
//! ## General Configuration
//!
//! [`options()`] returns the same builder with the draft detected from `$schema`:
//!
//! ```rust
//! # fn main() -> Result<(), Box<dyn std::error::Error>> {
//! use serde_json::json;
//!
//! let schema = json!({"type": "string"});
//! let validator = jsonschema::options()
//!     // Add configuration options here
//!     .build(&schema)?;
//!
//! assert!(validator.is_valid(&json!("Hello")));
//! # Ok(())
//! # }
//! ```
//!
//! [`ValidationOptions`] lists every option.
//!
//! ## Automatic Draft Detection
//!
//! If you don't need to specify a particular draft version, you can use `jsonschema::validator_for`
//! which automatically detects the appropriate draft:
//!
//! ```rust
//! # fn main() -> Result<(), Box<dyn std::error::Error>> {
//! use serde_json::json;
//!
//! let schema = json!({"$schema": "http://json-schema.org/draft-07/schema#", "type": "string"});
//! let validator = jsonschema::validator_for(&schema)?;
//!
//! assert!(validator.is_valid(&json!("Hello")));
//! # Ok(())
//! # }
//! ```
//!
//! # External References
//!
//! By default, `jsonschema` resolves HTTP references using `reqwest` and file references from the local file system.
//! Both blocking and non-blocking retrieval is supported during validator construction.
//!
//! ```rust
//! # async fn example() -> Result<(), Box<dyn std::error::Error>> {
//! use serde_json::json;
//!
//! let schema = json!({"$schema": "http://json-schema.org/draft-07/schema#", "type": "string"});
//!
//! // Building a validator with blocking retrieval (default)
//! let validator = jsonschema::validator_for(&schema)?;
//!
//! // Building a validator with non-blocking retrieval (requires `resolve-async` feature)
//! # #[cfg(feature = "resolve-async")]
//! let validator = jsonschema::async_validator_for(&schema).await?;
//!
//! // Validation is always synchronous
//! assert!(validator.is_valid(&json!("Hello")));
//! # Ok(())
//! # }
//! ```
//!
//! You can disable the default behavior using crate features:
//!
//! - Disable HTTP resolving: `default-features = false, features = ["resolve-file", "idna"]`
//! - Disable file resolving:
//!   `default-features = false, features = ["resolve-http", "tls-aws-lc-rs", "idna"]`
//! - Enable async resolution: `features = ["resolve-async"]`
//! - Disable all resolving: `default-features = false, features = ["idna"]`
//!
//! ## Custom retrievers
//!
//! A retriever fetches documents when needed, from a database or a cache. When the set of documents
//! is known up front, put them in a [`Registry`] instead.
//!
//! You can implement custom retrievers for both blocking and non-blocking retrieval:
//!
//! ```rust
//! # fn main() -> Result<(), Box<dyn std::error::Error>> {
//! use std::{collections::HashMap, sync::Arc};
//! use jsonschema::{Retrieve, Uri};
//! use serde_json::{json, Value};
//!
//! struct InMemoryRetriever {
//!     schemas: HashMap<String, Value>,
//! }
//!
//! impl Retrieve for InMemoryRetriever {
//!
//!    fn retrieve(
//!        &self,
//!        uri: &Uri<String>,
//!    ) -> Result<Value, Box<dyn std::error::Error + Send + Sync>> {
//!         self.schemas
//!             .get(uri.as_str())
//!             .cloned()
//!             .ok_or_else(|| format!("Schema not found: {uri}").into())
//!     }
//! }
//!
//! let mut schemas = HashMap::new();
//! schemas.insert(
//!     "https://example.com/person.json".to_string(),
//!     json!({
//!         "type": "object",
//!         "properties": {
//!             "name": { "type": "string" },
//!             "age": { "type": "integer" }
//!         },
//!         "required": ["name", "age"]
//!     }),
//! );
//!
//! let retriever = InMemoryRetriever { schemas };
//!
//! let schema = json!({
//!     "$ref": "https://example.com/person.json"
//! });
//!
//! let validator = jsonschema::options()
//!     .with_retriever(retriever)
//!     .build(&schema)?;
//!
//! assert!(validator.is_valid(&json!({
//!     "name": "Alice",
//!     "age": 30
//! })));
//!
//! assert!(!validator.is_valid(&json!({
//!     "name": "Bob"
//! })));
//! #    Ok(())
//! # }
//! ```
//!
//! And non-blocking version with the `resolve-async` feature enabled:
//!
//! ```rust,no_run
//! # #[cfg(all(
//! #     feature = "resolve-async",
//! #     any(
//! #         not(target_arch = "wasm32"),
//! #         all(target_arch = "wasm32", any(target_os = "unknown", target_os = "none")),
//! #     ),
//! # ))]
//! # async fn example() -> Result<(), Box<dyn std::error::Error>> {
//! use jsonschema::{AsyncRetrieve, Uri};
//! use serde_json::{Value, json};
//!
//! struct HttpRetriever;
//!
//! #[cfg_attr(target_family = "wasm", async_trait::async_trait(?Send))]
//! #[cfg_attr(not(target_family = "wasm"), async_trait::async_trait)]
//! impl AsyncRetrieve for HttpRetriever {
//!     async fn retrieve(
//!         &self,
//!         uri: &Uri<String>,
//!     ) -> Result<Value, Box<dyn std::error::Error + Send + Sync>> {
//!         reqwest::get(uri.as_str())
//!             .await?
//!             .json()
//!             .await
//!             .map_err(Into::into)
//!     }
//! }
//!
//! // Then use it to build a validator
//! let validator = jsonschema::async_options()
//!     .with_retriever(HttpRetriever)
//!     .build(&json!({"$ref": "https://example.com/user.json"}))
//!     .await?;
//! # Ok(())
//! # }
//! ```
//!
//! On `wasm32` targets, use `async_trait::async_trait(?Send)` so your retriever can rely on `Rc`, `JsFuture`, or other non-thread-safe types.
//!
//! ## Validating against schema definitions
//!
//! To validate against one definition of a larger schema, take it from [`validator_map_for`] by
//! pointer, or register the root schema and reference the definition from a wrapper schema:
//!
//! ```rust
//! # fn main() -> Result<(), Box<dyn std::error::Error>> {
//! use serde_json::json;
//! use jsonschema::{Registry, Resource};
//!
//! // Root schema with multiple definitions
//! let root_schema = json!({
//!     "$id": "https://example.com/root",
//!     "definitions": {
//!         "User": {
//!             "type": "object",
//!             "properties": {
//!                 "name": {"type": "string"},
//!                 "age": {"type": "integer", "minimum": 0}
//!             },
//!             "required": ["name"]
//!         },
//!         "Product": {
//!             "type": "object",
//!             "properties": {
//!                 "id": {"type": "integer"},
//!                 "title": {"type": "string"}
//!             },
//!             "required": ["id", "title"]
//!         }
//!     }
//! });
//!
//! // Create a schema that references the specific definition you want to validate against
//! let user_schema = json!({"$ref": "https://example.com/root#/definitions/User"});
//!
//! let registry = Registry::new()
//!     .add("https://example.com/root", root_schema)?
//!     .prepare()?;
//!
//! // Build validator for the specific definition via the shared prepared registry
//! let validator = jsonschema::options()
//!     .with_registry(&registry)
//!     .build(&user_schema)?;
//!
//! // Now validate data against just the User definition
//! assert!(validator.is_valid(&json!({"name": "Alice", "age": 30})));
//! assert!(!validator.is_valid(&json!({"age": 25})));  // Missing required "name"
//! # Ok(())
//! # }
//! ```
//!
//! ## Offline validation
//!
//! [`ValidationOptions::offline`] disables retrieval, so a reference that is not already in the
//! registry fails at construction instead of being fetched. The meta-schemas of every supported
//! draft ship with the crate, so references to them resolve whatever the draft of the schema:
//!
//! ```rust
//! # fn main() -> Result<(), Box<dyn std::error::Error>> {
//! use serde_json::json;
//!
//! let schema = json!({"$ref": "https://example.com/schema.json"});
//! assert!(jsonschema::options().offline().build(&schema).is_err());
//!
//! let schema = json!({"$ref": "https://json-schema.org/draft/2020-12/schema"});
//! let validator = jsonschema::draft7::options().offline().build(&schema)?;
//! assert!(!validator.is_valid(&json!({"type": 12})));
//! # Ok(())
//! # }
//! ```
//!
//! ## Bundling and dereferencing
//!
//! [`bundle`] embeds every referenced resource into the schema under `$defs` (`definitions` for
//! Draft 4/6/7), keeping each `$id` and leaving `$ref` values unchanged. The result is a Compound
//! Schema Document that needs no retrieval.
//!
//! [`dereference`] instead replaces each `$ref` with the schema it points to, for consumers that
//! do not resolve references. Circular references are left in place.
//!
//! # Regular Expression Configuration
//!
//! [`PatternOptions`] picks the engine for `pattern` and `patternProperties`.
//!
//! By default, the crate uses [`fancy-regex`](https://docs.rs/fancy-regex), which supports advanced
//! regular expression features such as lookaround and backreferences.
//!
//! The `regex` engine matches in linear time, so a hostile pattern in a user-provided schema
//! cannot stall validation; it lacks lookaround and backreferences.
//!
//! ### Example: Configure `fancy-regex` with Backtracking Limit
//!
//! ```rust
//! use serde_json::json;
//! use jsonschema::PatternOptions;
//!
//! let schema = json!({
//!     "type": "string",
//!     "pattern": "^(a+)+$"
//! });
//!
//! let validator = jsonschema::options()
//!     .with_pattern_options(
//!         PatternOptions::fancy_regex()
//!             .backtrack_limit(10_000)
//!     )
//!     .build(&schema)
//!     .expect("A valid schema");
//! ```
//!
//! ### Example: Use the `regex` Engine Instead
//!
//! ```rust
//! use serde_json::json;
//! use jsonschema::PatternOptions;
//!
//! let schema = json!({
//!     "type": "string",
//!     "pattern": "^a+$"
//! });
//!
//! let validator = jsonschema::options()
//!     .with_pattern_options(PatternOptions::regex())
//!     .build(&schema)
//!     .expect("A valid schema");
//! ```
//!
//! ### Example: Patterns in the Engine's Own Syntax
//!
//! Patterns are read as ECMA 262 and translated for the engine: `\d` matches `0-9` only. With
//! [`PatternSyntax::Engine`] they reach the engine unchanged, so `\d` matches every Unicode
//! decimal digit, as it does in the `regex` crate.
//!
//! ```rust
//! use serde_json::json;
//! use jsonschema::{PatternOptions, PatternSyntax};
//!
//! let schema = json!({"pattern": r"^\d+$"});
//!
//! let validator = jsonschema::options()
//!     .with_pattern_options(PatternOptions::regex().syntax(PatternSyntax::Engine))
//!     .build(&schema)
//!     .expect("A valid schema");
//!
//! assert!(validator.is_valid(&json!("٣")));
//! ```
//!
//! ### Notes
//!
//! - If no syntax is set, patterns are ECMA 262.
//! - Regular expressions that rely on advanced features like `(?<=...)` (lookbehind) or backreferences (`\1`) will fail with the `regex` engine.
//!
//! # Custom Keywords
//!
//! A custom keyword adds a check the standard keywords lack.
//! Keywords are generic over the instance representation ([`json`] module).
//!
//! To implement a custom keyword, you need to:
//! 1. Create a struct that implements the [`Keyword`] trait
//! 2. Create a factory function or closure that produces instances of your custom keyword
//! 3. Register the factory with [`ValidationOptions::with_keyword`]
//!
//! ```rust
//! use jsonschema::{paths::Location, Keyword, ValidationError};
//! use serde_json::{json, Map, Value};
//!
//! struct EvenNumberValidator;
//!
//! impl<'i> Keyword<'i> for EvenNumberValidator {
//!     fn validate(&self, instance: &'i Value) -> Result<(), ValidationError<'i>> {
//!         if let Some(n) = instance.as_i64() {
//!             if n % 2 == 0 {
//!                 return Ok(());
//!             }
//!         }
//!         Err(ValidationError::custom("value must be an even integer"))
//!     }
//!
//!     fn is_valid(&self, instance: &'i Value) -> bool {
//!         instance.as_i64().map_or(false, |n| n % 2 == 0)
//!     }
//! }
//!
//! fn even_number_factory<'a>(
//!     _parent: &'a Map<String, Value>,
//!     value: &'a Value,
//!     _path: Location,
//! ) -> Result<Box<dyn for<'i> Keyword<'i>>, ValidationError<'a>> {
//!     if value.as_bool() == Some(true) {
//!         Ok(Box::new(EvenNumberValidator))
//!     } else {
//!         Err(ValidationError::schema("The 'even-number' keyword must be set to true"))
//!     }
//! }
//!
//! let schema = json!({"even-number": true, "type": "integer"});
//! let validator = jsonschema::options()
//!     .with_keyword("even-number", even_number_factory)
//!     .build(&schema)
//!     .expect("Invalid schema");
//!
//! assert!(validator.is_valid(&json!(2)));
//! assert!(!validator.is_valid(&json!(3)));
//! assert!(!validator.is_valid(&json!("not a number")));
//! ```
//!
//! You can also use a closure instead of a factory function for simpler cases:
//!
//! ```rust
//! # use jsonschema::{paths::Location, Keyword, ValidationError};
//! # use serde_json::{json, Map, Value};
//! #
//! # struct EvenNumberValidator;
//! #
//! # impl<'i> Keyword<'i> for EvenNumberValidator {
//! #     fn validate(&self, instance: &'i Value) -> Result<(), ValidationError<'i>> {
//! #         Ok(())
//! #     }
//! #
//! #     fn is_valid(&self, instance: &'i Value) -> bool {
//! #         true
//! #     }
//! # }
//! let schema = json!({"even-number": true, "type": "integer"});
//! let validator = jsonschema::options()
//!     .with_keyword("even-number", |_, _, _| {
//!         Ok(Box::new(EvenNumberValidator))
//!     })
//!     .build(&schema)
//!     .expect("Invalid schema");
//! ```
//!
//! # Custom Formats
//!
//! [`ValidationOptions::with_format`] adds a check for a `format` name the built-ins do not cover.
//! Register a `fn(&str) -> bool` or a closure; on Draft 2019-09 and 2020-12 also call
//! `should_validate_formats(true)`:
//!
//! ```rust
//! use serde_json::json;
//!
//! // Step 1: Define the custom format validator function
//! fn ends_with_42(s: &str) -> bool {
//!     s.ends_with("42")
//! }
//!
//! # fn main() -> Result<(), Box<dyn std::error::Error>> {
//! // Step 2: Create a schema using the custom format
//! let schema = json!({
//!     "type": "string",
//!     "format": "ends-with-42"
//! });
//!
//! // Step 3: Build the validator with the custom format
//! let validator = jsonschema::options()
//!     .with_format("ends-with-42", ends_with_42)
//!     .with_format("ends-with-43", |s| s.ends_with("43"))
//!     .should_validate_formats(true)
//!     .build(&schema)?;
//!
//! // Step 4: Validate instances
//! assert!(validator.is_valid(&json!("Hello42")));
//! assert!(!validator.is_valid(&json!("Hello43")));
//! assert!(!validator.is_valid(&json!(42))); // Not a string
//! #    Ok(())
//! # }
//! ```
//!
//! ### Notes on Custom Format Validators
//!
//! - A custom format checks strings; [`ValidationOptions::with_number_format`] registers one that
//!   checks numbers. Instances of other types pass the format.
//! - In Draft 2019-09 and 2020-12, `format` checks nothing unless you call
//!   `.should_validate_formats(true)`.
//! - [`formats`] has the built-in checks, for a draft that does not define the format.
//!
//! # Arbitrary Precision Numbers
//!
//! Enable the `arbitrary-precision` feature for exact validation of numbers beyond standard numeric ranges:
//!
//! ```toml
//! jsonschema = { version = "x.y.z", features = ["arbitrary-precision"] }
//! ```
//!
//! This provides:
//! - Arbitrarily large integers (e.g., `18446744073709551616`)
//! - Exact decimal precision without `f64` rounding (e.g., `0.1`, `0.3`)
//!
//! **Important**: precision survives only when `serde_json` parses JSON text; a float literal in
//! `json!()` is an `f64` first.
//!
//! ```rust
//! # use jsonschema::Validator;
//! // Precision preserved - parsed from JSON string
//! let schema = serde_json::from_str(r#"{"minimum": 0.1}"#)?;
//! let instance = serde_json::from_str("0.3")?;
//! let validator = Validator::new(&schema)?;
//! assert!(validator.is_valid(&instance));
//! # Ok::<(), Box<dyn std::error::Error>>(())
//! ```
//!
//! # Custom JSON Representations
//!
//! Validators can accept instances in any in-memory JSON representation, not just
//! `serde_json::Value`. Implement the traits in the [`json`] module for your representation and
//! build validators with [`options_for`]:
//!
//! ```rust
//! # fn main() -> Result<(), Box<dyn std::error::Error>> {
//! # type MyJson = jsonschema::json::SerdeJson;
//! # let schema = serde_json::json!({"type": "string"});
//! # let my_instance = &serde_json::json!("data");
//! let validator = jsonschema::options_for::<MyJson>().build(&schema)?;
//! assert!(validator.is_valid(my_instance));
//! # Ok(())
//! # }
//! ```
//!
//! See the [`json`] module for the full trait contract, a worked example, and how to verify an
//! implementation. The Python bindings use this mechanism to validate Python objects directly.
//!
//! # WebAssembly support
//!
//! `jsonschema` supports WebAssembly with different capabilities based on the target platform:
//!
//! ## Browser/JavaScript (`wasm32-unknown-unknown`)
//!
//! On this target `resolve-file` and `resolve-http` do not compile: there is no filesystem and
//! no blocking HTTP. Disable default features:
//!
//! ```toml
//! jsonschema = { version = "x.y.z", default-features = false }
//! ```
//!
//! For external references in browser environments, implement a custom retriever that uses
//! browser APIs (like `fetch`). See the [External References](#external-references) section.
//!
//! ## WASI (`wasm32-wasip1` / `wasm32-wasip2`)
//!
//! WASI environments (preview 1 and preview 2) can compile schemas and run validators, but the bundled
//! HTTP retriever depends on `reqwest`’s blocking client, which isn't available on these targets. Use
//! file access and custom retrievers instead.
//!
//! **Supported:**
//! - Blocking file resolution (`resolve-file` feature)
//! - Custom blocking retrievers (including wrapping async operations)
//! - Custom async retrievers via the `resolve-async` feature (for example, `jsonschema::async_options`
//!   together with your own async runtime)
//!
//! **Not Supported:**
//! - The bundled HTTP retriever (depends on `reqwest`’s blocking client)
//!
//! ```toml
//! jsonschema = { version = "x.y.z", default-features = false, features = ["resolve-file"] }
//! ```
//!
//! **HTTP:** implement [`Retrieve`], or `AsyncRetrieve` with `resolve-async`, over your own HTTP
//! client.

#[cfg(all(
    target_arch = "wasm32",
    target_os = "unknown",
    any(feature = "resolve-file", feature = "resolve-http")
))]
compile_error!(
    "Features 'resolve-http' and 'resolve-file' are not supported on wasm32-unknown-unknown"
);
#[cfg(all(
    not(target_arch = "wasm32"),
    feature = "resolve-http",
    not(any(feature = "tls-aws-lc-rs", feature = "tls-ring"))
))]
compile_error!(
    "Feature `resolve-http` requires a TLS provider: enable `tls-aws-lc-rs` \
(default) or `tls-ring`."
);

pub(crate) mod bundler;
pub mod canonical;
pub(crate) mod compiler;
mod content_encoding;
mod content_media_type;
mod cycle_results;
pub(crate) mod dereferencer;
pub mod error;
mod evaluation;
pub mod formats;
mod hash;
pub(crate) use jsonschema_value::{
    cmp, numeric, unique, Array, Json, LazyInstance, Node, NodeIdentity, Object, SerdeJson,
};
/// Validating instances in a custom in-memory JSON representation.
///
/// Implement [`Json`], [`Node`], [`Object`], [`Array`], and [`JsonNumber`](json::JsonNumber)
/// for your representation, then build validators with [`options_for`]. Schemas are always
/// `serde_json::Value`; only instances use the custom representation. [`SerdeJson`] is the
/// built-in representation behind [`validator_for`] and the crate-level convenience functions.
///
/// Enable the `jsonb` feature for `json::Jsonb`, which reads a Postgres `jsonb` value in
/// place. It takes the container bytes without the varlena header, so detoast first:
///
/// ```rust,ignore
/// let detoasted = unsafe { pgrx::pg_sys::pg_detoast_datum_packed(datum.cast_mut_ptr()) };
/// let bytes = unsafe { pgrx::varlena_to_byte_slice(detoasted) };
/// validator.is_valid(Jsonb::root(bytes))
/// ```
///
/// The slice lives until the memory context resets. The bytes are in the server's native byte
/// order, and keys and strings are read as UTF-8. An error's instance is built on first access;
/// past 128 levels of nesting it holds `null`, and `json::jsonb::take_pending_error` returns
/// the message.
///
/// Enable the `json-text` feature for `json::JsonText`, which validates JSON text without building
/// a `serde_json::Value`. `JsonText::parse` accepts exactly what `serde_json::from_slice` accepts,
/// returning its error otherwise, and a repeated key keeps its last value:
///
/// ```rust,ignore
/// let document = JsonText::parse(bytes)?;
/// validator.is_valid(document.root())
/// ```
///
/// The accessors are infallible, so every node must map to a JSON value: reject nodes with no
/// JSON meaning (tags, foreign objects) before validation, or track them on a side channel of
/// the representation.
///
/// # Example
///
/// ```rust
/// use std::borrow::Cow;
///
/// use jsonschema::{
///     json::{Array, Json, JsonNumber, Node, NodeIdentity, Object},
///     JsonType,
/// };
/// use serde_json::Value;
///
/// #[derive(Default)]
/// enum ToyValue {
///     #[default]
///     Null,
///     Boolean(bool),
///     Number(f64),
///     String(String),
///     Array(Vec<ToyValue>),
///     Object(Vec<(String, ToyValue)>),
/// }
///
/// struct ToyJson;
///
/// impl Json for ToyJson {
///     // A cheap-to-`Clone` handle; `&ToyValue` plays the role `&serde_json::Value` does
///     // for the built-in representation.
///     type Node<'a> = &'a ToyValue;
///     // Property names are prepared once at schema compile time.
///     type PreparedKey = String;
///     // Scratch storage for nodes made from property names (`propertyNames`).
///     type StringBuffer = ToyValue;
///
///     fn prepare_key(key: &str) -> String {
///         key.to_owned()
///     }
///
///     fn with_string_node<T>(
///         buffer: &mut ToyValue,
///         string: &str,
///         f: impl FnOnce(&ToyValue) -> T,
///     ) -> T {
///         *buffer = ToyValue::String(string.to_owned());
///         f(buffer)
///     }
/// }
///
/// struct ToyNumber(f64);
///
/// impl JsonNumber for ToyNumber {
///     fn as_u64(&self) -> Option<u64> {
///         (self.0.fract() == 0.0 && self.0 >= 0.0).then_some(self.0 as u64)
///     }
///     fn as_i64(&self) -> Option<i64> {
///         (self.0.fract() == 0.0).then_some(self.0 as i64)
///     }
///     fn as_f64(&self) -> Option<f64> {
///         Some(self.0)
///     }
///     fn as_str(&self) -> Cow<'_, str> {
///         Cow::Owned(self.0.to_string())
///     }
///     fn to_number(&self) -> Cow<'_, serde_json::Number> {
///         Cow::Owned(serde_json::Number::from_f64(self.0).expect("finite"))
///     }
/// }
///
/// impl<'a> Node<'a, ToyJson> for &'a ToyValue {
///     type Object = &'a [(String, ToyValue)];
///     type Array = &'a [ToyValue];
///     type Number = ToyNumber;
///
///     fn as_object(&self) -> Option<&'a [(String, ToyValue)]> {
///         match self {
///             ToyValue::Object(members) => Some(members),
///             _ => None,
///         }
///     }
///     fn as_array(&self) -> Option<&'a [ToyValue]> {
///         match self {
///             ToyValue::Array(items) => Some(items),
///             _ => None,
///         }
///     }
///     fn as_string(&self) -> Option<Cow<'a, str>> {
///         match self {
///             ToyValue::String(string) => Some(Cow::Borrowed(string)),
///             _ => None,
///         }
///     }
///     fn as_number(&self) -> Option<ToyNumber> {
///         match self {
///             ToyValue::Number(number) => Some(ToyNumber(*number)),
///             _ => None,
///         }
///     }
///     fn as_boolean(&self) -> Option<bool> {
///         match self {
///             ToyValue::Boolean(boolean) => Some(*boolean),
///             _ => None,
///         }
///     }
///     fn is_null(&self) -> bool {
///         matches!(self, ToyValue::Null)
///     }
///     fn json_type(&self) -> JsonType {
///         match self {
///             ToyValue::Null => JsonType::Null,
///             ToyValue::Boolean(_) => JsonType::Boolean,
///             ToyValue::Number(_) => JsonType::Number,
///             ToyValue::String(_) => JsonType::String,
///             ToyValue::Array(_) => JsonType::Array,
///             ToyValue::Object(_) => JsonType::Object,
///         }
///     }
///     // Cold paths only: error messages, `const`/`enum` comparisons, `uniqueItems`.
///     fn to_value(&self) -> Cow<'a, Value> {
///         Cow::Owned(match self {
///             ToyValue::Null => Value::Null,
///             ToyValue::Boolean(boolean) => Value::Bool(*boolean),
///             ToyValue::Number(number) => serde_json::Number::from_f64(*number)
///                 .map(Value::Number)
///                 .expect("finite"),
///             ToyValue::String(string) => Value::String(string.clone()),
///             ToyValue::Array(items) => Value::Array(
///                 items.iter().map(|item| item.to_value().into_owned()).collect(),
///             ),
///             ToyValue::Object(members) => Value::Object(
///                 members
///                     .iter()
///                     .map(|(name, value)| (name.clone(), value.to_value().into_owned()))
///                     .collect(),
///             ),
///         })
///     }
///     // Stable per live node; see the trait docs for the exact contract.
///     fn identity(&self) -> Option<NodeIdentity> {
///         Some(NodeIdentity::new(std::ptr::from_ref::<ToyValue>(*self) as usize))
///     }
/// }
///
/// impl<'a> Object<'a, ToyJson> for &'a [(String, ToyValue)] {
///     type Node = &'a ToyValue;
///     type MemberName = &'a str;
///     type MembersIter = ToyMembersIter<'a>;
///
///     fn len(&self) -> usize {
///         <[(String, ToyValue)]>::len(self)
///     }
///     fn get(&self, key: &String) -> Option<&'a ToyValue> {
///         self.iter().find(|(name, _)| name == key).map(|(_, value)| value)
///     }
///     fn members(&self) -> ToyMembersIter<'a> {
///         ToyMembersIter(self.iter())
///     }
/// }
///
/// struct ToyMembersIter<'a>(std::slice::Iter<'a, (String, ToyValue)>);
///
/// impl<'a> Iterator for ToyMembersIter<'a> {
///     type Item = (&'a str, &'a ToyValue);
///     fn next(&mut self) -> Option<Self::Item> {
///         self.0.next().map(|(name, value)| (name.as_str(), value))
///     }
/// }
///
/// impl<'a> Array<'a, ToyJson> for &'a [ToyValue] {
///     type Node = &'a ToyValue;
///     type ElementsIter = std::slice::Iter<'a, ToyValue>;
///
///     fn len(&self) -> usize {
///         <[ToyValue]>::len(self)
///     }
///     fn elements(&self) -> std::slice::Iter<'a, ToyValue> {
///         self.iter()
///     }
/// }
///
/// # fn main() -> Result<(), Box<dyn std::error::Error>> {
/// let schema = serde_json::json!({
///     "type": "object",
///     "properties": {"name": {"type": "string", "minLength": 2}},
///     "required": ["name"]
/// });
/// let validator = jsonschema::options_for::<ToyJson>().build(&schema)?;
/// # let _ = format!("{:?}", jsonschema::options_for::<ToyJson>());
///
/// let valid = ToyValue::Object(vec![("name".into(), ToyValue::String("bob".into()))]);
/// let invalid = ToyValue::Object(vec![]);
/// assert!(validator.is_valid(&valid));
/// let error = validator.validate(&invalid).expect_err("missing required");
/// assert_eq!(error.to_string(), "\"name\" is a required property");
/// # Ok(())
/// # }
/// ```
///
/// # Verifying an implementation
///
/// Enable the `conformance` feature, encode the `conformance::document()` JSON document in your
/// representation, and run `conformance::assert_conformance` on it; it checks the accessor
/// contract the validator relies on, including the subtle parts (code-point string lengths,
/// mathematical number equality, node identity stability).
///
/// # Custom keywords
///
/// [`Keyword`] is generic over the representation and operates on `F::Node` directly; register
/// implementations with [`ValidationOptions::with_keyword`](crate::ValidationOptions::with_keyword).
pub mod json {
    #[cfg(feature = "conformance")]
    pub use jsonschema_value::conformance;
    #[cfg(feature = "pyo3")]
    pub use jsonschema_value::{
        call_python, inspect, narrow_array, narrow_object, object_values, stock_enum_value, Pyo3,
    };
    pub use jsonschema_value::{
        cmp, unique, Array, Json, JsonNumber, Node, NodeIdentity, Object, SerdeJson,
    };
    #[cfg(feature = "jsonb")]
    pub use jsonschema_value::{jsonb, Jsonb, JsonbNode};
    #[cfg(feature = "magnus")]
    pub use jsonschema_value::{
        magnus_big_decimal_text, magnus_child, magnus_invalidate_members_cache, magnus_is_object,
        magnus_object_values, magnus_probe_root, magnus_string_node, magnus_take_pending_error,
        Magnus, MagnusPendingErrorScope, PendingError, RbNode,
    };
    #[cfg(feature = "json-text")]
    pub use jsonschema_value::{JsonText, JsonTextDocument, JsonTextNode};
}
mod http;
mod keywords;
mod memo;
#[cfg(all(feature = "macros", not(target_family = "wasm")))]
mod meta_codegen;
mod node;
mod options;
pub mod output;
pub mod paths;
pub(crate) mod properties;
pub(crate) mod regex;
mod retriever;
mod unfinished_matches;
pub mod types {
    pub use jsonschema_value::types::{JsonType, JsonTypeSet, JsonTypeSetIterator};
}
mod validator;

pub use canonical::CanonicalizationError;
pub use error::{
    ErrorIterator, MaskedValidationError, ValidationError, ValidationErrorParts, ValidationErrors,
};
pub use evaluation::{
    AnnotationEntry, ErrorEntry, Evaluation, FlagOutput, HierarchicalOutput, ListOutput,
    MaskedErrorEntry, OutputUnit, OutputUnitChildren,
};
pub use http::HttpOptions;
#[doc(inline)]
#[cfg(feature = "macros")]
pub use jsonschema_macros::validator;
pub use keywords::custom::Keyword;
pub use options::{
    EmailOptions, FancyRegex, PatternCache, PatternOptions, PatternSyntax, Regex, ValidationOptions,
};
pub use referencing::{
    uri, Draft, Error as ReferencingError, OpenApi, Registry, RegistryBuilder, Resource, Retrieve,
    Uri,
};
#[cfg(all(feature = "resolve-http", not(target_arch = "wasm32")))]
pub use retriever::{HttpRetriever, HttpRetrieverError};
pub use types::{JsonType, JsonTypeSet, JsonTypeSetIterator};
pub use validator::{ValidationContext, Validator, ValidatorMap};

#[cfg(feature = "resolve-async")]
pub use referencing::AsyncRetrieve;
#[cfg(all(
    feature = "resolve-http",
    feature = "resolve-async",
    not(target_arch = "wasm32")
))]
pub use retriever::AsyncHttpRetriever;

use serde_json::Value;

/// Whether `schema` accepts `instance`. The draft is detected from `$schema`.
///
/// # Examples
///
/// ```rust
/// use serde_json::json;
///
/// let schema = json!({"maxLength": 5});
/// let instance = json!("foo");
/// assert!(jsonschema::is_valid(&schema, &instance));
/// ```
///
/// # Panics
///
/// Panics if the schema is invalid or a reference cannot be resolved.
///
/// This function **must not** be called from within an async runtime if the schema contains
/// external references that require network requests, or it will panic when attempting to block.
/// Use `async_validator_for` for async contexts, or run this in a separate blocking thread
/// via `tokio::task::spawn_blocking`.
#[must_use]
#[inline]
pub fn is_valid(schema: &Value, instance: &Value) -> bool {
    validator_for(schema)
        .expect("Invalid schema")
        .is_valid(instance)
}

/// Validate `instance` against `schema` and return the first error if any. Draft is detected automatically.
///
/// # Examples
///
/// ```rust
/// use serde_json::json;
///
/// let schema = json!({"maxLength": 5});
/// let instance = json!("foo");
/// assert!(jsonschema::validate(&schema, &instance).is_ok());
/// ```
///
/// # Errors
///
/// Returns the first [`ValidationError`] encountered when `instance` violates `schema`.
///
/// # Panics
///
/// Panics if the schema is invalid or a reference cannot be resolved.
///
/// This function **must not** be called from within an async runtime if the schema contains
/// external references that require network requests, or it will panic when attempting to block.
/// Use `async_validator_for` for async contexts, or run this in a separate blocking thread
/// via `tokio::task::spawn_blocking`.
#[inline]
pub fn validate<'i>(schema: &Value, instance: &'i Value) -> Result<(), ValidationError<'i>> {
    validator_for(schema)
        .expect("Invalid schema")
        .validate(instance)
}

/// Evaluate `instance` against `schema` and return structured validation output. Draft is detected automatically.
///
/// Returns an [`Evaluation`] containing detailed validation results in JSON Schema Output v1 format,
/// including annotations and errors across the entire validation tree.
///
/// # Examples
///
/// ```rust
/// use serde_json::json;
///
/// let schema = json!({"type": "string", "minLength": 3});
/// let instance = json!("foo");
/// let evaluation = jsonschema::evaluate(&schema, &instance);
/// assert!(evaluation.flag().valid);
/// ```
///
/// # Panics
///
/// Panics if the schema is invalid or a reference cannot be resolved.
///
/// This function **must not** be called from within an async runtime if the schema contains
/// external references that require network requests, or it will panic when attempting to block.
/// Use `async_validator_for` for async contexts, or run this in a separate blocking thread
/// via `tokio::task::spawn_blocking`.
#[must_use]
#[inline]
pub fn evaluate(schema: &Value, instance: &Value) -> Evaluation {
    validator_for(schema)
        .expect("Invalid schema")
        .evaluate(instance)
}

/// Create a validator for the input schema with automatic draft detection and default options.
///
/// # Examples
///
/// ```rust
/// # fn main() -> Result<(), Box<dyn std::error::Error>> {
/// use serde_json::json;
///
/// let schema = json!({"minimum": 5});
/// let instance = json!(42);
///
/// let validator = jsonschema::validator_for(&schema)?;
/// assert!(validator.is_valid(&instance));
/// # Ok(())
/// # }
/// ```
///
/// # Errors
///
/// Returns an error if the schema is invalid or external references cannot be resolved.
///
/// # Panics
///
/// This function **must not** be called from within an async runtime if the schema contains
/// external references that require network requests, or it will panic when attempting to block.
/// Use `async_validator_for` for async contexts, or run this in a separate blocking thread
/// via `tokio::task::spawn_blocking`.
pub fn validator_for(schema: &Value) -> Result<Validator, ValidationError<'static>> {
    Validator::new(schema)
}

/// Create a [`ValidatorMap`] from the input schema using automatic draft detection and
/// default options.
///
/// Every reachable subschema is compiled eagerly. The root schema is always present
/// under the key `"#"`. Subschemas that fail to compile (e.g. unresolvable `$ref`) are
/// silently omitted.
///
/// # Examples
///
/// ```rust
/// # fn main() -> Result<(), Box<dyn std::error::Error>> {
/// use serde_json::json;
///
/// let schema = json!({
///     "$defs": {
///         "User": {"type": "object", "required": ["name"]}
///     }
/// });
///
/// let map = jsonschema::validator_map_for(&schema)?;
///
/// let user_validator = map.get("#/$defs/User").unwrap();
/// assert!(user_validator.is_valid(&json!({"name": "Alice"})));
/// assert!(!user_validator.is_valid(&json!({})));
/// # Ok(())
/// # }
/// ```
///
/// # Errors
///
/// Returns an error if the schema is invalid or external references cannot be resolved.
///
/// # Panics
///
/// This function **must not** be called from within an async runtime if the schema contains
/// external references that require network requests, or it will panic when attempting to block.
/// Use `async_validator_map_for` for async contexts, or run this in a separate blocking thread
/// via `tokio::task::spawn_blocking`.
pub fn validator_map_for(schema: &Value) -> Result<ValidatorMap, ValidationError<'static>> {
    options().build_map(schema)
}

/// Embed all external `$ref` and `$dynamicRef` targets into a draft-appropriate container,
/// producing a Compound Schema Document that validates identically to the original.
/// Draft 4/6/7 use `definitions`; Draft 2019-09/2020-12 use `$defs`.
/// A `$ref` stays as written, except one that names a resource by a URI other than its `$id`: it
/// points at that `$id`.
/// An embedded Draft 4, 6 or 7 document that is a `$ref` holds it, with the keywords beside it,
/// under `allOf`, and references to those keywords point there.
/// An embedded resource of another draft gets both `id` and `$id`, so the root's draft finds
/// it too, and a `$schema` that names its draft.
/// The root gets the base URI in the options as its `$id` when a reference needs it to resolve.
/// The custom meta-schemas that schemas in the bundle name in `$schema` are embedded too.
///
/// For custom resources or retrievers, use [`options()`] and call `.bundle()`.
///
/// # Errors
///
/// Returns an error if the meta-schema named in `$schema`, an `$id` against its base URI, or
/// an external reference cannot be resolved.
///
/// # Panics
///
/// This function **must not** be called from within an async runtime if the schema contains
/// external references that require network requests, or it will panic when attempting to block.
/// Use `async_options().bundle()` for async contexts, or run this in a separate blocking thread
/// via `tokio::task::spawn_blocking`.
///
/// # Examples
///
/// ```rust
/// use serde_json::json;
///
/// let schema = json!({"type": "string"});
/// let bundled = jsonschema::bundle(&schema).expect("bundling failed");
/// assert_eq!(bundled, schema); // no external refs, returned unchanged
/// ```
pub fn bundle(schema: &Value) -> Result<Value, ReferencingError> {
    options().bundle(schema)
}

/// Dereference a JSON Schema by recursively replacing all `$ref` values
/// with the schemas they point to.
///
/// Circular references are left in place as `$ref` strings.
///
/// For custom retriever, registry, draft, or base URI, use [`options()`] and call `.dereference()`.
///
/// # Errors
///
/// Returns an error if any `$ref` cannot be resolved (e.g. points to an
/// external URI not present in the schema and no retriever is available),
/// or if the output is too large or nested too deep.
///
/// # Example
///
/// ```rust
/// use serde_json::json;
///
/// let schema = json!({
///     "$defs": {"tag": {"type": "string"}},
///     "properties": {"name": {"$ref": "#/$defs/tag"}}
/// });
/// let result = jsonschema::dereference(&schema).expect("dereference failed");
/// assert_eq!(result["properties"]["name"]["type"], "string");
/// ```
pub fn dereference(schema: &Value) -> Result<Value, ReferencingError> {
    options().dereference(schema)
}

/// Bundle a JSON Schema into a Compound Schema Document,
/// using async retrieval for external references.
///
/// Async counterpart to [`bundle`]. For custom resources or retrievers,
/// use [`async_options()`] and call `.bundle()`.
///
/// # Errors
///
/// Returns an error if the meta-schema named in `$schema`, an `$id` against its base URI, or
/// an external reference cannot be resolved.
#[cfg(feature = "resolve-async")]
pub async fn async_bundle(schema: &Value) -> Result<Value, ReferencingError> {
    async_options().bundle(schema).await
}

/// Dereference a JSON Schema asynchronously.
///
/// Async counterpart to [`dereference`]. For custom resources or retrievers,
/// use [`async_options()`] and call `.dereference()`.
///
/// # Errors
///
/// Returns an error if any `$ref` cannot be resolved, or if the output is too large or nested too deep.
#[cfg(feature = "resolve-async")]
pub async fn async_dereference(schema: &Value) -> Result<Value, ReferencingError> {
    async_options().dereference(schema).await
}

/// Create a validator for the input schema with automatic draft detection and default options,
/// using non-blocking retrieval for external references.
///
/// This is the async counterpart to [`validator_for`]. Only construction is asynchronous;
/// validation is synchronous.
///
/// # Examples
///
/// ```rust
/// # async fn example() -> Result<(), Box<dyn std::error::Error>> {
/// use serde_json::json;
///
/// let schema = json!({
///     "type": "object",
///     "properties": {
///         "user": { "$ref": "https://example.com/user.json" }
///     }
/// });
///
/// let validator = jsonschema::async_validator_for(&schema).await?;
/// assert!(validator.is_valid(&json!({"user": {"name": "Alice"}})));
/// # Ok(())
/// # }
/// ```
///
/// # Errors
///
/// Returns an error if the schema is invalid or external references cannot be resolved.
#[cfg(feature = "resolve-async")]
pub async fn async_validator_for(schema: &Value) -> Result<Validator, ValidationError<'static>> {
    Validator::async_new(schema).await
}

/// Create a [`ValidatorMap`] from the input schema using async retrieval for external references.
///
/// Async counterpart to [`validator_map_for`]. Note that only construction is asynchronous —
/// validation itself is always synchronous.
///
/// # Examples
///
/// ```rust
/// # async fn example() -> Result<(), Box<dyn std::error::Error>> {
/// use serde_json::json;
///
/// let schema = json!({"$defs": {"User": {"type": "object", "required": ["name"]}}});
/// let map = jsonschema::async_validator_map_for(&schema).await?;
/// assert!(map["#/$defs/User"].is_valid(&json!({"name": "Bob"})));
/// # Ok(())
/// # }
/// ```
///
/// # Errors
///
/// Returns an error if the schema is invalid or external references cannot be resolved.
#[cfg(feature = "resolve-async")]
pub async fn async_validator_map_for(
    schema: &Value,
) -> Result<ValidatorMap, ValidationError<'static>> {
    async_options().build_map(schema).await
}

/// Reduce a JSON Schema to a normal form that accepts the same values.
///
/// Experimental: keyword coverage is incomplete and the API may change in minor releases.
///
/// Use [`canonical::options`](fn@canonical::options) to configure canonicalization.
///
/// A schema the canonical form cannot model exactly still succeeds, as a `Raw` result holding the
/// original document; see [Unsupported schemas](canonical#unsupported-schemas).
///
/// # Errors
///
/// Returns [`CanonicalizationError`] when the input is not a valid JSON Schema document or a reference cannot be resolved.
pub fn canonicalize(value: &Value) -> Result<canonical::CanonicalSchema, CanonicalizationError> {
    canonical::options().canonicalize(value)
}

/// Create a builder for configuring JSON Schema validation options.
///
/// If [`with_draft`](ValidationOptions::with_draft) is not called, the draft is
/// auto-detected from the schema's `$schema` field, as in [`validator_for`].
///
/// **Note:** [`ValidationOptions::build`] panics inside an async runtime when the schema has
/// references that need network requests; use `async_options` there.
///
/// # Examples
///
/// Basic usage with draft specification:
///
/// ```
/// # fn main() -> Result<(), Box<dyn std::error::Error>> {
/// use serde_json::json;
/// use jsonschema::Draft;
///
/// let schema = json!({"type": "string"});
/// let validator = jsonschema::options()
///     .with_draft(Draft::Draft7)
///     .build(&schema)?;
///
/// assert!(validator.is_valid(&json!("Hello")));
/// # Ok(())
/// # }
/// ```
///
/// Advanced configuration:
///
/// ```
/// # fn main() -> Result<(), Box<dyn std::error::Error>> {
/// use serde_json::json;
///
/// let schema = json!({"type": "string", "format": "custom"});
/// let validator = jsonschema::options()
///     .with_format("custom", |value| value.len() == 3)
///     .should_validate_formats(true)
///     .build(&schema)?;
///
/// assert!(validator.is_valid(&json!("abc")));
/// assert!(!validator.is_valid(&json!("abcd")));
/// # Ok(())
/// # }
/// ```
///
/// See [`ValidationOptions`] for all available configuration options.
#[must_use]
pub fn options<'i>() -> ValidationOptions<'i> {
    Validator::options()
}

/// Create a builder whose validators accept instances in the JSON representation `F`.
///
/// Same configuration surface as [`options()`]; `build` yields a `Validator<F>`.
#[must_use]
pub fn options_for<'i, F: Json>() -> ValidationOptions<'i, std::sync::Arc<dyn Retrieve>, F> {
    ValidationOptions::default()
}

/// Create a builder whose validators accept instances in the JSON representation `F`, with
/// async retrieval of external references.
///
/// Same configuration surface as [`async_options()`]; `build` yields a `Validator<F>`.
#[cfg(feature = "resolve-async")]
#[must_use]
pub fn async_options_for<'i, F: Json>(
) -> ValidationOptions<'i, std::sync::Arc<dyn AsyncRetrieve>, F> {
    ValidationOptions::default()
}

/// Create a builder whose validators retrieve external references with non-blocking I/O.
///
/// # Examples
///
/// Basic usage with external references:
///
/// ```rust
/// # async fn example() -> Result<(), Box<dyn std::error::Error>> {
/// use serde_json::json;
///
/// let schema = json!({
///     "$ref": "https://example.com/user.json"
/// });
///
/// let validator = jsonschema::async_options()
///     .build(&schema)
///     .await?;
///
/// assert!(validator.is_valid(&json!({"name": "Alice"})));
/// # Ok(())
/// # }
/// ```
///
/// Advanced configuration:
///
/// ```rust
/// # async fn example() -> Result<(), Box<dyn std::error::Error>> {
/// use serde_json::{Value, json};
/// use jsonschema::{Draft, AsyncRetrieve, Uri};
///
/// // Custom async retriever
/// struct MyRetriever;
///
/// #[cfg_attr(target_family = "wasm", async_trait::async_trait(?Send))]
/// #[cfg_attr(not(target_family = "wasm"), async_trait::async_trait)]
/// impl AsyncRetrieve for MyRetriever {
///     async fn retrieve(&self, uri: &Uri<String>) -> Result<Value, Box<dyn std::error::Error + Send + Sync>> {
///         // Custom retrieval logic
///         Ok(json!({}))
///     }
/// }
///
/// let schema = json!({
///     "$ref": "https://example.com/user.json"
/// });
/// let validator = jsonschema::async_options()
///     .with_draft(Draft::Draft202012)
///     .with_retriever(MyRetriever)
///     .build(&schema)
///     .await?;
/// # Ok(())
/// # }
/// ```
///
/// On `wasm` targets the trait is declared with `async_trait(?Send)`, and your implementation
/// must use it too.
///
/// See [`ValidationOptions`] for all available configuration options.
#[cfg(feature = "resolve-async")]
#[must_use]
pub fn async_options<'i>() -> ValidationOptions<'i, std::sync::Arc<dyn AsyncRetrieve>> {
    Validator::async_options()
}

/// Validating schema documents against their meta-schemas.
pub mod meta {
    use crate::{
        compiler::DEFAULT_BASE_URI, error::ValidationError, retriever::DefaultRetriever, Draft,
        Json, Node, Object, Registry, SerdeJson, Validator,
    };
    use referencing::{Retrieve, Uri, SPECIFICATIONS};
    use serde_json::Value;
    use std::{
        any::{Any, TypeId},
        borrow::Cow,
        iter,
        sync::{Arc, OnceLock, RwLock},
    };

    pub use validator_handle::MetaValidator;

    /// Meta-schema validators that read a schema held as a Python object.
    ///
    /// The bundled drafts are compiled in, so a schema already in Python form is checked without
    /// being converted to [`serde_json::Value`]. A `$schema` outside them is reached through
    /// [`is_valid_for`] / [`validate_for`] instead.
    ///
    /// Needs the `macros` feature; without it, use [`is_valid_for`] / [`validate_for`] with
    /// [`json::Pyo3`](crate::json::Pyo3).
    #[cfg(all(feature = "macros", feature = "pyo3", not(target_family = "wasm")))]
    pub mod pyo3 {
        use crate::Draft;
        use ::pyo3::{types::PyAny, Borrowed};

        pub use crate::meta_codegen::pyo3::{is_valid_fn, validate_fn, IsValidFn, ValidateFn};

        /// The draft whose meta-schema `schema` names in `$schema`.
        ///
        /// `Draft::Unknown` means a URI outside the bundled drafts, which [`is_valid_fn`] and
        /// [`validate_fn`] cannot check; no `$schema` gives Draft 2020-12.
        #[must_use]
        pub fn draft_of(schema: Borrowed<'_, '_, PyAny>) -> Draft {
            super::meta_cache::<crate::json::Pyo3>().draft_of(&schema)
        }
    }

    /// Meta-schema validators that read a schema held as a Ruby object.
    ///
    /// The bundled drafts are compiled in, so a schema already in Ruby form is checked without
    /// being converted to [`serde_json::Value`]. A `$schema` outside them is reached through
    /// [`is_valid_for`] / [`validate_for`] instead.
    ///
    /// Needs the `macros` feature; without it, use [`is_valid_for`] / [`validate_for`] with
    /// [`json::Magnus`](crate::json::Magnus).
    #[cfg(all(feature = "macros", feature = "magnus", not(target_family = "wasm")))]
    pub mod magnus {
        use crate::{json::RbNode, Draft};

        pub use crate::meta_codegen::magnus::{is_valid_fn, validate_fn, IsValidFn, ValidateFn};

        /// The draft whose meta-schema `schema` names in `$schema`.
        ///
        /// `Draft::Unknown` means a URI outside the bundled drafts, which [`is_valid_fn`] and
        /// [`validate_fn`] cannot check; no `$schema` gives Draft 2020-12.
        #[must_use]
        pub fn draft_of(schema: RbNode<'_>) -> Draft {
            super::meta_cache::<crate::json::Magnus>().draft_of(&schema)
        }
    }

    /// Create a meta-validation options builder.
    ///
    /// # Examples
    ///
    /// ```rust
    /// use serde_json::json;
    /// use jsonschema::{Registry, Resource};
    ///
    /// let custom_meta = Resource::from_contents(json!({
    ///     "$schema": "https://json-schema.org/draft/2020-12/schema",
    ///     "type": "object"
    /// }));
    ///
    /// let registry = Registry::new()
    ///     .add("http://example.com/meta", custom_meta)
    ///     .unwrap()
    ///     .prepare()
    ///     .unwrap();
    ///
    /// let schema = json!({
    ///     "$schema": "http://example.com/meta",
    ///     "type": "string"
    /// });
    ///
    /// assert!(jsonschema::meta::options()
    ///     .with_registry(&registry)
    ///     .is_valid(&schema));
    /// ```
    #[must_use]
    pub fn options<'a>() -> MetaSchemaOptions<'a> {
        MetaSchemaOptions::default()
    }

    /// Options for meta-schema validation.
    #[derive(Clone, Default)]
    pub struct MetaSchemaOptions<'a> {
        registry: Option<&'a Registry<'a>>,
    }

    impl<'a> MetaSchemaOptions<'a> {
        /// Use a registry for resolving custom meta-schemas.
        ///
        /// # Examples
        ///
        /// ```rust
        /// use serde_json::json;
        /// use jsonschema::{Registry, Resource};
        ///
        /// let custom_meta = Resource::from_contents(json!({
        ///     "$schema": "https://json-schema.org/draft/2020-12/schema",
        ///     "type": "object"
        /// }));
        ///
        /// let registry = Registry::new()
        ///     .add("http://example.com/meta", custom_meta)
        ///     .unwrap()
        ///     .prepare()
        ///     .unwrap();
        ///
        /// let options = jsonschema::meta::options()
        ///     .with_registry(&registry);
        /// ```
        #[must_use]
        pub fn with_registry(mut self, registry: &'a Registry<'a>) -> Self {
            self.registry = Some(registry);
            self
        }

        /// Check if a schema is valid according to its meta-schema.
        ///
        /// # Panics
        ///
        /// Panics if the meta-schema cannot be resolved.
        #[must_use]
        pub fn is_valid(&self, schema: &Value) -> bool {
            match try_meta_validator_for(schema, self.registry) {
                Ok(validator) => validator.is_valid(schema),
                Err(e) => panic!("Failed to resolve meta-schema: {e}"),
            }
        }

        /// Validate a schema according to its meta-schema.
        ///
        /// # Errors
        ///
        /// Returns [`ValidationError`] if the schema is invalid or if the meta-schema cannot be resolved.
        pub fn validate<'schema>(
            &self,
            schema: &'schema Value,
        ) -> Result<(), ValidationError<'schema>> {
            let validator = try_meta_validator_for(schema, self.registry)?;
            validator.validate(schema)
        }
    }

    mod validator_handle {
        use crate::{
            compiler::{split_by_draft, SchemaScan, SplitSchema, DEFAULT_BASE_URI},
            meta::{nested_drafts, validator_for_draft},
            Draft, ErrorIterator, Evaluation, Registry, SerdeJson, ValidationError, Validator,
        };
        use referencing::Retrieve;
        use serde_json::Value;
        use std::{borrow::Cow, iter, marker::PhantomData, ops::Deref, sync::Arc};

        /// Handle to a meta-schema [`Validator`].
        ///
        /// A subschema whose `$schema` leads to another draft is checked against the meta-schema of
        /// that draft, by the methods defined here.
        pub struct MetaValidator<'a> {
            inner: MetaValidatorInner<'a>,
            custom_meta_schemas: CustomMetaSchemas<'a>,
        }

        /// What tells the drafts that the custom meta-schemas of subschemas build on.
        enum CustomMetaSchemas<'a> {
            /// The registry made for the schema around, `None` when it needed none.
            Decided(Option<&'a Registry<'a>>),
            /// Only those embedded in the checked schema.
            Embedded,
            EmbeddedOrRegistry(&'a Registry<'a>),
            EmbeddedOrRetrieved {
                retriever: Arc<dyn Retrieve>,
                /// The base URI of the checked schema.
                base_uri: Option<String>,
            },
        }

        // Native builds borrow cached validators or own one built for a custom meta-schema; wasm
        // targets always own them because `Validator` does not implement `Sync` there.
        // Under `macros`, native builds dispatch to compile-time generated validators; the cached
        // runtime validator is resolved lazily by draft only for the `evaluate` path (`AsRef`).
        //
        // `single_draft` accepts the valid schemas in which no subschema names another draft, so
        // only a schema it rejects is searched for such subschemas.
        enum MetaValidatorInner<'a> {
            #[cfg(all(not(feature = "macros"), not(target_family = "wasm")))]
            Borrowed {
                validator: &'a Validator,
                single_draft: &'a Validator,
            },
            Owned(Box<Validator>, PhantomData<&'a Validator>),
            #[cfg(all(feature = "macros", not(target_family = "wasm")))]
            Generated {
                draft: Draft,
                validate_formats: bool,
                single_draft: fn(&Value) -> bool,
                validate: crate::meta_codegen::ValidateFn,
                iter_errors: crate::meta_codegen::IterErrorsFn,
            },
        }

        // `borrowed` is the only method using `'a`; it is absent on wasm and under `macros`.
        #[cfg_attr(
            any(target_family = "wasm", feature = "macros"),
            allow(clippy::elidable_lifetime_names)
        )]
        impl<'a> MetaValidator<'a> {
            fn new(inner: MetaValidatorInner<'a>) -> Self {
                Self {
                    inner,
                    custom_meta_schemas: CustomMetaSchemas::Embedded,
                }
            }

            pub(crate) fn with_registry(mut self, registry: &'a Registry<'a>) -> Self {
                self.custom_meta_schemas = CustomMetaSchemas::EmbeddedOrRegistry(registry);
                self
            }

            pub(crate) fn with_retriever(
                mut self,
                retriever: Arc<dyn Retrieve>,
                base_uri: Option<String>,
            ) -> Self {
                self.custom_meta_schemas = CustomMetaSchemas::EmbeddedOrRetrieved {
                    retriever,
                    base_uri,
                };
                self
            }

            /// The registry that tells the drafts of the subschemas of `schema`. A custom
            /// meta-schema that leads to no draft leaves its subschema in the draft around it.
            fn registry_for<'s>(&'s self, schema: &'s Value) -> Option<Cow<'s, Registry<'s>>> {
                let registry = match &self.custom_meta_schemas {
                    CustomMetaSchemas::Decided(registry) => return registry.map(Cow::Borrowed),
                    CustomMetaSchemas::EmbeddedOrRegistry(registry) => Some(*registry),
                    _ => None,
                };
                if !SchemaScan::of(schema).has_nested_custom_schema_keyword {
                    return registry.map(Cow::Borrowed);
                }
                let (retriever, base_uri) = match &self.custom_meta_schemas {
                    CustomMetaSchemas::EmbeddedOrRetrieved {
                        retriever,
                        base_uri,
                    } => (Some(retriever), base_uri.as_deref()),
                    _ => (None, None),
                };
                let base_uri = base_uri.unwrap_or(DEFAULT_BASE_URI);
                let draft = self.meta_draft();
                let resource = draft.create_resource_ref(schema);
                let mut builder = match registry {
                    Some(registry) => registry.add(base_uri, resource),
                    None => Registry::new().add(base_uri, resource),
                }
                .ok()?
                .draft(draft);
                if let Some(retriever) = retriever {
                    builder = builder.retriever(Arc::clone(retriever));
                }
                let declared = nested_drafts::custom_meta_schemas::<SerdeJson>(&schema);
                builder.prepare_drafts(declared).ok().map(Cow::Owned)
            }

            #[cfg(all(not(feature = "macros"), not(target_family = "wasm")))]
            pub(crate) fn borrowed(validator: &'a Validator, single_draft: &'a Validator) -> Self {
                Self::new(MetaValidatorInner::Borrowed {
                    validator,
                    single_draft,
                })
            }

            pub(crate) fn owned(validator: Validator) -> Self {
                Self::new(MetaValidatorInner::Owned(Box::new(validator), PhantomData))
            }

            #[cfg(all(feature = "macros", not(target_family = "wasm")))]
            pub(crate) fn generated(draft: Draft) -> Self {
                Self::new(MetaValidatorInner::Generated {
                    draft,
                    validate_formats: true,
                    single_draft: crate::meta_codegen::single_draft_fn(draft),
                    validate: crate::meta_codegen::validate_fn(draft),
                    iter_errors: crate::meta_codegen::iter_errors_fn(draft),
                })
            }

            #[cfg(all(feature = "macros", not(target_family = "wasm")))]
            pub(crate) fn generated_without_formats(draft: Draft) -> Self {
                Self::new(MetaValidatorInner::Generated {
                    draft,
                    validate_formats: false,
                    single_draft: crate::meta_codegen::single_draft_fn_without_formats(draft),
                    validate: crate::meta_codegen::validate_fn_without_formats(draft),
                    iter_errors: crate::meta_codegen::iter_errors_fn_without_formats(draft),
                })
            }

            /// Validate `schema` against the meta-schema, returning `true` if valid.
            #[must_use]
            pub fn is_valid(&self, schema: &Value) -> bool {
                if self.accepts_as_single_draft(schema) {
                    return true;
                }
                let registry = self.registry_for(schema);
                match self.split(schema, registry.as_deref()) {
                    None => self.is_valid_as_written(schema),
                    Some(split) => self
                        .validate_split(schema, &split, registry.as_deref())
                        .is_ok(),
                }
            }

            /// Validate `schema` against the meta-schema, returning the first error if any.
            ///
            /// # Errors
            ///
            /// Returns the first [`ValidationError`] describing why the schema violates the meta-schema.
            pub fn validate<'i>(&self, schema: &'i Value) -> Result<(), ValidationError<'i>> {
                if self.accepts_as_single_draft(schema) {
                    return Ok(());
                }
                let registry = self.registry_for(schema);
                match self.split(schema, registry.as_deref()) {
                    None => self.validate_as_written(schema),
                    Some(split) => self.validate_split(schema, &split, registry.as_deref()),
                }
            }

            /// Validate `schema` against the meta-schema, yielding every error.
            #[must_use]
            pub fn iter_errors<'i>(&'i self, schema: &'i Value) -> ErrorIterator<'i> {
                if self.accepts_as_single_draft(schema) {
                    return ErrorIterator::from_iterator(iter::empty());
                }
                let registry = self.registry_for(schema);
                let Some(split) = self.split(schema, registry.as_deref()) else {
                    return self.iter_errors_as_written(schema);
                };
                let mut errors = Vec::new();
                if self.validate_enclosing(schema, &split).is_err() {
                    errors.extend(
                        self.iter_errors_as_written(&split.enclosing)
                            .map(ValidationError::to_owned),
                    );
                }
                for nested in &split.nested {
                    errors.extend(
                        nested_validator(nested.draft, registry.as_deref())
                            .iter_errors(nested.contents)
                            .map(|error| {
                                error.to_owned().with_instance_path_prefix(&nested.location)
                            }),
                    );
                }
                ErrorIterator::from_iterator(errors.into_iter())
            }

            /// Evaluate `schema` against the meta-schema and expose structured output formats.
            ///
            /// The results for a subschema of another draft are further units below the root, at the
            /// location of that subschema.
            #[must_use]
            pub fn evaluate(&self, schema: &Value) -> Evaluation {
                let validator = self.as_ref();
                let registry = self.registry_for(schema);
                let Some(split) = self.split(schema, registry.as_deref()) else {
                    return validator.evaluate(schema);
                };
                let mut enclosing = validator.evaluate(&split.enclosing);
                if !enclosing.is_valid() && self.validate_enclosing(schema, &split).is_ok() {
                    enclosing = validator.evaluate(schema);
                }
                enclosing.with_parts(split.nested.into_iter().map(|nested| {
                    let evaluation = nested_validator(nested.draft, registry.as_deref())
                        .evaluate(nested.contents);
                    (nested.location, evaluation)
                }))
            }

            fn validate_split(
                &self,
                schema: &Value,
                split: &SplitSchema<'_>,
                registry: Option<&Registry<'_>>,
            ) -> Result<(), ValidationError<'static>> {
                self.validate_enclosing(schema, split)?;
                for nested in &split.nested {
                    nested_validator(nested.draft, registry)
                        .validate(nested.contents)
                        .map_err(|error| {
                            error.to_owned().with_instance_path_prefix(&nested.location)
                        })?;
                }
                Ok(())
            }

            fn validate_enclosing(
                &self,
                schema: &Value,
                split: &SplitSchema<'_>,
            ) -> Result<(), ValidationError<'static>> {
                // A custom meta-schema may require what a subschema replaced by `{}` declares.
                if self.accepts_as_single_draft(&split.enclosing)
                    || (matches!(self.inner, MetaValidatorInner::Owned(..))
                        && self.is_valid_as_written(schema))
                {
                    return Ok(());
                }
                self.validate_as_written(&split.enclosing)
                    .map_err(ValidationError::to_owned)
            }

            #[cfg_attr(target_family = "wasm", allow(unused_variables))]
            fn accepts_as_single_draft(&self, schema: &Value) -> bool {
                // A custom meta-schema in the registry may build on another draft
                let has_registry = matches!(
                    self.custom_meta_schemas,
                    CustomMetaSchemas::Decided(Some(_)) | CustomMetaSchemas::EmbeddedOrRegistry(_)
                );
                if has_registry && SchemaScan::of(schema).has_nested_schema_keyword {
                    return false;
                }
                match &self.inner {
                    #[cfg(all(feature = "macros", not(target_family = "wasm")))]
                    MetaValidatorInner::Generated { single_draft, .. } => single_draft(schema),
                    #[cfg(all(not(feature = "macros"), not(target_family = "wasm")))]
                    MetaValidatorInner::Borrowed { single_draft, .. } => {
                        single_draft.is_valid(schema)
                    }
                    MetaValidatorInner::Owned(..) => false,
                }
            }

            fn split<'i>(
                &self,
                schema: &'i Value,
                registry: Option<&Registry<'_>>,
            ) -> Option<SplitSchema<'i>> {
                split_by_draft(self.meta_draft(), schema, registry)
            }

            /// The draft of the meta-schema.
            fn meta_draft(&self) -> Draft {
                match &self.inner {
                    #[cfg(all(feature = "macros", not(target_family = "wasm")))]
                    MetaValidatorInner::Generated { draft, .. } => *draft,
                    _ => self.as_ref().draft(),
                }
            }

            fn is_valid_as_written(&self, schema: &Value) -> bool {
                match &self.inner {
                    #[cfg(all(feature = "macros", not(target_family = "wasm")))]
                    MetaValidatorInner::Generated { validate, .. } => validate(schema).is_ok(),
                    _ => self.as_ref().is_valid(schema),
                }
            }

            fn validate_as_written<'i>(
                &self,
                schema: &'i Value,
            ) -> Result<(), ValidationError<'i>> {
                match &self.inner {
                    #[cfg(all(feature = "macros", not(target_family = "wasm")))]
                    MetaValidatorInner::Generated { validate, .. } => validate(schema),
                    _ => self.as_ref().validate(schema),
                }
            }

            fn iter_errors_as_written<'i>(&'i self, schema: &'i Value) -> ErrorIterator<'i> {
                match &self.inner {
                    #[cfg(all(feature = "macros", not(target_family = "wasm")))]
                    MetaValidatorInner::Generated { iter_errors, .. } => iter_errors(schema),
                    _ => self.as_ref().iter_errors(schema),
                }
            }
        }

        fn nested_validator<'r>(
            draft: Draft,
            registry: Option<&'r Registry<'r>>,
        ) -> MetaValidator<'r> {
            let mut validator = validator_for_draft(draft);
            validator.custom_meta_schemas = CustomMetaSchemas::Decided(registry);
            validator
        }

        impl AsRef<Validator> for MetaValidator<'_> {
            fn as_ref(&self) -> &Validator {
                match &self.inner {
                    #[cfg(all(not(feature = "macros"), not(target_family = "wasm")))]
                    MetaValidatorInner::Borrowed { validator, .. } => validator,
                    MetaValidatorInner::Owned(validator, _) => validator,
                    // `evaluate` has no generated counterpart; fall back to the runtime validator.
                    #[cfg(all(feature = "macros", not(target_family = "wasm")))]
                    MetaValidatorInner::Generated {
                        draft,
                        validate_formats,
                        ..
                    } => crate::meta::validators::runtime_validator_for_draft(
                        *draft,
                        *validate_formats,
                    ),
                }
            }
        }

        impl Deref for MetaValidator<'_> {
            type Target = Validator;

            fn deref(&self) -> &Self::Target {
                self.as_ref()
            }
        }
    }

    pub(crate) mod validators {
        #[cfg(any(target_family = "wasm", feature = "macros"))]
        use crate::Draft;
        use crate::Validator;
        #[cfg(not(target_family = "wasm"))]
        use std::sync::LazyLock;

        fn build_validator(schema: &serde_json::Value) -> Validator {
            crate::options()
                .without_schema_validation()
                .build(schema)
                .expect("Meta-schema should be valid")
        }

        // Draft 4 to 7 assert `format` by default, and their meta-schemas name formats, such as
        // `regex` for `pattern`. These leave them unchecked, for a build that does not validate
        // formats.
        fn build_validator_without_formats(schema: &serde_json::Value) -> Validator {
            crate::options()
                .without_schema_validation()
                .should_validate_formats(false)
                .build(schema)
                .expect("Meta-schema should be valid")
        }

        #[cfg(not(target_family = "wasm"))]
        pub(crate) static DRAFT4_META_VALIDATOR_WITHOUT_FORMATS: LazyLock<Validator> =
            LazyLock::new(|| build_validator_without_formats(&referencing::meta::DRAFT4));
        #[cfg(not(target_family = "wasm"))]
        pub(crate) static DRAFT6_META_VALIDATOR_WITHOUT_FORMATS: LazyLock<Validator> =
            LazyLock::new(|| build_validator_without_formats(&referencing::meta::DRAFT6));
        #[cfg(not(target_family = "wasm"))]
        pub(crate) static DRAFT7_META_VALIDATOR_WITHOUT_FORMATS: LazyLock<Validator> =
            LazyLock::new(|| build_validator_without_formats(&referencing::meta::DRAFT7));

        #[cfg(target_family = "wasm")]
        pub(crate) fn meta_validator_without_formats(draft: Draft) -> Validator {
            build_validator_without_formats(match draft {
                Draft::Draft4 => &referencing::meta::DRAFT4,
                Draft::Draft6 => &referencing::meta::DRAFT6,
                _ => &referencing::meta::DRAFT7,
            })
        }

        #[cfg(not(target_family = "wasm"))]
        pub(crate) static DRAFT4_META_VALIDATOR: LazyLock<Validator> =
            LazyLock::new(|| build_validator(&referencing::meta::DRAFT4));
        #[cfg(target_family = "wasm")]
        pub(crate) fn draft4_meta_validator() -> Validator {
            build_validator(&referencing::meta::DRAFT4)
        }

        #[cfg(not(target_family = "wasm"))]
        pub(crate) static DRAFT6_META_VALIDATOR: LazyLock<Validator> =
            LazyLock::new(|| build_validator(&referencing::meta::DRAFT6));
        #[cfg(target_family = "wasm")]
        pub(crate) fn draft6_meta_validator() -> Validator {
            build_validator(&referencing::meta::DRAFT6)
        }

        #[cfg(not(target_family = "wasm"))]
        pub(crate) static DRAFT7_META_VALIDATOR: LazyLock<Validator> =
            LazyLock::new(|| build_validator(&referencing::meta::DRAFT7));
        #[cfg(target_family = "wasm")]
        pub(crate) fn draft7_meta_validator() -> Validator {
            build_validator(&referencing::meta::DRAFT7)
        }

        #[cfg(all(not(feature = "macros"), not(target_family = "wasm")))]
        pub(crate) mod single_draft {
            use super::{build_validator, build_validator_without_formats};
            use crate::{meta::single_draft, Validator};
            use std::sync::LazyLock;

            pub(crate) static DRAFT4: LazyLock<Validator> =
                LazyLock::new(|| build_validator(&single_draft::DRAFT4));
            pub(crate) static DRAFT6: LazyLock<Validator> =
                LazyLock::new(|| build_validator(&single_draft::DRAFT6));
            pub(crate) static DRAFT7: LazyLock<Validator> =
                LazyLock::new(|| build_validator(&single_draft::DRAFT7));
            pub(crate) static DRAFT201909: LazyLock<Validator> =
                LazyLock::new(|| build_validator(&single_draft::DRAFT201909));
            pub(crate) static DRAFT202012: LazyLock<Validator> =
                LazyLock::new(|| build_validator(&single_draft::DRAFT202012));
            pub(crate) static DRAFT4_WITHOUT_FORMATS: LazyLock<Validator> =
                LazyLock::new(|| build_validator_without_formats(&single_draft::DRAFT4));
            pub(crate) static DRAFT6_WITHOUT_FORMATS: LazyLock<Validator> =
                LazyLock::new(|| build_validator_without_formats(&single_draft::DRAFT6));
            pub(crate) static DRAFT7_WITHOUT_FORMATS: LazyLock<Validator> =
                LazyLock::new(|| build_validator_without_formats(&single_draft::DRAFT7));
        }

        #[cfg(not(target_family = "wasm"))]
        pub(crate) static DRAFT201909_META_VALIDATOR: LazyLock<Validator> =
            LazyLock::new(|| build_validator(&referencing::meta::DRAFT201909));
        #[cfg(target_family = "wasm")]
        pub(crate) fn draft201909_meta_validator() -> Validator {
            build_validator(&referencing::meta::DRAFT201909)
        }

        #[cfg(not(target_family = "wasm"))]
        pub(crate) static DRAFT202012_META_VALIDATOR: LazyLock<Validator> =
            LazyLock::new(|| build_validator(&referencing::meta::DRAFT202012));
        #[cfg(target_family = "wasm")]
        pub(crate) fn draft202012_meta_validator() -> Validator {
            build_validator(&referencing::meta::DRAFT202012)
        }

        // Backs `evaluate` and the other `Deref` methods of a generated meta validator.
        #[cfg(all(feature = "macros", not(target_family = "wasm")))]
        pub(crate) fn runtime_validator_for_draft(
            draft: Draft,
            validate_formats: bool,
        ) -> &'static Validator {
            match draft {
                Draft::Draft4 if !validate_formats => &DRAFT4_META_VALIDATOR_WITHOUT_FORMATS,
                Draft::Draft6 if !validate_formats => &DRAFT6_META_VALIDATOR_WITHOUT_FORMATS,
                Draft::Draft7 if !validate_formats => &DRAFT7_META_VALIDATOR_WITHOUT_FORMATS,
                Draft::Draft4 => &DRAFT4_META_VALIDATOR,
                Draft::Draft6 => &DRAFT6_META_VALIDATOR,
                Draft::Draft7 => &DRAFT7_META_VALIDATOR,
                Draft::Draft201909 => &DRAFT201909_META_VALIDATOR,
                _ => &DRAFT202012_META_VALIDATOR,
            }
        }
    }

    pub(crate) fn validator_for_draft(draft: Draft) -> MetaValidator<'static> {
        #[cfg(all(feature = "macros", not(target_family = "wasm")))]
        {
            MetaValidator::generated(draft)
        }
        #[cfg(all(not(feature = "macros"), not(target_family = "wasm")))]
        {
            let (validator, single_draft): (&'static Validator, &'static Validator) = match draft {
                Draft::Draft4 => (
                    &validators::DRAFT4_META_VALIDATOR,
                    &validators::single_draft::DRAFT4,
                ),
                Draft::Draft6 => (
                    &validators::DRAFT6_META_VALIDATOR,
                    &validators::single_draft::DRAFT6,
                ),
                Draft::Draft7 => (
                    &validators::DRAFT7_META_VALIDATOR,
                    &validators::single_draft::DRAFT7,
                ),
                Draft::Draft201909 => (
                    &validators::DRAFT201909_META_VALIDATOR,
                    &validators::single_draft::DRAFT201909,
                ),
                // Draft202012, Unknown, or any future draft variants
                _ => (
                    &validators::DRAFT202012_META_VALIDATOR,
                    &validators::single_draft::DRAFT202012,
                ),
            };
            MetaValidator::borrowed(validator, single_draft)
        }
        #[cfg(target_family = "wasm")]
        {
            let validator = match draft {
                Draft::Draft4 => validators::draft4_meta_validator(),
                Draft::Draft6 => validators::draft6_meta_validator(),
                Draft::Draft7 => validators::draft7_meta_validator(),
                Draft::Draft201909 => validators::draft201909_meta_validator(),
                // Draft202012, Unknown, or any future draft variants
                _ => validators::draft202012_meta_validator(),
            };
            MetaValidator::owned(validator)
        }
    }

    /// The meta-schema validator of `draft` with its `format`s unchecked. Draft 2019-09 and later
    /// do not assert `format` by default, so their validators are the usual ones.
    pub(crate) fn validator_for_draft_without_formats(draft: Draft) -> MetaValidator<'static> {
        if !matches!(draft, Draft::Draft4 | Draft::Draft6 | Draft::Draft7) {
            return validator_for_draft(draft);
        }
        #[cfg(all(feature = "macros", not(target_family = "wasm")))]
        {
            MetaValidator::generated_without_formats(draft)
        }
        #[cfg(all(not(feature = "macros"), not(target_family = "wasm")))]
        {
            let (validator, single_draft): (&'static Validator, &'static Validator) = match draft {
                Draft::Draft4 => (
                    &validators::DRAFT4_META_VALIDATOR_WITHOUT_FORMATS,
                    &validators::single_draft::DRAFT4_WITHOUT_FORMATS,
                ),
                Draft::Draft6 => (
                    &validators::DRAFT6_META_VALIDATOR_WITHOUT_FORMATS,
                    &validators::single_draft::DRAFT6_WITHOUT_FORMATS,
                ),
                _ => (
                    &validators::DRAFT7_META_VALIDATOR_WITHOUT_FORMATS,
                    &validators::single_draft::DRAFT7_WITHOUT_FORMATS,
                ),
            };
            MetaValidator::borrowed(validator, single_draft)
        }
        #[cfg(target_family = "wasm")]
        {
            MetaValidator::owned(validators::meta_validator_without_formats(draft))
        }
    }

    /// Whether its meta-schema accepts `schema`. The draft is detected from `$schema`.
    ///
    /// # Examples
    ///
    /// ```rust
    /// use serde_json::json;
    ///
    /// let schema = json!({
    ///     "type": "string",
    ///     "maxLength": 5
    /// });
    /// assert!(jsonschema::meta::is_valid(&schema));
    /// ```
    ///
    /// # Panics
    ///
    /// Panics if the meta-schema cannot be resolved.
    ///
    /// # Note
    ///
    /// A custom `$schema` is fetched with the default retriever; to provide the meta-schema
    /// yourself, use [`meta::options().with_registry(...)`](crate::meta::options).
    #[must_use]
    pub fn is_valid(schema: &Value) -> bool {
        match try_meta_validator_for(schema, None) {
            Ok(validator) => validator.is_valid(schema),
            Err(error) => panic!("Failed to resolve meta-schema: {error}"),
        }
    }
    /// Validate a JSON Schema document against its meta-schema and return the first error if any.
    /// Draft version is detected automatically.
    ///
    /// # Examples
    ///
    /// ```rust
    /// use serde_json::json;
    ///
    /// let schema = json!({
    ///     "type": "string",
    ///     "maxLength": 5
    /// });
    /// assert!(jsonschema::meta::validate(&schema).is_ok());
    ///
    /// // Invalid schema
    /// let invalid_schema = json!({
    ///     "type": "invalid_type"
    /// });
    /// assert!(jsonschema::meta::validate(&invalid_schema).is_err());
    /// ```
    ///
    /// # Errors
    ///
    /// Returns the first [`ValidationError`] describing why the schema violates the detected
    /// meta-schema, or an error if the meta-schema cannot be resolved.
    ///
    /// # Note
    ///
    /// A custom `$schema` is fetched with the default retriever; to provide the meta-schema
    /// yourself, use [`meta::options().with_registry(...)`](crate::meta::options).
    pub fn validate(schema: &Value) -> Result<(), ValidationError<'_>> {
        let validator = try_meta_validator_for(schema, None)?;
        validator.validate(schema)
    }

    /// Build a validator for a JSON Schema's meta-schema.
    /// Draft version is detected automatically.
    ///
    /// Returns a [`MetaValidator`] that can be used to validate the schema or access
    /// structured validation output via the evaluate API.
    ///
    /// # Examples
    ///
    /// ```rust
    /// use serde_json::json;
    ///
    /// let schema = json!({
    ///     "type": "string",
    ///     "maxLength": 5
    /// });
    ///
    /// let validator = jsonschema::meta::validator_for(&schema)
    ///     .expect("Valid meta-schema");
    ///
    /// // Use evaluate API for structured output
    /// let evaluation = validator.evaluate(&schema);
    /// assert!(evaluation.flag().valid);
    /// ```
    ///
    /// # Errors
    ///
    /// Returns [`ValidationError`] if the meta-schema cannot be resolved or built.
    ///
    /// # Note
    ///
    /// A custom `$schema` is fetched with the default retriever; to provide the meta-schema
    /// yourself, use [`meta::options().with_registry(...)`](crate::meta::options).
    pub fn validator_for(
        schema: &Value,
    ) -> Result<MetaValidator<'static>, ValidationError<'static>> {
        try_meta_validator_for(schema, None)
    }

    /// Validate a schema document held in a custom JSON representation ([`json`](crate::json))
    /// against its meta-schema.
    /// Draft version is detected automatically.
    ///
    /// # Errors
    ///
    /// Returns the first [`ValidationError`], or a referencing error if the meta-schema cannot be
    /// resolved.
    ///
    /// # Panics
    ///
    /// Panics if a bundled meta-schema fails to build.
    pub fn validate_for<F: Json>(schema: F::Node<'_>) -> Result<(), ValidationError<'_>> {
        validate_from::<F>(schema, DefaultRetriever, false)
    }

    /// [`validate_for`] with a retriever for the meta-schemas outside the bundled drafts.
    #[doc(hidden)]
    pub fn validate_for_with_retriever<F: Json>(
        schema: F::Node<'_>,
        retriever: impl Retrieve + 'static,
    ) -> Result<(), ValidationError<'_>> {
        validate_from::<F>(schema, retriever, true)
    }

    fn validate_from<F: Json>(
        schema: F::Node<'_>,
        retriever: impl Retrieve + 'static,
        retrieves_for_subschemas: bool,
    ) -> Result<(), ValidationError<'_>> {
        if accepts_as_single_draft::<F>(&schema) {
            return Ok(());
        }
        match checker_for::<F>(&schema, retriever, retrieves_for_subschemas)? {
            Checker::OfDraft(validator) => validator.validate(schema),
            Checker::Custom(validator) => validator.validate(schema),
            Checker::BySubschema(validator) => validator
                .validate(&schema.to_value())
                .map_err(ValidationError::to_owned),
        }
    }

    fn accepts_as_single_draft<F: Json>(schema: &F::Node<'_>) -> bool {
        let cache = meta_cache::<F>();
        let draft = cache.draft_of(schema);
        draft != Draft::Unknown && cache.single_draft_validator(draft).is_valid(schema.clone())
    }

    /// Checks a schema held as `F`.
    enum Checker<F: Json> {
        OfDraft(&'static Validator<F>),
        Custom(Box<Validator<F>>),
        /// Checks each subschema by its own `$schema`, on the schema converted to a [`Value`].
        BySubschema(MetaValidator<'static>),
    }

    /// With `retrieves_for_subschemas`, a schema in a bundled draft has the custom meta-schemas of
    /// its subschemas retrieved too.
    fn checker_for<F: Json>(
        schema: &F::Node<'_>,
        retriever: impl Retrieve + 'static,
        retrieves_for_subschemas: bool,
    ) -> Result<Checker<F>, ValidationError<'static>> {
        let cache = meta_cache::<F>();
        let draft = cache.draft_of(schema);
        if draft != Draft::Unknown {
            let names_custom = nested_drafts::named::<F>(schema, draft, None);
            return Ok(if names_custom && retrieves_for_subschemas {
                Checker::BySubschema(
                    validator_for_draft(draft).with_retriever(Arc::new(retriever), None),
                )
            } else if nested_drafts::present::<F>(schema, draft)
                || (names_custom && nested_drafts::has_identifier::<F>(schema))
            {
                Checker::BySubschema(validator_for_draft(draft))
            } else {
                Checker::OfDraft(cache.validator(draft))
            });
        }
        let uri = cache.custom_meta_schema_uri(schema);
        let retriever = embedded_or_retrieved::<F>(schema, None, Arc::new(retriever))?;
        let validator = fetched_meta_validator::<F>(&uri, None, &retriever)?;
        if !nested_drafts::named::<F>(schema, validator.draft(), Some(&uri)) {
            return Ok(Checker::Custom(Box::new(validator)));
        }
        let validator = fetched_meta_validator(&uri, None, &retriever)?;
        Ok(Checker::BySubschema(
            MetaValidator::owned(validator).with_retriever(retriever, None),
        ))
    }

    /// Check a schema document held in a custom JSON representation against its meta-schema.
    /// Draft version is detected automatically.
    ///
    /// # Errors
    ///
    /// Returns a referencing error if the meta-schema cannot be resolved.
    ///
    /// # Panics
    ///
    /// Panics if a bundled meta-schema fails to build.
    pub fn is_valid_for<F: Json>(schema: F::Node<'_>) -> Result<bool, ValidationError<'static>> {
        is_valid_from::<F>(schema, DefaultRetriever, false)
    }

    /// [`is_valid_for`] with a retriever for the meta-schemas outside the bundled drafts.
    #[doc(hidden)]
    pub fn is_valid_for_with_retriever<F: Json>(
        schema: F::Node<'_>,
        retriever: impl Retrieve + 'static,
    ) -> Result<bool, ValidationError<'static>> {
        is_valid_from::<F>(schema, retriever, true)
    }

    /// [`validate_from`] without the error.
    fn is_valid_from<F: Json>(
        schema: F::Node<'_>,
        retriever: impl Retrieve + 'static,
        retrieves_for_subschemas: bool,
    ) -> Result<bool, ValidationError<'static>> {
        if accepts_as_single_draft::<F>(&schema) {
            return Ok(true);
        }
        let checker = checker_for::<F>(&schema, retriever, retrieves_for_subschemas)?;
        Ok(match checker {
            Checker::OfDraft(validator) => validator.is_valid(schema),
            Checker::Custom(validator) => validator.is_valid(schema),
            Checker::BySubschema(validator) => validator.is_valid(&schema.to_value()),
        })
    }

    /// Finds what is embedded in `schema`, and asks `retriever` for the rest.
    struct EmbeddedOrRetrieved {
        schema: Value,
        base_uri: Uri<String>,
        retriever: Arc<dyn Retrieve>,
    }

    // A retriever is `Send + Sync` on every other target
    #[cfg_attr(target_family = "wasm", allow(clippy::arc_with_non_send_sync))]
    fn embedded_or_retrieved<F: Json>(
        schema: &F::Node<'_>,
        base_uri: Option<&str>,
        retriever: Arc<dyn Retrieve>,
    ) -> Result<Arc<dyn Retrieve>, referencing::Error> {
        if !nested_drafts::has_identifier::<F>(schema) {
            return Ok(retriever);
        }
        Ok(Arc::new(EmbeddedOrRetrieved {
            schema: schema.to_value().into_owned(),
            base_uri: referencing::uri::from_str(base_uri.unwrap_or(DEFAULT_BASE_URI))?,
            retriever,
        }))
    }

    impl Retrieve for EmbeddedOrRetrieved {
        fn retrieve(
            &self,
            uri: &Uri<String>,
        ) -> Result<Value, Box<dyn std::error::Error + Send + Sync>> {
            let Some(embedded) = Registry::embedded_resource(&self.schema, &self.base_uri, uri)
            else {
                return self.retriever.retrieve(uri);
            };
            let mut embedded = embedded.clone();
            if let Some(keywords) = embedded.as_object_mut() {
                // `uri` already includes the identifier
                keywords.retain(|keyword, _| !matches!(keyword.as_str(), "$id" | "id"));
            }
            Ok(embedded)
        }
    }

    /// Meta-schemas outside the bundled drafts are resolved through the `$schema` chain.
    fn fetched_meta_validator<F: Json>(
        uri: &str,
        registry: Option<&Registry<'_>>,
        retriever: &Arc<dyn Retrieve>,
    ) -> Result<Validator<F>, ValidationError<'static>> {
        let builder = match registry {
            Some(registry) => registry.extend(iter::empty::<(&str, Value)>())?,
            None => Registry::new(),
        };
        let registry = builder
            .retriever(Arc::clone(retriever))
            .reference(meta_schema_document(uri)?)
            .prepare()
            .map_err(|error| match why_not_retrieved(&error, retriever) {
                Some(reason) => reason,
                None => error,
            })?;
        custom_meta_validator(uri, &registry)
    }

    /// The error of `retriever` for the meta-schema that `error` reports as unknown.
    fn why_not_retrieved(
        error: &referencing::Error,
        retriever: &Arc<dyn Retrieve>,
    ) -> Option<referencing::Error> {
        let referencing::Error::UnknownSpecification { specification } = error else {
            return None;
        };
        let reason = retriever
            .retrieve(&meta_schema_document(specification).ok()?)
            .err()?;
        Some(referencing::Error::unretrievable(specification, reason))
    }

    /// The validator of the meta-schema at `uri`, which `registry` holds or is part of a draft.
    fn custom_meta_validator<F: Json>(
        uri: &str,
        registry: &Registry<'_>,
    ) -> Result<Validator<F>, ValidationError<'static>> {
        let (meta_schema, draft) = resolve_meta_schema(uri, registry)?;
        crate::options_for::<F>()
            .with_draft(draft)
            // Relative references in the meta-schema resolve against it
            .with_base_uri(document_uri(uri))
            .without_schema_validation()
            .with_registry(registry)
            .build(&meta_schema)
    }

    /// A `Validator<F>` only accepts nodes of the representation it was built for, so meta-schema
    /// state is shared per `F` rather than globally.
    struct MetaCache<F: Json> {
        schema_key: F::PreparedKey,
        validators: [OnceLock<Validator<F>>; 5],
        /// Accept the valid schemas in which no subschema names another draft.
        single_draft_validators: [OnceLock<Validator<F>>; 5],
    }

    impl<F: Json> MetaCache<F> {
        fn meta_schema_uri<'a>(&self, schema: &F::Node<'a>) -> Option<Cow<'a, str>> {
            schema.as_object()?.get(&self.schema_key)?.as_string()
        }

        /// The `$schema` of a schema whose draft is unknown.
        fn custom_meta_schema_uri(&self, schema: &F::Node<'_>) -> String {
            self.meta_schema_uri(schema)
                .expect("`$schema` must exist when draft is Unknown")
                .into_owned()
        }

        fn draft_of(&self, schema: &F::Node<'_>) -> Draft {
            self.meta_schema_uri(schema)
                .map_or_else(Draft::default, |uri| Draft::from_schema_uri(&uri))
        }

        fn validator(&self, draft: Draft) -> &Validator<F> {
            let (index, meta_schema) = match draft {
                Draft::Draft4 => (0, &referencing::meta::DRAFT4),
                Draft::Draft6 => (1, &referencing::meta::DRAFT6),
                Draft::Draft7 => (2, &referencing::meta::DRAFT7),
                Draft::Draft201909 => (3, &referencing::meta::DRAFT201909),
                // Draft202012, Unknown, or any future draft variants
                _ => (4, &referencing::meta::DRAFT202012),
            };
            self.validators[index].get_or_init(|| Self::build(meta_schema))
        }

        fn single_draft_validator(&self, draft: Draft) -> &Validator<F> {
            let (index, meta_schema) = match draft {
                Draft::Draft4 => (0, &single_draft::DRAFT4),
                Draft::Draft6 => (1, &single_draft::DRAFT6),
                Draft::Draft7 => (2, &single_draft::DRAFT7),
                Draft::Draft201909 => (3, &single_draft::DRAFT201909),
                // Draft202012, Unknown, or any future draft variants
                _ => (4, &single_draft::DRAFT202012),
            };
            self.single_draft_validators[index].get_or_init(|| Self::build(meta_schema))
        }

        fn build(meta_schema: &Value) -> Validator<F> {
            crate::options_for::<F>()
                .without_schema_validation()
                .build(meta_schema)
                .expect("Meta-schema should be valid")
        }
    }

    /// Meta-schemas that accept what the bundled ones accept if no subschema names another draft in
    /// `$schema`.
    mod single_draft {
        use serde_json::Value;
        use std::sync::LazyLock;

        fn parse(meta_schema: &[u8]) -> Value {
            serde_json::from_slice(meta_schema).expect("Meta-schema should be valid JSON")
        }

        pub(crate) static DRAFT4: LazyLock<Value> =
            LazyLock::new(|| parse(include_bytes!("../metaschemas/single-draft/draft4.json")));
        pub(crate) static DRAFT6: LazyLock<Value> =
            LazyLock::new(|| parse(include_bytes!("../metaschemas/single-draft/draft6.json")));
        pub(crate) static DRAFT7: LazyLock<Value> =
            LazyLock::new(|| parse(include_bytes!("../metaschemas/single-draft/draft7.json")));
        pub(crate) static DRAFT201909: LazyLock<Value> = LazyLock::new(|| {
            parse(include_bytes!(
                "../metaschemas/single-draft/draft2019-09.json"
            ))
        });
        pub(crate) static DRAFT202012: LazyLock<Value> = LazyLock::new(|| {
            parse(include_bytes!(
                "../metaschemas/single-draft/draft2020-12.json"
            ))
        });
    }

    /// The search for subschemas of another draft in a schema that is not a [`Value`].
    pub(crate) mod nested_drafts {
        use crate::{
            json::{Array, Json, Node, Object},
            Draft,
        };
        use ahash::AHashSet;
        use std::collections::BTreeSet;

        /// Whether a subschema of `schema` names a bundled draft other than `draft`.
        pub(crate) fn present<F: Json>(schema: &F::Node<'_>, draft: Draft) -> bool {
            any_meta_schema::<F>(schema, |uri| {
                let named = Draft::from_schema_uri(uri);
                named != draft && named != Draft::Unknown
            })
        }

        /// Whether a subschema of `schema` names a meta-schema other than that of `draft` and
        /// `custom`, the `$schema` of `schema` itself.
        pub(crate) fn named<F: Json>(
            schema: &F::Node<'_>,
            draft: Draft,
            custom: Option<&str>,
        ) -> bool {
            any_meta_schema::<F>(schema, |uri| {
                custom != Some(uri) && Draft::from_schema_uri(uri) != draft
            })
        }

        /// Whether a subschema of `schema` has an identifier.
        pub(crate) fn has_identifier<F: Json>(schema: &F::Node<'_>) -> bool {
            any_subschema::<F>(schema, |keyword, _| matches!(keyword, "$id" | "id"))
        }

        /// The custom meta-schemas that the subschemas of `schema` name.
        pub(crate) fn custom_meta_schemas<F: Json>(schema: &F::Node<'_>) -> BTreeSet<String> {
            let mut uris = BTreeSet::new();
            any_meta_schema::<F>(schema, |uri| {
                if Draft::from_schema_uri(uri) == Draft::Unknown && !uris.contains(uri) {
                    uris.insert(uri.to_owned());
                }
                false
            });
            uris
        }

        /// Whether `matches` accepts the `$schema` of a subschema of `schema`.
        fn any_meta_schema<F: Json>(
            schema: &F::Node<'_>,
            mut matches: impl FnMut(&str) -> bool,
        ) -> bool {
            any_subschema::<F>(schema, |keyword, uri| keyword == "$schema" && matches(uri))
        }

        /// Whether `matches` accepts a keyword of a subschema of `schema` and its value, a string.
        ///
        /// Covers the keywords of every draft and reads no other values, which a representation
        /// may be unable to give a JSON form.
        fn any_subschema<F: Json>(
            schema: &F::Node<'_>,
            mut matches: impl FnMut(&str, &str) -> bool,
        ) -> bool {
            let Some(root) = schema.as_object() else {
                return false;
            };
            let mut subschemas = Vec::new();
            add_subschemas::<F>(&root, &mut subschemas);
            let mut visited = AHashSet::new();
            while let Some(subschema) = subschemas.pop() {
                let Some(object) = subschema.as_object() else {
                    continue;
                };
                if !F::ACYCLIC
                    && subschema
                        .container_identity()
                        .is_some_and(|identity| !visited.insert(identity))
                {
                    continue;
                }
                // An identifier or `$schema`
                let matched = object
                    .members()
                    .filter(|(name, _)| matches!(name.as_ref(), "$schema" | "$id" | "id"))
                    .any(|(name, uri)| {
                        uri.as_string()
                            .is_some_and(|uri| matches(name.as_ref(), &uri))
                    });
                if matched {
                    return true;
                }
                add_subschemas::<F>(&object, &mut subschemas);
            }
            false
        }

        fn add_subschemas<'a, F: Json>(
            schema: &<F::Node<'a> as Node<'a, F>>::Object,
            subschemas: &mut Vec<F::Node<'a>>,
        ) {
            for (keyword, value) in schema.members() {
                match keyword.as_ref() {
                    "$defs" | "definitions" | "dependencies" | "dependentSchemas"
                    | "patternProperties" | "properties" => {
                        if let Some(object) = value.as_object() {
                            subschemas.extend(object.members().map(|(_, subschema)| subschema));
                        }
                    }
                    "additionalItems"
                    | "additionalProperties"
                    | "allOf"
                    | "anyOf"
                    | "contains"
                    | "contentSchema"
                    | "else"
                    | "if"
                    | "items"
                    | "not"
                    | "oneOf"
                    | "prefixItems"
                    | "propertyNames"
                    | "then"
                    | "unevaluatedItems"
                    | "unevaluatedProperties" => match value.as_array() {
                        Some(array) => subschemas.extend(array.elements()),
                        None => subschemas.push(value),
                    },
                    _ => {}
                }
            }
        }
    }

    /// Statics cannot be generic over `F`, so entries are found by type. There is one per
    /// representation reaching this code, which a linear scan covers.
    fn meta_cache<F: Json>() -> &'static MetaCache<F> {
        static CACHE: RwLock<Vec<(TypeId, &'static (dyn Any + Send + Sync))>> =
            RwLock::new(Vec::new());

        fn find<F: Json>(
            entries: &[(TypeId, &'static (dyn Any + Send + Sync))],
        ) -> Option<&'static MetaCache<F>> {
            let type_id = TypeId::of::<F>();
            entries.iter().find(|(id, _)| *id == type_id).map(|(_, e)| {
                e.downcast_ref()
                    .expect("Entries are found by representation type")
            })
        }

        if let Some(cache) = find::<F>(&CACHE.read().expect("Meta-validator cache is poisoned")) {
            return cache;
        }
        let mut entries = CACHE.write().expect("Meta-validator cache is poisoned");
        if let Some(cache) = find::<F>(&entries) {
            return cache;
        }
        let cache: &'static MetaCache<F> = Box::leak(Box::new(MetaCache {
            schema_key: F::prepare_key("$schema"),
            validators: Default::default(),
            single_draft_validators: Default::default(),
        }));
        entries.push((TypeId::of::<F>(), cache));
        cache
    }

    fn try_meta_validator_for<'a>(
        schema: &Value,
        registry: Option<&'a Registry<'a>>,
    ) -> Result<MetaValidator<'a>, ValidationError<'static>> {
        let own_draft = Draft::default().detect(schema);
        let Some(registry) = registry else {
            return match own_draft {
                Draft::Unknown => validator_for_with_retriever(schema, &default_retriever(), None),
                draft => Ok(validator_for_draft(draft)),
            };
        };
        // Nothing is retrieved when there is a registry
        let validator = match custom_meta_schema_uri(schema) {
            Some(uri) => {
                let document = meta_schema_document(uri)?;
                let embedded = embedded_or_retrieved::<SerdeJson>(
                    &schema,
                    None,
                    Arc::new(referencing::DefaultRetriever),
                )?;
                let is_embedded = !registry.contains_resource(document.as_str())
                    && embedded.retrieve(&document).is_ok();
                MetaValidator::owned(if is_embedded {
                    fetched_meta_validator(uri, Some(registry), &embedded)?
                } else {
                    custom_meta_validator(uri, registry)?
                })
            }
            None => validator_for_draft(own_draft),
        };
        Ok(validator.with_registry(registry))
    }

    /// [`validator_for`] with a retriever for the meta-schemas outside the bundled drafts.
    pub(crate) fn validator_for_with_retriever(
        schema: &Value,
        retriever: &Arc<dyn Retrieve>,
        base_uri: Option<&str>,
    ) -> Result<MetaValidator<'static>, ValidationError<'static>> {
        let validator = match custom_meta_schema_uri(schema) {
            Some(uri) => {
                let retriever =
                    embedded_or_retrieved::<SerdeJson>(&schema, base_uri, Arc::clone(retriever))?;
                MetaValidator::owned(fetched_meta_validator(uri, None, &retriever)?)
            }
            None => validator_for_draft(Draft::default().detect(schema)),
        };
        Ok(validator.with_retriever(Arc::clone(retriever), base_uri.map(str::to_owned)))
    }

    fn default_retriever() -> Arc<dyn Retrieve> {
        Arc::new(DefaultRetriever)
    }

    /// The `$schema` of `schema` when it is not the meta-schema of a draft.
    fn custom_meta_schema_uri(schema: &Value) -> Option<&str> {
        let uri = schema.get("$schema")?.as_str()?;
        (Draft::from_schema_uri(uri) == Draft::Unknown).then_some(uri)
    }

    /// The draft that a schema whose `$schema` is `uri` follows. Only `registry` can tell it for a
    /// meta-schema outside the bundled drafts; nothing is fetched.
    #[doc(hidden)]
    pub fn draft_for_meta_schema(
        uri: &str,
        registry: Option<&Registry<'_>>,
    ) -> Result<Draft, referencing::Error> {
        match Draft::from_schema_uri(uri) {
            Draft::Unknown => registry
                .and_then(|registry| registry.meta_schema_draft(uri).ok()?)
                .ok_or_else(|| referencing::Error::unknown_specification(uri)),
            draft => Ok(draft),
        }
    }

    fn document_uri(uri: &str) -> &str {
        uri.split_once('#').map_or(uri, |(document, _)| document)
    }

    fn meta_schema_document(uri: &str) -> Result<Uri<String>, referencing::Error> {
        referencing::uri::from_str(document_uri(uri))
    }

    /// The meta-schema at `uri` with the draft it builds on.
    fn resolve_meta_schema(
        uri: &str,
        registry: &Registry<'_>,
    ) -> Result<(Value, Draft), referencing::Error> {
        let document = meta_schema_document(uri)?;
        let named_by_id = registry.is_named_by_id(&document);
        let lookup = |registry: &Registry<'_>| {
            let resolver = registry.resolver(document.clone());
            let (contents, _, draft) = resolver.lookup("")?.into_inner();
            Ok::<_, referencing::Error>((contents.clone(), draft))
        };
        // The registry need not hold what makes up a draft
        let (mut meta_schema, draft) =
            lookup(registry).or_else(|error| lookup(&SPECIFICATIONS).map_err(|_| error))?;
        if named_by_id {
            // The copy is built under `uri`, which already includes the `$id`
            if let Some(keywords) = meta_schema.as_object_mut() {
                keywords.remove(draft.id_keyword());
            }
        }
        let draft = match draft {
            Draft::Unknown => registry
                .meta_schema_draft(uri)?
                .ok_or_else(|| referencing::Error::unknown_specification(uri))?,
            draft => draft,
        };
        Ok((meta_schema, draft))
    }
}

/// Validators for JSON Schema Draft 4.
///
/// [![Draft 4](https://img.shields.io/endpoint?url=https%3A%2F%2Fbowtie.report%2Fbadges%2Frust-jsonschema%2Fcompliance%2Fdraft4.json)](https://bowtie.report/#/implementations/rust-jsonschema)
///
/// # Examples
///
/// ```rust
/// use serde_json::json;
///
/// let schema = json!({"type": "number", "multipleOf": 2});
/// let instance = json!(4);
///
/// assert!(jsonschema::draft4::is_valid(&schema, &instance));
/// ```
pub mod draft4 {
    use super::{Draft, ValidationError, ValidationOptions, Validator, Value};

    /// Create a new JSON Schema validator using Draft 4 specifications.
    ///
    /// # Examples
    ///
    /// ```rust
    /// # fn main() -> Result<(), Box<dyn std::error::Error>> {
    /// use serde_json::json;
    ///
    /// let schema = json!({"minimum": 5});
    /// let instance = json!(42);
    ///
    /// let validator = jsonschema::draft4::new(&schema)?;
    /// assert!(validator.is_valid(&instance));
    /// # Ok(())
    /// # }
    /// ```
    ///
    /// # Errors
    ///
    /// Returns an error if the schema is not a valid Draft 4 document or if referenced resources
    /// cannot be resolved.
    pub fn new(schema: &Value) -> Result<Validator, ValidationError<'static>> {
        options().build(schema)
    }
    /// Whether `schema` accepts `instance` under Draft 4, building a validator per call.
    ///
    /// # Examples
    ///
    /// ```rust
    /// use serde_json::json;
    ///
    /// let schema = json!({"minimum": 5});
    /// let valid = json!(42);
    /// let invalid = json!(3);
    ///
    /// assert!(jsonschema::draft4::is_valid(&schema, &valid));
    /// assert!(!jsonschema::draft4::is_valid(&schema, &invalid));
    /// ```
    ///
    /// # Panics
    ///
    /// Panics if `schema` cannot be compiled into a Draft 4 validator.
    #[must_use]
    pub fn is_valid(schema: &Value, instance: &Value) -> bool {
        new(schema).expect("Invalid schema").is_valid(instance)
    }
    /// Validate `instance` against `schema` under Draft 4 and return the first error,
    /// building a validator per call.
    ///
    /// # Examples
    ///
    /// ```rust
    /// use serde_json::json;
    ///
    /// let schema = json!({"minimum": 5});
    /// let valid = json!(42);
    /// let invalid = json!(3);
    ///
    /// assert!(jsonschema::draft4::validate(&schema, &valid).is_ok());
    /// assert!(jsonschema::draft4::validate(&schema, &invalid).is_err());
    /// ```
    ///
    /// # Errors
    ///
    /// Returns the first [`ValidationError`] when `instance` violates the schema.
    ///
    /// # Panics
    ///
    /// Panics if `schema` cannot be compiled into a Draft 4 validator.
    pub fn validate<'i>(schema: &Value, instance: &'i Value) -> Result<(), ValidationError<'i>> {
        new(schema).expect("Invalid schema").validate(instance)
    }
    /// Creates a [`ValidationOptions`] builder pre-configured for JSON Schema Draft 4.
    ///
    /// This function provides a shorthand for `jsonschema::options().with_draft(Draft::Draft4)`.
    ///
    /// # Examples
    ///
    /// ```
    /// # fn main() -> Result<(), Box<dyn std::error::Error>> {
    /// use serde_json::json;
    ///
    /// let schema = json!({"type": "string", "format": "ends-with-42"});
    /// let validator = jsonschema::draft4::options()
    ///     .with_format("ends-with-42", |s| s.ends_with("42"))
    ///     .should_validate_formats(true)
    ///     .build(&schema)?;
    ///
    /// assert!(validator.is_valid(&json!("Hello 42")));
    /// assert!(!validator.is_valid(&json!("No!")));
    /// # Ok(())
    /// # }
    /// ```
    ///
    /// See [`ValidationOptions`] for all available configuration options.
    #[must_use]
    pub fn options<'i>() -> ValidationOptions<'i> {
        crate::options().with_draft(Draft::Draft4)
    }

    /// Checking schemas against the Draft 4 meta-schema.
    pub mod meta {
        use crate::{meta::MetaValidator, ValidationError};
        use serde_json::Value;

        /// Returns a handle to the Draft 4 meta-schema validator.
        #[must_use]
        pub fn validator() -> MetaValidator<'static> {
            crate::meta::validator_for_draft(super::Draft::Draft4)
        }

        /// Whether the Draft 4 meta-schema accepts `schema`.
        ///
        /// # Examples
        ///
        /// ```rust
        /// use serde_json::json;
        ///
        /// let schema = json!({
        ///     "type": "string",
        ///     "maxLength": 5
        /// });
        /// assert!(jsonschema::draft4::meta::is_valid(&schema));
        /// ```
        #[must_use]
        #[inline]
        pub fn is_valid(schema: &Value) -> bool {
            validator().is_valid(schema)
        }

        /// Validate a JSON Schema document against Draft 4 meta-schema and return the first error if any.
        ///
        /// # Examples
        ///
        /// ```rust
        /// use serde_json::json;
        ///
        /// let schema = json!({
        ///     "type": "string",
        ///     "maxLength": 5
        /// });
        /// assert!(jsonschema::draft4::meta::validate(&schema).is_ok());
        ///
        /// // Invalid schema
        /// let invalid_schema = json!({
        ///     "type": "invalid_type"
        /// });
        /// assert!(jsonschema::draft4::meta::validate(&invalid_schema).is_err());
        /// ```
        ///
        /// # Errors
        ///
        /// Returns the first [`ValidationError`] describing why the schema violates the Draft 4 meta-schema.
        #[inline]
        pub fn validate(schema: &Value) -> Result<(), ValidationError<'_>> {
            validator().validate(schema)
        }
    }
}

/// Validators for JSON Schema Draft 6.
///
/// [![Draft 6](https://img.shields.io/endpoint?url=https%3A%2F%2Fbowtie.report%2Fbadges%2Frust-jsonschema%2Fcompliance%2Fdraft6.json)](https://bowtie.report/#/implementations/rust-jsonschema)
///
/// # Examples
///
/// ```rust
/// use serde_json::json;
///
/// let schema = json!({"type": "string", "format": "uri"});
/// let instance = json!("https://www.example.com");
///
/// assert!(jsonschema::draft6::is_valid(&schema, &instance));
/// ```
pub mod draft6 {
    use super::{Draft, ValidationError, ValidationOptions, Validator, Value};

    /// Create a new JSON Schema validator using Draft 6 specifications.
    ///
    /// # Examples
    ///
    /// ```rust
    /// # fn main() -> Result<(), Box<dyn std::error::Error>> {
    /// use serde_json::json;
    ///
    /// let schema = json!({"minimum": 5});
    /// let instance = json!(42);
    ///
    /// let validator = jsonschema::draft6::new(&schema)?;
    /// assert!(validator.is_valid(&instance));
    /// # Ok(())
    /// # }
    /// ```
    ///
    /// # Errors
    ///
    /// Returns an error if the schema is not a valid Draft 6 document or if referenced resources
    /// cannot be resolved.
    pub fn new(schema: &Value) -> Result<Validator, ValidationError<'static>> {
        options().build(schema)
    }
    /// Whether `schema` accepts `instance` under Draft 6, building a validator per call.
    ///
    /// # Examples
    ///
    /// ```rust
    /// use serde_json::json;
    ///
    /// let schema = json!({"minimum": 5});
    /// let valid = json!(42);
    /// let invalid = json!(3);
    ///
    /// assert!(jsonschema::draft6::is_valid(&schema, &valid));
    /// assert!(!jsonschema::draft6::is_valid(&schema, &invalid));
    /// ```
    ///
    /// # Panics
    ///
    /// Panics if `schema` cannot be compiled into a Draft 6 validator.
    #[must_use]
    pub fn is_valid(schema: &Value, instance: &Value) -> bool {
        new(schema).expect("Invalid schema").is_valid(instance)
    }
    /// Validate `instance` against `schema` under Draft 6 and return the first error,
    /// building a validator per call.
    ///
    /// # Examples
    ///
    /// ```rust
    /// use serde_json::json;
    ///
    /// let schema = json!({"minimum": 5});
    /// let valid = json!(42);
    /// let invalid = json!(3);
    ///
    /// assert!(jsonschema::draft6::validate(&schema, &valid).is_ok());
    /// assert!(jsonschema::draft6::validate(&schema, &invalid).is_err());
    /// ```
    ///
    /// # Errors
    ///
    /// Returns the first [`ValidationError`] when `instance` violates the schema.
    ///
    /// # Panics
    ///
    /// Panics if `schema` cannot be compiled into a Draft 6 validator.
    pub fn validate<'i>(schema: &Value, instance: &'i Value) -> Result<(), ValidationError<'i>> {
        new(schema).expect("Invalid schema").validate(instance)
    }
    /// Creates a [`ValidationOptions`] builder pre-configured for JSON Schema Draft 6.
    ///
    /// This function provides a shorthand for `jsonschema::options().with_draft(Draft::Draft6)`.
    ///
    /// # Examples
    ///
    /// ```
    /// # fn main() -> Result<(), Box<dyn std::error::Error>> {
    /// use serde_json::json;
    ///
    /// let schema = json!({"type": "string", "format": "ends-with-42"});
    /// let validator = jsonschema::draft6::options()
    ///     .with_format("ends-with-42", |s| s.ends_with("42"))
    ///     .should_validate_formats(true)
    ///     .build(&schema)?;
    ///
    /// assert!(validator.is_valid(&json!("Hello 42")));
    /// assert!(!validator.is_valid(&json!("No!")));
    /// # Ok(())
    /// # }
    /// ```
    ///
    /// See [`ValidationOptions`] for all available configuration options.
    #[must_use]
    pub fn options<'i>() -> ValidationOptions<'i> {
        crate::options().with_draft(Draft::Draft6)
    }

    /// Checking schemas against the Draft 6 meta-schema.
    pub mod meta {
        use crate::{meta::MetaValidator, ValidationError};
        use serde_json::Value;

        /// Returns a handle to the Draft 6 meta-schema validator.
        #[must_use]
        pub fn validator() -> MetaValidator<'static> {
            crate::meta::validator_for_draft(super::Draft::Draft6)
        }

        /// Whether the Draft 6 meta-schema accepts `schema`.
        ///
        /// # Examples
        ///
        /// ```rust
        /// use serde_json::json;
        ///
        /// let schema = json!({
        ///     "type": "string",
        ///     "maxLength": 5
        /// });
        /// assert!(jsonschema::draft6::meta::is_valid(&schema));
        /// ```
        #[must_use]
        #[inline]
        pub fn is_valid(schema: &Value) -> bool {
            validator().is_valid(schema)
        }

        /// Validate a JSON Schema document against Draft 6 meta-schema and return the first error if any.
        ///
        /// # Examples
        ///
        /// ```rust
        /// use serde_json::json;
        ///
        /// let schema = json!({
        ///     "type": "string",
        ///     "maxLength": 5
        /// });
        /// assert!(jsonschema::draft6::meta::validate(&schema).is_ok());
        ///
        /// // Invalid schema
        /// let invalid_schema = json!({
        ///     "type": "invalid_type"
        /// });
        /// assert!(jsonschema::draft6::meta::validate(&invalid_schema).is_err());
        /// ```
        ///
        /// # Errors
        ///
        /// Returns the first [`ValidationError`] describing why the schema violates the Draft 6 meta-schema.
        #[inline]
        pub fn validate(schema: &Value) -> Result<(), ValidationError<'_>> {
            validator().validate(schema)
        }
    }
}

/// Validators for JSON Schema Draft 7.
///
/// [![Draft 7](https://img.shields.io/endpoint?url=https%3A%2F%2Fbowtie.report%2Fbadges%2Frust-jsonschema%2Fcompliance%2Fdraft7.json)](https://bowtie.report/#/implementations/rust-jsonschema)
///
/// # Examples
///
/// ```rust
/// use serde_json::json;
///
/// let schema = json!({"type": "string", "pattern": "^[a-zA-Z0-9]+$"});
/// let instance = json!("abc123");
///
/// assert!(jsonschema::draft7::is_valid(&schema, &instance));
/// ```
pub mod draft7 {
    use super::{Draft, ValidationError, ValidationOptions, Validator, Value};

    /// Create a new JSON Schema validator using Draft 7 specifications.
    ///
    /// # Examples
    ///
    /// ```rust
    /// # fn main() -> Result<(), Box<dyn std::error::Error>> {
    /// use serde_json::json;
    ///
    /// let schema = json!({"minimum": 5});
    /// let instance = json!(42);
    ///
    /// let validator = jsonschema::draft7::new(&schema)?;
    /// assert!(validator.is_valid(&instance));
    /// # Ok(())
    /// # }
    /// ```
    ///
    /// # Errors
    ///
    /// Returns an error if the schema is not a valid Draft 7 document or if referenced resources
    /// cannot be resolved.
    pub fn new(schema: &Value) -> Result<Validator, ValidationError<'static>> {
        options().build(schema)
    }
    /// Whether `schema` accepts `instance` under Draft 7, building a validator per call.
    ///
    /// # Examples
    ///
    /// ```rust
    /// use serde_json::json;
    ///
    /// let schema = json!({"minimum": 5});
    /// let valid = json!(42);
    /// let invalid = json!(3);
    ///
    /// assert!(jsonschema::draft7::is_valid(&schema, &valid));
    /// assert!(!jsonschema::draft7::is_valid(&schema, &invalid));
    /// ```
    ///
    /// # Panics
    ///
    /// Panics if `schema` cannot be compiled into a Draft 7 validator.
    #[must_use]
    pub fn is_valid(schema: &Value, instance: &Value) -> bool {
        new(schema).expect("Invalid schema").is_valid(instance)
    }
    /// Validate `instance` against `schema` under Draft 7 and return the first error,
    /// building a validator per call.
    ///
    /// # Examples
    ///
    /// ```rust
    /// use serde_json::json;
    ///
    /// let schema = json!({"minimum": 5});
    /// let valid = json!(42);
    /// let invalid = json!(3);
    ///
    /// assert!(jsonschema::draft7::validate(&schema, &valid).is_ok());
    /// assert!(jsonschema::draft7::validate(&schema, &invalid).is_err());
    /// ```
    ///
    /// # Errors
    ///
    /// Returns the first [`ValidationError`] when `instance` violates the schema.
    ///
    /// # Panics
    ///
    /// Panics if `schema` cannot be compiled into a Draft 7 validator.
    pub fn validate<'i>(schema: &Value, instance: &'i Value) -> Result<(), ValidationError<'i>> {
        new(schema).expect("Invalid schema").validate(instance)
    }
    /// Creates a [`ValidationOptions`] builder pre-configured for JSON Schema Draft 7.
    ///
    /// This function provides a shorthand for `jsonschema::options().with_draft(Draft::Draft7)`.
    ///
    /// # Examples
    ///
    /// ```
    /// # fn main() -> Result<(), Box<dyn std::error::Error>> {
    /// use serde_json::json;
    ///
    /// let schema = json!({"type": "string", "format": "ends-with-42"});
    /// let validator = jsonschema::draft7::options()
    ///     .with_format("ends-with-42", |s| s.ends_with("42"))
    ///     .should_validate_formats(true)
    ///     .build(&schema)?;
    ///
    /// assert!(validator.is_valid(&json!("Hello 42")));
    /// assert!(!validator.is_valid(&json!("No!")));
    /// # Ok(())
    /// # }
    /// ```
    ///
    /// See [`ValidationOptions`] for all available configuration options.
    #[must_use]
    pub fn options<'i>() -> ValidationOptions<'i> {
        crate::options().with_draft(Draft::Draft7)
    }

    /// Checking schemas against the Draft 7 meta-schema.
    pub mod meta {
        use crate::{meta::MetaValidator, ValidationError};
        use serde_json::Value;

        /// Returns a handle to the Draft 7 meta-schema validator.
        #[must_use]
        pub fn validator() -> MetaValidator<'static> {
            crate::meta::validator_for_draft(super::Draft::Draft7)
        }

        /// Whether the Draft 7 meta-schema accepts `schema`.
        ///
        /// # Examples
        ///
        /// ```rust
        /// use serde_json::json;
        ///
        /// let schema = json!({
        ///     "type": "string",
        ///     "maxLength": 5
        /// });
        /// assert!(jsonschema::draft7::meta::is_valid(&schema));
        /// ```
        #[must_use]
        #[inline]
        pub fn is_valid(schema: &Value) -> bool {
            validator().is_valid(schema)
        }

        /// Validate a JSON Schema document against Draft 7 meta-schema and return the first error if any.
        ///
        /// # Examples
        ///
        /// ```rust
        /// use serde_json::json;
        ///
        /// let schema = json!({
        ///     "type": "string",
        ///     "maxLength": 5
        /// });
        /// assert!(jsonschema::draft7::meta::validate(&schema).is_ok());
        ///
        /// // Invalid schema
        /// let invalid_schema = json!({
        ///     "type": "invalid_type"
        /// });
        /// assert!(jsonschema::draft7::meta::validate(&invalid_schema).is_err());
        /// ```
        ///
        /// # Errors
        ///
        /// Returns the first [`ValidationError`] describing why the schema violates the Draft 7 meta-schema.
        #[inline]
        pub fn validate(schema: &Value) -> Result<(), ValidationError<'_>> {
            validator().validate(schema)
        }
    }
}

/// Validators for JSON Schema Draft 2019-09.
///
/// [![Draft 2019-09](https://img.shields.io/endpoint?url=https%3A%2F%2Fbowtie.report%2Fbadges%2Frust-jsonschema%2Fcompliance%2Fdraft2019-09.json)](https://bowtie.report/#/implementations/rust-jsonschema)
///
/// # Examples
///
/// ```rust
/// use serde_json::json;
///
/// let schema = json!({"type": "array", "minItems": 2, "uniqueItems": true});
/// let instance = json!([1, 2]);
///
/// assert!(jsonschema::draft201909::is_valid(&schema, &instance));
/// ```
pub mod draft201909 {
    use super::{Draft, ValidationError, ValidationOptions, Validator, Value};

    /// Create a new JSON Schema validator using Draft 2019-09 specifications.
    ///
    /// # Examples
    ///
    /// ```rust
    /// # fn main() -> Result<(), Box<dyn std::error::Error>> {
    /// use serde_json::json;
    ///
    /// let schema = json!({"minimum": 5});
    /// let instance = json!(42);
    ///
    /// let validator = jsonschema::draft201909::new(&schema)?;
    /// assert!(validator.is_valid(&instance));
    /// # Ok(())
    /// # }
    /// ```
    ///
    /// # Errors
    ///
    /// Returns an error if the schema is not a valid Draft 2019-09 document or if referenced resources
    /// cannot be resolved.
    pub fn new(schema: &Value) -> Result<Validator, ValidationError<'static>> {
        options().build(schema)
    }
    /// Whether `schema` accepts `instance` under Draft 2019-09, building a validator per call.
    ///
    /// # Examples
    ///
    /// ```rust
    /// use serde_json::json;
    ///
    /// let schema = json!({"minimum": 5});
    /// let valid = json!(42);
    /// let invalid = json!(3);
    ///
    /// assert!(jsonschema::draft201909::is_valid(&schema, &valid));
    /// assert!(!jsonschema::draft201909::is_valid(&schema, &invalid));
    /// ```
    ///
    /// # Panics
    ///
    /// Panics if `schema` cannot be compiled into a Draft 2019-09 validator.
    #[must_use]
    pub fn is_valid(schema: &Value, instance: &Value) -> bool {
        new(schema).expect("Invalid schema").is_valid(instance)
    }
    /// Validate `instance` against `schema` under Draft 2019-09 and return the first error,
    /// building a validator per call.
    ///
    /// # Examples
    ///
    /// ```rust
    /// use serde_json::json;
    ///
    /// let schema = json!({"minimum": 5});
    /// let valid = json!(42);
    /// let invalid = json!(3);
    ///
    /// assert!(jsonschema::draft201909::validate(&schema, &valid).is_ok());
    /// assert!(jsonschema::draft201909::validate(&schema, &invalid).is_err());
    /// ```
    ///
    /// # Errors
    ///
    /// Returns the first [`ValidationError`] when `instance` violates the schema.
    ///
    /// # Panics
    ///
    /// Panics if `schema` cannot be compiled into a Draft 2019-09 validator.
    pub fn validate<'i>(schema: &Value, instance: &'i Value) -> Result<(), ValidationError<'i>> {
        new(schema).expect("Invalid schema").validate(instance)
    }
    /// Creates a [`ValidationOptions`] builder pre-configured for JSON Schema Draft 2019-09.
    ///
    /// This function provides a shorthand for `jsonschema::options().with_draft(Draft::Draft201909)`.
    ///
    /// # Examples
    ///
    /// ```
    /// # fn main() -> Result<(), Box<dyn std::error::Error>> {
    /// use serde_json::json;
    ///
    /// let schema = json!({"type": "string", "format": "ends-with-42"});
    /// let validator = jsonschema::draft201909::options()
    ///     .with_format("ends-with-42", |s| s.ends_with("42"))
    ///     .should_validate_formats(true)
    ///     .build(&schema)?;
    ///
    /// assert!(validator.is_valid(&json!("Hello 42")));
    /// assert!(!validator.is_valid(&json!("No!")));
    /// # Ok(())
    /// # }
    /// ```
    ///
    /// See [`ValidationOptions`] for all available configuration options.
    #[must_use]
    pub fn options<'i>() -> ValidationOptions<'i> {
        crate::options().with_draft(Draft::Draft201909)
    }

    /// Checking schemas against the Draft 2019-09 meta-schema.
    pub mod meta {
        use crate::{meta::MetaValidator, ValidationError};
        use serde_json::Value;

        /// Returns a handle to the Draft 2019-09 meta-schema validator.
        #[must_use]
        pub fn validator() -> MetaValidator<'static> {
            crate::meta::validator_for_draft(super::Draft::Draft201909)
        }
        /// Whether the Draft 2019-09 meta-schema accepts `schema`.
        ///
        /// # Examples
        ///
        /// ```rust
        /// use serde_json::json;
        ///
        /// let schema = json!({
        ///     "type": "string",
        ///     "maxLength": 5
        /// });
        /// assert!(jsonschema::draft201909::meta::is_valid(&schema));
        /// ```
        #[must_use]
        #[inline]
        pub fn is_valid(schema: &Value) -> bool {
            validator().is_valid(schema)
        }

        /// Validate a JSON Schema document against Draft 2019-09 meta-schema and return the first error if any.
        ///
        /// # Examples
        ///
        /// ```rust
        /// use serde_json::json;
        ///
        /// let schema = json!({
        ///     "type": "string",
        ///     "maxLength": 5
        /// });
        /// assert!(jsonschema::draft201909::meta::validate(&schema).is_ok());
        ///
        /// // Invalid schema
        /// let invalid_schema = json!({
        ///     "type": "invalid_type"
        /// });
        /// assert!(jsonschema::draft201909::meta::validate(&invalid_schema).is_err());
        /// ```
        ///
        /// # Errors
        ///
        /// Returns the first [`ValidationError`] describing why the schema violates the Draft 2019-09 meta-schema.
        #[inline]
        pub fn validate(schema: &Value) -> Result<(), ValidationError<'_>> {
            validator().validate(schema)
        }
    }
}

/// Validators for JSON Schema Draft 2020-12.
///
/// [![Draft 2020-12](https://img.shields.io/endpoint?url=https%3A%2F%2Fbowtie.report%2Fbadges%2Frust-jsonschema%2Fcompliance%2Fdraft2020-12.json)](https://bowtie.report/#/implementations/rust-jsonschema)
///
/// # Examples
///
/// ```rust
/// # fn main() -> Result<(), Box<dyn std::error::Error>> {
/// use serde_json::json;
///
/// let schema = json!({"type": "object", "properties": {"name": {"type": "string"}}, "required": ["name"]});
/// let instance = json!({"name": "John Doe"});
///
/// assert!(jsonschema::draft202012::is_valid(&schema, &instance));
/// # Ok(())
/// # }
/// ```
pub mod draft202012 {
    use super::{Draft, ValidationError, ValidationOptions, Validator, Value};

    /// Create a new JSON Schema validator using Draft 2020-12 specifications.
    ///
    /// # Examples
    ///
    /// ```rust
    /// # fn main() -> Result<(), Box<dyn std::error::Error>> {
    /// use serde_json::json;
    ///
    /// let schema = json!({"minimum": 5});
    /// let instance = json!(42);
    ///
    /// let validator = jsonschema::draft202012::new(&schema)?;
    /// assert!(validator.is_valid(&instance));
    /// # Ok(())
    /// # }
    /// ```
    ///
    /// # Errors
    ///
    /// Returns an error if the schema is not a valid Draft 2020-12 document or if referenced resources
    /// cannot be resolved.
    pub fn new(schema: &Value) -> Result<Validator, ValidationError<'static>> {
        options().build(schema)
    }
    /// Whether `schema` accepts `instance` under Draft 2020-12, building a validator per call.
    ///
    /// # Examples
    ///
    /// ```rust
    /// use serde_json::json;
    ///
    /// let schema = json!({"minimum": 5});
    /// let valid = json!(42);
    /// let invalid = json!(3);
    ///
    /// assert!(jsonschema::draft202012::is_valid(&schema, &valid));
    /// assert!(!jsonschema::draft202012::is_valid(&schema, &invalid));
    /// ```
    ///
    /// # Panics
    ///
    /// Panics if `schema` cannot be compiled into a Draft 2020-12 validator.
    #[must_use]
    pub fn is_valid(schema: &Value, instance: &Value) -> bool {
        new(schema).expect("Invalid schema").is_valid(instance)
    }
    /// Validate `instance` against `schema` under Draft 2020-12 and return the first error,
    /// building a validator per call.
    ///
    /// # Examples
    ///
    /// ```rust
    /// use serde_json::json;
    ///
    /// let schema = json!({"minimum": 5});
    /// let valid = json!(42);
    /// let invalid = json!(3);
    ///
    /// assert!(jsonschema::draft202012::validate(&schema, &valid).is_ok());
    /// assert!(jsonschema::draft202012::validate(&schema, &invalid).is_err());
    /// ```
    ///
    /// # Errors
    ///
    /// Returns the first [`ValidationError`] when `instance` violates the schema.
    ///
    /// # Panics
    ///
    /// Panics if `schema` cannot be compiled into a Draft 2020-12 validator.
    pub fn validate<'i>(schema: &Value, instance: &'i Value) -> Result<(), ValidationError<'i>> {
        new(schema).expect("Invalid schema").validate(instance)
    }
    /// Creates a [`ValidationOptions`] builder pre-configured for JSON Schema Draft 2020-12.
    ///
    /// This function provides a shorthand for `jsonschema::options().with_draft(Draft::Draft202012)`.
    ///
    /// # Examples
    ///
    /// ```
    /// # fn main() -> Result<(), Box<dyn std::error::Error>> {
    /// use serde_json::json;
    ///
    /// let schema = json!({"type": "string", "format": "ends-with-42"});
    /// let validator = jsonschema::draft202012::options()
    ///     .with_format("ends-with-42", |s| s.ends_with("42"))
    ///     .should_validate_formats(true)
    ///     .build(&schema)?;
    ///
    /// assert!(validator.is_valid(&json!("Hello 42")));
    /// assert!(!validator.is_valid(&json!("No!")));
    /// # Ok(())
    /// # }
    /// ```
    ///
    /// See [`ValidationOptions`] for all available configuration options.
    #[must_use]
    pub fn options<'i>() -> ValidationOptions<'i> {
        crate::options().with_draft(Draft::Draft202012)
    }

    /// Checking schemas against the Draft 2020-12 meta-schema.
    pub mod meta {
        use crate::{meta::MetaValidator, ValidationError};
        use serde_json::Value;

        /// Returns a handle to the Draft 2020-12 meta-schema validator.
        #[must_use]
        pub fn validator() -> MetaValidator<'static> {
            crate::meta::validator_for_draft(super::Draft::Draft202012)
        }

        /// Whether the Draft 2020-12 meta-schema accepts `schema`.
        ///
        /// # Examples
        ///
        /// ```rust
        /// use serde_json::json;
        ///
        /// let schema = json!({
        ///     "type": "string",
        ///     "maxLength": 5
        /// });
        /// assert!(jsonschema::draft202012::meta::is_valid(&schema));
        /// ```
        #[must_use]
        #[inline]
        pub fn is_valid(schema: &Value) -> bool {
            validator().is_valid(schema)
        }

        /// Validate a JSON Schema document against Draft 2020-12 meta-schema and return the first error if any.
        ///
        /// # Examples
        ///
        /// ```rust
        /// use serde_json::json;
        ///
        /// let schema = json!({
        ///     "type": "string",
        ///     "maxLength": 5
        /// });
        /// assert!(jsonschema::draft202012::meta::validate(&schema).is_ok());
        ///
        /// // Invalid schema
        /// let invalid_schema = json!({
        ///     "type": "invalid_type"
        /// });
        /// assert!(jsonschema::draft202012::meta::validate(&invalid_schema).is_err());
        /// ```
        ///
        /// # Errors
        ///
        /// Returns the first [`ValidationError`] describing why the schema violates the Draft 2020-12 meta-schema.
        #[inline]
        pub fn validate(schema: &Value) -> Result<(), ValidationError<'_>> {
            validator().validate(schema)
        }
    }
}

#[cfg(feature = "macros")]
#[doc(hidden)]
pub mod __private {
    #[cfg(feature = "pyo3")]
    pub mod pyo3 {
        pub use pyo3::{intern, types::PyString, Borrowed, Bound, PyAny, PyResult};
    }

    // Expands to the generated `backend = Pyo3` code, or without the `pyo3` feature to one
    // `compile_error!` naming it.
    #[cfg(feature = "pyo3")]
    #[doc(hidden)]
    #[macro_export]
    macro_rules! __pyo3_backend {
        ($($generated:tt)*) => { $($generated)* };
    }

    #[cfg(not(feature = "pyo3"))]
    #[doc(hidden)]
    #[macro_export]
    macro_rules! __pyo3_backend {
        ($($generated:tt)*) => {
            ::core::compile_error!("`backend = Pyo3` needs the `pyo3` feature of `jsonschema`");
        };
    }

    pub use crate::__pyo3_backend as pyo3_backend;

    #[cfg(feature = "magnus")]
    pub mod magnus {
        pub use ::magnus::{rb_sys::AsRawValue, Error, Value};
    }

    // Expands to the generated `backend = Magnus` code, or without the `magnus` feature to one
    // `compile_error!` naming it.
    #[cfg(feature = "magnus")]
    #[doc(hidden)]
    #[macro_export]
    macro_rules! __magnus_backend {
        ($($generated:tt)*) => { $($generated)* };
    }

    #[cfg(not(feature = "magnus"))]
    #[doc(hidden)]
    #[macro_export]
    macro_rules! __magnus_backend {
        ($($generated:tt)*) => {
            ::core::compile_error!("`backend = Magnus` needs the `magnus` feature of `jsonschema`");
        };
    }

    pub use crate::__magnus_backend as magnus_backend;

    pub use ::serde_json;

    pub mod fancy_regex {
        pub use fancy_regex::{Regex, RegexBuilder};
    }
    pub mod regex {
        pub use jsonschema_regex::{contains_ecma_whitespace, RepeatedClass};
        pub use regex::{Regex, RegexBuilder};
    }
    /// Regex matching for generated code: a match the engine cannot finish is resolved by running
    /// validation under each of its outcomes, as the runtime validator does.
    pub mod unfinished_matches {
        use std::{
            borrow::Cow,
            cell::{Cell, RefCell},
            mem::{self, ManuallyDrop},
        };

        use serde_json::Value;

        use crate::{
            paths::LazyLocation,
            regex::FancyRegexError,
            unfinished_matches::{
                assume_each_outcome, errors, validity, MatchAssumptions, MatchSite,
            },
            Evaluation, LazyInstance, ValidationError, Validator,
        };

        std::thread_local! {
            static MATCHES: RefCell<Option<Box<MatchAssumptions>>> = const { RefCell::new(None) };
            /// Replaces `MATCHES` once the exiting thread dropped it. Nothing drops this one, so it
            /// holds a record only inside [`swapped`].
            static MATCHES_AT_EXIT: RefCell<ManuallyDrop<Option<Box<MatchAssumptions>>>> =
                const { RefCell::new(ManuallyDrop::new(None)) };
            /// Whether a run on this thread reached an unfinished match, readable without a borrow.
            static REACHED_UNFINISHED: Cell<bool> = const { Cell::new(false) };
        }

        #[cold]
        fn with_matches<T>(f: impl FnOnce(&mut Option<Box<MatchAssumptions>>) -> T) -> T {
            if MATCHES.try_with(|_| ()).is_ok() {
                MATCHES.with_borrow_mut(f)
            } else {
                MATCHES_AT_EXIT.with_borrow_mut(|matches| f(matches))
            }
        }

        /// Whether a run on this thread reached a regex match the engine could not finish.
        #[inline]
        #[must_use]
        pub fn reached_unfinished_match() -> bool {
            REACHED_UNFINISHED.get()
        }

        /// Whether `regex` matches `subject`. A match the engine cannot finish is recorded at
        /// `schema_path` with the instance location when the caller tracks one.
        #[inline]
        #[must_use]
        pub fn fancy_is_match(
            regex: &fancy_regex::Regex,
            subject: &str,
            schema_path: &str,
            instance_path: Option<&LazyLocation>,
        ) -> bool {
            if REACHED_UNFINISHED.get() {
                if let Some(matches) =
                    resolve_unfinished(regex, subject, schema_path, instance_path)
                {
                    return matches;
                }
            }
            match regex.is_match(subject) {
                Ok(matches) => matches,
                Err(error) => resolve(regex, subject, error, schema_path, instance_path),
            }
        }

        /// The outcome for a match a run could not finish, without the engine, which would only
        /// fail again.
        #[cold]
        fn resolve_unfinished(
            regex: &fancy_regex::Regex,
            subject: &str,
            schema_path: &str,
            instance_path: Option<&LazyLocation>,
        ) -> Option<bool> {
            with_matches(|matches| {
                let matches = matches.as_mut()?;
                matches.is_unfinished(regex.as_str(), subject).then(|| {
                    matches.resolve_unfinished(regex.as_str(), subject, || {
                        site(schema_path, instance_path)
                    })
                })
            })
        }

        #[cold]
        fn resolve(
            regex: &fancy_regex::Regex,
            subject: &str,
            error: fancy_regex::Error,
            schema_path: &str,
            instance_path: Option<&LazyLocation>,
        ) -> bool {
            let error = FancyRegexError {
                error,
                pattern: regex.as_str().into(),
            };
            REACHED_UNFINISHED.set(true);
            let _ = MATCHES.try_with(|matches| {
                matches.borrow_mut().get_or_insert_with(Box::default);
            });
            // A run without a record assumes nothing, so the match counts as a miss
            with_matches(|matches| {
                matches.as_mut().is_some_and(|matches| {
                    matches.resolve(subject, error, || site(schema_path, instance_path))
                })
            })
        }

        fn site(schema_path: &str, instance_path: Option<&LazyLocation>) -> MatchSite {
            MatchSite::generated(schema_path, instance_path)
        }

        /// Whether the `if` subschema at `schema_path` accepts the instance, as `holds` tells. An
        /// unfinished match in it is reported there.
        #[inline]
        #[must_use]
        pub fn condition(
            schema_path: &str,
            instance_path: &LazyLocation,
            holds: impl FnOnce() -> bool,
        ) -> bool {
            if REACHED_UNFINISHED.get() {
                enter_condition(schema_path, instance_path);
            }
            let holds = holds();
            if REACHED_UNFINISHED.get() {
                with_assumptions(MatchAssumptions::leave_condition);
            }
            holds
        }

        #[cold]
        fn enter_condition(schema_path: &str, instance_path: &LazyLocation) {
            with_assumptions(|matches| {
                matches.enter_condition(site(schema_path, Some(instance_path)));
            });
        }

        #[cold]
        pub(super) fn with_assumptions(f: impl FnOnce(&mut MatchAssumptions)) {
            with_matches(|matches| matches.as_deref_mut().map(f));
        }

        fn swap(matches: &mut Option<Box<MatchAssumptions>>) {
            with_matches(|current| mem::swap(current, matches));
        }

        /// Runs `run` with `matches` as the thread's record.
        fn swapped<T>(matches: &mut Option<Box<MatchAssumptions>>, run: impl FnOnce() -> T) -> T {
            swap(matches);
            let result = run();
            swap(matches);
            result
        }

        /// Runs `run` in a state of its own: the record the entry's run left may belong to an
        /// enclosing run. `Err` holds the result of a run that reached no unfinished match.
        fn first_run<T>(run: impl FnOnce() -> T) -> Result<MatchAssumptions, T> {
            let mut first = Some(Box::<MatchAssumptions>::default());
            let result = swapped(&mut first, run);
            first
                .filter(|first| first.reached_unassumed())
                .map_or(Err(result), |first| Ok(*first))
        }

        /// Runs `resolve` for an entry whose run reached an unfinished match. Unless the thread
        /// reached one before the entry, later runs start as if none was reached.
        fn resolved<T>(reached_before: bool, resolve: impl FnOnce() -> T) -> T {
            let result = resolve();
            if !reached_before {
                REACHED_UNFINISHED.set(false);
                with_matches(|matches| *matches = None);
            }
            result
        }

        /// `is_valid` for an entry whose run reached an unfinished match. `run` is the generated
        /// function itself, taken by pointer so the entry's own call to it stays inlinable.
        #[cold]
        #[must_use]
        pub fn is_valid<N: Copy>(reached_before: bool, run: fn(N) -> bool, node: N) -> bool {
            resolved(reached_before, || match first_run(|| run(node)) {
                Ok(first) => validity(assume_each_outcome(
                    |matches| swapped(matches, || run(node)),
                    first,
                )),
                Err(valid) => valid,
            })
        }

        type Collect<'i, N> = fn(N, &LazyLocation, &mut super::error::Errors<'i>) -> bool;

        fn collect_all<N>(collect: Collect<'_, N>, node: N) -> Vec<ValidationError<'_>> {
            let mut errors = super::error::Errors::new(false);
            let _ = collect(node, &LazyLocation::new(), &mut errors);
            errors.into_vec()
        }

        /// The errors under every outcome for the unfinished matches that `first` reached. `root`
        /// gives an error of the whole schema for the whole instance.
        fn errors_after<'i, N: Copy>(
            first: MatchAssumptions,
            root: impl FnOnce() -> ValidationError<'i>,
            collect: Collect<'i, N>,
            node: N,
        ) -> Vec<ValidationError<'i>> {
            let outcomes = assume_each_outcome(
                |matches| swapped(matches, || collect_all(collect, node)),
                first,
            );
            errors(outcomes, root)
        }

        /// `validate` for an entry whose run reached an unfinished match. `base` locates the root
        /// schema.
        #[cold]
        #[must_use]
        pub fn validate<'i, N: Copy>(
            reached_before: bool,
            instance: impl FnOnce() -> LazyInstance<'i>,
            base: Option<&str>,
            collect: Collect<'i, N>,
            node: N,
        ) -> Option<ValidationError<'i>> {
            resolved(reached_before, || {
                let first = match first_run(|| {
                    let mut errors = super::error::Errors::new(true);
                    let _ = collect(node, &LazyLocation::new(), &mut errors);
                    errors.into_first()
                }) {
                    Ok(first) => first,
                    Err(error) => return error,
                };
                errors_after(
                    first,
                    || super::error::at_root(instance(), base),
                    collect,
                    node,
                )
                .into_iter()
                .next()
            })
        }

        /// `collect_errors` for an entry whose run reached an unfinished match.
        #[cold]
        #[must_use]
        pub fn collect_errors<'i, N: Copy>(
            reached_before: bool,
            instance: impl FnOnce() -> LazyInstance<'i>,
            base: Option<&str>,
            collect: Collect<'i, N>,
            node: N,
        ) -> Vec<ValidationError<'i>> {
            resolved(reached_before, || {
                match first_run(|| collect_all(collect, node)) {
                    Ok(first) => errors_after(
                        first,
                        || super::error::at_root(instance(), base),
                        collect,
                        node,
                    ),
                    Err(errors) => errors,
                }
            })
        }

        /// `evaluate` for an entry whose run reached an unfinished match.
        #[cold]
        #[must_use]
        pub fn evaluate<'i, N: Copy>(
            reached_before: bool,
            instance: impl FnOnce() -> LazyInstance<'i>,
            base: Option<&str>,
            run: fn(N) -> Evaluation,
            collect: Collect<'i, N>,
            node: N,
        ) -> Evaluation {
            resolved(reached_before, || {
                let first = match first_run(|| run(node)) {
                    Ok(first) => first,
                    Err(evaluation) => return evaluation,
                };
                // The location is the same for any instance
                let root =
                    super::error::at_root(LazyInstance::Ready(Cow::Owned(Value::Null)), base);
                let location = crate::evaluation::format_keyword_location(
                    root.schema_path(),
                    root.absolute_keyword_location_uri(),
                );
                <Validator>::evaluation_from_errors(
                    location,
                    &errors_after(
                        first,
                        || super::error::at_root(instance(), base),
                        collect,
                        node,
                    ),
                )
            })
        }
    }
    /// Stacks generated code keeps on each thread.
    pub mod stacks {
        use std::{
            cell::RefCell,
            mem::{self, ManuallyDrop},
            thread::LocalKey,
        };

        pub struct Stack<T: 'static> {
            items: &'static LocalKey<RefCell<Vec<T>>>,
            /// Replaces `items` once the exiting thread dropped them.
            at_exit: &'static LocalKey<RefCell<ManuallyDrop<Vec<T>>>>,
        }

        impl<T: Copy> Stack<T> {
            #[must_use]
            pub const fn new(
                items: &'static LocalKey<RefCell<Vec<T>>>,
                at_exit: &'static LocalKey<RefCell<ManuallyDrop<Vec<T>>>>,
            ) -> Self {
                Self { items, at_exit }
            }

            #[inline]
            pub fn with<R>(&self, mut f: impl FnMut(&mut Vec<T>) -> R) -> R {
                self.items
                    .try_with(|items| f(&mut items.borrow_mut()))
                    .unwrap_or_else(|_| self.with_at_exit(f))
            }

            #[cold]
            fn with_at_exit<R>(&self, mut f: impl FnMut(&mut Vec<T>) -> R) -> R {
                self.at_exit.with_borrow_mut(|items| {
                    let result = f(items);
                    // Nothing else frees it
                    if items.is_empty() {
                        drop(mem::take(&mut **items));
                    }
                    result
                })
            }

            #[inline]
            pub fn push(&self, item: T) {
                self.with(|items| items.push(item));
            }

            /// Takes the last `count` items off.
            #[inline]
            pub fn pop(&self, count: usize) {
                self.with(|items| items.truncate(items.len() - count));
            }

            /// Pushes `item`, or returns `false` when it is on the stack.
            #[inline]
            #[must_use]
            pub fn enter(&self, item: T) -> bool
            where
                T: PartialEq,
            {
                self.with(|items| {
                    let entered = !items.contains(&item);
                    if entered {
                        items.push(item);
                    }
                    entered
                })
            }
        }
    }
    /// Runs of generated code for representations where a value can contain itself.
    ///
    /// A run takes the instance for a tree and counts how deep it nests through `$ref` cycles. It
    /// stops once it comes back to a value that contains itself, or past the limit, and starts over
    /// as an exact run, where every result remembers which `$ref` targets it assumed to accept.
    pub mod nesting {
        use std::{cell::Cell, mem::ManuallyDrop};

        use super::stacks::Stack;
        use crate::{
            cycle_results::{AssumedResults, AssumedRun},
            hash::{AHashMap, AHashSet},
            json::{Json, Node, NodeIdentity},
            validator::contains_itself,
        };

        /// Past what documents nest, and well within the stack of a small thread.
        const LIMIT: u32 = 128;
        /// A stopped run's count, which stays above `LIMIT` as the run unwinds.
        const STOPPED: u32 = 1 << 30;
        /// The count an exact run starts from.
        const EXACT: u32 = 1 << 31;

        std::thread_local! {
            static LEVEL: Level = const { Level(Cell::new(0)) };
            /// Nothing drops it, so it works while the thread exits. [`run`] takes back what it
            /// puts in.
            static STATE: Cell<ManuallyDrop<Option<Box<State>>>> =
                const { Cell::new(ManuallyDrop::new(None)) };
        }

        /// What a run knows once it comes back to a value.
        #[derive(Default)]
        struct State {
            /// Containers with no value in them that contains itself.
            trees: AHashSet<NodeIdentity>,
            results: AssumedResults<ResultKey>,
            /// Checks running, innermost last, `None` for one on a scalar, whose result is not kept.
            /// An exact run nests as deep as the instance, so they are not on the stack.
            checks: Vec<Option<(ResultKey, AssumedRun)>>,
            /// Targets running without keeping their results, innermost last.
            unkept: Vec<AssumedRun>,
            /// Targets running in an exact run, innermost last.
            guard: Vec<Running>,
            /// The positions in `guard`.
            positions: AHashMap<Running, usize>,
            /// The number of each member name.
            names: AHashMap<Box<str>, usize>,
        }

        #[derive(Clone, Copy, PartialEq, Eq, Hash)]
        struct Running {
            target: usize,
            instance: NodeIdentity,
        }

        #[derive(Clone, Copy, PartialEq, Eq, Hash)]
        struct ResultKey {
            running: Running,
            /// The dynamic scope the target runs in.
            scope: usize,
            check: Check,
        }

        #[derive(Clone, Copy, PartialEq, Eq, Hash)]
        enum Check {
            IsValid,
            /// Whether the target evaluates the member with this name, by its number in `names`,
            /// or the item with this index.
            Evaluates(usize),
        }

        impl State {
            /// Puts `running` on the guard. `false` when it is there: what runs now depends on it.
            fn enter(&mut self, running: Running) -> bool {
                if let Some(&position) = self.positions.get(&running) {
                    self.results.depend_on(position);
                    return false;
                }
                self.positions.insert(running, self.guard.len());
                self.guard.push(running);
                true
            }

            fn leave(&mut self) -> usize {
                let running = self.guard.pop().expect("a target runs");
                self.positions.remove(&running);
                self.guard.len()
            }
        }

        fn with_state<T>(f: impl FnOnce(&mut State) -> T) -> T {
            let mut state = replace_state(None).unwrap_or_default();
            let result = f(&mut state);
            replace_state(Some(state));
            result
        }

        #[inline]
        fn replace_state(state: Option<Box<State>>) -> Option<Box<State>> {
            ManuallyDrop::into_inner(STATE.replace(ManuallyDrop::new(state)))
        }

        /// How deep the current run on this thread is.
        pub struct Level(Cell<u32>);

        /// Runs `f` with the level. Generated code passes it down the `$ref` calls, as looking the
        /// thread-local up again at each costs more than the rest of the count.
        #[inline]
        pub fn with<T>(f: impl FnOnce(&Level) -> T) -> T {
            LEVEL.with(f)
        }

        /// [`Level::enter`] for code without the level.
        #[inline(never)]
        #[must_use]
        pub fn enter() -> bool {
            with(Level::enter)
        }

        /// [`Level::leave`] for code without the level.
        #[inline(never)]
        pub fn leave() {
            with(Level::leave);
        }

        impl Level {
            /// Goes one level deeper. `false` when the run stopped and goes no further.
            #[inline]
            #[must_use]
            pub fn enter(&self) -> bool {
                let level = self.0.get();
                if level < LIMIT {
                    self.0.set(level + 1);
                } else if level != EXACT {
                    self.0.set(STOPPED);
                    return false;
                }
                true
            }

            /// Ends [`Self::enter`].
            #[inline]
            pub fn leave(&self) {
                let level = self.0.get();
                if level != EXACT {
                    self.0.set(level - 1);
                }
            }

            /// Whether the run still takes the instance for a tree.
            #[inline]
            #[must_use]
            pub fn is_on_tree(&self) -> bool {
                self.0.get() <= LIMIT
            }
        }

        fn is_exact() -> bool {
            with(|level| level.0.get() == EXACT)
        }

        /// Whether results for `instance` come from this module: the run stopped, or it is an exact
        /// one and `instance` is a container. Nothing comes back to a scalar through its members.
        #[inline]
        pub(super) fn leaves_tree<F: Json>(instance: &F::Node<'_>) -> bool {
            !F::ACYCLIC
                && !with(Level::is_on_tree)
                && (!is_exact() || instance.container_identity().is_some())
        }

        /// The result of `run`, from an exact run if the first one stopped.
        #[inline]
        pub fn run<F: Json, T>(mut run: impl FnMut() -> T) -> T {
            let outer = replace_state(None);
            let (result, level) = run_from(0, &mut run);
            let result = if level <= LIMIT {
                result
            } else {
                drop(result);
                run_exactly::<F, T>(run)
            };
            replace_state(outer);
            result
        }

        #[cold]
        fn run_exactly<F: Json, T>(run: impl FnOnce() -> T) -> T {
            F::forget_errors();
            run_from(EXACT, run).0
        }

        /// The result of `run` started at `level`, and the level it ended at. A custom keyword can
        /// start a run inside another, which goes on from its own level.
        #[inline]
        fn run_from<T>(level: u32, run: impl FnOnce() -> T) -> (T, u32) {
            let outer = with(|current| current.0.replace(level));
            let result = run();
            (result, with(|current| current.0.replace(outer)))
        }

        /// Drops the results of the previous walk of the instance in this run, which can assume
        /// other outcomes for the regex matches the engine did not finish.
        #[inline]
        pub fn clear() {
            if !with(Level::is_on_tree) {
                with_state(|state| state.results = AssumedResults::default());
            }
        }

        /// Validation came back to `instance` before it was through with it: the run stops if a
        /// value there contains itself.
        #[cold]
        #[inline(never)]
        fn come_back_to<F: Json>(instance: &F::Node<'_>) {
            if instance.container_identity().is_some()
                && with(Level::is_on_tree)
                && with_state(|state| contains_itself::<F>(instance, &mut state.trees))
            {
                with(|level| level.0.set(STOPPED));
            }
        }

        /// Puts `mark` on `marks`. `false` when it is there: the instance is being checked against
        /// the target already.
        #[inline]
        fn enter_on_tree<F: Json>(
            marks: &Stack<(usize, usize)>,
            mark: (usize, usize),
            instance: &F::Node<'_>,
        ) -> bool {
            let entered = marks.enter(mark);
            if !entered {
                come_back_to::<F>(instance);
            }
            entered
        }

        /// Puts `target` on the guard of an exact run. `false` when it is there or the run stopped.
        #[cold]
        #[inline(never)]
        fn enter_past_tree<F: Json>(target: usize, instance: &F::Node<'_>) -> bool {
            let Some(instance) = instance.container_identity().filter(|_| is_exact()) else {
                return false;
            };
            with_state(|state| state.enter(Running { target, instance }))
        }

        #[cold]
        #[inline(never)]
        fn leave_past_tree() {
            with_state(State::leave);
        }

        /// [`enter_past_tree`] for a target whose result is not kept.
        #[cold]
        #[inline(never)]
        fn start_past_tree<F: Json>(target: usize, instance: &F::Node<'_>) -> bool {
            let entered = enter_past_tree::<F>(target, instance);
            if entered {
                with_state(|state| {
                    let run = state.results.start();
                    state.unkept.push(run);
                });
            }
            entered
        }

        /// Ends [`start_past_tree`]. Results that came back to the target are dropped.
        #[cold]
        #[inline(never)]
        fn end_past_tree() {
            with_state(|state| {
                let own = state.leave();
                let run = state.unkept.pop().expect("a target runs");
                state.results.keep(None, Some(own), false, false, run);
            });
        }

        /// Whether a run past the tree guards `instance` in `State`, and not on the marks.
        #[inline]
        fn is_guarded_past_tree<F: Json>(instance: &F::Node<'_>) -> bool {
            !F::ACYCLIC && is_exact() && instance.container_identity().is_some()
        }

        /// Puts `mark` of the target to run on the guard. `false` when the instance is being
        /// checked against the target already: it accepts. [`leave_target`] ends it. Both return
        /// before the target runs, so that they take no stack at each level.
        #[inline]
        #[must_use]
        pub fn enter_target<F: Json>(
            marks: &Stack<(usize, usize)>,
            mark: (usize, usize),
            instance: &F::Node<'_>,
        ) -> bool {
            if leaves_tree::<F>(instance) {
                enter_past_tree::<F>(mark.0, instance)
            } else {
                enter_on_tree::<F>(marks, mark, instance)
            }
        }

        #[inline]
        pub fn leave_target<F: Json>(marks: &Stack<(usize, usize)>, instance: &F::Node<'_>) {
            if is_guarded_past_tree::<F>(instance) {
                leave_past_tree();
            } else {
                marks.pop(1);
            }
        }

        /// [`enter_target`] for a reference that nothing but a value that contains itself brings
        /// back to its instance: a run on a tree needs no mark.
        #[inline]
        #[must_use]
        pub fn enter_member<F: Json>(level: &Level, target: usize, instance: &F::Node<'_>) -> bool {
            level.is_on_tree()
                || !leaves_tree::<F>(instance)
                || enter_past_tree::<F>(target, instance)
        }

        #[inline]
        pub fn leave_member<F: Json>(level: &Level, instance: &F::Node<'_>) {
            if !level.is_on_tree() && is_guarded_past_tree::<F>(instance) {
                leave_past_tree();
            }
        }

        /// [`enter_target`] for a call giving the errors of the target or what it evaluates: nothing
        /// inside itself.
        #[inline]
        #[must_use]
        pub fn enter_target_errors<F: Json>(
            marks: &Stack<(usize, usize)>,
            mark: (usize, usize),
            instance: &F::Node<'_>,
        ) -> bool {
            if leaves_tree::<F>(instance) {
                start_past_tree::<F>(mark.0, instance)
            } else {
                enter_on_tree::<F>(marks, mark, instance)
            }
        }

        #[inline]
        pub fn leave_target_errors<F: Json>(marks: &Stack<(usize, usize)>, instance: &F::Node<'_>) {
            if is_guarded_past_tree::<F>(instance) {
                end_past_tree();
            } else {
                marks.pop(1);
            }
        }

        /// [`enter_member`] for a call reporting the errors of the target.
        #[inline]
        #[must_use]
        pub fn enter_member_errors<F: Json>(target: usize, instance: &F::Node<'_>) -> bool {
            !leaves_tree::<F>(instance) || start_past_tree::<F>(target, instance)
        }

        #[inline]
        pub fn leave_member_errors<F: Json>(instance: &F::Node<'_>) {
            if is_guarded_past_tree::<F>(instance) {
                end_past_tree();
            }
        }

        /// [`guard`](super::evaluation::guard) for the targets that `evaluate` runs.
        #[must_use]
        pub fn guard<F: Json>(
            marks: &Stack<(usize, usize)>,
            mark: (usize, usize),
            instance: &F::Node<'_>,
            enter: bool,
        ) -> bool {
            let Some(identity) = instance.container_identity().filter(|_| is_exact()) else {
                if enter && leaves_tree::<F>(instance) {
                    return true;
                }
                return super::evaluation::guard(marks, mark, enter);
            };
            with_state(|state| {
                if enter {
                    !state.enter(Running {
                        target: mark.0,
                        instance: identity,
                    })
                } else {
                    let own = state.leave();
                    let run = state.results.start();
                    state.results.keep(None, Some(own), false, false, run);
                    false
                }
            })
        }

        /// Whether `target` accepts `instance`, for a run past the tree. Without an answer the
        /// target has to run and give [`end_check`] its result. No function here calls it, as that
        /// would take a stack frame at each level.
        #[cold]
        #[inline(never)]
        pub fn start_target<'a, F: Json>(
            target: fn(F::Node<'a>) -> bool,
            instance: &F::Node<'a>,
            scope: fn() -> usize,
        ) -> Option<bool> {
            if !is_exact() {
                return Some(true);
            }
            let Some(identity) = instance.container_identity() else {
                with_state(|state| state.checks.push(None));
                return None;
            };
            start_check(target as usize, identity, scope, Check::IsValid)
        }

        /// The kept result of `check`. Without one the check has to run and give [`end_check`] its
        /// result.
        #[inline(never)]
        fn start_check(
            target: usize,
            instance: NodeIdentity,
            scope: fn() -> usize,
            check: Check,
        ) -> Option<bool> {
            let key = ResultKey {
                running: Running { target, instance },
                scope: scope(),
                check,
            };
            with_state(|state| {
                let kept = state.results.get(key);
                if kept.is_none() {
                    let run = state.results.start();
                    state.checks.push(Some((key, run)));
                }
                kept
            })
        }

        /// Keeps `result` of the innermost check running, and gives it back.
        #[inline(never)]
        #[must_use]
        pub fn end_check(result: bool) -> bool {
            with_state(|state| {
                let Some((key, run)) = state.checks.pop().expect("a check runs") else {
                    return;
                };
                let own = (state.guard.last() == Some(&key.running)).then(|| state.guard.len() - 1);
                state.results.keep(Some(key), own, result, result, run);
            });
            result
        }

        /// [`start_target`] for whether `target` evaluates the member `name` of `instance`.
        #[cold]
        #[inline(never)]
        pub(super) fn start_member<F: Json>(
            target: usize,
            instance: &F::Node<'_>,
            scope: fn() -> usize,
            name: &str,
        ) -> Option<bool> {
            let number = with_state(|state| {
                if let Some(&number) = state.names.get(name) {
                    return number;
                }
                let number = state.names.len();
                state.names.insert(name.into(), number);
                number
            });
            start_item::<F>(target, instance, scope, number)
        }

        /// [`start_target`] for whether `target` evaluates the item of `instance` at `index`.
        #[cold]
        #[inline(never)]
        pub(super) fn start_item<F: Json>(
            target: usize,
            instance: &F::Node<'_>,
            scope: fn() -> usize,
            index: usize,
        ) -> Option<bool> {
            let Some(instance) = instance.container_identity().filter(|_| is_exact()) else {
                return Some(false);
            };
            start_check(target, instance, scope, Check::Evaluates(index))
        }
    }
    /// Results of `$ref` cycles that reach deeper instances, so the keywords that reach one
    /// instance through the same cycle validate it once per run.
    pub mod ref_memo {
        use std::{
            cell::{Cell, RefCell},
            hash::Hash,
            mem::{self, ManuallyDrop},
        };

        use ahash::AHashMap;

        use super::nesting;
        use crate::{
            json::{Json, Node, NodeIdentity},
            validator::{MemoKey, ScalarScopes, MEMO_MIN_VISITS},
        };

        type Results<K> = Option<AHashMap<K, bool>>;
        /// Results by member name.
        type ByName = AHashMap<Box<str>, bool>;

        /// What this thread keeps for a run, and the dynamic scopes seen on it.
        struct Memo {
            results: Results<(usize, MemoKey)>,
            /// Results under a dynamic scope, by the scope's identity in `scopes`.
            scoped_results: Results<(usize, usize, MemoKey)>,
            scalar_scopes: Option<ScalarScopes>,
            /// Code addresses stay fixed, so an identity holds across runs.
            scopes: Option<Scopes>,
            /// Whether `unevaluatedProperties` checks evaluated a member, by its name.
            key_results: Option<AHashMap<(usize, usize, NodeIdentity), ByName>>,
            /// Whether `unevaluatedItems` checks evaluated an item, by its index.
            item_results: Results<(usize, usize, NodeIdentity, usize)>,
        }

        impl Memo {
            const EMPTY: Self = Self {
                results: None,
                scoped_results: None,
                scalar_scopes: None,
                scopes: None,
                key_results: None,
                item_results: None,
            };

            #[inline]
            fn clear_scalar_scopes(&mut self) {
                if let Some(scopes) = &mut self.scalar_scopes {
                    scopes.clear();
                }
            }
        }

        std::thread_local! {
            /// Targets computed so far; a call's share of it decides whether its result is kept.
            static VISITS: Cell<u32> = const { Cell::new(0) };
            /// Re-entries cut short so far. A check that cut one evaluated less than it would on
            /// another path to it, so its result is not kept.
            static CUTS: Cell<u32> = const { Cell::new(0) };
            static MEMO: RefCell<Memo> = const { RefCell::new(Memo::EMPTY) };
            /// Replaces `MEMO` once the exiting thread dropped it. Nothing drops this one, so the
            /// outermost [`CallAtExit`] empties it.
            static MEMO_AT_EXIT: RefCell<ManuallyDrop<Memo>> =
                const { RefCell::new(ManuallyDrop::new(Memo::EMPTY)) };
            static CALLS_AT_EXIT: Cell<u32> = const { Cell::new(0) };
        }

        #[inline]
        fn with_memo<T>(f: impl Fn(&mut Memo) -> T) -> T {
            MEMO.try_with(|memo| f(&mut memo.borrow_mut()))
                .unwrap_or_else(|_| with_memo_at_exit(f))
        }

        #[cold]
        fn with_memo_at_exit<T>(f: impl Fn(&mut Memo) -> T) -> T {
            MEMO_AT_EXIT.with_borrow_mut(|memo| f(memo))
        }

        /// A call that keeps its result in `MEMO_AT_EXIT`.
        struct CallAtExit;

        impl CallAtExit {
            #[cold]
            fn start() -> Self {
                CALLS_AT_EXIT.set(CALLS_AT_EXIT.get() + 1);
                Self
            }
        }

        impl Drop for CallAtExit {
            #[cold]
            fn drop(&mut self) {
                let outer = CALLS_AT_EXIT.get() - 1;
                CALLS_AT_EXIT.set(outer);
                if outer == 0 {
                    drop(with_memo_at_exit(|memo| mem::replace(memo, Memo::EMPTY)));
                }
            }
        }

        /// The kept result `find` gives, and what to hold while computing a missing one.
        #[inline]
        fn look_up(find: impl Fn(&mut Memo) -> Option<bool>) -> (Option<bool>, Option<CallAtExit>) {
            MEMO.try_with(|memo| (find(&mut memo.borrow_mut()), None))
                .unwrap_or_else(|_| {
                    let call = CallAtExit::start();
                    (with_memo_at_exit(find), Some(call))
                })
        }

        /// Each dynamic scope's identity, by the code it binds the looked-up names to.
        #[derive(Default)]
        struct Scopes {
            identities: AHashMap<Box<[usize]>, usize>,
            /// The bindings of each identity.
            bindings: Vec<Box<[usize]>>,
            /// The identity given last, which nested calls in one scope ask for again.
            last: usize,
        }

        /// Drops the results of the previous run on this thread.
        #[inline]
        pub fn clear() {
            with_memo(|memo| {
                memo.results = None;
                memo.clear_scalar_scopes();
            });
        }

        /// Drops the results [`is_valid_in_scope`] kept in the previous run on this thread.
        #[inline]
        pub fn clear_in_scope() {
            with_memo(|memo| {
                memo.scoped_results = None;
                memo.clear_scalar_scopes();
            });
        }

        /// The key of `instance`'s kept results, and whether the walk on it starts a scalar's
        /// scope, which then ends with [`end_scalar_scope`].
        #[inline]
        fn memo_key<F: Json>(instance: &F::Node<'_>) -> Option<(MemoKey, bool)> {
            if let Some(identity) = instance.container_identity() {
                return Some((MemoKey::Container(identity), false));
            }
            let identity = instance.identity()?;
            Some(with_memo(|memo| {
                memo.scalar_scopes
                    .get_or_insert_with(ScalarScopes::default)
                    .start(identity)
            }))
        }

        #[inline]
        fn end_scalar_scope() {
            with_memo(|memo| {
                if let Some(scopes) = &mut memo.scalar_scopes {
                    scopes.end();
                }
            });
        }

        /// Drops the results [`key_evaluated`] and [`item_evaluated`] kept in the previous run on
        /// this thread.
        #[inline]
        pub fn clear_evaluated() {
            with_memo(|memo| {
                memo.key_results = None;
                memo.item_results = None;
            });
        }

        /// Records a re-entry an evaluation check cut short.
        #[inline]
        pub fn cut() {
            CUTS.set(CUTS.get().wrapping_add(1));
        }

        /// `target(instance, object, key)`: whether the `$ref` target that `target` checks
        /// evaluates the member `key` of `instance`. Computed once per member and dynamic `scope`,
        /// once it costs enough to keep.
        #[inline]
        pub fn key_evaluated<'a, F: Json, M>(
            target: fn(F::Node<'a>, M, &str) -> bool,
            instance: F::Node<'a>,
            object: M,
            key: &str,
            scope: fn() -> usize,
        ) -> bool {
            if nesting::leaves_tree::<F>(&instance) {
                return match nesting::start_member::<F>(target as usize, &instance, scope, key) {
                    Some(evaluates) => evaluates,
                    None => nesting::end_check(target(instance, object, key)),
                };
            }
            let Some(identity) = instance.container_identity() else {
                return target(instance, object, key);
            };
            let entry = (target as usize, scope(), identity);
            let (found, _call) =
                look_up(|memo| memo.key_results.as_ref()?.get(&entry)?.get(key).copied());
            if let Some(evaluated) = found {
                return evaluated;
            }
            let evaluated = compute_check(|| target(instance, object, key));
            if let Some(evaluated) = evaluated.kept {
                with_memo(|memo| {
                    memo.key_results
                        .get_or_insert_with(AHashMap::new)
                        .entry(entry)
                        .or_default()
                        .insert(key.into(), evaluated);
                });
            }
            evaluated.value
        }

        /// `target(instance, array, index, item)`: [`key_evaluated`] for the item at `index`.
        #[inline]
        pub fn item_evaluated<'a, F: Json, A>(
            target: fn(F::Node<'a>, A, usize, F::Node<'a>) -> bool,
            instance: F::Node<'a>,
            array: A,
            index: usize,
            item: F::Node<'a>,
            scope: fn() -> usize,
        ) -> bool {
            if nesting::leaves_tree::<F>(&instance) {
                return match nesting::start_item::<F>(target as usize, &instance, scope, index) {
                    Some(evaluates) => evaluates,
                    None => nesting::end_check(target(instance, array, index, item)),
                };
            }
            let Some(identity) = instance.container_identity() else {
                return target(instance, array, index, item);
            };
            let key = (target as usize, scope(), identity, index);
            let (found, _call) = look_up(|memo| memo.item_results.as_ref()?.get(&key).copied());
            if let Some(evaluated) = found {
                return evaluated;
            }
            let evaluated = compute_check(|| target(instance, array, index, item));
            if let Some(evaluated) = evaluated.kept {
                with_memo(|memo| {
                    memo.item_results
                        .get_or_insert_with(AHashMap::new)
                        .insert(key, evaluated);
                });
            }
            evaluated.value
        }

        /// A computed evaluation check.
        struct ComputedCheck {
            value: bool,
            /// `value`, when it costs enough to keep and no re-entry was cut short computing it.
            kept: Option<bool>,
        }

        #[inline]
        fn compute_check(compute: impl FnOnce() -> bool) -> ComputedCheck {
            let visit = VISITS.get();
            VISITS.set(visit.wrapping_add(1));
            let cuts = CUTS.get();
            let value = compute();
            let keep = VISITS.get().wrapping_sub(visit) >= MEMO_MIN_VISITS && CUTS.get() == cuts;
            ComputedCheck {
                value,
                kept: keep.then_some(value),
            }
        }

        /// `target(instance)`, computed once per container once it costs enough to keep.
        #[inline]
        pub fn is_valid<'a, F: Json>(
            target: fn(F::Node<'a>) -> bool,
            instance: F::Node<'a>,
        ) -> bool {
            if nesting::leaves_tree::<F>(&instance) {
                return target(instance);
            }
            let Some((key, opened)) = memo_key::<F>(&instance) else {
                return target(instance);
            };
            let valid = kept(
                |memo| &mut memo.results,
                (target as usize, key),
                || target(instance),
            );
            if opened {
                end_scalar_scope();
            }
            valid
        }

        /// [`is_valid`] for a target whose result depends on the dynamic scope: `scope` gives the
        /// scope's identity, so a result is kept for the scope it was computed in.
        #[inline]
        pub fn is_valid_in_scope<'a, F: Json>(
            target: fn(F::Node<'a>) -> bool,
            instance: F::Node<'a>,
            scope: fn() -> usize,
        ) -> bool {
            if nesting::leaves_tree::<F>(&instance) {
                return target(instance);
            }
            let Some((key, opened)) = memo_key::<F>(&instance) else {
                return target(instance);
            };
            let valid = kept(
                |memo| &mut memo.scoped_results,
                (target as usize, scope(), key),
                || target(instance),
            );
            if opened {
                end_scalar_scope();
            }
            valid
        }

        /// The identity of the dynamic scope given by `bindings`: for each name a dynamic
        /// reference looks up, the address of the code bound to it, or `0` when unbound.
        #[must_use]
        #[inline]
        pub fn scope<const N: usize>(bindings: &[usize; N]) -> usize {
            with_memo(|memo| {
                let scopes = memo.scopes.get_or_insert_with(Scopes::default);
                if scopes.bindings.get(scopes.last).is_some_and(|last| {
                    last.len() == N && last.iter().zip(bindings).all(|(last, bound)| last == bound)
                }) {
                    return scopes.last;
                }
                let scope = if let Some(&scope) = scopes.identities.get(&bindings[..]) {
                    scope
                } else {
                    let scope = scopes.bindings.len();
                    scopes.identities.insert(bindings[..].into(), scope);
                    scopes.bindings.push(bindings[..].into());
                    scope
                };
                scopes.last = scope;
                scope
            })
        }

        /// The kept result under `key`, or `compute`'s, kept once it costs enough.
        #[inline]
        fn kept<K: Copy + Hash + Eq>(
            results: impl Fn(&mut Memo) -> &mut Results<K>,
            key: K,
            compute: impl FnOnce() -> bool,
        ) -> bool {
            let (found, _call) = look_up(|memo| results(memo).as_ref()?.get(&key).copied());
            if let Some(valid) = found {
                return valid;
            }
            let visit = VISITS.get();
            VISITS.set(visit.wrapping_add(1));
            let valid = compute();
            if VISITS.get().wrapping_sub(visit) >= MEMO_MIN_VISITS {
                with_memo(|memo| {
                    results(memo)
                        .get_or_insert_with(AHashMap::new)
                        .insert(key, valid);
                });
            }
            valid
        }
    }
    pub mod unique_items {
        pub use crate::unique::is_unique;
    }
    pub mod cmp {
        pub use crate::cmp::{equal, equal_numbers};
    }
    /// String lengths in code points, as `minLength` and `maxLength` count them.
    pub mod string {
        /// Number of code points in `text`.
        #[inline]
        #[must_use]
        pub fn length(text: &str) -> u64 {
            bytecount::num_chars(text.as_bytes()) as u64
        }

        /// Whether `text` has between `min` and `max` code points, both included.
        #[inline]
        #[must_use]
        pub fn length_within(text: &str, min: u64, max: u64) -> bool {
            // A code point takes one to four bytes, so the count lies in `ceil(bytes / 4)..=bytes`.
            let bytes = text.len() as u64;
            let fewest = bytes.div_ceil(4);
            if bytes < min || fewest > max {
                return false;
            }
            if min <= fewest && bytes <= max {
                return true;
            }
            (min..=max).contains(&length(text))
        }
    }
    pub mod custom {
        use crate::{
            json::{Json, Node},
            paths::Location,
        };

        #[must_use]
        pub fn location(path: &str) -> Location {
            Location::from_generated(path)
        }

        /// Run a custom keyword and fill in error context exactly like the runtime validator's `CustomKeyword` wrapper.
        pub fn validate<'i, F: Json>(
            keyword: &dyn crate::Keyword<'i, F>,
            instance: &F::Node<'i>,
            instance_path: Location,
            schema_path: &'static str,
            keyword_name: &str,
        ) -> Option<crate::ValidationError<'i>> {
            match keyword.validate(instance.clone()) {
                Ok(()) => None,
                Err(error) => Some(error.with_generated_context(
                    instance.to_value(),
                    instance_path,
                    super::schema_location(schema_path),
                    keyword_name,
                )),
            }
        }

        /// Report a custom keyword's errors: its `validate` error when only the first is wanted,
        /// its `iter_errors` otherwise, with context filled in exactly like [`validate`] does.
        /// `true` when the caller must stop.
        pub fn errors<'i, F: Json>(
            keyword: &dyn crate::Keyword<'i, F>,
            instance: &F::Node<'i>,
            instance_path: Location,
            schema_path: &'static str,
            keyword_name: &str,
            errors: &mut super::error::Errors<'i>,
        ) -> bool {
            if errors.first_only() {
                return validate(keyword, instance, instance_path, schema_path, keyword_name)
                    .is_some_and(|error| errors.push(error));
            }
            let mut found = keyword.iter_errors(instance.clone()).peekable();
            if found.peek().is_none() {
                return false;
            }
            let value = instance.to_value();
            for error in found {
                let _ = errors.push(error.with_generated_context(
                    value.clone(),
                    instance_path.clone(),
                    super::schema_location(schema_path),
                    keyword_name,
                ));
            }
            false
        }
    }
    pub mod types {
        /// Integer check per drafts 6+: floats with zero fractional part count.
        #[must_use]
        pub fn is_integer(n: &serde_json::Number) -> bool {
            jsonschema_value::types::number_is_integer(n)
        }
        /// Integer check per draft 4: numbers written with a decimal point are not integers.
        #[must_use]
        pub fn is_integer_draft4(n: &serde_json::Number) -> bool {
            crate::keywords::legacy::type_draft_4::is_integer(n)
        }
    }
    pub mod format {
        use std::{cell::RefCell, thread::LocalKey};

        #[cfg(feature = "idna")]
        pub use crate::keywords::format::is_valid_idn_hostname;
        pub use crate::keywords::format::{
            is_valid_date, is_valid_datetime, is_valid_duration, is_valid_fancy_regex_engine_regex,
            is_valid_hostname, is_valid_hostname_rfc1034, is_valid_ipv4, is_valid_ipv6,
            is_valid_iri, is_valid_iri_reference, is_valid_json_pointer, is_valid_regex,
            is_valid_regex_engine_regex, is_valid_relative_json_pointer, is_valid_time,
            is_valid_uri, is_valid_uri_reference, is_valid_uri_template, is_valid_uuid,
        };

        // Without `idna` the format is unknown, and an unknown format accepts every instance.
        #[cfg(not(feature = "idna"))]
        #[must_use]
        pub fn is_valid_idn_hostname(_: &str) -> bool {
            true
        }

        /// Per-call memoization cache for URI/IRI `format` checks in generated validators.
        pub type Cache = std::collections::HashMap<Box<str>, bool, ahash::RandomState>;

        /// `is_valid(text)`, kept in `cache`.
        #[inline]
        pub fn cached(
            cache: &'static LocalKey<RefCell<Cache>>,
            text: &str,
            is_valid: impl Fn(&str) -> bool,
        ) -> bool {
            cache
                .try_with(|cache| {
                    let mut cache = cache.borrow_mut();
                    if let Some(&valid) = cache.get(text) {
                        return valid;
                    }
                    let valid = is_valid(text);
                    cache.insert(Box::from(text), valid);
                    valid
                })
                .unwrap_or_else(|_| is_valid(text))
        }

        #[inline]
        pub fn clear(cache: &'static LocalKey<RefCell<Cache>>) {
            let _ = cache.try_with(|cache| cache.borrow_mut().clear());
        }

        /// Validate an email format using configured [`crate::EmailOptions`].
        #[must_use]
        pub fn is_valid_email_with_options(
            value: &str,
            options: Option<&crate::EmailOptions>,
        ) -> bool {
            crate::keywords::format::is_valid_email(value, options.map(|opts| &opts.inner))
        }

        /// Validate an IDN email format using configured [`crate::EmailOptions`].
        #[cfg(feature = "idna")]
        #[must_use]
        pub fn is_valid_idn_email_with_options(
            value: &str,
            options: Option<&crate::EmailOptions>,
        ) -> bool {
            crate::keywords::format::is_valid_idn_email(value, options.map(|opts| &opts.inner))
        }

        // Without `idna` the format is unknown, and an unknown format accepts every instance.
        #[cfg(not(feature = "idna"))]
        #[must_use]
        pub fn is_valid_idn_email_with_options(_: &str, _: Option<&crate::EmailOptions>) -> bool {
            true
        }
    }
    pub mod content {
        pub use crate::{
            content_encoding::{
                from_base16, from_base32, from_base32hex, from_base64, from_base64url, is_base16,
                is_base32, is_base32hex, is_base64, is_base64url,
            },
            content_media_type::is_json,
        };
    }
    pub mod numeric {
        /// Compare `value` >= `limit` using runtime numeric semantics.
        pub fn ge<T>(value: &serde_json::Number, limit: T) -> bool
        where
            T: Copy + num_traits::ToPrimitive,
            u64: jsonschema_value::num_cmp::NumCmp<T>,
            i64: jsonschema_value::num_cmp::NumCmp<T>,
            f64: jsonschema_value::num_cmp::NumCmp<T>,
        {
            crate::numeric::ge(value, limit)
        }

        /// Compare `value` <= `limit` using runtime numeric semantics.
        pub fn le<T>(value: &serde_json::Number, limit: T) -> bool
        where
            T: Copy + num_traits::ToPrimitive,
            u64: jsonschema_value::num_cmp::NumCmp<T>,
            i64: jsonschema_value::num_cmp::NumCmp<T>,
            f64: jsonschema_value::num_cmp::NumCmp<T>,
        {
            crate::numeric::le(value, limit)
        }

        pub fn eq<T>(value: &serde_json::Number, limit: T) -> bool
        where
            T: Copy + num_traits::ToPrimitive,
            u64: jsonschema_value::num_cmp::NumCmp<T>,
            i64: jsonschema_value::num_cmp::NumCmp<T>,
            f64: jsonschema_value::num_cmp::NumCmp<T>,
        {
            crate::numeric::eq(value, limit)
        }

        /// Compare `value` > `limit` using runtime numeric semantics.
        pub fn gt<T>(value: &serde_json::Number, limit: T) -> bool
        where
            T: Copy + num_traits::ToPrimitive,
            u64: jsonschema_value::num_cmp::NumCmp<T>,
            i64: jsonschema_value::num_cmp::NumCmp<T>,
            f64: jsonschema_value::num_cmp::NumCmp<T>,
        {
            crate::numeric::gt(value, limit)
        }

        /// Compare `value` < `limit` using runtime numeric semantics.
        pub fn lt<T>(value: &serde_json::Number, limit: T) -> bool
        where
            T: Copy + num_traits::ToPrimitive,
            u64: jsonschema_value::num_cmp::NumCmp<T>,
            i64: jsonschema_value::num_cmp::NumCmp<T>,
            f64: jsonschema_value::num_cmp::NumCmp<T>,
        {
            crate::numeric::lt(value, limit)
        }

        /// Check `multipleOf` with integer divisors using runtime numeric semantics.
        #[must_use]
        pub fn is_multiple_of_integer(value: &serde_json::Number, multiple: f64) -> bool {
            crate::numeric::is_multiple_of_integer(value, multiple)
        }

        /// Check `multipleOf` with fractional divisors using runtime numeric semantics.
        #[must_use]
        pub fn is_multiple_of_float(value: &serde_json::Number, multiple: f64) -> bool {
            crate::numeric::is_multiple_of_float(value, multiple)
        }

        /// Check `multipleOf` with whole divisors past `2^53` using runtime numeric semantics.
        #[must_use]
        pub fn is_multiple_of_whole(value: &serde_json::Number, multiple: u64) -> bool {
            crate::numeric::is_multiple_of_whole(value, multiple)
        }

        /// Check numeric bounds with a compiled descriptor for arbitrary-precision schemas.
        #[cfg(feature = "arbitrary-precision")]
        #[must_use]
        pub fn check_compiled_bound(
            value: &serde_json::Number,
            op: u8,
            limit_literal: &'static str,
        ) -> bool {
            use jsonschema_value::numeric_check::{
                check_bound, compile_bound, BoundOp, CompiledBound,
            };

            #[inline]
            fn literal_key(literal: &'static str) -> (usize, usize) {
                (literal.as_ptr() as usize, literal.len())
            }

            type BoundCache =
                std::cell::RefCell<ahash::AHashMap<((usize, usize), u8), CompiledBound>>;
            std::thread_local! {
                static CACHE: BoundCache = std::cell::RefCell::new(ahash::AHashMap::default());
            }

            let op_tag = op;
            let Some(op) = BoundOp::from_u8(op_tag) else {
                unreachable!("codegen emits only bound op tags 0..=3")
            };
            let key = (literal_key(limit_literal), op_tag);

            let compile = || {
                let limit = serde_json::from_str::<serde_json::Number>(limit_literal)
                    .expect("Codegen emitted an invalid numeric literal");
                compile_bound(op, &limit)
            };
            CACHE
                .try_with(|cache| {
                    let mut cache = cache.borrow_mut();
                    check_bound(cache.entry(key).or_insert_with(compile), value)
                })
                .unwrap_or_else(|_| check_bound(&compile(), value))
        }

        /// Check `multipleOf` with a compiled descriptor for arbitrary-precision schemas.
        #[cfg(feature = "arbitrary-precision")]
        #[must_use]
        pub fn check_compiled_multiple_of(
            value: &serde_json::Number,
            limit_literal: &'static str,
        ) -> bool {
            use jsonschema_value::numeric_check::{
                check_multiple_of, compile_multiple_of, CompiledMultipleOf,
            };

            #[inline]
            fn literal_key(literal: &'static str) -> (usize, usize) {
                (literal.as_ptr() as usize, literal.len())
            }

            std::thread_local! {
                static CACHE: std::cell::RefCell<ahash::AHashMap<(usize, usize), CompiledMultipleOf>> =
                    std::cell::RefCell::new(ahash::AHashMap::default());
            }
            let key = literal_key(limit_literal);

            let compile = || {
                let limit = serde_json::from_str::<serde_json::Number>(limit_literal)
                    .expect("Codegen emitted an invalid numeric literal");
                compile_multiple_of(&limit)
            };
            CACHE
                .try_with(|cache| {
                    let mut cache = cache.borrow_mut();
                    check_multiple_of(cache.entry(key).or_insert_with(compile), value)
                })
                .unwrap_or_else(|_| check_multiple_of(&compile(), value))
        }
    }

    pub use crate::evaluation::generated as evaluation;

    /// The schema path of an error a generated validator reports, shared by every error at that
    /// site on this thread instead of allocated per error.
    fn schema_location(path: &'static str) -> crate::paths::Location {
        /// Every site's location, and the last one asked for, as errors at one site come in runs.
        #[derive(Default)]
        struct Locations {
            last: Option<((usize, usize), crate::paths::Location)>,
            all: ahash::AHashMap<(usize, usize), crate::paths::Location>,
        }
        std::thread_local! {
            static LOCATIONS: std::cell::RefCell<Locations> = std::cell::RefCell::default();
        }
        if path.is_empty() {
            return crate::paths::Location::new();
        }
        let key = (path.as_ptr().addr(), path.len());
        // During thread teardown the cache is gone, and the path is built as it would be without it.
        LOCATIONS
            .try_with(|locations| {
                let mut locations = locations.borrow_mut();
                if let Some((last, location)) = &locations.last {
                    if *last == key {
                        return location.clone();
                    }
                }
                let location = locations
                    .all
                    .entry(key)
                    .or_insert_with(|| crate::paths::Location::from_generated(path))
                    .clone();
                locations.last = Some((key, location.clone()));
                location
            })
            .unwrap_or_else(|_| crate::paths::Location::from_generated(path))
    }

    pub mod error {
        use serde_json::Value;

        use crate::{
            paths::Location,
            types::{JsonType, JsonTypeSet},
            unfinished_matches::MatchAssumptions,
            validator::LazyEvaluationPath,
            ErrorIterator, LazyInstance, ValidationError,
        };

        use super::unfinished_matches::{reached_unfinished_match, with_assumptions};

        /// Wrap errors collected by generated `collect_errors` code into an [`ErrorIterator`].
        #[inline]
        #[must_use]
        pub fn iterator_from(errors: Vec<ValidationError<'_>>) -> ErrorIterator<'_> {
            ErrorIterator::from_iterator(errors.into_iter())
        }

        fn parse_base(base: &str) -> referencing::Uri<String> {
            referencing::uri::from_str(base).expect("the generator writes a URI base")
        }

        /// An error of the root schema, in the resource at `base`.
        pub(super) fn at_root<'i>(
            instance: LazyInstance<'i>,
            base: Option<&str>,
        ) -> ValidationError<'i> {
            let mut error = false_schema("", Location::new(), instance);
            let mut buffer = referencing::uri::EncodedBuffer::new();
            error.locate_in(base.map(parse_base).as_ref(), 0, &mut buffer);
            error
        }

        /// Errors reported by generated code: all of them for `iter_errors`, or only the first
        /// one for `validate`.
        pub enum Errors<'i> {
            First(Option<ValidationError<'i>>),
            All(Vec<ValidationError<'i>>),
        }

        impl<'i> Errors<'i> {
            #[inline]
            #[must_use]
            pub fn new(first_only: bool) -> Self {
                if first_only {
                    Self::First(None)
                } else {
                    Self::All(Vec::new())
                }
            }

            /// Records `error`; `true` when the caller must stop because only the first error
            /// is wanted.
            #[inline]
            #[must_use]
            pub fn push(&mut self, error: ValidationError<'i>) -> bool {
                match self {
                    Self::First(first) => {
                        *first = Some(error);
                        true
                    }
                    Self::All(errors) => {
                        errors.push(error);
                        false
                    }
                }
            }

            #[inline]
            #[must_use]
            pub fn first_only(&self) -> bool {
                matches!(self, Self::First(_))
            }

            /// Whether the run keeps where it reached unfinished matches: one that reports every
            /// error, after a run that reached one.
            #[inline]
            fn keeps_sites(&self) -> bool {
                !self.first_only() && reached_unfinished_match()
            }

            /// Where the errors recorded next start, for one call of
            /// [`Self::place_below_reference`], [`Self::nest_under`] or [`Self::locate_in`].
            #[inline]
            #[must_use]
            pub fn mark(&self) -> usize {
                if self.keeps_sites() {
                    with_assumptions(MatchAssumptions::mark_sites);
                }
                match self {
                    Self::First(first) => usize::from(first.is_some()),
                    Self::All(errors) => errors.len(),
                }
            }

            fn since(&mut self, start: usize) -> &mut [ValidationError<'i>] {
                match self {
                    Self::First(first) => {
                        let first = first.as_mut().map(std::slice::from_mut).unwrap_or_default();
                        let start = start.min(first.len());
                        &mut first[start..]
                    }
                    Self::All(errors) => &mut errors[start..],
                }
            }

            /// Applies `edit` to the errors recorded since `start`, and to the places where the run
            /// reached unfinished matches since then.
            fn edit_since(&mut self, start: usize, mut edit: impl FnMut(&mut ValidationError<'_>)) {
                for error in self.since(start) {
                    error.edit_all(&mut edit);
                }
                if self.keeps_sites() {
                    with_assumptions(|matches| matches.edit_marked_sites(&mut edit));
                }
            }

            /// The errors recorded since `start` come from the subschema at `pointer`, reached
            /// through the reference at `site`: their evaluation paths move from `pointer` to
            /// `site`. With `base`, errors not yet located are placed in that resource, which
            /// starts `offset` bytes into their schema paths.
            pub fn place_below_reference(
                &mut self,
                start: usize,
                pointer: &str,
                base: Option<&str>,
                offset: usize,
                site: &str,
            ) {
                if self.since(start).is_empty() && !self.keeps_sites() {
                    return;
                }
                let mut parsed = None;
                let mut buffer = referencing::uri::EncodedBuffer::new();
                let moves = !pointer.is_empty() || !site.is_empty();
                self.edit_since(start, |error| {
                    if let Some(base) = base {
                        if error.is_unlocated() {
                            let base = parsed.get_or_insert_with(|| parse_base(base));
                            error.locate_in(Some(base), offset, &mut buffer);
                        }
                    }
                    if moves {
                        error.move_evaluation_path(pointer, site);
                    }
                });
            }

            /// The errors recorded since `start` come from the subschema in place at `site`, through
            /// the function that reports them relative to that subschema.
            pub fn nest_under(&mut self, start: usize, site: &str) {
                self.edit_since(start, |error| error.nest_under(site));
            }

            /// Places the errors recorded since `start` and not yet located in the resource at
            /// `base` (the default base for `None`), which starts `offset` bytes into their schema
            /// paths.
            pub fn locate_in(&mut self, start: usize, base: Option<&str>, offset: usize) {
                if self.since(start).is_empty() && !self.keeps_sites() {
                    return;
                }
                let mut parsed = None;
                let mut buffer = referencing::uri::EncodedBuffer::new();
                self.edit_since(start, |error| {
                    if error.is_unlocated() {
                        let base = parsed.get_or_insert_with(|| base.map(parse_base));
                        error.locate_in(base.as_ref(), offset, &mut buffer);
                    }
                });
            }

            #[inline]
            #[must_use]
            pub fn into_first(self) -> Option<ValidationError<'i>> {
                match self {
                    Self::First(first) => first,
                    Self::All(errors) => errors.into_iter().next(),
                }
            }

            #[inline]
            #[must_use]
            pub fn into_vec(self) -> Vec<ValidationError<'i>> {
                match self {
                    Self::First(first) => first.into_iter().collect(),
                    Self::All(errors) => errors,
                }
            }
        }

        /// `contentEncoding` keyword violation.
        #[inline]
        pub fn content_encoding<'i>(
            schema_path: &'static str,
            instance_path: Location,
            instance: impl Into<LazyInstance<'i>>,
            encoding: &str,
        ) -> ValidationError<'i> {
            ValidationError::content_encoding(
                super::schema_location(schema_path),
                LazyEvaluationPath::SameAsSchemaPath,
                instance_path,
                instance.into(),
                encoding,
            )
        }

        /// A failure to convert the decoded content, reported at the `contentEncoding` location
        /// as the runtime does.
        #[inline]
        pub fn content_conversion<'i>(
            schema_path: &'static str,
            instance_path: Location,
            instance: impl Into<LazyInstance<'i>>,
            error: ValidationError<'_>,
        ) -> ValidationError<'i> {
            ValidationError::new(
                instance.into(),
                error.into_parts().kind,
                instance_path,
                super::schema_location(schema_path),
                LazyEvaluationPath::SameAsSchemaPath,
            )
        }

        /// `contentMediaType` keyword violation.
        #[inline]
        pub fn content_media_type<'i>(
            schema_path: &'static str,
            instance_path: Location,
            instance: impl Into<LazyInstance<'i>>,
            media_type: &str,
        ) -> ValidationError<'i> {
            ValidationError::content_media_type(
                super::schema_location(schema_path),
                LazyEvaluationPath::SameAsSchemaPath,
                instance_path,
                instance.into(),
                media_type,
            )
        }

        /// `minLength` keyword violation: string is shorter than `limit` characters.
        #[inline]
        pub fn min_length<'i>(
            schema_path: &'static str,
            instance_path: Location,
            instance: impl Into<LazyInstance<'i>>,
            limit: u64,
        ) -> ValidationError<'i> {
            ValidationError::min_length(
                super::schema_location(schema_path),
                LazyEvaluationPath::SameAsSchemaPath,
                instance_path,
                instance.into(),
                limit,
            )
        }

        /// `maxLength` keyword violation: string exceeds `limit` characters.
        #[inline]
        pub fn max_length<'i>(
            schema_path: &'static str,
            instance_path: Location,
            instance: impl Into<LazyInstance<'i>>,
            limit: u64,
        ) -> ValidationError<'i> {
            ValidationError::max_length(
                super::schema_location(schema_path),
                LazyEvaluationPath::SameAsSchemaPath,
                instance_path,
                instance.into(),
                limit,
            )
        }

        /// `pattern` keyword violation.
        #[inline]
        pub fn pattern<'i>(
            schema_path: &'static str,
            instance_path: Location,
            instance: impl Into<LazyInstance<'i>>,
            pattern: &str,
        ) -> ValidationError<'i> {
            ValidationError::pattern(
                super::schema_location(schema_path),
                LazyEvaluationPath::SameAsSchemaPath,
                instance_path,
                instance.into(),
                pattern.to_string(),
            )
        }

        /// `format` keyword violation.
        #[inline]
        pub fn format<'i>(
            schema_path: &'static str,
            instance_path: Location,
            instance: impl Into<LazyInstance<'i>>,
            format: &str,
        ) -> ValidationError<'i> {
            ValidationError::format(
                super::schema_location(schema_path),
                LazyEvaluationPath::SameAsSchemaPath,
                instance_path,
                instance.into(),
                format,
            )
        }

        /// `type` keyword violation for one expected type; [`multiple_types`] takes several.
        #[inline]
        pub fn single_type<'i>(
            schema_path: &'static str,
            instance_path: Location,
            instance: impl Into<LazyInstance<'i>>,
            ty: JsonType,
        ) -> ValidationError<'i> {
            ValidationError::single_type_error(
                super::schema_location(schema_path),
                LazyEvaluationPath::SameAsSchemaPath,
                instance_path,
                instance.into(),
                ty,
            )
        }

        /// `type` keyword violation for a union of expected types.
        #[inline]
        pub fn multiple_types<'i>(
            schema_path: &'static str,
            instance_path: Location,
            instance: impl Into<LazyInstance<'i>>,
            types: JsonTypeSet,
        ) -> ValidationError<'i> {
            ValidationError::multiple_type_error(
                super::schema_location(schema_path),
                LazyEvaluationPath::SameAsSchemaPath,
                instance_path,
                instance.into(),
                types,
            )
        }

        /// `minimum` keyword violation: value is less than `limit`.
        #[inline]
        pub fn minimum<'i>(
            schema_path: &'static str,
            instance_path: Location,
            instance: impl Into<LazyInstance<'i>>,
            limit: Value,
        ) -> ValidationError<'i> {
            ValidationError::minimum(
                super::schema_location(schema_path),
                LazyEvaluationPath::SameAsSchemaPath,
                instance_path,
                instance.into(),
                limit,
            )
        }

        /// `maximum` keyword violation: value exceeds `limit`.
        #[inline]
        pub fn maximum<'i>(
            schema_path: &'static str,
            instance_path: Location,
            instance: impl Into<LazyInstance<'i>>,
            limit: Value,
        ) -> ValidationError<'i> {
            ValidationError::maximum(
                super::schema_location(schema_path),
                LazyEvaluationPath::SameAsSchemaPath,
                instance_path,
                instance.into(),
                limit,
            )
        }

        /// `exclusiveMinimum` keyword violation: value is not strictly greater than `limit`.
        #[inline]
        pub fn exclusive_minimum<'i>(
            schema_path: &'static str,
            instance_path: Location,
            instance: impl Into<LazyInstance<'i>>,
            limit: Value,
        ) -> ValidationError<'i> {
            ValidationError::exclusive_minimum(
                super::schema_location(schema_path),
                LazyEvaluationPath::SameAsSchemaPath,
                instance_path,
                instance.into(),
                limit,
            )
        }

        /// `exclusiveMaximum` keyword violation: value is not strictly less than `limit`.
        #[inline]
        pub fn exclusive_maximum<'i>(
            schema_path: &'static str,
            instance_path: Location,
            instance: impl Into<LazyInstance<'i>>,
            limit: Value,
        ) -> ValidationError<'i> {
            ValidationError::exclusive_maximum(
                super::schema_location(schema_path),
                LazyEvaluationPath::SameAsSchemaPath,
                instance_path,
                instance.into(),
                limit,
            )
        }

        /// `multipleOf` keyword violation (non-arbitrary-precision).
        #[cfg(not(feature = "arbitrary-precision"))]
        #[inline]
        pub fn multiple_of<'i>(
            schema_path: &'static str,
            instance_path: Location,
            instance: impl Into<LazyInstance<'i>>,
            multiple_of: f64,
        ) -> ValidationError<'i> {
            ValidationError::multiple_of(
                super::schema_location(schema_path),
                LazyEvaluationPath::SameAsSchemaPath,
                instance_path,
                instance.into(),
                multiple_of,
            )
        }

        /// `multipleOf` keyword violation (arbitrary-precision).
        #[cfg(feature = "arbitrary-precision")]
        #[inline]
        pub fn multiple_of<'i>(
            schema_path: &'static str,
            instance_path: Location,
            instance: impl Into<LazyInstance<'i>>,
            multiple_of: Value,
        ) -> ValidationError<'i> {
            ValidationError::multiple_of(
                super::schema_location(schema_path),
                LazyEvaluationPath::SameAsSchemaPath,
                instance_path,
                instance.into(),
                multiple_of,
            )
        }

        /// `minItems` keyword violation: array has fewer items than `limit`.
        #[inline]
        pub fn min_items<'i>(
            schema_path: &'static str,
            instance_path: Location,
            instance: impl Into<LazyInstance<'i>>,
            limit: u64,
        ) -> ValidationError<'i> {
            ValidationError::min_items(
                super::schema_location(schema_path),
                LazyEvaluationPath::SameAsSchemaPath,
                instance_path,
                instance.into(),
                limit,
            )
        }

        /// `maxItems` keyword violation: array exceeds `limit` items.
        #[inline]
        pub fn max_items<'i>(
            schema_path: &'static str,
            instance_path: Location,
            instance: impl Into<LazyInstance<'i>>,
            limit: u64,
        ) -> ValidationError<'i> {
            ValidationError::max_items(
                super::schema_location(schema_path),
                LazyEvaluationPath::SameAsSchemaPath,
                instance_path,
                instance.into(),
                limit,
            )
        }

        /// `additionalItems` keyword violation (drafts 4 to 2019-09, array form of `items`).
        #[inline]
        pub fn additional_items<'i>(
            schema_path: &'static str,
            instance_path: Location,
            instance: impl Into<LazyInstance<'i>>,
            limit: usize,
        ) -> ValidationError<'i> {
            ValidationError::additional_items(
                super::schema_location(schema_path),
                LazyEvaluationPath::SameAsSchemaPath,
                instance_path,
                instance.into(),
                limit,
            )
        }

        /// `uniqueItems` keyword violation: array contains duplicate elements.
        #[inline]
        pub fn unique_items<'i>(
            schema_path: &'static str,
            instance_path: Location,
            instance: impl Into<LazyInstance<'i>>,
        ) -> ValidationError<'i> {
            ValidationError::unique_items(
                super::schema_location(schema_path),
                LazyEvaluationPath::SameAsSchemaPath,
                instance_path,
                instance.into(),
            )
        }

        /// `contains` keyword violation: no array item matched the `contains` schema.
        #[inline]
        pub fn contains<'i>(
            schema_path: &'static str,
            instance_path: Location,
            instance: impl Into<LazyInstance<'i>>,
        ) -> ValidationError<'i> {
            ValidationError::contains(
                super::schema_location(schema_path),
                LazyEvaluationPath::SameAsSchemaPath,
                instance_path,
                instance.into(),
            )
        }

        /// `minContains` keyword violation: fewer than `limit` items match `contains`.
        #[inline]
        pub fn min_contains<'i>(
            schema_path: &'static str,
            instance_path: Location,
            instance: impl Into<LazyInstance<'i>>,
            limit: u64,
        ) -> ValidationError<'i> {
            ValidationError::min_contains(
                super::schema_location(schema_path),
                LazyEvaluationPath::SameAsSchemaPath,
                instance_path,
                instance.into(),
                limit,
            )
        }

        /// `maxContains` keyword violation: more than `limit` items match `contains`.
        #[inline]
        pub fn max_contains<'i>(
            schema_path: &'static str,
            instance_path: Location,
            instance: impl Into<LazyInstance<'i>>,
            limit: u64,
        ) -> ValidationError<'i> {
            ValidationError::max_contains(
                super::schema_location(schema_path),
                LazyEvaluationPath::SameAsSchemaPath,
                instance_path,
                instance.into(),
                limit,
            )
        }

        /// `minProperties` keyword violation: object has fewer properties than `limit`.
        #[inline]
        pub fn min_properties<'i>(
            schema_path: &'static str,
            instance_path: Location,
            instance: impl Into<LazyInstance<'i>>,
            limit: u64,
        ) -> ValidationError<'i> {
            ValidationError::min_properties(
                super::schema_location(schema_path),
                LazyEvaluationPath::SameAsSchemaPath,
                instance_path,
                instance.into(),
                limit,
            )
        }

        /// `maxProperties` keyword violation: object exceeds `limit` properties.
        #[inline]
        pub fn max_properties<'i>(
            schema_path: &'static str,
            instance_path: Location,
            instance: impl Into<LazyInstance<'i>>,
            limit: u64,
        ) -> ValidationError<'i> {
            ValidationError::max_properties(
                super::schema_location(schema_path),
                LazyEvaluationPath::SameAsSchemaPath,
                instance_path,
                instance.into(),
                limit,
            )
        }

        /// `propertyNames` keyword violation: `error` is why the subschema rejects one property
        /// name.
        #[inline]
        pub fn property_names<'i>(
            instance_path: Location,
            instance: impl Into<LazyInstance<'i>>,
            error: ValidationError<'_>,
        ) -> ValidationError<'i> {
            ValidationError::property_names(instance_path, instance.into(), error.to_owned())
        }

        /// `required` keyword violation: object is missing `property`.
        #[inline]
        pub fn required<'i>(
            schema_path: &'static str,
            instance_path: Location,
            instance: impl Into<LazyInstance<'i>>,
            property: &str,
        ) -> ValidationError<'i> {
            ValidationError::required(
                super::schema_location(schema_path),
                LazyEvaluationPath::SameAsSchemaPath,
                instance_path,
                instance.into(),
                Value::String(property.to_owned()),
            )
        }

        /// `additionalProperties` keyword violation (the `false` schema form).
        #[inline]
        pub fn additional_properties<'i>(
            schema_path: &'static str,
            instance_path: Location,
            instance: impl Into<LazyInstance<'i>>,
            unexpected: Vec<String>,
        ) -> ValidationError<'i> {
            ValidationError::additional_properties(
                super::schema_location(schema_path),
                LazyEvaluationPath::SameAsSchemaPath,
                instance_path,
                instance.into(),
                unexpected,
            )
        }

        /// `const` keyword violation: instance does not equal the expected constant.
        #[inline]
        pub fn constant<'i>(
            schema_path: &'static str,
            instance_path: Location,
            instance: impl Into<LazyInstance<'i>>,
            expected: &std::sync::Arc<Value>,
        ) -> ValidationError<'i> {
            ValidationError::new(
                instance.into(),
                crate::error::ValidationErrorKind::Constant {
                    expected_value: std::sync::Arc::clone(expected),
                },
                instance_path,
                super::schema_location(schema_path),
                LazyEvaluationPath::SameAsSchemaPath,
            )
        }

        /// `enum` keyword violation: instance does not match any of the allowed values.
        #[inline]
        pub fn enumeration<'i>(
            schema_path: &'static str,
            instance_path: Location,
            instance: impl Into<LazyInstance<'i>>,
            options: &std::sync::Arc<Value>,
        ) -> ValidationError<'i> {
            ValidationError::enumeration(
                super::schema_location(schema_path),
                LazyEvaluationPath::SameAsSchemaPath,
                instance_path,
                instance.into(),
                options,
            )
        }

        /// `false` schema violation: nothing is valid against a `false` schema.
        #[inline]
        pub fn false_schema<'i>(
            schema_path: &'static str,
            instance_path: Location,
            instance: impl Into<LazyInstance<'i>>,
        ) -> ValidationError<'i> {
            ValidationError::false_schema(
                super::schema_location(schema_path),
                LazyEvaluationPath::SameAsSchemaPath,
                instance_path,
                instance.into(),
            )
        }

        /// `not` keyword violation: instance is valid against the negated schema.
        #[inline]
        pub fn not<'i>(
            schema_path: &'static str,
            instance_path: Location,
            instance: impl Into<LazyInstance<'i>>,
            schema: &std::sync::Arc<Value>,
        ) -> ValidationError<'i> {
            ValidationError::not(
                super::schema_location(schema_path),
                LazyEvaluationPath::SameAsSchemaPath,
                instance_path,
                instance.into(),
                std::sync::Arc::clone(schema),
            )
        }

        /// `anyOf` keyword violation: instance is not valid under any of the listed schemas.
        #[inline]
        pub fn any_of<'i>(
            schema_path: &'static str,
            instance_path: Location,
            instance: impl Into<LazyInstance<'i>>,
            context: Vec<Vec<ValidationError<'i>>>,
        ) -> ValidationError<'i> {
            ValidationError::any_of(
                super::schema_location(schema_path),
                LazyEvaluationPath::SameAsSchemaPath,
                instance_path,
                instance.into(),
                context,
            )
        }

        /// `oneOf` keyword violation: instance is not valid under any of the listed schemas.
        #[inline]
        pub fn one_of_not_valid<'i>(
            schema_path: &'static str,
            instance_path: Location,
            instance: impl Into<LazyInstance<'i>>,
            context: Vec<Vec<ValidationError<'i>>>,
        ) -> ValidationError<'i> {
            ValidationError::one_of_not_valid(
                super::schema_location(schema_path),
                LazyEvaluationPath::SameAsSchemaPath,
                instance_path,
                instance.into(),
                context,
            )
        }

        /// `oneOf` keyword violation: instance is valid under more than one of the listed schemas.
        #[inline]
        pub fn one_of_multiple_valid<'i>(
            schema_path: &'static str,
            instance_path: Location,
            instance: impl Into<LazyInstance<'i>>,
            context: Vec<Vec<ValidationError<'i>>>,
        ) -> ValidationError<'i> {
            ValidationError::one_of_multiple_valid(
                super::schema_location(schema_path),
                LazyEvaluationPath::SameAsSchemaPath,
                instance_path,
                instance.into(),
                context,
            )
        }

        /// `unevaluatedProperties` keyword violation.
        #[inline]
        pub fn unevaluated_properties<'i>(
            schema_path: &'static str,
            instance_path: Location,
            instance: impl Into<LazyInstance<'i>>,
            unexpected: Vec<String>,
        ) -> ValidationError<'i> {
            ValidationError::unevaluated_properties(
                super::schema_location(schema_path),
                LazyEvaluationPath::SameAsSchemaPath,
                instance_path,
                instance.into(),
                unexpected,
            )
        }

        /// `unevaluatedItems` keyword violation.
        #[inline]
        pub fn unevaluated_items<'i>(
            schema_path: &'static str,
            instance_path: Location,
            instance: impl Into<LazyInstance<'i>>,
            unexpected: Vec<String>,
        ) -> ValidationError<'i> {
            ValidationError::unevaluated_items(
                super::schema_location(schema_path),
                LazyEvaluationPath::SameAsSchemaPath,
                instance_path,
                instance.into(),
                unexpected,
            )
        }
    }
}

#[cfg(test)]
pub(crate) mod tests_util {
    use super::Validator;
    use crate::{Retrieve, Uri, ValidationError};
    use serde_json::{json, Value};
    use std::{cell::RefCell, fmt::Write, rc::Rc, sync::mpsc, thread};

    struct RunOnDrop(Box<dyn Fn()>);

    impl Drop for RunOnDrop {
        fn drop(&mut self) {
            (self.0)();
        }
    }

    thread_local! {
        static AT_THREAD_EXIT: RefCell<Option<RunOnDrop>> = const { RefCell::new(None) };
    }

    /// The results of `run` in a thread and in a destructor of that thread, which has dropped by
    /// then what `run` kept for it.
    pub(crate) fn before_and_at_thread_exit<T: Send + 'static>(
        run: impl Fn() -> T + Send + 'static,
    ) -> Vec<T> {
        let (sender, receiver) = mpsc::channel();
        thread::spawn(move || {
            let run = Rc::new(move || sender.send(run()).expect("the test receives it"));
            AT_THREAD_EXIT.set(Some(RunOnDrop(Box::new({
                let run = Rc::clone(&run);
                move || run()
            }))));
            run();
        })
        .join()
        .expect("the thread exits");
        receiver.iter().collect()
    }

    /// Retrieves the members of an object by their full URI.
    pub(crate) struct Documents(pub(crate) Value);

    impl Retrieve for Documents {
        fn retrieve(
            &self,
            uri: &Uri<String>,
        ) -> Result<Value, Box<dyn std::error::Error + Send + Sync>> {
            self.0
                .get(uri.as_str())
                .cloned()
                .ok_or_else(|| format!("Unknown document: {uri}").into())
        }
    }

    /// `{path} @{instance location} ok|FAIL` per unit of the hierarchical output, children
    /// indented below their parent.
    pub(crate) fn evaluation_outline(schema: &Value, instance: &Value) -> Vec<String> {
        let evaluation = crate::validator_for(schema)
            .expect("valid schema")
            .evaluate(instance);
        let mut lines = Vec::new();
        outline(
            &serde_json::to_value(evaluation.hierarchical()).expect("hierarchical output"),
            0,
            &mut lines,
        );
        lines
    }

    fn outline(node: &Value, depth: usize, lines: &mut Vec<String>) {
        let mut line = format!(
            "{}{} @{} {}",
            "  ".repeat(depth),
            node["evaluationPath"].as_str().expect("path"),
            node["instanceLocation"].as_str().expect("location"),
            if node["valid"] == json!(true) {
                "ok"
            } else {
                "FAIL"
            },
        );
        if let Some(annotations) = node.get("annotations") {
            write!(line, " ann={annotations}").expect("writes to a string");
        }
        if let Some(annotations) = node.get("droppedAnnotations") {
            write!(line, " dropped={annotations}").expect("writes to a string");
        }
        if let Some(errors) = node.get("errors").and_then(Value::as_object) {
            let keywords: Vec<_> = errors.keys().map(String::as_str).collect();
            write!(line, " err={}", keywords.join(",")).expect("writes to a string");
        }
        lines.push(line);
        for child in node["details"].as_array().into_iter().flatten() {
            outline(child, depth + 1, lines);
        }
    }

    #[track_caller]
    pub(crate) fn is_not_valid_with(validator: &Validator, instance: &Value) {
        assert!(
            !validator.is_valid(instance),
            "{instance} should not be valid (via is_valid)",
        );
        assert!(
            validator.validate(instance).is_err(),
            "{instance} should not be valid (via validate)",
        );
        assert!(
            validator.iter_errors(instance).next().is_some(),
            "{instance} should not be valid (via validate)",
        );
        let evaluation = validator.evaluate(instance);
        assert!(
            !evaluation.flag().valid,
            "{instance} should not be valid (via evaluate)",
        );
    }

    /// `is_valid` and every error as `(schema path, message)` per instance, under a 2020-12
    /// meta-schema that enables only `vocabulary` beside core.
    pub(crate) fn outcomes_with_only_vocabulary(
        vocabulary: &str,
        schema: &Value,
        instances: &[Value],
    ) -> Vec<(bool, Vec<(String, String)>)> {
        let meta_id = format!("json-schema:///meta/only-{vocabulary}");
        let meta = serde_json::json!({
            "$id": meta_id,
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "$vocabulary": {
                "https://json-schema.org/draft/2020-12/vocab/core": true,
                format!("https://json-schema.org/draft/2020-12/vocab/{vocabulary}"): true
            }
        });
        let registry = crate::Registry::new()
            .add(meta_id.as_str(), &meta)
            .expect("meta-schema registers")
            .prepare()
            .expect("registry prepares");
        let mut schema = schema.clone();
        schema["$schema"] = Value::String(meta_id);
        let validator = crate::options()
            .with_registry(&registry)
            .build(&schema)
            .expect("schema compiles");
        instances
            .iter()
            .map(|instance| {
                let errors = validator
                    .iter_errors(instance)
                    .map(|error| (error.schema_path().as_str().to_string(), error.to_string()))
                    .collect();
                (validator.is_valid(instance), errors)
            })
            .collect()
    }

    #[track_caller]
    pub(crate) fn is_not_valid(schema: &Value, instance: &Value) {
        let validator = crate::options()
            .should_validate_formats(true)
            .build(schema)
            .expect("Invalid schema");
        is_not_valid_with(&validator, instance);
    }

    pub(crate) fn expect_errors(schema: &Value, instance: &Value, errors: &[&str]) {
        let mut actual = crate::validator_for(schema)
            .expect("Should be a valid schema")
            .iter_errors(instance)
            .map(|e| e.to_string())
            .collect::<Vec<String>>();
        actual.sort();
        assert_eq!(actual, errors);
    }

    #[track_caller]
    pub(crate) fn is_valid_with(validator: &Validator, instance: &Value) {
        if let Some(first) = validator.iter_errors(instance).next() {
            panic!(
                "{} should be valid (via validate). Error: {} at {}",
                instance,
                first,
                first.instance_path()
            );
        }
        assert!(
            validator.is_valid(instance),
            "{instance} should be valid (via is_valid)",
        );
        assert!(
            validator.validate(instance).is_ok(),
            "{instance} should be valid (via is_valid)",
        );
        let evaluation = validator.evaluate(instance);
        assert!(
            evaluation.flag().valid,
            "{instance} should be valid (via evaluate)",
        );
    }

    #[track_caller]
    pub(crate) fn is_valid(schema: &Value, instance: &Value) {
        let validator = crate::options()
            .should_validate_formats(true)
            .build(schema)
            .expect("Invalid schema");
        is_valid_with(&validator, instance);
    }

    pub(crate) fn parse_json(text: &str) -> Value {
        serde_json::from_str(text).expect("Invalid JSON")
    }

    /// Checks that `schema` accepts `instance` when `expected` is `true` and rejects it otherwise.
    #[track_caller]
    pub(crate) fn assert_validity(schema: &Value, instance: &Value, expected: bool) {
        if expected {
            is_valid(schema, instance);
        } else {
            is_not_valid(schema, instance);
        }
    }

    #[track_caller]
    pub(crate) fn assert_validity_with_draft4(schema: &Value, instance: &Value, expected: bool) {
        if expected {
            is_valid_with_draft4(schema, instance);
        } else {
            is_not_valid_with_draft4(schema, instance);
        }
    }

    #[track_caller]
    pub(crate) fn validate(schema: &Value, instance: &Value) -> ValidationError<'static> {
        let validator = crate::options()
            .should_validate_formats(true)
            .build(schema)
            .expect("Invalid schema");
        validator
            .validate(instance)
            .expect_err("Should be an error")
            .to_owned()
    }

    #[track_caller]
    pub(crate) fn assert_schema_location(schema: &Value, instance: &Value, expected: &str) {
        let error = validate(schema, instance);
        assert_eq!(error.schema_path().as_str(), expected);
    }

    #[track_caller]
    pub(crate) fn assert_absolute_keyword_locations(
        schema: &Value,
        instance: &Value,
        expected: &[(&str, &str)],
    ) {
        let validator = crate::validator_for(schema).expect("Invalid schema");
        let actual: Vec<(String, String)> = validator
            .iter_errors(instance)
            .map(|error| {
                (
                    error.kind().keyword().to_string(),
                    error
                        .absolute_keyword_location()
                        .expect("Absolute keyword location")
                        .to_string(),
                )
            })
            .collect();
        let expected: Vec<(String, String)> = expected
            .iter()
            .map(|(keyword, location)| ((*keyword).to_string(), (*location).to_string()))
            .collect();
        assert_eq!(actual, expected);
    }

    /// Message, instance path, schema path and absolute keyword location of an error.
    type ErrorLocations = (String, String, String, Option<String>);

    fn error_locations(error: &ValidationError<'_>) -> ErrorLocations {
        (
            error.to_string(),
            error.instance_path().as_str().to_owned(),
            error.schema_path().as_str().to_owned(),
            error.absolute_keyword_location().map(ToString::to_string),
        )
    }

    /// Asserts the errors from `iter_errors` and the one from `validate` against `expected`
    /// (message, instance path, schema path), with `schema` both at the root of a resource and
    /// behind a `$ref`. The absolute keyword location must name the schema path.
    #[track_caller]
    pub(crate) fn assert_error_locations(
        schema: &Value,
        instance: &Value,
        expected: &[(&str, &str, &str)],
    ) {
        const BASE: &str = "https://example.com/s.json";
        let mut root = schema.clone();
        root["$id"] = Value::from(BASE);
        let behind_ref =
            serde_json::json!({"$id": BASE, "$defs": {"t": schema}, "$ref": "#/$defs/t"});
        for (schema, prefix) in [(root, ""), (behind_ref, "/$defs/t")] {
            let validator = crate::validator_for(&schema).expect("Invalid schema");
            let expected: Vec<ErrorLocations> = expected
                .iter()
                .map(|(message, instance_path, schema_path)| {
                    (
                        (*message).to_owned(),
                        (*instance_path).to_owned(),
                        format!("{prefix}{schema_path}"),
                        Some(format!("{BASE}#{prefix}{schema_path}")),
                    )
                })
                .collect();
            let actual: Vec<ErrorLocations> = validator
                .iter_errors(instance)
                .map(|error| error_locations(&error))
                .collect();
            assert_eq!(actual, expected, "iter_errors for {schema}");
            let first = validator
                .validate(instance)
                .expect_err("Should be an error");
            assert_eq!(
                Some(error_locations(&first)),
                expected.first().cloned(),
                "validate for {schema}"
            );
        }
    }

    /// Asserts the errors and the output units that the keywords at the root of `schema` report:
    /// the message of each failing keyword, or `None`, in the order of the units.
    #[track_caller]
    pub(crate) fn assert_keyword_outputs(
        draft: crate::Draft,
        schema: &Value,
        instance: &Value,
        expected: &[(&str, Option<&str>)],
    ) {
        const BASE: &str = "https://example.com/s.json";
        let validator = crate::options()
            .with_draft(draft)
            .with_base_uri(BASE)
            .build(schema)
            .expect("Invalid schema");
        let errors: Vec<ErrorLocations> = expected
            .iter()
            .filter_map(|(keyword, message)| {
                Some((
                    (*message)?.to_owned(),
                    String::new(),
                    format!("/{keyword}"),
                    Some(format!("{BASE}#/{keyword}")),
                ))
            })
            .collect();
        let actual: Vec<ErrorLocations> = validator
            .iter_errors(instance)
            .map(|error| error_locations(&error))
            .collect();
        assert_eq!(actual, errors);
        let first = validator.validate(instance).err();
        assert_eq!(first.as_ref().map(error_locations), errors.first().cloned());
        assert_eq!(validator.is_valid(instance), errors.is_empty());

        let units: Vec<Value> = expected
            .iter()
            .map(|(keyword, message)| {
                let mut unit = json!({
                    "valid": message.is_none(),
                    "evaluationPath": format!("/{keyword}"),
                    "schemaLocation": format!("{BASE}#/{keyword}"),
                    "instanceLocation": "",
                });
                if let Some(message) = message {
                    unit["errors"] = json!({ *keyword: message });
                }
                unit
            })
            .collect();
        let mut root = json!({
            "valid": errors.is_empty(),
            "evaluationPath": "",
            "schemaLocation": format!("{BASE}#"),
            "instanceLocation": "",
            "details": units,
        });
        let evaluation = validator.evaluate(instance);
        assert_eq!(
            serde_json::to_value(evaluation.hierarchical()).expect("hierarchical output"),
            root
        );
        root.as_object_mut().expect("an object").remove("details");
        let details: Vec<Value> = std::iter::once(root).chain(units).collect();
        assert_eq!(
            serde_json::to_value(evaluation.list()).expect("list output"),
            json!({"valid": errors.is_empty(), "details": details})
        );
    }

    #[track_caller]
    pub(crate) fn assert_locations(schema: &Value, instance: &Value, expected: &[&str]) {
        let validator = crate::validator_for(schema).unwrap();
        let mut errors: Vec<_> = validator
            .iter_errors(instance)
            .map(|error| error.schema_path().as_str().to_string())
            .collect();
        errors.sort();
        for (error, location) in errors.into_iter().zip(expected) {
            assert_eq!(error, *location);
        }
    }

    #[track_caller]
    pub(crate) fn assert_keyword_location(
        validator: &Validator,
        instance: &Value,
        instance_pointer: &str,
        keyword_pointer: &str,
    ) {
        fn pointer_from_schema_location(location: &str) -> &str {
            location
                .split_once('#')
                .map_or(location, |(_, fragment)| fragment)
        }

        let evaluation = validator.evaluate(instance);
        let serialized =
            serde_json::to_value(evaluation.list()).expect("List output should be serializable");
        let details = serialized
            .get("details")
            .and_then(|value| value.as_array())
            .expect("List output must contain details");
        let mut available = Vec::new();
        for entry in details {
            let Some(instance_location) = entry
                .get("instanceLocation")
                .and_then(|value| value.as_str())
            else {
                continue;
            };
            if instance_location != instance_pointer {
                continue;
            }
            let schema_location = entry
                .get("schemaLocation")
                .and_then(|value| value.as_str())
                .unwrap_or("");
            let pointer = pointer_from_schema_location(schema_location);
            if pointer == keyword_pointer {
                return;
            }
            available.push(pointer.to_string());
        }

        panic!(
            "No annotation for instance pointer `{instance_pointer}` with keyword location `{keyword_pointer}`. Available keyword locations for pointer: {available:?}"
        );
    }

    #[track_caller]
    pub(crate) fn is_valid_with_draft4(schema: &Value, instance: &Value) {
        let validator = crate::options()
            .with_draft(crate::Draft::Draft4)
            .should_validate_formats(true)
            .build(schema)
            .expect("Invalid schema");
        is_valid_with(&validator, instance);
    }

    #[track_caller]
    pub(crate) fn is_not_valid_with_draft4(schema: &Value, instance: &Value) {
        let validator = crate::options()
            .with_draft(crate::Draft::Draft4)
            .should_validate_formats(true)
            .build(schema)
            .expect("Invalid schema");
        is_not_valid_with(&validator, instance);
    }

    /// Compiles `subschema` behind a `$ref`: the meta-schema never sees a subschema under an
    /// unknown keyword, so malformed keyword values reach the keyword compilers. `location` is
    /// relative to `subschema`.
    #[track_caller]
    pub(crate) fn assert_compile_error_with(
        options: &crate::ValidationOptions,
        subschema: &Value,
        message: &str,
        location: &str,
    ) {
        let error = options
            .build(&serde_json::json!({"$ref": "#/x", "x": subschema}))
            .expect_err("Should fail to compile");
        let location = format!("/x{location}");
        assert_eq!(
            (
                error.to_string(),
                error.instance_path().as_str(),
                error.schema_path().as_str()
            ),
            (message.to_string(), location.as_str(), location.as_str())
        );
    }

    #[track_caller]
    pub(crate) fn assert_compile_error(subschema: &Value, message: &str, location: &str) {
        assert_compile_error_with(&crate::options(), subschema, message, location);
    }
}

#[cfg(test)]
mod tests {
    use crate::{
        validator_for, CanonicalizationError, OpenApi, Registry, Retrieve, SerdeJson, Uri,
        ValidationError,
    };

    use super::Draft;
    use referencing::uri::from_str;
    use serde_json::{json, Value};
    use test_case::{test_case, test_matrix};

    // A build error judges the schema itself, so its instance path is the location that failed
    // to compile.
    #[test_case(&json!({"type": "object", "properties": {"sku": {"type": "string", "pattern": "([unclosed"}}}), "/properties/sku/pattern")]
    #[test_case(&json!({"patternProperties": {"([unclosed": {"type": "string"}}}), "/patternProperties/([unclosed")]
    fn build_error_instance_path(schema: &Value, expected: &str) {
        let error = validator_for(schema).expect_err("Should fail to compile");
        assert_eq!(error.instance_path().as_str(), expected);
    }

    // A subschema's `$schema` switches the draft for that subschema, whatever the root draft.
    #[test_case(Draft::Draft4, &json!({"$schema": "https://json-schema.org/draft/2020-12/schema", "prefixItems": [{"type": "string"}]}), false ; "2020-12 under draft 4")]
    #[test_case(Draft::Draft4, &json!({"$schema": "https://json-schema.org/draft/2019-09/schema", "items": [{"type": "string"}]}), false ; "2019-09 under draft 4")]
    #[test_case(Draft::Draft7, &json!({"$schema": "https://json-schema.org/draft/2020-12/schema", "prefixItems": [{"type": "string"}]}), false ; "2020-12 under draft 7")]
    #[test_case(Draft::Draft4, &json!({"$schema": "http://json-schema.org/draft-07/schema#", "items": [{"type": "string"}]}), false ; "draft 7 under draft 4")]
    #[test_case(Draft::Draft201909, &json!({"$schema": "https://json-schema.org/draft/2020-12/schema", "prefixItems": [{"type": "string"}]}), false ; "2020-12 under 2019-09")]
    #[test_case(Draft::Draft202012, &json!({"$schema": "http://json-schema.org/draft-04/schema#", "prefixItems": [{"type": "string"}]}), true ; "draft 4 under 2020-12")]
    fn nested_schema_switches_draft(root: Draft, pair: &Value, expected: bool) {
        let validator = crate::options()
            .with_draft(root)
            .build(&json!({"properties": {"pair": pair}}))
            .expect("Should build validator");
        assert_eq!(validator.is_valid(&json!({"pair": [1]})), expected);
    }

    // A subschema's `$schema` picks its draft whether evaluation reaches it inline or through a
    // `$ref`, in either compilation order.
    #[test_case(DRAFT202012, &json!({"$schema": DRAFT4, "type": "integer"}), &json!(1.0), false ; "draft 4 type under 2020-12")]
    #[test_case(DRAFT201909, &json!({"$schema": DRAFT4, "type": "integer"}), &json!(1.0), false ; "draft 4 type under 2019-09")]
    #[test_case(DRAFT7, &json!({"$schema": DRAFT4, "type": "integer"}), &json!(1.0), false ; "draft 4 type under draft 7")]
    #[test_case(DRAFT202012, &json!({"$schema": DRAFT4, "maximum": 5, "exclusiveMaximum": true}), &json!(5), false ; "draft 4 boolean exclusiveMaximum under 2020-12")]
    #[test_case(DRAFT201909, &json!({"$schema": DRAFT4, "maximum": 5, "exclusiveMaximum": true}), &json!(5), false ; "draft 4 boolean exclusiveMaximum under 2019-09")]
    #[test_case(DRAFT7, &json!({"$schema": DRAFT4, "maximum": 5, "exclusiveMaximum": true}), &json!(5), false ; "draft 4 boolean exclusiveMaximum under draft 7")]
    #[test_case(DRAFT7, &json!({"$schema": DRAFT201909, "dependentRequired": {"foo": ["bar"]}}), &json!({"foo": 1}), false ; "2019-09 dependentRequired under draft 7")]
    #[test_case(DRAFT202012, &json!({"$schema": DRAFT201909, "prefixItems": [{"type": "string"}]}), &json!([1]), true ; "2019-09 prefixItems under 2020-12")]
    #[test_case(DRAFT202012, &json!({"$schema": DRAFT7, "prefixItems": [{"type": "string"}]}), &json!([1]), true ; "draft 7 prefixItems under 2020-12")]
    #[test_case(DRAFT201909, &json!({"$schema": DRAFT202012, "prefixItems": [{"type": "string"}]}), &json!([1]), false ; "2020-12 prefixItems under 2019-09")]
    #[test_case(DRAFT7, &json!({"$schema": DRAFT202012, "prefixItems": [{"type": "string"}]}), &json!([1]), false ; "2020-12 prefixItems under draft 7")]
    #[test_case(DRAFT202012, &json!({"$schema": DRAFT201909, "items": [{"type": "string"}]}), &json!([1]), false ; "2019-09 array items under 2020-12")]
    #[test_case(DRAFT202012, &json!({"$schema": DRAFT7, "items": [{"type": "string"}]}), &json!([1]), false ; "draft 7 array items under 2020-12")]
    #[test_case(DRAFT202012, &json!({"$schema": DRAFT7, "allOf": [{"$ref": "https://example.com/any", "type": "integer"}]}), &json!("x"), true ; "draft 7 keyword beside ref under 2020-12")]
    #[test_case(DRAFT201909, &json!({"$schema": DRAFT7, "allOf": [{"$ref": "https://example.com/any", "type": "integer"}]}), &json!("x"), true ; "draft 7 keyword beside ref under 2019-09")]
    #[test_case(DRAFT7, &json!({"$schema": DRAFT201909, "allOf": [{"$ref": "https://example.com/any", "type": "integer"}]}), &json!("x"), false ; "2019-09 keyword beside ref under draft 7")]
    #[test_case(DRAFT7, &json!({"$schema": DRAFT202012, "allOf": [{"$ref": "https://example.com/any", "type": "integer"}]}), &json!("x"), false ; "2020-12 keyword beside ref under draft 7")]
    #[test_case(DRAFT202012, &json!({"$id": "https://example.com/x", "id": "https://example.com/x", "$schema": DRAFT4, "type": "integer"}), &json!(1.0), false ; "draft 4 resource under 2020-12")]
    #[test_case(DRAFT7, &json!({"$id": "https://example.com/x", "$schema": DRAFT201909, "dependentRequired": {"foo": ["bar"]}}), &json!({"foo": 1}), false ; "2019-09 resource under draft 7")]
    #[test_case(DRAFT7, &json!({"$id": "https://example.com/x", "$schema": DRAFT202012, "prefixItems": [{"type": "string"}]}), &json!([1]), false ; "2020-12 resource under draft 7")]
    fn nested_schema_applies_inline_and_through_ref(
        root: &str,
        body: &Value,
        instance: &Value,
        expected: bool,
    ) {
        let any = json!({});
        let registry = Registry::new()
            .add("https://example.com/any", &any)
            .expect("Valid resource")
            .prepare()
            .expect("Registry builds");
        let verdict = |schema: Value, property: &str| {
            crate::options()
                .with_registry(&registry)
                .build(&schema)
                .expect("Should build validator")
                .is_valid(&json!({property: instance}))
        };
        let inline_first =
            json!({"$schema": root, "properties": {"a": body, "b": {"$ref": "#/properties/a"}}});
        let reference_first =
            json!({"$schema": root, "properties": {"a": {"$ref": "#/properties/b"}, "b": body}});
        assert_eq!(
            [
                verdict(json!({"$schema": root, "properties": {"a": body}}), "a"),
                verdict(
                    json!({"$schema": root, "properties": {"a": {"$ref": "#/definitions/x"}}, "definitions": {"x": body}}),
                    "a"
                ),
                verdict(inline_first.clone(), "a"),
                verdict(inline_first, "b"),
                verdict(reference_first.clone(), "a"),
                verdict(reference_first, "b"),
            ],
            [expected; 6]
        );
    }

    // A subschema below a `$schema` is in that draft too, and a `$ref` target is in the draft of
    // where it is written, whatever draft the `$ref` sits in.
    #[test_case(&json!({"properties": {"a": {"$schema": DRAFT4, "allOf": [{"type": "integer"}]}}}), &json!({"a": 1.0}), false ; "child inline")]
    #[test_case(&json!({"properties": {"a": {"$ref": "#/$defs/x/allOf/0"}}, "$defs": {"x": {"$schema": DRAFT4, "allOf": [{"type": "integer"}]}}}), &json!({"a": 1.0}), false ; "child through ref")]
    #[test_case(&json!({"properties": {"a": {"$ref": "#/$defs/x/allOf/0"}}, "$defs": {"x": {"$id": "https://example.com/x", "id": "https://example.com/x", "$schema": DRAFT4, "allOf": [{"type": "integer"}]}}}), &json!({"a": 1.0}), false ; "child of a resource through ref")]
    #[test_case(&json!({"properties": {"a": {"$schema": DRAFT4, "properties": {"n": {"$ref": "#/$defs/t"}}}, "b": {"$ref": "#/$defs/t"}}, "$defs": {"t": {"type": "integer"}}}), &json!({"a": {"n": 1.0}}), true ; "target in root draft from draft 4 first")]
    #[test_case(&json!({"properties": {"a": {"$schema": DRAFT4, "properties": {"n": {"$ref": "#/$defs/t"}}}, "b": {"$ref": "#/$defs/t"}}, "$defs": {"t": {"type": "integer"}}}), &json!({"b": 1.0}), true ; "target in root draft from root draft second")]
    #[test_case(&json!({"properties": {"a": {"$ref": "#/$defs/t"}, "b": {"$schema": DRAFT4, "properties": {"n": {"$ref": "#/$defs/t"}}}}, "$defs": {"t": {"type": "integer"}}}), &json!({"b": {"n": 1.0}}), true ; "target in root draft from draft 4 second")]
    #[test_case(&json!({"properties": {"a": {"$ref": "#/$defs/t"}, "b": {"$schema": DRAFT4, "properties": {"n": {"$ref": "#/$defs/t"}}}}, "$defs": {"t": {"$schema": DRAFT4, "type": "integer"}}}), &json!({"a": 1.0}), false ; "target in draft 4 from root draft first")]
    #[test_case(&json!({"properties": {"a": {"$ref": "#/$defs/t"}, "b": {"$schema": DRAFT4, "properties": {"n": {"$ref": "#/$defs/t"}}}}, "$defs": {"t": {"$schema": DRAFT4, "type": "integer"}}}), &json!({"b": {"n": 1.0}}), false ; "target in draft 4 from draft 4 second")]
    // Draft 4 names a resource with `id`, so the pointer enters it and its `$ref`s resolve there.
    #[test_case(&json!({"properties": {"a": {"$ref": "#/$defs/x"}}, "$defs": {"x": {"$schema": DRAFT4, "id": "https://example.com/x", "properties": {"n": {"$ref": "#/definitions/y"}}, "definitions": {"y": {"type": "integer"}}}}}), &json!({"a": {"n": 1.0}}), false ; "draft 4 id through ref")]
    #[test_case(&json!({"properties": {"a": {"$ref": "#/$defs/x/definitions/y"}}, "$defs": {"x": {"$schema": DRAFT4, "definitions": {"y": {"id": "https://example.com/y", "properties": {"n": {"$ref": "#/definitions/z"}}, "definitions": {"z": {"type": "integer"}}}}}}}), &json!({"a": {"n": 1.0}}), false ; "draft 4 id below a draft 4 subschema through ref")]
    // Where no keyword leads, `$schema` counts for what keywords lead to from it.
    #[test_case(&json!({"properties": {"a": {"$ref": "#/x/a"}}, "x": {"a": {"$schema": DRAFT4, "minimum": 0, "exclusiveMinimum": true}}}), &json!({"a": 0}), false ; "under an unknown keyword")]
    #[test_case(&json!({"properties": {"a": {"$ref": "#/x/y/0/a"}}, "x": {"y": [{"a": {"$schema": DRAFT4, "type": "integer"}}]}}), &json!({"a": 1.0}), false ; "deep under an unknown keyword")]
    #[test_case(&json!({"properties": {"a": {"$ref": "#/$defs/x/y/a"}}, "$defs": {"x": {"$schema": DRAFT7, "y": {"a": {"$schema": DRAFT4, "type": "integer"}}}}}), &json!({"a": 1.0}), false ; "under an unknown keyword of another draft")]
    #[test_case(&json!({"properties": {"a": {"$ref": "#/x/a"}}, "x": {"a": {"$schema": DRAFT4, "allOf": [{"$ref": "#/x/a/definitions/b"}], "definitions": {"b": {"type": "integer"}}}}}), &json!({"a": 1.0}), false ; "child through ref under an unknown keyword")]
    #[test_case(&json!({"properties": {"a": {"$ref": "#/x/a/properties/b"}}, "x": {"a": {"$schema": DRAFT4, "properties": {"b": {"$schema": DRAFT202012, "type": "integer"}}}}}), &json!({"a": 1.0}), true ; "innermost of two under an unknown keyword")]
    #[test_case(&json!({"properties": {"a": {"$ref": "#/x/a"}}, "x": {"$schema": DRAFT4, "a": {"type": "integer"}}}), &json!({"a": 1.0}), true ; "sibling of schemas under an unknown keyword")]
    fn nested_schema_draft_through_ref(schema: &Value, instance: &Value, expected: bool) {
        let validator = validator_for(schema).expect("Should build validator");
        assert_eq!(validator.is_valid(instance), expected);
    }

    const NO_VALIDATION: &str = "json-schema:///meta/no-validation";
    /// Declares no vocabularies, so the default ones are in effect.
    const NO_VOCABULARIES: &str = "json-schema:///meta/no-vocabularies";
    const ONLY_VALIDATION: &str = "json-schema:///meta/only-validation";

    // The vocabularies a subschema's `$schema` declares hold for its children, inline and
    // through a `$ref`: the meta-schema turns `minimum` off.
    #[test_case(&json!({"properties": {"a": {"$schema": NO_VALIDATION, "allOf": [{"minimum": 5}]}}}), true ; "custom inline")]
    #[test_case(&json!({"properties": {"a": {"$ref": "#/$defs/x"}}, "$defs": {"x": {"$schema": NO_VALIDATION, "allOf": [{"minimum": 5}]}}}), true ; "custom through ref")]
    #[test_case(&json!({"properties": {"a": {"$ref": "#/$defs/x/allOf/0"}}, "$defs": {"x": {"$schema": NO_VALIDATION, "allOf": [{"minimum": 5}]}}}), true ; "custom child through ref")]
    #[test_case(&json!({"$schema": DRAFT7, "properties": {"a": {"$ref": "#/x/a"}}, "x": {"a": {"$schema": NO_VALIDATION, "allOf": [{"minimum": 5}]}}}), true ; "custom through ref under an unknown keyword")]
    #[test_case(&json!({"$schema": NO_VALIDATION, "properties": {"a": {"$schema": DRAFT201909, "allOf": [{"minimum": 5}]}}}), false ; "standard under custom inline")]
    #[test_case(&json!({"$schema": NO_VALIDATION, "properties": {"a": {"$schema": DRAFT202012, "allOf": [{"minimum": 5}]}}}), false ; "standard of the same draft under custom inline")]
    #[test_case(&json!({"$schema": NO_VALIDATION, "$ref": "#/$defs/x", "$defs": {"x": {"properties": {"a": {"$schema": DRAFT202012, "minimum": 5}}}}}), false ; "standard of the same draft under custom below ref")]
    #[test_case(&json!({"properties": {"a": {"$schema": NO_VALIDATION, "allOf": [{"$schema": ONLY_VALIDATION, "minimum": 5}]}}}), false ; "custom under another custom inline")]
    #[test_case(&json!({"properties": {"a": {"$schema": NO_VOCABULARIES, "allOf": [{"$schema": NO_VALIDATION, "minimum": 5}]}}}), true ; "custom under another custom without vocabularies inline")]
    #[test_case(&json!({"$schema": NO_VALIDATION, "properties": {"a": {"$ref": "#/$defs/x/allOf/0"}}, "$defs": {"x": {"$schema": DRAFT201909, "allOf": [{"minimum": 5}]}}}), false ; "standard under custom child through ref")]
    #[test_case(&json!({"properties": {"a": {"$ref": "#c"}}, "$defs": {"x": {"$schema": NO_VALIDATION, "allOf": [{"$anchor": "c", "minimum": 5}]}}}), true ; "custom child through anchor")]
    #[test_case(&json!({"properties": {"a": {"$dynamicRef": "#c"}}, "$defs": {"x": {"$schema": NO_VALIDATION, "allOf": [{"$dynamicAnchor": "c", "minimum": 5}]}}}), true ; "custom child through dynamic anchor")]
    #[test_case(&json!({"$schema": NO_VALIDATION, "properties": {"a": {"$ref": "#c"}}, "$defs": {"x": {"$schema": DRAFT202012, "allOf": [{"$anchor": "c", "minimum": 5}]}}}), false ; "standard under custom child through anchor")]
    #[test_case(&json!({"$schema": NO_VALIDATION, "properties": {"a": {"$id": "https://example.com/r", "allOf": [{"minimum": 5}]}}}), true ; "resource under custom inline")]
    #[test_case(&json!({"$schema": NO_VALIDATION, "properties": {"a": {"$ref": "https://example.com/r"}}, "$defs": {"r": {"$id": "https://example.com/r", "allOf": [{"minimum": 5}]}}}), true ; "resource under custom through ref")]
    #[test_case(&json!({"properties": {"a": {"$ref": "https://example.com/r"}}, "$defs": {"x": {"$schema": NO_VALIDATION, "allOf": [{"$id": "https://example.com/r", "minimum": 5}]}}}), true ; "resource below custom through ref")]
    #[test_case(&json!({"properties": {"a": {"$ref": "#/$defs/x/y"}}, "$defs": {"x": {"$schema": NO_VALIDATION, "y": {"allOf": [{"minimum": 5}]}}}}), true ; "unknown keyword under custom through ref")]
    #[test_case(&json!({"properties": {"a": {"$ref": "#/x/a/allOf/0"}}, "x": {"a": {"$schema": NO_VALIDATION, "allOf": [{"minimum": 5}]}}}), true ; "custom child through ref under an unknown keyword")]
    #[test_case(&json!({"$schema": NO_VALIDATION, "properties": {"a": {"$ref": "#/$defs/x/y"}}, "$defs": {"x": {"$schema": DRAFT202012, "y": {"minimum": 5}}}}), false ; "unknown keyword under standard under custom through ref")]
    #[test_case(&json!({"$schema": NO_VALIDATION, "properties": {"a": {"$ref": "#/$defs/x/y"}}, "$defs": {"x": {"$id": "https://example.com/r", "y": {"minimum": 5}}}}), true ; "unknown keyword of a resource under custom through ref")]
    #[test_case(&json!({"properties": {"a": {"$ref": "https://example.com/r#/y"}}, "$defs": {"x": {"$schema": NO_VALIDATION, "allOf": [{"$id": "https://example.com/r", "y": {"minimum": 5}}]}}}), true ; "unknown keyword of a resource below custom through ref")]
    #[test_case(&json!({"properties": {"a": {"$ref": "#/x/a/allOf/0"}}, "x": {"a": {"$schema": "https://json-schema.org/draft/2020-12/meta/applicator", "allOf": [{"minimum": 5}]}}}), true ; "child of a part of a draft through ref under an unknown keyword")]
    #[test_case(&json!({"properties": {"a": {"allOf": [{"$ref": "#/x/a/allOf/0/allOf/0"}, {"$ref": "#/x/a/allOf/0"}]}}, "x": {"a": {"$schema": NO_VALIDATION, "allOf": [{"allOf": [{"minimum": 5}, {"minimum": 6}]}]}}}), true ; "child and grandchild of custom through ref under an unknown keyword")]
    fn nested_schema_vocabularies_through_ref(schema: &Value, expected: bool) {
        let registry = no_validation_registry(None);
        let validator = crate::options()
            .with_registry(&registry)
            .build(schema)
            .expect("Should build validator");
        assert_eq!(validator.is_valid(&json!({"a": 1})), expected);
    }

    fn no_validation_registry(deep: Option<Value>) -> Registry<'static> {
        let meta_schema = json!({
            "$id": NO_VALIDATION,
            "$schema": DRAFT202012,
            "$vocabulary": {
                "https://json-schema.org/draft/2020-12/vocab/core": true,
                "https://json-schema.org/draft/2020-12/vocab/applicator": true,
                "https://json-schema.org/draft/2020-12/vocab/validation": false
            }
        });
        let registry = Registry::new()
            .add(NO_VALIDATION, meta_schema)
            .expect("Valid resource")
            .add(
                NO_VOCABULARIES,
                json!({"$id": NO_VOCABULARIES, "$schema": DRAFT202012}),
            )
            .expect("Valid resource")
            .add(
                ONLY_VALIDATION,
                json!({
                    "$id": ONLY_VALIDATION,
                    "$schema": DRAFT202012,
                    "$vocabulary": {
                        "https://json-schema.org/draft/2020-12/vocab/core": true,
                        "https://json-schema.org/draft/2020-12/vocab/validation": true
                    }
                }),
            )
            .expect("Valid resource");
        match deep {
            Some(document) => registry.add("https://example.com/deep", document),
            None => Ok(registry),
        }
        .expect("Valid resource")
        .prepare()
        .expect("Registry builds")
    }

    // An anchor nested deeper than the registry crawls recursively, below a subschema whose
    // `$schema` turns `minimum` off, in the document itself and in an owned resource.
    #[test_case(false ; "borrowed")]
    #[test_case(true ; "owned")]
    fn nested_schema_vocabularies_deep_below(owned: bool) {
        let mut nested = json!({"$anchor": "c", "minimum": 5});
        for _ in 0..200 {
            nested = json!({"allOf": [nested]});
        }
        let document =
            json!({"$defs": {"x": {"$schema": NO_VALIDATION, "allOf": [nested]}}, "$ref": "#c"});
        let (registry, schema) = if owned {
            (
                no_validation_registry(Some(document)),
                json!({"$ref": "https://example.com/deep#c"}),
            )
        } else {
            (no_validation_registry(None), document)
        };
        let validator = crate::options()
            .with_registry(&registry)
            .build(&schema)
            .expect("Should build validator");
        assert!(validator.is_valid(&json!(1)));
    }

    // The fragment of an absolute keyword location is a JSON Pointer from the root of the
    // resource that holds the keyword, not from the root of the document embedding it.
    #[test_case(
        &json!({"properties": {"tree": {"$id": "https://example.com/tree", "type": "object", "properties": {"value": {"type": "string"}}}}}),
        &json!({"tree": {"value": 1}}),
        &["https://example.com/tree#/properties/value/type"];
        "draft 2020-12"
    )]
    #[test_case(
        &json!({"properties": {"tree": {"$id": "https://example.com/tree", "type": "object"}}}),
        &json!({"tree": 1}),
        &["https://example.com/tree#/type"];
        "keyword at resource root"
    )]
    #[test_case(
        &json!({"$schema": "https://json-schema.org/draft/2019-09/schema", "properties": {"tree": {"$id": "https://example.com/tree", "properties": {"value": {"type": "string"}}}}}),
        &json!({"tree": {"value": 1}}),
        &["https://example.com/tree#/properties/value/type"];
        "draft 2019-09"
    )]
    #[test_case(
        &json!({"$schema": "http://json-schema.org/draft-07/schema#", "properties": {"tree": {"$id": "https://example.com/tree", "properties": {"value": {"type": "string"}}}}}),
        &json!({"tree": {"value": 1}}),
        &["https://example.com/tree#/properties/value/type"];
        "draft 7"
    )]
    #[test_case(
        &json!({"$schema": "http://json-schema.org/draft-06/schema#", "properties": {"tree": {"$id": "https://example.com/tree", "properties": {"value": {"type": "string"}}}}}),
        &json!({"tree": {"value": 1}}),
        &["https://example.com/tree#/properties/value/type"];
        "draft 6"
    )]
    #[test_case(
        &json!({"$schema": "http://json-schema.org/draft-04/schema#", "properties": {"tree": {"id": "https://example.com/tree", "properties": {"value": {"type": "string"}}}}}),
        &json!({"tree": {"value": 1}}),
        &["https://example.com/tree#/properties/value/type"];
        "draft 4"
    )]
    #[test_case(
        &json!({"$id": "https://example.com/root.json", "properties": {"tree": {"$id": "tree.json", "properties": {"value": {"type": "string"}}}}}),
        &json!({"tree": {"value": 1}}),
        &["https://example.com/tree.json#/properties/value/type"];
        "relative id"
    )]
    #[test_case(
        &json!({
            "$id": "https://example.com/root.json",
            "properties": {
                "outer": {
                    "$id": "outer/",
                    "properties": {
                        "inner": {"$id": "inner.json", "properties": {"value": {"type": "string"}}},
                        "count": {"type": "integer"}
                    }
                },
                "name": {"type": "string"}
            }
        }),
        &json!({"outer": {"inner": {"value": 1}, "count": "x"}, "name": 1}),
        &[
            "https://example.com/outer/#/properties/count/type",
            "https://example.com/outer/inner.json#/properties/value/type",
            "https://example.com/root.json#/properties/name/type",
        ];
        "id nested in id"
    )]
    #[test_case(
        &json!({"$schema": "http://json-schema.org/draft-07/schema#", "$id": "https://example.com/root", "properties": {"tree": {"$id": "#tree", "properties": {"value": {"type": "string"}}}}}),
        &json!({"tree": {"value": 1}}),
        &["https://example.com/root#/properties/tree/properties/value/type"];
        "draft 7 fragment-only id names no resource"
    )]
    #[test_case(
        &json!({"$schema": "http://json-schema.org/draft-07/schema#", "$id": "https://example.com/root", "properties": {"tree": {"$id": "https://example.com/tree", "$ref": "#/definitions/leaf"}}, "definitions": {"leaf": {"type": "string"}}}),
        &json!({"tree": 1}),
        &["https://example.com/root#/definitions/leaf/type"];
        "draft 7 id beside ref names no resource"
    )]
    fn absolute_keyword_location_in_nested_resource(
        schema: &Value,
        instance: &Value,
        expected: &[&str],
    ) {
        let validator = validator_for(schema).expect("Should build validator");
        let mut locations: Vec<String> = validator
            .iter_errors(instance)
            .map(|error| {
                error
                    .absolute_keyword_location()
                    .expect("Absolute keyword location")
                    .to_string()
            })
            .collect();
        locations.sort();
        assert_eq!(locations, expected);
        let evaluation = validator.evaluate(instance);
        let mut locations: Vec<String> = evaluation
            .iter_errors()
            .map(|entry| {
                entry
                    .absolute_keyword_location
                    .expect("Absolute keyword location")
                    .to_string()
            })
            .collect();
        locations.sort();
        assert_eq!(locations, expected);
    }

    #[test_case("http://json-schema.org/draft-04/schema#", "id", "https://example.com/root#main", "#/definitions/count"; "draft 4 pointer")]
    #[test_case("http://json-schema.org/draft-06/schema#", "$id", "https://example.com/root#main", "#/definitions/count"; "draft 6 pointer")]
    #[test_case("http://json-schema.org/draft-07/schema#", "$id", "https://example.com/root#main", "#/definitions/count"; "draft 7 pointer")]
    #[test_case("http://json-schema.org/draft-07/schema#", "$id", "https://example.com/root#main", "https://example.com/root#/definitions/count"; "absolute reference")]
    #[test_case("http://json-schema.org/draft-07/schema#", "$id", "root.json#main", "#/definitions/count"; "relative identifier")]
    #[test_case("http://json-schema.org/draft-07/schema#", "$id", "urn:example:root#main", "#/definitions/count"; "urn identifier")]
    #[test_case("http://json-schema.org/draft-07/schema#", "$id", "https://example.com/root#/definitions/other", "#/definitions/count"; "identifier with a pointer")]
    fn reference_below_an_identifier_with_a_fragment(
        dialect: &str,
        keyword: &str,
        identifier: &str,
        reference: &str,
    ) {
        let schema = json!({
            "$schema": dialect,
            keyword: identifier,
            "properties": {"count": {"$ref": reference}},
            "definitions": {"count": {"type": "integer"}}
        });
        let validator = validator_for(&schema).expect("Should build validator");
        assert!(validator.is_valid(&json!({"count": 1})));
        assert!(!validator.is_valid(&json!({"count": "x"})));
    }

    #[test_case(
        &json!({"$id": "https://example.com/root#main", "properties": {"child": {"$ref": "#main"}}, "type": "object"}),
        &json!({"child": {}}),
        &json!({"child": 1});
        "root anchor"
    )]
    #[test_case(
        &json!({"$id": "https://example.com/root", "properties": {"count": {"$ref": "count#own"}}, "definitions": {"count": {"$id": "count#own", "type": "integer"}}}),
        &json!({"count": 1}),
        &json!({"count": "x"});
        "anchor of a nested schema"
    )]
    #[test_case(
        &json!({"$id": "https://example.com/root", "properties": {"count": {"$ref": "shared#count"}, "name": {"$ref": "shared#name"}}, "definitions": {"count": {"$id": "shared#count", "type": "integer"}, "name": {"$id": "shared#name", "type": "string"}}}),
        &json!({"count": 1, "name": "x"}),
        &json!({"count": 1, "name": 1});
        "two anchors in one URI"
    )]
    #[test_case(
        &json!({"$id": "https://example.com/root", "properties": {"count": {"$ref": "shared"}}, "definitions": {"a": {"$id": "shared", "type": "integer"}, "b": {"$id": "shared#name", "type": "string"}}}),
        &json!({"count": 1}),
        &json!({"count": "x"});
        "anchor after the schema that has the URI"
    )]
    #[test_case(
        &json!({"$id": "https://example.com/root", "properties": {"count": {"$ref": "shared"}}, "definitions": {"a": {"$id": "shared#name", "type": "string"}, "b": {"$id": "shared", "type": "integer"}}}),
        &json!({"count": 1}),
        &json!({"count": "x"});
        "anchor before the schema that has the URI"
    )]
    #[test_case(
        &json!({"$id": "https://example.com/root", "properties": {"count": {"$id": "https://example.com/root#/properties/count", "items": {"$ref": "#/definitions/count"}}}, "definitions": {"count": {"type": "integer"}}}),
        &json!({"count": [1]}),
        &json!({"count": ["x"]});
        "nested identifier with a pointer into the root"
    )]
    fn draft7_identifier_with_a_uri_and_an_anchor(schema: &Value, valid: &Value, invalid: &Value) {
        let validator = crate::draft7::new(schema).expect("Should build validator");
        assert!(validator.is_valid(valid));
        assert!(!validator.is_valid(invalid));
    }

    #[test_case(
        &json!({"properties": {"tree": {"$id": "https://example.com/tree", "properties": {"value": false}}}}),
        &json!({"tree": {"value": 1}}),
        &[("https://example.com/tree#/properties/value", Some("https://example.com/tree#/properties/value"))],
        &[Some("https://example.com/tree#/properties/value")];
        "false subschema in nested resource"
    )]
    #[test_case(
        &json!({"properties": {"tree": {"$id": "https://example.com/tree", "unevaluatedProperties": false}}}),
        &json!({"tree": {"a": 1, "b": 2}}),
        &[
            ("https://example.com/tree#/unevaluatedProperties", Some("https://example.com/tree#/unevaluatedProperties")),
            ("https://example.com/tree#/unevaluatedProperties", Some("https://example.com/tree#/unevaluatedProperties")),
            ("https://example.com/tree#/unevaluatedProperties", Some("https://example.com/tree#/unevaluatedProperties")),
        ],
        &[Some("https://example.com/tree#/unevaluatedProperties")];
        "unevaluatedProperties false in nested resource"
    )]
    #[test_case(
        &json!({"$id": "https://example.com/root", "$ref": "#/$defs/never", "$defs": {"never": false}}),
        &json!(1),
        &[("https://example.com/root#/$defs/never", Some("https://example.com/root#/$defs/never"))],
        &[Some("https://example.com/root#/$defs/never")];
        "ref to false in same resource"
    )]
    #[test_case(
        &json!({"$id": "https://example.com/root", "$ref": "other#/$defs/never", "$defs": {"other": {"$id": "other", "$defs": {"never": false}}}}),
        &json!(1),
        &[("https://example.com/other#/$defs/never", Some("https://example.com/other#/$defs/never"))],
        &[Some("https://example.com/other#/$defs/never")];
        "ref to false in other resource"
    )]
    #[test_case(
        &json!({"properties": {"value": false}}),
        &json!({"value": 1}),
        &[("/properties/value", None)],
        &[None];
        "false subschema without id"
    )]
    fn false_schema_error_locations(
        schema: &Value,
        instance: &Value,
        evaluate: &[(&str, Option<&str>)],
        iter_errors: &[Option<&str>],
    ) {
        let validator = validator_for(schema).expect("Should build validator");
        let evaluation = validator.evaluate(instance);
        let locations: Vec<(&str, Option<String>)> = evaluation
            .iter_errors()
            .map(|entry| {
                (
                    entry.schema_location,
                    entry.absolute_keyword_location.map(ToString::to_string),
                )
            })
            .collect();
        let expected: Vec<(&str, Option<String>)> = evaluate
            .iter()
            .map(|(schema_location, absolute)| (*schema_location, absolute.map(str::to_string)))
            .collect();
        assert_eq!(locations, expected);
        let locations: Vec<Option<String>> = validator
            .iter_errors(instance)
            .map(|error| error.absolute_keyword_location().map(ToString::to_string))
            .collect();
        let expected: Vec<Option<String>> = iter_errors
            .iter()
            .map(|absolute| absolute.map(str::to_string))
            .collect();
        assert_eq!(locations, expected);
    }

    #[test_case(
        &json!({"$id": "https://example.com/tree", "properties": {"a": {"type": "string"}, "b": {"type": "string"}}, "required": ["a", "b"]}),
        &json!({}),
        &["", "/properties", "https://example.com/tree#", "https://example.com/tree#/required", "https://example.com/tree#/properties"];
        "required"
    )]
    #[test_case(
        &json!({"$id": "https://example.com/tree", "minLength": 1, "maxLength": 2}),
        &json!("abc"),
        &["", "/properties", "https://example.com/tree#", "https://example.com/tree#/minLength", "https://example.com/tree#/maxLength"];
        "maxLength beside minLength"
    )]
    #[test_case(
        &json!({"$id": "https://example.com/tree", "type": "array", "minItems": 2, "maxItems": 0, "items": {"type": "string"}}),
        &json!([1]),
        &["", "/properties", "https://example.com/tree#", "https://example.com/tree#/type", "https://example.com/tree#/minItems", "https://example.com/tree#/maxItems", "https://example.com/tree#/items", "https://example.com/tree#/items", "https://example.com/tree#/items/type"];
        "array bounds beside items"
    )]
    #[test_case(
        &json!({"$id": "https://example.com/tree", "type": "array", "items": {"type": "string"}}),
        &json!(1),
        &["", "/properties", "https://example.com/tree#", "https://example.com/tree#/type", "https://example.com/tree#/items"];
        "type beside items"
    )]
    #[test_case(
        &json!({"$id": "https://example.com/tree", "patternProperties": {"^a": {}}, "additionalProperties": false}),
        &json!({"a": 1, "b": 1}),
        &["", "/properties", "https://example.com/tree#", "https://example.com/tree#/patternProperties", "https://example.com/tree#/patternProperties/%5Ea", "https://example.com/tree#/additionalProperties", "https://example.com/tree#/additionalProperties"];
        "patternProperties beside additionalProperties"
    )]
    fn list_schema_locations_in_nested_resource(tree: &Value, instance: &Value, expected: &[&str]) {
        let validator =
            validator_for(&json!({"properties": {"tree": tree}})).expect("Should build validator");
        let evaluation = validator.evaluate(&json!({"tree": instance}));
        let list = serde_json::to_value(evaluation.list()).expect("List output");
        let locations: Vec<&str> = list["details"]
            .as_array()
            .expect("List output details")
            .iter()
            .map(|entry| entry["schemaLocation"].as_str().expect("Schema location"))
            .collect();
        assert_eq!(locations, expected);
    }

    #[test]
    fn output_locations_in_nested_resource() {
        let validator = validator_for(&json!({
            "properties": {
                "tree": {"$id": "https://example.com/tree", "properties": {"value": {"type": "string"}}}
            }
        }))
        .expect("Should build validator");

        let evaluation = validator.evaluate(&json!({"tree": {"value": 1}}));
        let list = serde_json::to_value(evaluation.list()).expect("List output");
        let locations: Vec<&str> = list["details"]
            .as_array()
            .expect("List output details")
            .iter()
            .map(|entry| entry["schemaLocation"].as_str().expect("Schema location"))
            .collect();
        assert_eq!(
            locations,
            [
                "",
                "/properties",
                "https://example.com/tree#",
                "https://example.com/tree#/properties",
                "https://example.com/tree#/properties/value",
                "https://example.com/tree#/properties/value/type",
            ]
        );

        let evaluation = validator.evaluate(&json!({"tree": {"value": "leaf"}}));
        let annotations: Vec<Option<String>> = evaluation
            .iter_annotations()
            .map(|entry| entry.absolute_keyword_location.map(ToString::to_string))
            .collect();
        assert_eq!(
            annotations,
            [
                None,
                Some("https://example.com/tree#/properties".to_string())
            ]
        );
    }

    #[test_case(
        &json!({"$id": "https://example.com/root", "patternProperties": {"^a": {}}, "additionalProperties": false}),
        &json!({"a": 1}),
        &[("https://example.com/root#/patternProperties", Some("https://example.com/root#/patternProperties"))];
        "patternProperties beside additionalProperties at resource root"
    )]
    #[test_case(
        &json!({"properties": {"tree": {"$id": "https://example.com/tree", "patternProperties": {"^a": {}}, "additionalProperties": false}}}),
        &json!({"tree": {"a": 1}}),
        &[
            ("/properties", None),
            ("https://example.com/tree#/patternProperties", Some("https://example.com/tree#/patternProperties")),
        ];
        "patternProperties beside additionalProperties in nested resource"
    )]
    #[test_case(
        &json!({"properties": {"tree": {"$id": "https://example.com/tree", "unknown": 1}}}),
        &json!({"tree": 1}),
        &[
            ("/properties", None),
            ("https://example.com/tree#", Some("https://example.com/tree#")),
        ];
        "unknown keyword at nested resource root"
    )]
    fn annotation_locations(schema: &Value, instance: &Value, expected: &[(&str, Option<&str>)]) {
        let validator = validator_for(schema).expect("Should build validator");
        let evaluation = validator.evaluate(instance);
        let locations: Vec<(&str, Option<String>)> = evaluation
            .iter_annotations()
            .map(|entry| {
                (
                    entry.schema_location,
                    entry.absolute_keyword_location.map(ToString::to_string),
                )
            })
            .collect();
        let expected: Vec<(&str, Option<String>)> = expected
            .iter()
            .map(|(schema_location, absolute)| (*schema_location, absolute.map(str::to_string)))
            .collect();
        assert_eq!(locations, expected);
    }

    fn property_with_space() -> crate::Validator {
        validator_for(&json!({
            "$id": "https://example.com/root",
            "properties": {"s p": {"type": "string"}}
        }))
        .expect("Should build validator")
    }

    #[test]
    fn list_output_encodes_schema_locations() {
        let validator = property_with_space();
        let evaluation = validator.evaluate(&json!({"s p": 1}));
        assert_eq!(
            serde_json::to_value(evaluation.list()).expect("List output"),
            json!({
                "valid": false,
                "details": [
                    {
                        "valid": false,
                        "evaluationPath": "",
                        "schemaLocation": "https://example.com/root#",
                        "instanceLocation": ""
                    },
                    {
                        "valid": false,
                        "evaluationPath": "/properties",
                        "schemaLocation": "https://example.com/root#/properties",
                        "instanceLocation": "",
                        "droppedAnnotations": ["s p"]
                    },
                    {
                        "valid": false,
                        "evaluationPath": "/properties/s p",
                        "schemaLocation": "https://example.com/root#/properties/s%20p",
                        "instanceLocation": "/s p"
                    },
                    {
                        "valid": false,
                        "evaluationPath": "/properties/s p/type",
                        "schemaLocation": "https://example.com/root#/properties/s%20p/type",
                        "instanceLocation": "/s p",
                        "errors": {"type": "1 is not of type \"string\""}
                    }
                ]
            })
        );
    }

    #[test]
    fn hierarchical_output_encodes_schema_locations() {
        let validator = property_with_space();
        let evaluation = validator.evaluate(&json!({"s p": 1}));
        assert_eq!(
            serde_json::to_value(evaluation.hierarchical()).expect("Hierarchical output"),
            json!({
                "valid": false,
                "evaluationPath": "",
                "schemaLocation": "https://example.com/root#",
                "instanceLocation": "",
                "details": [
                    {
                        "valid": false,
                        "evaluationPath": "/properties",
                        "schemaLocation": "https://example.com/root#/properties",
                        "instanceLocation": "",
                        "droppedAnnotations": ["s p"],
                        "details": [
                            {
                                "valid": false,
                                "evaluationPath": "/properties/s p",
                                "schemaLocation": "https://example.com/root#/properties/s%20p",
                                "instanceLocation": "/s p",
                                "details": [
                                    {
                                        "valid": false,
                                        "evaluationPath": "/properties/s p/type",
                                        "schemaLocation": "https://example.com/root#/properties/s%20p/type",
                                        "instanceLocation": "/s p",
                                        "errors": {"type": "1 is not of type \"string\""}
                                    }
                                ]
                            }
                        ]
                    }
                ]
            })
        );
    }

    #[test]
    fn annotation_locations_are_encoded() {
        let validator = validator_for(&json!({
            "$id": "https://example.com/root",
            "properties": {"s p": {"properties": {"a b": true}}}
        }))
        .expect("Should build validator");
        let evaluation = validator.evaluate(&json!({"s p": {"a b": 1}}));
        let locations: Vec<(&str, Option<String>, &str)> = evaluation
            .iter_annotations()
            .map(|entry| {
                (
                    entry.schema_location,
                    entry.absolute_keyword_location.map(ToString::to_string),
                    entry.instance_location.as_str(),
                )
            })
            .collect();
        assert_eq!(
            locations,
            [
                (
                    "https://example.com/root#/properties",
                    Some("https://example.com/root#/properties".to_string()),
                    ""
                ),
                (
                    "https://example.com/root#/properties/s%20p/properties",
                    Some("https://example.com/root#/properties/s%20p/properties".to_string()),
                    "/s p"
                ),
            ]
        );
        assert_eq!(
            serde_json::to_value(evaluation.list()).expect("List output"),
            json!({
                "valid": true,
                "details": [
                    {
                        "valid": true,
                        "evaluationPath": "",
                        "schemaLocation": "https://example.com/root#",
                        "instanceLocation": ""
                    },
                    {
                        "valid": true,
                        "evaluationPath": "/properties",
                        "schemaLocation": "https://example.com/root#/properties",
                        "instanceLocation": "",
                        "annotations": ["s p"]
                    },
                    {
                        "valid": true,
                        "evaluationPath": "/properties/s p",
                        "schemaLocation": "https://example.com/root#/properties/s%20p",
                        "instanceLocation": "/s p"
                    },
                    {
                        "valid": true,
                        "evaluationPath": "/properties/s p/properties",
                        "schemaLocation": "https://example.com/root#/properties/s%20p/properties",
                        "instanceLocation": "/s p",
                        "annotations": ["a b"]
                    },
                    {
                        "valid": true,
                        "evaluationPath": "/properties/s p/properties/a b",
                        "schemaLocation": "https://example.com/root#/properties/s%20p/properties/a%20b",
                        "instanceLocation": "/s p/a b"
                    }
                ]
            })
        );
    }

    #[test_case("s p", "s p", "s%20p")]
    #[test_case("a%b", "a%b", "a%25b")]
    #[test_case("q\"t", "q\"t", "q%22t")]
    #[test_case("c^d", "c^d", "c%5Ed")]
    #[test_case("[x]", "[x]", "%5Bx%5D")]
    #[test_case("{y}", "{y}", "%7By%7D")]
    #[test_case("p|q", "p|q", "p%7Cq")]
    #[test_case("b\\s", "b\\s", "b%5Cs")]
    #[test_case("<>", "<>", "%3C%3E")]
    #[test_case("`b", "`b", "%60b")]
    #[test_case("#h", "#h", "%23h")]
    #[test_case("é", "é", "%C3%A9")]
    #[test_case("t~e", "t~0e", "t~0e")]
    #[test_case("s/l", "s~1l", "s~1l")]
    fn error_locations_agree_on_encoding(name: &str, pointer: &str, encoded: &str) {
        let validator = validator_for(&json!({
            "$id": "https://example.com/root",
            "properties": {name: {"type": "string"}}
        }))
        .expect("Should build validator");
        let instance = json!({name: 1});
        let expected = vec![(
            format!("/properties/{pointer}/type"),
            format!("https://example.com/root#/properties/{encoded}/type"),
            format!("/{pointer}"),
        )];

        let from_iter_errors: Vec<(String, String, String)> = validator
            .iter_errors(&instance)
            .map(|error| {
                (
                    error.schema_path().to_string(),
                    error
                        .absolute_keyword_location()
                        .expect("Absolute keyword location")
                        .to_string(),
                    error.instance_path().to_string(),
                )
            })
            .collect();
        assert_eq!(from_iter_errors, expected);

        let evaluation = validator.evaluate(&instance);
        let from_entries: Vec<(String, Option<String>, String)> = evaluation
            .iter_errors()
            .map(|entry| {
                (
                    entry.schema_location.to_string(),
                    entry.absolute_keyword_location.map(ToString::to_string),
                    entry.instance_location.to_string(),
                )
            })
            .collect();
        assert_eq!(
            from_entries,
            [(
                expected[0].1.clone(),
                Some(expected[0].1.clone()),
                expected[0].2.clone()
            )]
        );

        let list = serde_json::to_value(evaluation.list()).expect("List output");
        let from_list: Vec<(String, String, String)> = list["details"]
            .as_array()
            .expect("List output details")
            .iter()
            .filter(|entry| entry.get("errors").is_some())
            .map(|entry| {
                let field = |key: &str| entry[key].as_str().expect("Location").to_string();
                (
                    field("evaluationPath"),
                    field("schemaLocation"),
                    field("instanceLocation"),
                )
            })
            .collect();
        assert_eq!(from_list, expected);
    }

    #[test]
    fn ref_target_location_is_encoded() {
        let validator = validator_for(&json!({
            "$id": "https://example.com/root",
            "$ref": "#/$defs/s%20p",
            "$defs": {"s p": {"type": "string"}}
        }))
        .expect("Should build validator");
        let evaluation = validator.evaluate(&json!(1));
        let list = serde_json::to_value(evaluation.list()).expect("List output");
        let locations: Vec<(&str, &str)> = list["details"]
            .as_array()
            .expect("List output details")
            .iter()
            .map(|entry| {
                (
                    entry["evaluationPath"].as_str().expect("Evaluation path"),
                    entry["schemaLocation"].as_str().expect("Schema location"),
                )
            })
            .collect();
        assert_eq!(
            locations,
            [
                ("", "https://example.com/root#"),
                ("/$ref", "https://example.com/root#/$defs/s%20p"),
                ("/$ref/type", "https://example.com/root#/$defs/s%20p/type"),
            ]
        );
        let absolute: Vec<Option<String>> = validator
            .iter_errors(&json!(1))
            .map(|error| error.absolute_keyword_location().map(ToString::to_string))
            .collect();
        assert_eq!(
            absolute,
            [Some(
                "https://example.com/root#/$defs/s%20p/type".to_string()
            )]
        );
    }

    const DRAFT4: &str = "http://json-schema.org/draft-04/schema#";
    const DRAFT6: &str = "http://json-schema.org/draft-06/schema#";
    const DRAFT7: &str = "http://json-schema.org/draft-07/schema#";
    const DRAFT202012: &str = "https://json-schema.org/draft/2020-12/schema";

    fn with_subschema(root: &str, subschema: &Value) -> Value {
        json!({"$schema": root, "properties": {"a": subschema}})
    }

    // A subschema is checked against the meta-schema of its own `$schema`, not the root's.
    #[test_case(DRAFT202012, &json!({"$id": "https://example.com/a", "$schema": DRAFT4, "items": [{"type": "string"}]}), &json!(["x"]), &json!([1]) ; "draft 4 tuple items under 2020-12")]
    #[test_case(DRAFT202012, &json!({"$schema": DRAFT4, "items": [{"type": "string"}]}), &json!(["x"]), &json!([1]) ; "draft 4 tuple items without id under 2020-12")]
    #[test_case(DRAFT7, &json!({"$schema": DRAFT4, "minimum": 5, "exclusiveMinimum": true}), &json!(6), &json!(5) ; "draft 4 boolean exclusiveMinimum without id under draft 7")]
    #[test_case(DRAFT202012, &json!({"$id": "https://example.com/a", "$schema": DRAFT4, "minimum": 5, "exclusiveMinimum": true}), &json!(6), &json!(5) ; "draft 4 boolean exclusiveMinimum under 2020-12")]
    #[test_case(DRAFT6, &json!({"$id": "https://example.com/a", "$schema": DRAFT4, "minimum": 5, "exclusiveMinimum": true}), &json!(6), &json!(5) ; "draft 4 boolean exclusiveMinimum under draft 6")]
    #[test_case(DRAFT4, &json!({"$id": "https://example.com/a", "$schema": DRAFT202012, "exclusiveMinimum": 5}), &json!(6), &json!(5) ; "2020-12 numeric exclusiveMinimum under draft 4")]
    fn subschema_follows_own_meta_schema(
        root: &str,
        subschema: &Value,
        valid: &Value,
        invalid: &Value,
    ) {
        let validator =
            validator_for(&with_subschema(root, subschema)).expect("Should build validator");
        assert_eq!(
            (
                validator.is_valid(&json!({"a": valid})),
                validator.is_valid(&json!({"a": invalid}))
            ),
            (true, false)
        );
    }

    /// What `jsonschema::meta` finds in `schema`: the message and instance path of every error.
    fn meta_schema_errors(schema: &Value) -> Vec<(String, String)> {
        fn describe(error: &ValidationError<'_>) -> (String, String) {
            (error.to_string(), error.instance_path().to_string())
        }

        let validator = crate::meta::validator_for(schema).expect("Meta-schema is resolvable");
        let errors: Vec<_> = validator
            .iter_errors(schema)
            .map(|error| describe(&error))
            .collect();
        for result in [
            crate::meta::validate(schema),
            crate::meta::options().validate(schema),
            crate::meta::validate_for::<SerdeJson>(schema),
            validator.validate(schema),
        ] {
            assert_eq!(result.err().as_ref().map(describe), errors.first().cloned());
        }
        assert_eq!(
            [
                crate::meta::is_valid(schema),
                crate::meta::options().is_valid(schema),
                crate::meta::is_valid_for::<SerdeJson>(schema).expect("Meta-schema is resolvable"),
                validator.is_valid(schema),
                validator.evaluate(schema).is_valid(),
            ],
            [errors.is_empty(); 5]
        );
        errors
    }

    // `meta` checks each subschema against the meta-schema its own `$schema` names.
    #[test_case(&json!({"$schema": DRAFT7, "definitions": {"a": {"$schema": DRAFT4, "minimum": 0, "exclusiveMinimum": true}}}), &[] ; "valid draft 4 in draft 7")]
    #[test_case(&json!({"$schema": DRAFT4, "definitions": {"a": {"$schema": DRAFT6, "exclusiveMinimum": 0}}}), &[] ; "valid draft 6 in draft 4")]
    #[test_case(&json!({"$schema": DRAFT6, "definitions": {"a": {"$schema": DRAFT4, "minimum": 0, "exclusiveMinimum": true}}}), &[] ; "valid draft 4 in draft 6")]
    #[test_case(&json!({"$schema": DRAFT201909, "$defs": {"a": {"$schema": DRAFT4, "minimum": 0, "exclusiveMinimum": true}}}), &[] ; "valid draft 4 in 2019-09")]
    #[test_case(&json!({"$defs": {"a": {"$schema": DRAFT7, "items": [{}]}}}), &[] ; "valid draft 7 in 2020-12")]
    #[test_case(&json!({"$defs": {"a": {"$id": "https://example.com/a", "$schema": DRAFT7, "items": [{}]}}}), &[] ; "valid draft 7 with id in 2020-12")]
    #[test_case(&json!({"$defs": {"a": {"$schema": DRAFT4, "definitions": {"b": {"$schema": DRAFT202012, "exclusiveMinimum": 0}}}}}), &[] ; "valid 2020-12 in draft 4 in 2020-12")]
    #[test_case(&json!({"$defs": {"a": {"$schema": DRAFT4, "minimum": 0, "exclusiveMinimum": 5}}}), &[("5 is not of type \"boolean\"", "/$defs/a/exclusiveMinimum")] ; "draft 4 in 2020-12")]
    #[test_case(&json!({"$schema": DRAFT4, "definitions": {"a": {"$schema": DRAFT6, "contains": 5}}}), &[("5 is not of types \"boolean\", \"object\"", "/definitions/a/contains")] ; "draft 6 in draft 4")]
    #[test_case(&json!({"$schema": DRAFT6, "definitions": {"a": {"$schema": DRAFT7, "if": 5}}}), &[("5 is not of types \"boolean\", \"object\"", "/definitions/a/if")] ; "draft 7 in draft 6")]
    #[test_case(&json!({"$schema": DRAFT7, "properties": {"a/b": {"$schema": DRAFT201909, "minContains": -1}}}), &[("-1 is less than the minimum of 0", "/properties/a~1b/minContains")] ; "2019-09 in draft 7")]
    #[test_case(&json!({"$schema": DRAFT201909, "allOf": [{}, {"$schema": DRAFT202012, "prefixItems": 5}]}), &[("5 is not of type \"array\"", "/allOf/1/prefixItems")] ; "2020-12 in 2019-09")]
    #[test_case(&json!({"$defs": {"a": {"$schema": DRAFT4, "definitions": {"b": {"$schema": DRAFT202012, "minContains": -1}}}}}), &[("-1 is less than the minimum of 0", "/$defs/a/definitions/b/minContains")] ; "2020-12 in draft 4 in 2020-12")]
    #[test_case(&json!({"$defs": {"a": {"$schema": DRAFT4, "minimum": 0, "exclusiveMinimum": 5}, "b": {"$schema": DRAFT7, "if": 5}}, "minimum": "x"}), &[
        ("\"x\" is not of type \"number\"", "/minimum"),
        ("5 is not of type \"boolean\"", "/$defs/a/exclusiveMinimum"),
        ("5 is not of types \"boolean\", \"object\"", "/$defs/b/if"),
    ] ; "errors in every part")]
    fn meta_checks_subschema_against_own_meta_schema(schema: &Value, expected: &[(&str, &str)]) {
        let expected: Vec<_> = expected
            .iter()
            .map(|(message, path)| ((*message).to_owned(), (*path).to_owned()))
            .collect();
        assert_eq!(meta_schema_errors(schema), expected);
        assert_eq!(crate::validator_for(schema).is_ok(), expected.is_empty());
    }

    #[test_case("$defs/a")]
    #[test_case("additionalItems")]
    #[test_case("additionalProperties")]
    #[test_case("allOf/0")]
    #[test_case("anyOf/0")]
    #[test_case("contains")]
    #[test_case("contentSchema")]
    #[test_case("definitions/a")]
    #[test_case("dependencies/a")]
    #[test_case("dependentSchemas/a")]
    #[test_case("else")]
    #[test_case("if")]
    #[test_case("items")]
    #[test_case("items/0")]
    #[test_case("not")]
    #[test_case("oneOf/0")]
    #[test_case("patternProperties/a")]
    #[test_case("prefixItems/0")]
    #[test_case("properties/a")]
    #[test_case("propertyNames")]
    #[test_case("then")]
    #[test_case("unevaluatedItems")]
    #[test_case("unevaluatedProperties")]
    fn meta_finds_subschema_of_another_draft_under(place: &str) {
        let subschema = json!({"$schema": DRAFT202012, "minContains": -1});
        let mut schema = match place.split_once('/') {
            Some((keyword, "0")) => json!({keyword: [subschema]}),
            Some((keyword, name)) => json!({keyword: {name: subschema}}),
            None => json!({place: subschema}),
        };
        schema["$schema"] = json!(DRAFT4);
        assert_eq!(
            meta_schema_errors(&schema),
            [(
                "-1 is less than the minimum of 0".to_owned(),
                format!("/{place}/minContains")
            )]
        );
    }

    // Only a subschema that names another bundled draft is checked on its own.
    #[test_case(&json!({"$defs": {"a": {"$schema": "https://example.com/meta", "minimum": 5}}}), &[] ; "valid under a custom meta-schema")]
    #[test_case(&json!({"$defs": {"a": {"$schema": "https://example.com/meta", "minimum": "x"}}}), &[("\"x\" is not of type \"number\"", "/$defs/a/minimum")] ; "invalid under a custom meta-schema")]
    #[test_case(&json!({"$defs": {"a": {"$schema": 5}}}), &[("5 is not of type \"string\"", "/$defs/a/$schema")] ; "not a string")]
    #[test_case(&json!({"const": {"$schema": DRAFT4, "exclusiveMinimum": 5}}), &[] ; "in a value")]
    #[test_case(&json!({"properties": 5}), &[("5 is not of type \"object\"", "/properties")] ; "in no subschema")]
    #[test_case(&json!({"$defs": {"a": {"$schema": "https://json-schema.org/schema", "minimum": 5}}}), &[] ; "version-less")]
    fn meta_checks_other_subschema_with_enclosing_schema(
        schema: &Value,
        expected: &[(&str, &str)],
    ) {
        let expected: Vec<_> = expected
            .iter()
            .map(|(message, path)| ((*message).to_owned(), (*path).to_owned()))
            .collect();
        assert_eq!(meta_schema_errors(schema), expected);
    }

    #[test_case(crate::draft4::meta::validate, crate::draft4::meta::is_valid, &json!({"$schema": DRAFT6, "exclusiveMinimum": 0}) ; "draft 4")]
    #[test_case(crate::draft6::meta::validate, crate::draft6::meta::is_valid, &json!({"$schema": DRAFT4, "minimum": 0, "exclusiveMinimum": true}) ; "draft 6")]
    #[test_case(crate::draft7::meta::validate, crate::draft7::meta::is_valid, &json!({"$schema": DRAFT4, "minimum": 0, "exclusiveMinimum": true}) ; "draft 7")]
    #[test_case(crate::draft201909::meta::validate, crate::draft201909::meta::is_valid, &json!({"$schema": DRAFT4, "minimum": 0, "exclusiveMinimum": true}) ; "draft 2019-09")]
    #[test_case(crate::draft202012::meta::validate, crate::draft202012::meta::is_valid, &json!({"$schema": DRAFT7, "items": [{}]}) ; "draft 2020-12")]
    fn draft_meta_checks_subschema_against_own_meta_schema(
        validate: fn(&Value) -> Result<(), ValidationError<'_>>,
        is_valid: fn(&Value) -> bool,
        subschema: &Value,
    ) {
        let schema = json!({"properties": {"a": subschema}});
        assert_eq!(validate(&schema).map_err(|error| error.to_string()), Ok(()));
        assert!(is_valid(&schema));
    }

    // A meta-schema of the root's own decides over the enclosing schema, which it may see with or
    // without the subschemas of another draft.
    #[test_case(&json!({}), &json!({"$schema": DRAFT4, "minimum": 0, "exclusiveMinimum": true}), &[] ; "valid subschema")]
    #[test_case(&json!({}), &json!({"$schema": DRAFT4, "minimum": 0, "exclusiveMinimum": 5}), &[("5 is not of type \"boolean\"", "/$defs/a/exclusiveMinimum")] ; "invalid subschema")]
    #[test_case(&json!({"$ref": DRAFT202012}), &json!({"$schema": DRAFT4, "minimum": 0, "exclusiveMinimum": true}), &[] ; "accepted without the subschema")]
    #[test_case(&json!({"properties": {"$defs": {"additionalProperties": {"required": ["$schema"]}}}}), &json!({"$schema": DRAFT4}), &[] ; "accepted as written")]
    #[test_case(&json!({"required": ["title"]}), &json!({"$schema": DRAFT4}), &[("\"title\" is a required property", "")] ; "rejected both ways")]
    #[cfg(all(not(target_arch = "wasm32"), feature = "resolve-file"))]
    fn meta_checks_subschema_in_custom_meta_schema(
        meta_schema: &Value,
        subschema: &Value,
        expected: &[(&str, &str)],
    ) {
        let expected: Vec<_> = expected
            .iter()
            .map(|(message, path)| ((*message).to_owned(), (*path).to_owned()))
            .collect();
        let mut meta_schema = meta_schema.clone();
        meta_schema["$schema"] = json!(DRAFT202012);
        let file = tempfile::NamedTempFile::new().expect("Failed to create temp file");
        std::fs::write(file.path(), meta_schema.to_string()).expect("Failed to write a file");
        let uri = crate::retriever::path_to_uri(file.path());
        let schema = json!({"$schema": uri, "$defs": {"a": subschema}});
        assert_eq!(meta_schema_errors(&schema), expected);
        let registry = Registry::new()
            .add(&uri, &meta_schema)
            .expect("Valid resource")
            .prepare()
            .expect("Registry builds");
        let options = crate::meta::options().with_registry(&registry);
        assert_eq!(options.is_valid(&schema), expected.is_empty());
        assert_eq!(options.validate(&schema).is_ok(), expected.is_empty());
    }

    // The units of a subschema of another draft follow those of the enclosing schema.
    #[test]
    fn meta_evaluate_reports_subschema_at_own_location() {
        let schema =
            json!({"$defs": {"a": {"$schema": DRAFT4, "minimum": 0, "exclusiveMinimum": 5}}});
        let validator = crate::meta::validator_for(&schema).expect("Meta-schema is resolvable");
        let evaluation = validator.evaluate(&schema);
        let errors: Vec<_> = evaluation
            .iter_errors()
            .map(|entry| {
                (
                    entry.error.to_string(),
                    entry.instance_location.to_string(),
                    entry.schema_location.to_string(),
                )
            })
            .collect();
        assert_eq!(
            errors,
            [(
                "5 is not of type \"boolean\"".to_owned(),
                "/$defs/a/exclusiveMinimum".to_owned(),
                "http://json-schema.org/draft-04/schema#/properties/exclusiveMinimum/type"
                    .to_owned()
            )]
        );
        let units: Vec<_> = evaluation
            .root()
            .children()
            .filter(|unit| unit.schema_location().starts_with(DRAFT4))
            .map(|unit| (unit.instance_location().to_string(), unit.valid()))
            .collect();
        assert_eq!(units, [("/$defs/a".to_owned(), false)]);
    }

    // `required` holds valid items only, which `evaluate` stores together
    #[test]
    fn meta_evaluate_reports_every_item_in_subschema_of_another_draft() {
        let subschema = json!({"$schema": DRAFT4, "required": ["b", "c", "d"]});
        let schema = json!({"$defs": {"a": subschema}});
        let units = |schema: &Value| {
            let validator = crate::meta::validator_for(schema).expect("Meta-schema is resolvable");
            let list = serde_json::to_value(validator.evaluate(schema).list())
                .expect("Output is serializable");
            list["details"].as_array().expect("Units").clone()
        };
        let expected: Vec<_> = units(&subschema)
            .into_iter()
            .map(|mut unit| {
                let location = unit["instanceLocation"].as_str().expect("Location");
                unit["instanceLocation"] = json!(format!("/$defs/a{location}"));
                unit
            })
            .collect();
        let actual: Vec<_> = units(&schema)
            .into_iter()
            .filter(|unit| {
                unit["schemaLocation"]
                    .as_str()
                    .is_some_and(|location| location.starts_with(DRAFT4))
            })
            .collect();
        assert_eq!(actual, expected);
    }

    // The error points at the offending keyword inside the subschema.
    #[test_case(DRAFT7, &json!({"$id": "https://example.com/a", "$schema": DRAFT202012, "minContains": -1}), "/properties/a/minContains" ; "2020-12 under draft 7")]
    #[test_case(DRAFT202012, &json!({"$id": "https://example.com/a", "$schema": DRAFT4, "minimum": 1, "exclusiveMinimum": 5}), "/properties/a/exclusiveMinimum" ; "draft 4 under 2020-12")]
    #[test_case(DRAFT202012, &json!({"$id": "https://example.com/a", "$schema": DRAFT4, "properties": {"b": {"$id": "https://example.com/b", "$schema": DRAFT202012, "minContains": -1}}}), "/properties/a/properties/b/minContains" ; "2020-12 under draft 4 under 2020-12")]
    #[test_case(DRAFT202012, &json!({"$schema": DRAFT4, "exclusiveMaximum": 5}), "/properties/a/exclusiveMaximum" ; "draft 4 without id under 2020-12")]
    #[test_case(DRAFT201909, &json!({"$schema": DRAFT4, "exclusiveMaximum": 5}), "/properties/a/exclusiveMaximum" ; "draft 4 without id under 2019-09")]
    #[test_case(DRAFT7, &json!({"$schema": DRAFT4, "exclusiveMaximum": 5}), "/properties/a/exclusiveMaximum" ; "draft 4 without id under draft 7")]
    fn subschema_rejected_by_own_meta_schema(root: &str, subschema: &Value, expected: &str) {
        let error = validator_for(&with_subschema(root, subschema))
            .expect_err("Should reject the subschema");
        assert_eq!(error.instance_path().as_str(), expected);
    }

    const DRAFT201909: &str = "https://json-schema.org/draft/2019-09/schema";

    fn build_error(schema: &Value) -> ValidationError<'static> {
        validator_for(schema).expect_err("Should reject the schema")
    }

    fn build_error_with_draft4(schema: &Value) -> ValidationError<'static> {
        crate::options()
            .with_draft(Draft::Draft4)
            .build(schema)
            .expect_err("Should reject the schema")
    }

    fn build_error_asserting_formats(schema: &Value) -> ValidationError<'static> {
        crate::options()
            .should_validate_formats(true)
            .build(schema)
            .expect_err("Should reject the schema")
    }

    fn build_error_ignoring_formats(schema: &Value) -> ValidationError<'static> {
        crate::options()
            .should_validate_formats(false)
            .build(schema)
            .expect_err("Should reject the schema")
    }

    // `$schema` names a registered meta-schema written against Draft 7.
    fn build_error_with_custom_meta_schema(schema: &Value) -> ValidationError<'static> {
        let registry = Registry::new()
            .add(
                "https://example.com/meta",
                json!({"$schema": DRAFT7, "type": "object"}),
            )
            .expect("Should accept the meta-schema")
            .prepare()
            .expect("Should create registry");
        crate::options()
            .with_registry(&registry)
            .build(schema)
            .expect_err("Should reject the schema")
    }

    fn build_error_with_retrieved_meta_schema(schema: &Value) -> ValidationError<'static> {
        crate::options()
            .with_retriever(CustomMetaSchemaRetriever)
            .build(schema)
            .expect_err("Should reject the schema")
    }

    fn build_map_error_with_retrieved_meta_schema(schema: &Value) -> ValidationError<'static> {
        crate::options()
            .with_retriever(CustomMetaSchemaRetriever)
            .build_map(schema)
            .expect_err("Should reject the schema")
    }

    fn build_map_error(schema: &Value) -> ValidationError<'static> {
        crate::options()
            .build_map(schema)
            .expect_err("Should reject the schema")
    }

    fn canonical_prepare_error(schema: &Value) -> ValidationError<'static> {
        let Err(CanonicalizationError::ValidationError(error)) =
            crate::canonical::options().prepare(schema)
        else {
            panic!("Should reject the schema against its meta-schema");
        };
        error
    }

    // A schema its meta-schema rejects fails to build with the first error that meta-schema reports.
    #[test_case(build_error, &json!({"$schema": DRAFT4, "minimum": "foo"}), "\"foo\" is not of type \"number\"", "/minimum", "/properties/minimum/type", "/properties/minimum/type", "http://json-schema.org/draft-04/schema#/properties/minimum/type", "type" ; "draft 4")]
    #[test_case(build_error_with_draft4, &json!({"minimum": "foo"}), "\"foo\" is not of type \"number\"", "/minimum", "/properties/minimum/type", "/properties/minimum/type", "http://json-schema.org/draft-04/schema#/properties/minimum/type", "type" ; "explicit draft 4")]
    #[test_case(build_error, &json!({"$schema": DRAFT6, "exclusiveMinimum": true}), "true is not of type \"number\"", "/exclusiveMinimum", "/properties/exclusiveMinimum/type", "/properties/exclusiveMinimum/type", "http://json-schema.org/draft-06/schema#/properties/exclusiveMinimum/type", "type" ; "draft 6")]
    #[test_case(build_error, &json!({"$schema": DRAFT7, "properties": {"a": {"type": "invalid_type"}}}), "\"invalid_type\" is not valid under any of the schemas listed in the 'anyOf' keyword", "/properties/a/type", "/properties/type/anyOf", "/properties/properties/additionalProperties/$ref/properties/type/anyOf", "http://json-schema.org/draft-07/schema#/properties/type/anyOf", "anyOf" ; "draft 7 subschema")]
    #[test_case(build_error, &json!({"$schema": DRAFT7, "pattern": "["}), "\"[\" is not a \"regex\"", "/pattern", "/properties/pattern/format", "/properties/pattern/format", "http://json-schema.org/draft-07/schema#/properties/pattern/format", "format" ; "draft 7 regex format")]
    #[test_case(build_error_ignoring_formats, &json!({"$schema": DRAFT7, "pattern": "["}), "\"[\" is not a \"regex\"", "/pattern", "/pattern", "/pattern", "", "format" ; "draft 7 regex format with formats ignored")]
    #[test_case(build_error, &json!({"$schema": DRAFT201909, "items": {"minItems": -1}}), "{\"minItems\":-1} is not valid under any of the schemas listed in the 'anyOf' keyword", "/items", "/properties/items/anyOf", "/allOf/1/$ref/properties/items/anyOf", "https://json-schema.org/draft/2019-09/meta/applicator#/properties/items/anyOf", "anyOf" ; "2019-09 subschema")]
    #[test_case(build_error, &json!({"properties": {"a": {"$defs": {"b": {"required": "x"}}}}}), "\"x\" is not of type \"array\"", "/properties/a/$defs/b/required", "/$defs/stringArray/type", "/allOf/1/$ref/properties/properties/additionalProperties/$dynamicRef/allOf/0/$ref/properties/$defs/additionalProperties/$dynamicRef/allOf/3/$ref/properties/required/$ref/type", "https://json-schema.org/draft/2020-12/meta/validation#/$defs/stringArray/type", "type" ; "2020-12 subschema")]
    #[test_case(build_error_asserting_formats, &json!({"properties": {"a": {"$defs": {"b": {"required": "x"}}}}}), "\"x\" is not of type \"array\"", "/properties/a/$defs/b/required", "/$defs/stringArray/type", "/allOf/1/$ref/properties/properties/additionalProperties/$dynamicRef/allOf/0/$ref/properties/$defs/additionalProperties/$dynamicRef/allOf/3/$ref/properties/required/$ref/type", "https://json-schema.org/draft/2020-12/meta/validation#/$defs/stringArray/type", "type" ; "2020-12 subschema with formats asserted")]
    #[test_case(build_error, &json!({"type": "invalid_type", "minimum": "not_a_number", "required": true}), "\"not_a_number\" is not of type \"number\"", "/minimum", "/properties/minimum/type", "/allOf/3/$ref/properties/minimum/type", "https://json-schema.org/draft/2020-12/meta/validation#/properties/minimum/type", "type" ; "several violations")]
    #[test_case(build_error_with_custom_meta_schema, &json!({"$schema": "https://example.com/meta", "minLength": -1}), "-1 is less than the minimum of 0", "/minLength", "/definitions/nonNegativeInteger/minimum", "/properties/minLength/$ref/allOf/0/$ref/minimum", "http://json-schema.org/draft-07/schema#/definitions/nonNegativeInteger/minimum", "minimum" ; "registered custom meta-schema")]
    #[test_case(build_error_with_retrieved_meta_schema, &json!({"$schema": "https://example.com/draft4", "minimum": 0, "exclusiveMinimum": 1}), "1 is not of type \"boolean\"", "/exclusiveMinimum", "/properties/exclusiveMinimum/type", "/properties/exclusiveMinimum/type", "http://json-schema.org/draft-04/schema#/properties/exclusiveMinimum/type", "type" ; "retrieved custom meta-schema")]
    #[test_case(build_map_error_with_retrieved_meta_schema, &json!({"$schema": "https://example.com/draft4", "minimum": 0, "exclusiveMinimum": 1}), "1 is not of type \"boolean\"", "/exclusiveMinimum", "/properties/exclusiveMinimum/type", "/properties/exclusiveMinimum/type", "http://json-schema.org/draft-04/schema#/properties/exclusiveMinimum/type", "type" ; "validator map with a retrieved custom meta-schema")]
    #[test_case(build_error_with_retrieved_meta_schema, &json!({"properties": {"a": {"$schema": "https://example.com/draft4", "minimum": 0, "exclusiveMinimum": 1}}}), "1 is not of type \"boolean\"", "/properties/a/exclusiveMinimum", "/properties/exclusiveMinimum/type", "/properties/exclusiveMinimum/type", "http://json-schema.org/draft-04/schema#/properties/exclusiveMinimum/type", "type" ; "subschema with a retrieved custom meta-schema")]
    #[test_case(build_map_error_with_retrieved_meta_schema, &json!({"properties": {"a": {"$schema": "https://example.com/draft4", "minimum": 0, "exclusiveMinimum": 1}}}), "1 is not of type \"boolean\"", "/properties/a/exclusiveMinimum", "/properties/exclusiveMinimum/type", "/properties/exclusiveMinimum/type", "http://json-schema.org/draft-04/schema#/properties/exclusiveMinimum/type", "type" ; "validator map of a subschema with a retrieved custom meta-schema")]
    #[test_case(build_error_with_retrieved_meta_schema, &json!({"properties": {"a": {"$schema": DRAFT7, "properties": {"b": {"$schema": "https://example.com/draft4", "minimum": 0, "exclusiveMinimum": 1}}}}}), "1 is not of type \"boolean\"", "/properties/a/properties/b/exclusiveMinimum", "/properties/exclusiveMinimum/type", "/properties/exclusiveMinimum/type", "http://json-schema.org/draft-04/schema#/properties/exclusiveMinimum/type", "type" ; "retrieved custom meta-schema below a subschema in another draft")]
    #[test_case(build_error, &json!({"properties": {"a": {"$schema": "https://example.com/unknown", "minLength": -1}}}), "-1 is less than the minimum of 0", "/properties/a/minLength", "/$defs/nonNegativeInteger/minimum", "/allOf/1/$ref/properties/properties/additionalProperties/$dynamicRef/allOf/3/$ref/properties/minLength/$ref/$ref/minimum", "https://json-schema.org/draft/2020-12/meta/validation#/$defs/nonNegativeInteger/minimum", "minimum" ; "subschema with an unregistered meta-schema")]
    #[test_case(build_error, &json!({"$schema": "https://example.com/unknown", "minLength": -1}), "Unknown meta-schema: 'https://example.com/unknown'. Custom meta-schemas must be registered in the registry before use", "", "", "", "", "$ref" ; "unregistered meta-schema")]
    #[test_case(build_error, &json!({"$schema": DRAFT7, "properties": {"a": {"$id": "https://example.com/a", "$schema": DRAFT202012, "minContains": -1}}}), "-1 is less than the minimum of 0", "/properties/a/minContains", "/$defs/nonNegativeInteger/minimum", "/allOf/3/$ref/properties/minContains/$ref/minimum", "https://json-schema.org/draft/2020-12/meta/validation#/$defs/nonNegativeInteger/minimum", "minimum" ; "embedded resource")]
    #[test_case(build_error, &json!({"$schema": DRAFT202012, "minLength": -1, "properties": {"a": {"$id": "https://example.com/a", "$schema": DRAFT4, "items": [{}]}}}), "-1 is less than the minimum of 0", "/minLength", "/$defs/nonNegativeInteger/minimum", "/allOf/3/$ref/properties/minLength/$ref/$ref/minimum", "https://json-schema.org/draft/2020-12/meta/validation#/$defs/nonNegativeInteger/minimum", "minimum" ; "resource enclosing an embedded one")]
    #[test_case(build_map_error, &json!({"properties": {"a": {"$defs": {"b": {"required": "x"}}}}}), "\"x\" is not of type \"array\"", "/properties/a/$defs/b/required", "/$defs/stringArray/type", "/allOf/1/$ref/properties/properties/additionalProperties/$dynamicRef/allOf/0/$ref/properties/$defs/additionalProperties/$dynamicRef/allOf/3/$ref/properties/required/$ref/type", "https://json-schema.org/draft/2020-12/meta/validation#/$defs/stringArray/type", "type" ; "validator map")]
    #[test_case(canonical_prepare_error, &json!({"$schema": DRAFT4, "minimum": "foo"}), "\"foo\" is not of type \"number\"", "/minimum", "/properties/minimum/type", "/properties/minimum/type", "http://json-schema.org/draft-04/schema#/properties/minimum/type", "type" ; "canonicalization")]
    fn meta_schema_rejection(
        reject: fn(&Value) -> ValidationError<'static>,
        schema: &Value,
        message: &str,
        instance_path: &str,
        schema_path: &str,
        evaluation_path: &str,
        absolute_keyword_location: &str,
        keyword: &str,
    ) {
        let error = reject(schema);
        assert_eq!(
            (
                error.to_string(),
                error.instance_path().as_str(),
                error.schema_path().as_str(),
                error.evaluation_path().as_str(),
                error
                    .absolute_keyword_location()
                    .map(ToString::to_string)
                    .unwrap_or_default(),
                error.kind().keyword(),
            ),
            (
                message.to_string(),
                instance_path,
                schema_path,
                evaluation_path,
                absolute_keyword_location.to_string(),
                keyword,
            )
        );
    }

    #[test_case(crate::is_valid ; "autodetect")]
    #[test_case(crate::draft4::is_valid ; "draft4")]
    #[test_case(crate::draft6::is_valid ; "draft6")]
    #[test_case(crate::draft7::is_valid ; "draft7")]
    #[test_case(crate::draft201909::is_valid ; "draft201909")]
    #[test_case(crate::draft202012::is_valid ; "draft202012")]
    fn test_is_valid(is_valid_fn: fn(&serde_json::Value, &serde_json::Value) -> bool) {
        let schema = json!({
            "type": "object",
            "properties": {
                "name": {"type": "string"},
                "age": {"type": "integer", "minimum": 0}
            },
            "required": ["name"]
        });

        let valid_instance = json!({
            "name": "John Doe",
            "age": 30
        });

        let invalid_instance = json!({
            "age": -5
        });

        assert!(is_valid_fn(&schema, &valid_instance));
        assert!(!is_valid_fn(&schema, &invalid_instance));
    }

    #[test_case(crate::validate ; "autodetect")]
    #[test_case(crate::draft4::validate ; "draft4")]
    #[test_case(crate::draft6::validate ; "draft6")]
    #[test_case(crate::draft7::validate ; "draft7")]
    #[test_case(crate::draft201909::validate ; "draft201909")]
    #[test_case(crate::draft202012::validate ; "draft202012")]
    fn test_validate(
        validate_fn: for<'i> fn(
            &serde_json::Value,
            &'i serde_json::Value,
        ) -> Result<(), ValidationError<'i>>,
    ) {
        let schema = json!({
            "type": "object",
            "properties": {
                "name": {"type": "string"},
                "age": {"type": "integer", "minimum": 0}
            },
            "required": ["name"]
        });

        let valid_instance = json!({
            "name": "John Doe",
            "age": 30
        });

        let invalid_instance = json!({
            "age": -5
        });

        assert!(validate_fn(&schema, &valid_instance).is_ok());
        assert!(validate_fn(&schema, &invalid_instance).is_err());
    }

    #[test]
    fn test_evaluate() {
        let schema = json!({
            "type": "object",
            "properties": {
                "name": {"type": "string"},
                "age": {"type": "integer", "minimum": 0}
            },
            "required": ["name"]
        });

        let valid_instance = json!({
            "name": "John Doe",
            "age": 30
        });

        let invalid_instance = json!({
            "age": -5
        });

        let valid_eval = crate::evaluate(&schema, &valid_instance);
        assert!(valid_eval.flag().valid);

        let invalid_eval = crate::evaluate(&schema, &invalid_instance);
        assert!(!invalid_eval.flag().valid);
        let errors: Vec<_> = invalid_eval.iter_errors().collect();
        assert!(!errors.is_empty());
    }

    #[test_case(crate::meta::validate, crate::meta::is_valid ; "autodetect")]
    #[test_case(crate::draft4::meta::validate, crate::draft4::meta::is_valid ; "draft4")]
    #[test_case(crate::draft6::meta::validate, crate::draft6::meta::is_valid ; "draft6")]
    #[test_case(crate::draft7::meta::validate, crate::draft7::meta::is_valid ; "draft7")]
    #[test_case(crate::draft201909::meta::validate, crate::draft201909::meta::is_valid ; "draft201909")]
    #[test_case(crate::draft202012::meta::validate, crate::draft202012::meta::is_valid ; "draft202012")]
    fn test_meta_validation(
        validate_fn: fn(&serde_json::Value) -> Result<(), ValidationError>,
        is_valid_fn: fn(&serde_json::Value) -> bool,
    ) {
        let valid = json!({
            "type": "object",
            "properties": {
                "name": {"type": "string"},
                "age": {"type": "integer", "minimum": 0}
            },
            "required": ["name"]
        });

        let invalid = json!({
            "type": "invalid_type",
            "minimum": "not_a_number",
            "required": true  // should be an array
        });

        assert!(validate_fn(&valid).is_ok());
        assert!(validate_fn(&invalid).is_err());
        assert!(is_valid_fn(&valid));
        assert!(!is_valid_fn(&invalid));
    }

    #[test_case(&json!({"type": "object", "required": ["name"]}), true ; "valid")]
    #[test_case(&json!({"type": "invalid_type", "required": true}), false ; "invalid")]
    #[test_case(&json!(true), true ; "boolean schema")]
    #[test_case(&json!({"$schema": "http://json-schema.org/draft-04/schema#", "minimum": 5, "exclusiveMinimum": true}), true ; "draft4 boolean exclusive minimum")]
    #[test_case(&json!({"$schema": "http://json-schema.org/draft-04/schema#", "exclusiveMinimum": 5}), false ; "draft4 numeric exclusive minimum")]
    #[test_case(&json!({"$schema": "https://json-schema.org/draft/2020-12/schema", "exclusiveMinimum": 5}), true ; "draft2020-12 numeric exclusive minimum")]
    #[test_case(&json!({"$schema": "http://json-schema.org/draft-06/schema#", "if": 1}), true ; "draft6 without if")]
    #[test_case(&json!({"$schema": "http://json-schema.org/draft-06/schema#", "contains": 1}), false ; "draft6 numeric contains")]
    #[test_case(&json!({"$schema": "http://json-schema.org/draft-07/schema#", "dependentRequired": 1}), true ; "draft7 without dependentRequired")]
    #[test_case(&json!({"$schema": "http://json-schema.org/draft-07/schema#", "if": 1}), false ; "draft7 numeric if")]
    #[test_case(&json!({"$schema": "https://json-schema.org/draft/2019-09/schema", "prefixItems": 1}), true ; "draft2019-09 without prefixItems")]
    #[test_case(&json!({"$schema": "https://json-schema.org/draft/2019-09/schema", "dependentRequired": 1}), false ; "draft2019-09 numeric dependentRequired")]
    fn test_meta_validate_for(schema: &serde_json::Value, expected: bool) {
        let result = crate::meta::validate_for::<SerdeJson>(schema);
        assert_eq!(result.is_ok(), expected);
        assert_eq!(result.is_ok(), crate::meta::validate(schema).is_ok());
        assert_eq!(
            crate::meta::is_valid_for::<SerdeJson>(schema).expect("Meta-schema is resolvable"),
            expected
        );
    }

    #[test]
    fn test_meta_validate_for_unresolvable_meta_schema() {
        let schema = json!({"$schema": "htt://json-schema.org/draft-07/schema"});
        let error = crate::meta::validate_for::<SerdeJson>(&schema)
            .expect_err("Unresolvable meta-schema should fail");
        assert!(matches!(
            error.kind(),
            crate::error::ValidationErrorKind::Referencing(_)
        ));
        let error = crate::meta::is_valid_for::<SerdeJson>(&schema)
            .expect_err("Unresolvable meta-schema should fail");
        assert!(matches!(
            error.kind(),
            crate::error::ValidationErrorKind::Referencing(_)
        ));
    }

    // `prefixItems` applies only under the draft the custom meta-schema is written in
    #[test_case("https://json-schema.org/draft/2020-12/schema", false ; "draft2020-12")]
    #[test_case("https://json-schema.org/draft/2019-09/schema", true ; "draft2019-09")]
    #[cfg(all(not(target_arch = "wasm32"), feature = "resolve-file"))]
    fn test_meta_validate_for_custom_meta_schema(draft: &str, expected: bool) {
        let file = tempfile::NamedTempFile::new().expect("Failed to create temp file");
        let meta_schema = json!({
            "$schema": draft,
            "properties": {"enum": {"prefixItems": [{"type": "string"}]}}
        });
        std::fs::write(file.path(), meta_schema.to_string()).expect("Failed to write a file");
        let schema = json!({
            "$schema": crate::retriever::path_to_uri(file.path()),
            "enum": [1]
        });
        let error = crate::meta::validate_for::<SerdeJson>(&schema)
            .err()
            .map(|error| (error.to_string(), error.instance_path().to_string()));
        assert_eq!(
            error,
            (!expected).then(|| {
                (
                    r#"1 is not of type "string""#.to_owned(),
                    "/enum/0".to_owned(),
                )
            })
        );
        assert_eq!(
            crate::meta::is_valid_for::<SerdeJson>(&schema).expect("Meta-schema is resolvable"),
            expected
        );
    }

    #[test_case("" ; "without fragment")]
    #[test_case("#" ; "with empty fragment")]
    #[test_case("#name" ; "with fragment")]
    #[cfg(all(not(target_arch = "wasm32"), feature = "resolve-file"))]
    fn test_custom_meta_schema_with_relative_reference(fragment: &str) {
        let directory = tempfile::tempdir().expect("Failed to create temp dir");
        let custom = directory.path().join("custom.json");
        let meta_schema = json!({"$schema": "https://json-schema.org/draft/2020-12/schema", "$ref": "owned.json"});
        std::fs::write(&custom, meta_schema.to_string()).expect("Failed to write a file");
        std::fs::write(
            directory.path().join("owned.json"),
            json!({"required": ["owner"]}).to_string(),
        )
        .expect("Failed to write a file");
        let uri = format!("{}{fragment}", crate::retriever::path_to_uri(&custom));

        let accepted = json!({"$schema": uri, "owner": "me"});
        assert!(crate::meta::is_valid(&accepted));
        assert!(crate::meta::is_valid_for::<SerdeJson>(&accepted).expect("Resolvable references"));

        let rejected = json!({"$schema": uri});
        let error = crate::meta::validate(&rejected).expect_err("`owner` is required");
        assert_eq!(error.to_string(), r#""owner" is a required property"#);
        let error =
            crate::meta::validate_for::<SerdeJson>(&rejected).expect_err("`owner` is required");
        assert_eq!(error.to_string(), r#""owner" is a required property"#);
    }

    #[test]
    #[cfg(all(not(target_arch = "wasm32"), feature = "resolve-file"))]
    fn test_meta_schema_chain_names_the_unretrievable_link() {
        let directory = tempfile::tempdir().expect("Failed to create temp dir");
        let missing = crate::retriever::path_to_uri(&directory.path().join("missing.json"));
        let custom = directory.path().join("custom.json");
        std::fs::write(&custom, json!({"$schema": missing}).to_string())
            .expect("Failed to write a file");
        let schema = json!({"$schema": crate::retriever::path_to_uri(&custom)});
        let error = crate::meta::validate(&schema).expect_err("The chain does not resolve");
        let crate::error::ValidationErrorKind::Referencing(referencing::Error::Unretrievable {
            uri,
            ..
        }) = error.kind()
        else {
            panic!("Unexpected error: {error}");
        };
        assert_eq!(uri, &missing);
    }

    #[test]
    #[should_panic(
        expected = "Failed to resolve meta-schema: Resource 'json-schema:///custom' is not present in a registry"
    )]
    fn test_meta_is_valid_panics_on_unresolvable_meta_schema() {
        let _ = crate::meta::is_valid(&json!({"$schema": "json-schema:///custom"}));
    }

    #[test]
    fn test_exclusive_minimum_across_drafts() {
        // In Draft 4, exclusiveMinimum is a boolean modifier for minimum
        let draft4_schema = json!({
            "$schema": "http://json-schema.org/draft-04/schema#",
            "minimum": 5,
            "exclusiveMinimum": true
        });
        assert!(crate::meta::is_valid(&draft4_schema));
        assert!(crate::meta::validate(&draft4_schema).is_ok());

        // This is invalid in Draft 4 (exclusiveMinimum must be boolean)
        let invalid_draft4 = json!({
            "$schema": "http://json-schema.org/draft-04/schema#",
            "exclusiveMinimum": 5
        });
        assert!(!crate::meta::is_valid(&invalid_draft4));
        assert!(crate::meta::validate(&invalid_draft4).is_err());

        // In Draft 6 and later, exclusiveMinimum is a numeric value
        let drafts = [
            "http://json-schema.org/draft-06/schema#",
            "http://json-schema.org/draft-07/schema#",
            "https://json-schema.org/draft/2019-09/schema",
            "https://json-schema.org/draft/2020-12/schema",
        ];

        for uri in drafts {
            // Valid in Draft 6+ (numeric exclusiveMinimum)
            let valid_schema = json!({
                "$schema": uri,
                "exclusiveMinimum": 5
            });
            assert!(
                crate::meta::is_valid(&valid_schema),
                "Schema should be valid for {uri}"
            );
            assert!(
                crate::meta::validate(&valid_schema).is_ok(),
                "Schema validation should succeed for {uri}",
            );

            // Invalid in Draft 6+ (can't use boolean with minimum)
            let invalid_schema = json!({
                "$schema": uri,
                "minimum": 5,
                "exclusiveMinimum": true
            });
            assert!(
                !crate::meta::is_valid(&invalid_schema),
                "Schema should be invalid for {uri}",
            );
            assert!(
                crate::meta::validate(&invalid_schema).is_err(),
                "Schema validation should fail for {uri}",
            );
        }
    }

    #[test_case(
        "http://json-schema.org/draft-04/schema#",
        true,
        5,
        true ; "draft4 valid"
    )]
    #[test_case(
        "http://json-schema.org/draft-04/schema#",
        5,
        true,
        false ; "draft4 invalid"
    )]
    #[test_case(
        "http://json-schema.org/draft-06/schema#",
        5,
        true,
        false ; "draft6 invalid"
    )]
    #[test_case(
        "http://json-schema.org/draft-07/schema#",
        5,
        true,
        false ; "draft7 invalid"
    )]
    #[test_case(
        "https://json-schema.org/draft/2019-09/schema",
        5,
        true,
        false ; "draft2019-09 invalid"
    )]
    #[test_case(
        "https://json-schema.org/draft/2020-12/schema",
        5,
        true,
        false ; "draft2020-12 invalid"
    )]
    fn test_exclusive_minimum_detection(
        schema_uri: &str,
        exclusive_minimum: impl Into<serde_json::Value>,
        minimum: impl Into<serde_json::Value>,
        expected: bool,
    ) {
        let schema = json!({
            "$schema": schema_uri,
            "minimum": minimum.into(),
            "exclusiveMinimum": exclusive_minimum.into()
        });

        let is_valid_result = crate::meta::is_valid(&schema);
        assert_eq!(is_valid_result, expected);

        let validate_result = crate::meta::validate(&schema);
        assert_eq!(validate_result.is_ok(), expected);
    }

    // A build that does not validate formats checks none in the schema either: a pattern nothing
    // applies is not read, and one the build applies still fails it.
    #[test_case(Draft::Draft4, &json!({"definitions": {"x": {"pattern": "["}}}), true ; "draft 4 unapplied")]
    #[test_case(Draft::Draft6, &json!({"definitions": {"x": {"pattern": "["}}}), true ; "draft 6 unapplied")]
    #[test_case(Draft::Draft7, &json!({"definitions": {"x": {"pattern": "["}}}), true ; "draft 7 unapplied")]
    #[test_case(Draft::Draft7, &json!({"patternProperties": {"[": {}}, "definitions": {}}), false ; "draft 7 applied")]
    #[test_case(Draft::Draft7, &json!({"pattern": "["}), false ; "draft 7 applied pattern")]
    fn meta_schema_formats_follow_the_build(draft: Draft, schema: &Value, builds: bool) {
        let without_formats = crate::options()
            .with_draft(draft)
            .should_validate_formats(false)
            .build(schema);
        assert_eq!(without_formats.is_ok(), builds, "{without_formats:?}");
        let error = crate::options()
            .with_draft(draft)
            .build(schema)
            .expect_err("Draft 4 to 7 assert formats by default");
        assert_eq!(error.to_string(), "\"[\" is not a \"regex\"");
    }

    // The same holds for a resource of an earlier draft inside a later one
    #[test]
    fn meta_schema_formats_follow_the_build_in_nested_dialects() {
        let schema = json!({
            "$defs": {
                "draft7": {
                    "$schema": DRAFT7,
                    "$id": "https://example.com/draft7",
                    "definitions": {"x": {"pattern": "["}}
                }
            }
        });
        crate::options()
            .should_validate_formats(false)
            .build(&schema)
            .expect("Should build without formats");
        let error = crate::options()
            .build(&schema)
            .expect_err("Draft 7 asserts formats by default");
        assert_eq!(error.to_string(), "\"[\" is not a \"regex\"");
    }

    // A map built without formats has no entry for a schema with a pattern that does not build
    #[test]
    fn meta_schema_formats_follow_the_build_in_maps() {
        let schema = json!({"definitions": {"x": {"pattern": "["}}});
        let map = crate::options()
            .with_draft(Draft::Draft7)
            .should_validate_formats(false)
            .build_map(&schema)
            .expect("Should build without formats");
        assert!(map.get("#").is_some());
        assert!(map.get("#/definitions/x").is_none());
        let error = crate::options()
            .with_draft(Draft::Draft7)
            .build_map(&schema)
            .expect_err("Draft 7 asserts formats by default");
        assert_eq!(error.to_string(), "\"[\" is not a \"regex\"");
    }

    #[test]
    fn test_invalid_schema_uri() {
        let schema = json!({
            "$schema": "invalid-uri",
            "type": "string"
        });

        let result = crate::options().without_schema_validation().build(&schema);

        assert!(result.is_err());
        let error = result.unwrap_err();
        assert!(error.to_string().contains("Unknown meta-schema"));
        assert!(error.to_string().contains("invalid-uri"));
    }

    #[test]
    fn test_invalid_schema_keyword() {
        let schema = json!({
            // Note `htt`, not `http`
            "$schema": "htt://json-schema.org/draft-07/schema",
            "type": "string"
        });

        // Without registering the meta-schema, this should fail
        let result = crate::options().without_schema_validation().build(&schema);

        assert!(result.is_err());
        let error = result.unwrap_err();
        assert!(error.to_string().contains("Unknown meta-schema"));
        assert!(error
            .to_string()
            .contains("htt://json-schema.org/draft-07/schema"));
    }

    #[test_case("http://json-schema.org/draft-04/schema#", &json!([]), Some("[] has less than 1 item") ; "draft4 empty")]
    #[test_case("http://json-schema.org/draft-04/schema#", &json!([0, 0.0]), Some("[0,0.0] has non-unique elements") ; "draft4 equal members")]
    #[test_case("http://json-schema.org/draft-06/schema#", &json!([]), None ; "draft6 empty")]
    #[test_case("http://json-schema.org/draft-06/schema#", &json!([0, 0.0]), None ; "draft6 equal members")]
    #[test_case("http://json-schema.org/draft-07/schema#", &json!([]), None ; "draft7 empty")]
    #[test_case("http://json-schema.org/draft-07/schema#", &json!([0, 0.0]), None ; "draft7 equal members")]
    fn enum_members_in_meta_schemas(schema_uri: &str, members: &Value, expected: Option<&str>) {
        // Draft 4 requires a non-empty `enum` with unique members; Draft 6 and 7 only recommend it.
        let schema = json!({"$schema": schema_uri, "enum": members});
        assert_eq!(crate::meta::is_valid(&schema), expected.is_none());
        assert_eq!(
            crate::validator_for(&schema)
                .err()
                .map(|error| error.to_string()),
            expected.map(str::to_owned)
        );
    }

    #[test]
    fn incomplete_escape_in_pattern() {
        // An incomplete `\u` escape in `pattern` fails to build.
        let schema = json!({"pattern": "\\u"});
        assert!(crate::validator_for(&schema).is_err());
    }

    #[test]
    fn validation_error_propagation() {
        fn foo() -> Result<(), Box<dyn std::error::Error>> {
            let schema = json!({});
            let validator = validator_for(&schema)?;
            let _ = validator.is_valid(&json!({}));
            Ok(())
        }
        let _ = foo();
    }

    #[test]
    fn test_meta_validation_with_unknown_schema() {
        let schema = json!({
            "$schema": "json-schema:///custom",
            "type": "string"
        });

        // Meta-validation errors when the meta-schema cannot be retrieved
        assert!(crate::meta::validate(&schema).is_err());

        // Building a validator also fails without registration
        let result = crate::validator_for(&schema);
        assert!(result.is_err());
    }

    #[test]
    #[cfg(all(not(target_arch = "wasm32"), feature = "resolve-file"))]
    fn test_meta_validation_respects_metaschema_draft() {
        use std::io::Write;

        let mut temp_file = tempfile::NamedTempFile::new().expect("Failed to create temp file");
        let meta_schema_draft7 = json!({
            "$id": "http://example.com/meta/draft7",
            "$schema": "http://json-schema.org/draft-07/schema",
            "type": ["object", "boolean"],
            "properties": {
                "$schema": { "type": "string" },
                "type": {},
                "properties": { "type": "object" }
            },
            "additionalProperties": false
        });
        write!(temp_file, "{meta_schema_draft7}").expect("Failed to write to temp file");

        let uri = crate::retriever::path_to_uri(temp_file.path());

        let schema_using_draft7_meta = json!({
            "$schema": uri,
            "type": "object",
            "properties": {
                "name": { "type": "string" }
            },
            "unevaluatedProperties": false
        });

        let schema_valid_for_draft7_meta = json!({
            "$schema": uri,
            "type": "object",
            "properties": {
                "name": { "type": "string" }
            }
        });

        assert!(crate::meta::is_valid(&meta_schema_draft7));
        assert!(!crate::meta::is_valid(&schema_using_draft7_meta));
        assert!(crate::meta::is_valid(&schema_valid_for_draft7_meta));
    }

    #[test]
    #[cfg(all(not(target_arch = "wasm32"), feature = "resolve-file"))]
    fn test_meta_schema_chain_resolution() {
        use std::io::Write;

        // Create intermediate meta-schema pointing to Draft 2020-12
        let mut intermediate_file =
            tempfile::NamedTempFile::new().expect("Failed to create temp file");
        let intermediate_meta = json!({
            "$id": "http://example.com/meta/intermediate",
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "type": "object"
        });
        write!(intermediate_file, "{intermediate_meta}").expect("Failed to write to temp file");
        let intermediate_uri = crate::retriever::path_to_uri(intermediate_file.path());

        // Create custom meta-schema with unknown draft that points to intermediate
        // This triggers the chain resolution code path in resolve_meta_schema_chain
        let mut custom_file = tempfile::NamedTempFile::new().expect("Failed to create temp file");
        let custom_meta = json!({
            "$id": "http://example.com/meta/custom",
            "$schema": intermediate_uri,
            "type": "object"
        });
        write!(custom_file, "{custom_meta}").expect("Failed to write to temp file");
        let custom_uri = crate::retriever::path_to_uri(custom_file.path());

        let schema = json!({
            "$schema": custom_uri,
            "type": "string"
        });

        // Should successfully resolve through the chain and detect Draft 2020-12
        assert!(crate::meta::is_valid(&schema));
    }

    #[test]
    #[cfg(all(not(target_arch = "wasm32"), feature = "resolve-file"))]
    fn test_circular_meta_schema_reference() {
        use std::io::Write;

        // Create meta-schema A pointing to meta-schema B
        let mut meta_a_file = tempfile::NamedTempFile::new().expect("Failed to create temp file");
        let meta_a_uri = crate::retriever::path_to_uri(meta_a_file.path());

        // Create meta-schema B pointing back to meta-schema A
        let mut meta_b_file = tempfile::NamedTempFile::new().expect("Failed to create temp file");
        let meta_b_uri = crate::retriever::path_to_uri(meta_b_file.path());

        let meta_a = json!({
            "$id": "http://example.com/meta/a",
            "$schema": &meta_b_uri,
            "type": "object"
        });
        write!(meta_a_file, "{meta_a}").expect("Failed to write to temp file");

        let meta_b = json!({
            "$id": "http://example.com/meta/b",
            "$schema": &meta_a_uri,
            "type": "object"
        });
        write!(meta_b_file, "{meta_b}").expect("Failed to write to temp file");

        let schema = json!({
            "$schema": meta_a_uri.clone(),
            "type": "string"
        });

        // Should return a circular meta-schema error
        let result = crate::meta::options().validate(&schema);
        assert!(result.is_err());
        assert!(result
            .unwrap_err()
            .to_string()
            .contains("Circular meta-schema reference"));
    }

    #[test]
    fn simple_schema_with_unknown_draft() {
        let meta_schema = json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "$id": "http://custom.example.com/schema",
            "$vocabulary": {
                "https://json-schema.org/draft/2020-12/vocab/core": true,
                "https://json-schema.org/draft/2020-12/vocab/applicator": true,
                "https://json-schema.org/draft/2020-12/vocab/validation": true,
            }
        });

        let schema = json!({
            "$schema": "http://custom.example.com/schema",
            "type": "object",
            "properties": {
                "name": { "type": "string" }
            }
        });

        let registry = Registry::new()
            .add("http://custom.example.com/schema", meta_schema)
            .expect("Should accept meta-schema")
            .prepare()
            .expect("Should create registry");
        let validator = crate::options()
            .without_schema_validation()
            .with_registry(&registry)
            .build(&schema)
            .expect("Should build validator");

        assert!(validator.is_valid(&json!({"name": "test"})));
        assert!(!validator.is_valid(&json!({"name": 123})));
        assert!(!validator.is_valid(&json!("not an object")));
    }

    #[test]
    fn anchor_of_replaced_registry_resource_does_not_resolve() {
        let registry = Registry::new()
            .add(
                "https://example.com/schema.json",
                json!({"$defs": {"name": {"$anchor": "name", "type": "string"}}}),
            )
            .expect("Should accept schema")
            .prepare()
            .expect("Should create registry");
        let error = crate::options()
            .with_registry(&registry)
            .with_base_uri("https://example.com/schema.json")
            .build(&json!({"$ref": "#name"}))
            .expect_err("No such anchor");
        assert_eq!(error.to_string(), "Anchor 'name' does not exist");
    }

    #[test]
    fn custom_meta_schema_support() {
        // Define a custom meta-schema that extends Draft 2020-12
        let meta_schema = json!({
            "$id": "http://example.com/meta/schema",
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "title": "Core schema definition",
            "type": "object",
            "allOf": [
                {
                    "$ref": "#/$defs/editable"
                },
                {
                    "$ref": "#/$defs/core"
                }
            ],
            "properties": {
                "properties": {
                    "type": "object",
                    "patternProperties": {
                        ".*": {
                            "type": "object",
                            "properties": {
                                "type": {
                                    "type": "string",
                                    "enum": [
                                        "array",
                                        "boolean",
                                        "integer",
                                        "number",
                                        "object",
                                        "string",
                                        "null"
                                    ]
                                }
                            }
                        }
                    },
                    "propertyNames": {
                        "type": "string",
                        "pattern": "^[A-Za-z_][A-Za-z0-9_]*$"
                    }
                }
            },
            "unevaluatedProperties": false,
            "required": [
                "properties"
            ],
            "$defs": {
                "core": {
                    "type": "object",
                    "properties": {
                        "$id": {
                            "type": "string"
                        },
                        "$schema": {
                            "type": "string"
                        },
                        "type": {
                            "const": "object"
                        },
                        "title": {
                            "type": "string"
                        },
                        "description": {
                            "type": "string"
                        },
                        "additionalProperties": {
                            "type": "boolean",
                            "const": false
                        }
                    },
                    "required": [
                        "$id",
                        "$schema",
                        "type"
                    ]
                },
                "editable": {
                    "type": "object",
                    "properties": {
                        "creationDate": {
                            "type": "string",
                            "format": "date-time"
                        },
                        "updateDate": {
                            "type": "string",
                            "format": "date-time"
                        }
                    },
                    "required": [
                        "creationDate"
                    ]
                }
            }
        });

        // A schema that uses the custom meta-schema
        let element_schema = json!({
            "$schema": "http://example.com/meta/schema",
            "$id": "http://example.com/schemas/element",
            "title": "Element",
            "description": "An element",
            "creationDate": "2024-12-31T12:31:53+01:00",
            "properties": {
                "value": {
                    "type": "string"
                }
            },
            "type": "object"
        });

        let registry = Registry::new()
            .add("http://example.com/meta/schema", meta_schema)
            .expect("Should accept meta-schema")
            .prepare()
            .expect("Should create registry");
        let validator = crate::options()
            .without_schema_validation()
            .with_registry(&registry)
            .build(&element_schema)
            .expect("Should successfully build validator with custom meta-schema");

        let valid_instance = json!({
            "value": "test string"
        });
        assert!(validator.is_valid(&valid_instance));

        let invalid_instance = json!({
            "value": 123
        });
        assert!(!validator.is_valid(&invalid_instance));
    }

    #[test]
    fn custom_meta_schema_with_fragment_finds_vocabularies() {
        // Custom meta-schema URIs with trailing # should be found in registry
        let custom_meta = json!({
            "$id": "http://example.com/custom-with-unevaluated",
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "$vocabulary": {
                "https://json-schema.org/draft/2020-12/vocab/core": true,
                "https://json-schema.org/draft/2020-12/vocab/applicator": true,
                "https://json-schema.org/draft/2020-12/vocab/validation": true,
                "https://json-schema.org/draft/2020-12/vocab/unevaluated": true
            }
        });

        let registry = Registry::new()
            .add("http://example.com/custom-with-unevaluated", custom_meta)
            .expect("Should accept meta-schema")
            .prepare()
            .expect("Should create registry");

        let schema = json!({
            "$id": "http://example.com/subject",
            "$schema": "http://example.com/custom-with-unevaluated#",
            "type": "object",
            "properties": {
                "foo": { "type": "string" }
            },
            "unevaluatedProperties": false
        });

        let validator = crate::options()
            .without_schema_validation()
            .with_registry(&registry)
            .build(&schema)
            .expect("Should build validator");

        assert!(validator.is_valid(&json!({"foo": "bar"})));
        assert!(!validator.is_valid(&json!({"foo": "bar", "extra": "value"})));
    }

    fn dialect_registry(vocabularies: &Value) -> Registry<'static> {
        Registry::new()
            .add(
                "https://example.com/dialect",
                json!({
                    "$schema": "https://json-schema.org/draft/2020-12/schema",
                    "$id": "https://example.com/dialect",
                    "$vocabulary": vocabularies,
                }),
            )
            .expect("Should accept meta-schema")
            .prepare()
            .expect("Should create registry")
    }

    fn format_assertion_dialect(required: bool) -> Value {
        json!({
            "https://json-schema.org/draft/2020-12/vocab/core": true,
            "https://json-schema.org/draft/2020-12/vocab/validation": true,
            "https://json-schema.org/draft/2020-12/vocab/format-assertion": required,
        })
    }

    // The boolean only steers implementations that do not know the vocabulary.
    #[test_case(true)]
    #[test_case(false)]
    fn format_assertion_vocabulary_asserts_without_opt_in(required: bool) {
        let registry = dialect_registry(&format_assertion_dialect(required));
        let validator = crate::options()
            .with_registry(&registry)
            .build(&json!({
                "$schema": "https://example.com/dialect",
                "type": "string",
                "format": "date-time"
            }))
            .expect("Should build validator");

        assert!(validator.is_valid(&json!("2026-08-22T12:00:00Z")));
        assert!(!validator.is_valid(&json!("not-a-date")));
    }

    #[test_case(false)]
    #[test_case(true)]
    fn format_assertion_vocabulary_rejects_unknown_format(ignore_unknown_formats: bool) {
        let registry = dialect_registry(&format_assertion_dialect(true));
        let error = crate::options()
            .with_registry(&registry)
            .should_ignore_unknown_formats(ignore_unknown_formats)
            .build(&json!({
                "$schema": "https://example.com/dialect",
                "format": "totally-made-up"
            }))
            .expect_err("Should reject unknown format");

        assert_eq!(
            error.to_string(),
            "Unknown format: 'totally-made-up'. The meta-schema asserts formats, so unrecognized ones cannot be ignored. Register a check for it or disable format validation"
        );
    }

    #[test]
    fn format_assertion_vocabulary_honors_explicit_opt_out() {
        let registry = dialect_registry(&format_assertion_dialect(true));
        let validator = crate::options()
            .with_registry(&registry)
            .should_validate_formats(false)
            .build(&json!({
                "$schema": "https://example.com/dialect",
                "format": "date-time"
            }))
            .expect("Should build validator");

        assert!(validator.is_valid(&json!("not-a-date")));
    }

    #[test_case(true, false ; "required")]
    #[test_case(false, true ; "optional")]
    fn draft201909_format_vocabulary_asserts_when_required(required: bool, expected: bool) {
        let registry = Registry::new()
            .add(
                "https://example.com/dialect",
                json!({
                    "$schema": "https://json-schema.org/draft/2019-09/schema",
                    "$id": "https://example.com/dialect",
                    "$vocabulary": {
                        "https://json-schema.org/draft/2019-09/vocab/core": true,
                        "https://json-schema.org/draft/2019-09/vocab/validation": true,
                        "https://json-schema.org/draft/2019-09/vocab/format": required,
                    },
                }),
            )
            .expect("Should accept meta-schema")
            .prepare()
            .expect("Should create registry");
        let validator = crate::options()
            .with_registry(&registry)
            .build(&json!({
                "$schema": "https://example.com/dialect",
                "format": "ipv4"
            }))
            .expect("Should build validator");

        assert_eq!(validator.is_valid(&json!("not-an-ipv4")), expected);
    }

    #[test]
    fn dialect_without_id_declares_vocabularies() {
        let registry = Registry::new()
            .add(
                "https://example.com/dialect",
                json!({
                    "$schema": "https://json-schema.org/draft/2020-12/schema",
                    "$vocabulary": format_assertion_dialect(true),
                }),
            )
            .expect("Should accept meta-schema")
            .prepare()
            .expect("Should create registry");
        let validator = crate::options()
            .with_registry(&registry)
            .build(&json!({
                "$schema": "https://example.com/dialect",
                "format": "ipv4"
            }))
            .expect("Should build validator");

        assert!(!validator.is_valid(&json!("not-an-ipv4")));
    }

    #[test]
    fn openapi_document_root_declares_no_dialect() {
        let document = json!({
            "openapi": "3.1.0",
            "$schema": "https://example.com/dialect",
            "components": {"schemas": {"Name": {"type": "string"}}}
        });
        let dialects = dialect_registry(&json!({
            "https://json-schema.org/draft/2020-12/vocab/core": true,
            "https://json-schema.org/draft/2020-12/vocab/applicator": true,
        }));
        let registry = dialects
            .add(
                "https://example.com/openapi.json",
                OpenApi::document(&document),
            )
            .expect("Should accept document")
            .prepare()
            .expect("Should create registry");
        let validator = crate::options()
            .with_registry(&registry)
            .build(&json!({"$ref": "https://example.com/openapi.json#/components/schemas/Name"}))
            .expect("Should build validator");

        assert!(validator.is_valid(&json!("name")));
        assert!(!validator.is_valid(&json!(1)));
    }

    #[test]
    fn openapi_document_root_declares_no_recursive_anchor() {
        let document = json!({
            "openapi": "3.1.0",
            "$recursiveAnchor": true,
            "components": {"schemas": {
                "Node": {
                    "$schema": "https://json-schema.org/draft/2019-09/schema",
                    "$id": "https://example.com/node",
                    "$recursiveAnchor": true,
                    "type": "object",
                    "properties": {"child": {"$recursiveRef": "#"}}
                },
                "Tree": {"$ref": "https://example.com/node"}
            }}
        });
        let registry = Registry::new()
            .add(
                "https://example.com/openapi.json",
                OpenApi::document(&document),
            )
            .expect("Should accept document")
            .prepare()
            .expect("Should create registry");
        let validator = crate::options()
            .with_registry(&registry)
            .build(&json!({"$ref": "https://example.com/openapi.json#/components/schemas/Tree"}))
            .expect("Should build validator");

        assert!(validator.is_valid(&json!({"child": {}})));
        assert!(!validator.is_valid(&json!({"child": 1})));
    }

    const OPENAPI_URI: &str = "https://example.com/openapi.json";

    fn users_openapi_document() -> Value {
        json!({
            "openapi": "3.1.0",
            "info": {"title": "Users", "version": "1"},
            "paths": {"/users/{id}": {"get": {
                "parameters": [
                    {"name": "id", "in": "path", "required": true, "schema": {"type": "integer"}}
                ],
                "responses": {"200": {
                    "description": "A user",
                    "content": {"application/json": {"schema": {"$ref": "#/components/schemas/User"}}}
                }}
            }}},
            "components": {"schemas": {
                "User": {
                    "type": "object",
                    "required": ["name"],
                    "properties": {"name": {"type": "string"}}
                },
                "Tags": {"type": "array", "items": {"type": 1}}
            }}
        })
    }

    #[test_case("/paths/~1users~1{id}/get/responses/200/content/application~1json/schema", &json!({"name": "Alice"}), &json!({}) ; "response schema with a local reference")]
    #[test_case("/paths/~1users~1{id}/get/parameters/0/schema", &json!(1), &json!("1") ; "parameter schema")]
    #[test_case("/components/schemas/User/properties/name", &json!("Alice"), &json!(1) ; "subschema of a schema object")]
    fn build_at_openapi_schema_object(pointer: &str, valid: &Value, invalid: &Value) {
        let document = users_openapi_document();
        let registry = Registry::new()
            .add(OPENAPI_URI, OpenApi::document(&document))
            .expect("Should accept document")
            .prepare()
            .expect("Should create registry");
        let validator = crate::options()
            .with_registry(&registry)
            .build_at(OPENAPI_URI, pointer)
            .expect("Should build validator");

        assert!(validator.is_valid(valid));
        assert!(!validator.is_valid(invalid));
    }

    #[test_case("", &json!({"user": {"name": "Alice"}}), &json!({"user": {"name": 1}}) ; "whole resource")]
    #[test_case("/$defs/User", &json!({"name": "Alice"}), &json!({"name": 1}) ; "definition with a local reference")]
    fn build_at_schema_resource(pointer: &str, valid: &Value, invalid: &Value) {
        let registry = Registry::new()
            .add(
                "https://example.com/schema.json",
                json!({
                    "properties": {"user": {"$ref": "#/$defs/User"}},
                    "$defs": {
                        "Name": {"type": "string"},
                        "User": {"properties": {"name": {"$ref": "#/$defs/Name"}}}
                    }
                }),
            )
            .expect("Should accept schema")
            .prepare()
            .expect("Should create registry");
        let validator = crate::options()
            .with_registry(&registry)
            .build_at("https://example.com/schema.json", pointer)
            .expect("Should build validator");

        assert!(validator.is_valid(valid));
        assert!(!validator.is_valid(invalid));
    }

    // A schema reachable under its retrieval URI `/root.json` and its `$id` URI `/own/`, with a
    // nested resource of the same relative `$id` at `/own/own/`.
    fn registry_with_directory_ids(draft: &str) -> Registry<'static> {
        let id = if draft == DRAFT4 { "id" } else { "$id" };
        Registry::new()
            .extend([
                (
                    "https://example.com/root.json",
                    json!({
                        "$schema": draft,
                        id: "own/",
                        "allOf": [{"$ref": "item.json"}],
                        "definitions": {
                            "item": {"$ref": "item.json"},
                            "nested": {
                                id: "own/",
                                "allOf": [{"$ref": "item.json"}],
                                "definitions": {"item": {"$ref": "item.json"}}
                            }
                        }
                    }),
                ),
                (
                    "https://example.com/own/item.json",
                    json!({"type": "string"}),
                ),
                (
                    "https://example.com/own/own/item.json",
                    json!({"type": "integer"}),
                ),
            ])
            .expect("Should accept the resources")
            .prepare()
            .expect("Should create registry")
    }

    #[test_case(DRAFT4, "own/", "", &json!("a"), &json!(1); "draft 4 id uri")]
    #[test_case(DRAFT7, "own/", "", &json!("a"), &json!(1); "draft 7 id uri")]
    #[test_case(DRAFT201909, "own/", "", &json!("a"), &json!(1); "2019-09 id uri")]
    #[test_case(DRAFT202012, "own/", "", &json!("a"), &json!(1); "id uri")]
    #[test_case(DRAFT202012, "own/", "/definitions/item", &json!("a"), &json!(1); "subschema at id uri")]
    #[test_case(DRAFT202012, "own/", "/definitions/nested", &json!(1), &json!("a"); "nested resource at id uri")]
    #[test_case(DRAFT202012, "own/own/", "", &json!(1), &json!("a"); "nested id uri")]
    #[test_case(DRAFT202012, "own/own/", "/definitions/item", &json!(1), &json!("a"); "subschema at nested id uri")]
    #[test_case(DRAFT202012, "root.json", "", &json!("a"), &json!(1); "retrieval uri")]
    #[test_case(DRAFT202012, "root.json", "/definitions/item", &json!("a"), &json!(1); "subschema at retrieval uri")]
    #[test_case(DRAFT202012, "root.json", "/definitions/nested", &json!(1), &json!("a"); "nested resource at retrieval uri")]
    fn build_at_resource_with_relative_id(
        draft: &str,
        uri: &str,
        pointer: &str,
        valid: &Value,
        invalid: &Value,
    ) {
        let registry = registry_with_directory_ids(draft);
        let validator = crate::options()
            .with_registry(&registry)
            .with_base_uri("https://example.com/")
            .build_at(uri, pointer)
            .expect("Should build validator");

        assert!(validator.is_valid(valid));
        assert!(!validator.is_valid(invalid));
    }

    // `/own/` is where the resource was retrieved from, so its `$id` names `/own/own/`.
    #[test_case("https://example.com/own/"; "retrieval uri")]
    #[test_case("https://example.com/own/own/"; "id uri")]
    fn build_at_resource_retrieved_from_a_directory(uri: &str) {
        let registry = Registry::new()
            .extend([
                (
                    "https://example.com/own/",
                    json!({"$id": "own/", "$ref": "item.json"}),
                ),
                (
                    "https://example.com/own/item.json",
                    json!({"type": "string"}),
                ),
                (
                    "https://example.com/own/own/item.json",
                    json!({"type": "integer"}),
                ),
            ])
            .expect("Should accept the resources")
            .prepare()
            .expect("Should create registry");
        let validator = crate::options()
            .with_registry(&registry)
            .build_at(uri, "")
            .expect("Should build validator");

        assert!(validator.is_valid(&json!(1)));
        assert!(!validator.is_valid(&json!("a")));
    }

    #[test_case(DRAFT4, "json-schema:///meta.json", "title", "description"; "draft 4 retrieval uri")]
    #[test_case(DRAFT4, "json-schema:///own/", "title", "description"; "draft 4 id uri")]
    #[test_case(DRAFT7, "json-schema:///meta.json", "title", "description"; "draft 7 retrieval uri")]
    #[test_case(DRAFT7, "json-schema:///own/#", "title", "description"; "draft 7 id uri with an empty fragment")]
    #[test_case(DRAFT202012, "json-schema:///meta.json", "title", "description"; "2020-12 retrieval uri")]
    #[test_case(DRAFT202012, "json-schema:///own/", "title", "description"; "2020-12 id uri")]
    #[test_case(DRAFT202012, "json-schema:///own/own/", "description", "$comment"; "2020-12 nested id uri")]
    #[test_case(DRAFT202012, "json-schema:///directory/", "$comment", "title"; "2020-12 retrieval uri of a directory")]
    fn meta_schema_with_relative_id(draft: &str, uri: &str, required: &str, other: &str) {
        let id = if draft == DRAFT4 { "id" } else { "$id" };
        let registry = Registry::new()
            .extend([
                (
                    "json-schema:///meta.json",
                    json!({
                        "$schema": draft,
                        id: "own/",
                        "allOf": [{"$ref": "item.json"}],
                        "definitions": {"nested": {
                            "$schema": draft,
                            id: "own/",
                            "allOf": [{"$ref": "item.json"}]
                        }}
                    }),
                ),
                (
                    "json-schema:///directory/",
                    json!({"$schema": draft, id: "directory/", "allOf": [{"$ref": "item.json"}]}),
                ),
                (
                    "json-schema:///own/item.json",
                    json!({"required": ["title"]}),
                ),
                (
                    "json-schema:///own/own/item.json",
                    json!({"required": ["description"]}),
                ),
                (
                    "json-schema:///own/own/own/item.json",
                    json!({"required": ["$comment"]}),
                ),
                (
                    "json-schema:///directory/item.json",
                    json!({"required": ["title"]}),
                ),
                (
                    "json-schema:///directory/directory/item.json",
                    json!({"required": ["$comment"]}),
                ),
            ])
            .expect("Should accept the resources")
            .prepare()
            .expect("Should create registry");
        let options = || crate::meta::options().with_registry(&registry);
        let valid = json!({"$schema": uri, required: "text"});
        let invalid = json!({"$schema": uri, other: "text"});

        assert!(options().is_valid(&valid));
        assert!(options().validate(&valid).is_ok());
        assert!(!options().is_valid(&invalid));
        assert!(options().validate(&invalid).is_err());
    }

    #[test_case("https://example.com/first.json", "https://example.com/own/"; "first")]
    #[test_case("https://example.com/second.json", "https://example.com/own/"; "second")]
    #[test_case("https://example.com/first.json", "own/"; "first with a relative id")]
    #[test_case("https://example.com/second.json", "own/"; "second with a relative id")]
    fn build_at_resources_with_one_id(uri: &str, id: &str) {
        let resource = json!({"$id": id, "$ref": "item.json"});
        let registry = Registry::new()
            .extend([
                ("https://example.com/first.json", resource.clone()),
                ("https://example.com/second.json", resource),
                (
                    "https://example.com/own/item.json",
                    json!({"type": "string"}),
                ),
                ("https://example.com/item.json", json!({"type": "integer"})),
            ])
            .expect("Should accept the resources")
            .prepare()
            .expect("Should create registry");
        let validator = crate::options()
            .with_registry(&registry)
            .build_at(uri, "")
            .expect("Should build validator");

        assert!(validator.is_valid(&json!("a")));
        assert!(!validator.is_valid(&json!(1)));
    }

    #[test_case("json-schema:///first.json", "json-schema:///own/"; "first")]
    #[test_case("json-schema:///second.json", "json-schema:///own/"; "second")]
    #[test_case("json-schema:///first.json", "own/"; "first with a relative id")]
    #[test_case("json-schema:///second.json", "own/"; "second with a relative id")]
    fn meta_schemas_with_one_id(uri: &str, id: &str) {
        let meta_schema = json!({"$schema": DRAFT202012, "$id": id, "$ref": "item.json"});
        let registry = Registry::new()
            .extend([
                ("json-schema:///first.json", meta_schema.clone()),
                ("json-schema:///second.json", meta_schema),
                (
                    "json-schema:///own/item.json",
                    json!({"required": ["title"]}),
                ),
                (
                    "json-schema:///item.json",
                    json!({"required": ["description"]}),
                ),
            ])
            .expect("Should accept the resources")
            .prepare()
            .expect("Should create registry");
        let options = || crate::meta::options().with_registry(&registry);

        assert!(options().is_valid(&json!({"$schema": uri, "title": "text"})));
        assert!(!options().is_valid(&json!({"$schema": uri, "description": "text"})));
    }

    #[test_case("https://example.com/draft7#"; "with an empty fragment")]
    #[test_case("https://json-schema.org/draft/2020-12/meta/validation"; "part of a draft")]
    #[test_case("https://example.com/built-on-part"; "through a part of a draft")]
    fn meta_schema_check_requests_only_custom_meta_schemas(meta_schema: &str) {
        let schema = json!({"$schema": meta_schema, "minimum": 1});
        let validator = crate::options()
            .with_retriever(CustomMetaSchemaRetriever)
            .meta_validator_for(&schema)
            .expect("Should find the meta-schema");
        let registry = Registry::new()
            .retriever(CustomMetaSchemaRetriever)
            .add("https://example.com/schema", &schema)
            .expect("Should accept the schema")
            .prepare()
            .expect("Should create registry");

        assert!(validator.is_valid(&schema));
        assert!(crate::meta::is_valid_for_with_retriever::<SerdeJson>(
            &schema,
            CustomMetaSchemaRetriever
        )
        .expect("Should find the meta-schema"));
        assert!(crate::meta::options()
            .with_registry(&registry)
            .is_valid(&schema));
    }

    #[test]
    fn meta_schema_check_finds_a_part_of_a_draft_absent_from_the_registry() {
        let registry = Registry::new().prepare().expect("Should create registry");
        let options = crate::meta::options().with_registry(&registry);
        let schema = |minimum: Value| {
            json!({
                "$schema": "https://json-schema.org/draft/2020-12/meta/validation",
                "minimum": minimum
            })
        };

        assert!(options.validate(&schema(json!(1))).is_ok());
        assert!(options.validate(&schema(json!("1"))).is_err());
    }

    #[test_case(None, DRAFT202012, &json!({}); "directly")]
    #[test_case(None, DRAFT202012, &json!({"$schema": DRAFT7}); "inside a subschema of another draft")]
    #[test_case(None, "https://example.com/draft7", &json!({}); "under a custom meta-schema")]
    #[test_case(None, "https://example.com/draft7", &json!({"$id": "https://example.com/nested"}); "beside an identifier under a custom meta-schema")]
    #[test_case(Some(Draft::Draft7), DRAFT7, &json!({}); "with a chosen draft")]
    #[test_case(None, DRAFT202012, &json!({"items": {"$schema": "https://example.com/missing"}}); "beside a missing meta-schema")]
    #[test_case(None, DRAFT202012, &json!({"items": {"$schema": "https://example.com/built-on-missing"}}); "beside a meta-schema built on a missing one")]
    #[test_case(None, DRAFT202012, &json!({"items": {"$schema": "https://example.com/missing-reference"}}); "beside a meta-schema with a missing reference")]
    #[test_case(None, DRAFT202012, &json!({"items": {"$schema": "https://example.com/itself"}}); "beside a circular meta-schema")]
    #[test_case(None, DRAFT202012, &json!({"items": {"$schema": "not a uri"}}); "beside an invalid uri")]
    fn meta_schema_check_retrieves_the_custom_meta_schema_of_a_subschema(
        draft: Option<Draft>,
        root: &str,
        enclosing: &Value,
    ) {
        let mut options = crate::options().with_retriever(CustomMetaSchemaRetriever);
        if let Some(draft) = draft {
            options = options.with_draft(draft);
        }
        let schema = |subschema: Value| {
            let mut enclosing = enclosing.clone();
            enclosing["properties"] = json!({"a": subschema});
            json!({"$schema": root, "properties": {"nested": enclosing}})
        };
        let meta_schema = "https://example.com/draft4";
        let valid = schema(json!({"$schema": meta_schema, "minimum": 1, "exclusiveMinimum": true}));
        let invalid = schema(json!({"$schema": meta_schema, "exclusiveMinimum": 1}));

        let check = |schema: &Value, expected: Option<&str>| {
            let validator = options
                .meta_validator_for(schema)
                .expect("Should find the meta-schema");
            let first_error = crate::meta::validate_for_with_retriever::<SerdeJson>(
                schema,
                CustomMetaSchemaRetriever,
            )
            .err();
            let is_valid = crate::meta::is_valid_for_with_retriever::<SerdeJson>(
                schema,
                CustomMetaSchemaRetriever,
            );
            let message = |error: Option<ValidationError<'_>>| error.map(|error| error.to_string());

            assert_eq!(validator.is_valid(schema), expected.is_none());
            assert_eq!(validator.evaluate(schema).flag().valid, expected.is_none());
            assert_eq!(
                message(validator.validate(schema).err()).as_deref(),
                expected
            );
            assert_eq!(
                message(validator.iter_errors(schema).next()).as_deref(),
                expected
            );
            assert_eq!(message(first_error).as_deref(), expected);
            assert_eq!(
                is_valid.expect("Should find the meta-schema"),
                expected.is_none()
            );
        };
        check(&valid, None);
        check(&invalid, Some("1 is not of type \"boolean\""));
    }

    #[test_case(DRAFT202012, "https://example.com/embedded", &json!(1), true; "of a subschema")]
    #[test_case(DRAFT202012, "https://example.com/embedded", &json!("1"), false; "of an invalid subschema")]
    #[test_case(DRAFT202012, "https://example.com/embedded-extended", &json!(1), true; "of a subschema through another embedded meta-schema")]
    #[test_case("https://example.com/embedded", "https://example.com/embedded", &json!(1), true; "of the root")]
    #[test_case("https://example.com/embedded", "https://example.com/embedded", &json!("1"), false; "of an invalid root")]
    #[test_case("https://example.com/embedded-extended", "https://example.com/embedded", &json!(1), true; "of the root through another embedded meta-schema")]
    fn meta_schema_check_finds_an_embedded_meta_schema(
        root: &str,
        meta_schema: &str,
        minimum: &Value,
        expected: bool,
    ) {
        let schema = json!({
            "$schema": root,
            "definitions": {
                "meta": {
                    "id": "https://example.com/embedded",
                    "$id": "https://example.com/embedded",
                    "$schema": DRAFT4,
                    "allOf": [{"$ref": DRAFT4}]
                },
                "extended": {
                    "id": "https://example.com/embedded-extended",
                    "$id": "https://example.com/embedded-extended",
                    "$schema": "https://example.com/embedded",
                    "allOf": [{"$ref": "embedded"}]
                },
                // `exclusiveMinimum` is a boolean in Draft 4
                "a": {"$schema": meta_schema, "minimum": minimum, "exclusiveMinimum": true}
            }
        });
        let options = crate::options().with_retriever(CustomMetaSchemaRetriever);
        let empty = Registry::new().prepare().expect("Should create registry");

        assert_eq!(options.build(&schema).is_ok(), expected);
        assert_eq!(
            options
                .meta_validator_for(&schema)
                .expect("Should find the meta-schema")
                .is_valid(&schema),
            expected
        );
        assert_eq!(
            crate::meta::is_valid_for_with_retriever::<SerdeJson>(
                &schema,
                CustomMetaSchemaRetriever
            )
            .expect("Should find the meta-schema"),
            expected
        );
        assert_eq!(crate::meta::is_valid(&schema), expected);
        assert_eq!(
            crate::meta::is_valid_for::<SerdeJson>(&schema).expect("Should find the meta-schema"),
            expected
        );
        assert_eq!(
            crate::meta::options()
                .with_registry(&empty)
                .is_valid(&schema),
            expected
        );
    }

    #[test_case(DRAFT202012; "of a subschema")]
    #[test_case("https://example.com/schemas/meta"; "of the root")]
    fn meta_schema_check_resolves_an_embedded_identifier_against_the_base_uri(root: &str) {
        let schema = json!({
            "$schema": root,
            "definitions": {
                "meta": {"id": "meta", "$id": "meta", "$schema": DRAFT4, "$ref": DRAFT4},
                "a": {
                    "$schema": "https://example.com/schemas/meta",
                    "minimum": 1,
                    "exclusiveMinimum": true
                }
            }
        });
        let options = crate::options()
            .with_retriever(CustomMetaSchemaRetriever)
            .with_base_uri("https://example.com/schemas/root.json");

        assert!(options.build(&schema).is_ok());
        assert!(options
            .meta_validator_for(&schema)
            .expect("Should find the meta-schema")
            .is_valid(&schema));
    }

    #[test]
    fn meta_schema_check_reads_a_meta_schema_without_a_draft_by_that_of_the_root() {
        let schema = json!({
            "$schema": DRAFT4,
            "definitions": {"a": {
                "$schema": "https://example.com/tuple.json",
                "minimum": 1,
                "exclusiveMinimum": true
            }}
        });
        let options = crate::options().with_retriever(CustomMetaSchemaRetriever);

        assert!(options.build(&schema).is_ok());
        assert!(options
            .meta_validator_for(&schema)
            .expect("Should find the meta-schema")
            .is_valid(&schema));
    }

    #[test_case(DRAFT202012, "https://example.com/meta", &json!({}); "directly")]
    #[test_case(DRAFT202012, "https://example.com/extended", &json!({}); "through another meta-schema")]
    #[test_case(DRAFT202012, "https://example.com/meta", &json!({"$schema": DRAFT7}); "inside a subschema of another draft")]
    #[test_case("https://example.com/latest", "https://example.com/meta", &json!({}); "under a custom meta-schema")]
    fn meta_schema_check_of_a_subschema_with_a_custom_meta_schema(
        root: &str,
        meta_schema: &str,
        enclosing: &Value,
    ) {
        let registry = Registry::new()
            .extend([
                (
                    "https://example.com/meta",
                    json!({"$schema": DRAFT4, "id": "https://example.com/meta"}),
                ),
                (
                    "https://example.com/extended",
                    json!({"$schema": "https://example.com/meta"}),
                ),
                (
                    "https://example.com/latest",
                    json!({"$schema": DRAFT202012, "$ref": DRAFT202012}),
                ),
            ])
            .expect("Should accept the resources")
            .prepare()
            .expect("Should create registry");
        let options = crate::meta::options().with_registry(&registry);
        let schema = |minimum: Value| {
            let mut enclosing = enclosing.clone();
            enclosing["properties"] = json!({"a": minimum});
            json!({"$schema": root, "properties": {"nested": enclosing}})
        };
        let valid = schema(json!({"$schema": meta_schema, "minimum": 1, "exclusiveMinimum": true}));
        let invalid = schema(json!({"$schema": meta_schema, "exclusiveMinimum": 1}));

        assert!(options.is_valid(&valid));
        assert!(options.validate(&valid).is_ok());
        assert!(!options.is_valid(&invalid));
        let error = options.validate(&invalid).expect_err("Should be invalid");
        assert_eq!(
            error.instance_path().as_str(),
            "/properties/nested/properties/a/exclusiveMinimum"
        );
        let build = |schema| crate::options().with_registry(&registry).build(schema);
        assert!(build(&valid).is_ok());
        assert!(build(&invalid).is_err());
    }

    #[test_case(OPENAPI_URI, "/components/schemas/Missing", "Pointer '/components/schemas/Missing' does not exist" ; "missing pointer")]
    #[test_case(OPENAPI_URI, "#/components/schemas/User", "Pointer '#/components/schemas/User' does not exist" ; "pointer written as a fragment")]
    #[test_case(OPENAPI_URI, "/info", "Pointer '/info' is not in a Schema Object" ; "info object")]
    #[test_case(OPENAPI_URI, "/paths/~1users~1{id}/get/parameters/0", "Pointer '/paths/~1users~1{id}/get/parameters/0' is not in a Schema Object" ; "parameter object")]
    #[test_case(OPENAPI_URI, "", "Pointer '' is not in a Schema Object" ; "document root")]
    #[test_case(OPENAPI_URI, "/components/schemas/User/required", "[\"name\"] is not of types \"boolean\", \"object\"" ; "keyword value that is not a schema")]
    #[test_case(OPENAPI_URI, "/components/schemas/Tags", "1 is not valid under any of the schemas listed in the 'anyOf' keyword" ; "schema its meta-schema rejects")]
    #[test_case("https://example.com/unknown.json", "/components/schemas/User", "Resource 'https://example.com/unknown.json' is not present in a registry and retrieving it failed: No resource at https://example.com/unknown.json" ; "unknown uri")]
    fn build_at_error(uri: &str, pointer: &str, message: &str) {
        let document = users_openapi_document();
        let registry = Registry::new()
            .add(OPENAPI_URI, OpenApi::document(&document))
            .expect("Should accept document")
            .prepare()
            .expect("Should create registry");
        let error = crate::options()
            .with_registry(&registry)
            .with_retriever(ApiRetriever)
            .build_at(uri, pointer)
            .expect_err("Should not build validator");

        assert_eq!(error.to_string(), message);
    }

    struct ApiRetriever;

    impl Retrieve for ApiRetriever {
        fn retrieve(
            &self,
            uri: &Uri<String>,
        ) -> Result<Value, Box<dyn std::error::Error + Send + Sync>> {
            match uri.as_str() {
                "https://example.com/api.json" => Ok(json!({
                    "openapi": "3.1.0",
                    "info": {"title": "Users"},
                    "paths": {"/users/{id}": {"schema": {"$ref": "#/x-schemas/User"}}},
                    "x-schemas": {"User": {
                        "required": ["id"],
                        "properties": {
                            "id": {"$ref": "common.json#/$defs/Id"},
                            "name": {"$ref": "https://example.com/common.json#/$defs/Name"}
                        }
                    }}
                })),
                "https://example.com/common.json" => Ok(json!({
                    "$defs": {"Id": {"type": "integer"}, "Name": {"type": "string"}}
                })),
                "https://example.com/name.json" => Ok(json!({"type": "string"})),
                "https://example.com/draft4.json" => Ok(json!({
                    "x-schemas": {"Positive": {"minimum": 0, "exclusiveMinimum": true}}
                })),
                "https://example.com/mixed.json" => Ok(json!({
                    "$schema": DRAFT7,
                    "x-schemas": {"Positive": {
                        "$schema": DRAFT4, "minimum": 0, "exclusiveMinimum": true
                    }}
                })),
                _ => Err(format!("No resource at {uri}").into()),
            }
        }
    }

    #[test_case("https://example.com/api.json", "/x-schemas/User", &json!({"id": 1, "name": "Alice"}), &json!({"id": "1"}) ; "location no keyword leads to")]
    #[test_case("https://example.com/mixed.json", "/x-schemas/Positive", &json!(1), &json!(0) ; "schema in another draft at a location no keyword leads to")]
    #[test_case("https://example.com/api.json", "/x-schemas/User", &json!({"id": 1}), &json!({"id": 1, "name": 1}) ; "absolute reference to another resource")]
    #[test_case("https://example.com/api.json", "/paths/~1users~1{id}/schema", &json!({"id": 1}), &json!({}) ; "templated path with a local reference")]
    #[test_case("https://example.com/common.json", "/$defs/Id", &json!(1), &json!("1") ; "keyword location")]
    #[test_case("https://example.com/name.json", "", &json!("Alice"), &json!(1) ; "whole resource")]
    #[test_case(DRAFT202012, "", &json!({"minimum": 1}), &json!({"minimum": "1"}) ; "meta-schema of a draft")]
    #[test_case("https://json-schema.org/draft/2020-12/meta/validation", "", &json!({"minimum": 1}), &json!({"minimum": "1"}) ; "part of a draft")]
    fn build_at_retrieved_resource(uri: &str, pointer: &str, valid: &Value, invalid: &Value) {
        let validator = crate::options()
            .with_retriever(ApiRetriever)
            .build_at(uri, pointer)
            .expect("Should build validator");

        assert!(validator.is_valid(valid));
        assert!(!validator.is_valid(invalid));
    }

    // A retrieved Open API document reads as a schema, wherever the pointer leads
    #[test]
    fn build_at_retrieved_resource_outside_schemas() {
        let validator = crate::options()
            .with_retriever(ApiRetriever)
            .build_at("https://example.com/api.json", "/info")
            .expect("Should build validator");

        assert!(validator.is_valid(&json!(1)));
    }

    fn registry_of_items() -> Registry<'static> {
        Registry::new()
            .extend([
                ("json-schema:///item.json", json!({"type": "null"})),
                ("json-schema:///own/item.json", json!({"type": "string"})),
                (
                    "json-schema:///own/own/item.json",
                    json!({"type": "integer"}),
                ),
            ])
            .expect("Should accept the resources")
            .prepare()
            .expect("Should create registry")
    }

    // Without a base URI, the root `$id` is resolved against the default one.
    #[test_case(&json!({"$schema": DRAFT4, "id": "own/", "allOf": [{"$ref": "item.json"}]}), &json!("a"); "draft 4 directory")]
    #[test_case(&json!({"$schema": DRAFT4, "id": "own/root.json#", "allOf": [{"$ref": "item.json"}]}), &json!("a"); "draft 4 file with an empty fragment")]
    #[test_case(&json!({"$schema": DRAFT6, "$id": "own/", "allOf": [{"$ref": "item.json"}]}), &json!("a"); "draft 6 directory")]
    #[test_case(&json!({"$schema": DRAFT7, "$id": "own/root.json", "allOf": [{"$ref": "item.json"}]}), &json!("a"); "draft 7 file")]
    #[test_case(&json!({"$schema": DRAFT7, "$id": "#own", "allOf": [{"$ref": "item.json"}]}), &json!(null); "draft 7 fragment")]
    #[test_case(&json!({"$schema": DRAFT7, "$id": "own/", "$ref": "item.json"}), &json!(null); "draft 7 beside a reference")]
    #[test_case(&json!({"$schema": DRAFT201909, "$id": "own/", "$ref": "item.json"}), &json!("a"); "2019-09 beside a reference")]
    #[test_case(&json!({"$id": "own/", "$ref": "item.json"}), &json!("a"); "2020-12 directory")]
    #[test_case(&json!({"$id": "own/root.json", "$ref": "item.json"}), &json!("a"); "2020-12 file")]
    #[test_case(&json!({"$id": "root.json", "$ref": "item.json"}), &json!(null); "file at the default base")]
    #[test_case(&json!({"$id": "/own/", "$ref": "item.json"}), &json!("a"); "absolute path")]
    #[test_case(&json!({"$id": "own/", "allOf": [{"$id": "own/", "$ref": "item.json"}]}), &json!(1); "nested relative id")]
    #[test_case(
        &json!({"$id": "own/", "allOf": [{"$id": "nested/", "$ref": "#/$defs/a", "$defs": {"a": {"type": "string"}}}]}),
        &json!("a");
        "local reference in a nested resource"
    )]
    #[test_case(
        &json!({"$id": "own/", "$ref": "/own/nested/", "$defs": {"a": {"$id": "nested/", "type": "string"}}}),
        &json!("a");
        "reference to a nested resource"
    )]
    fn relative_root_id_without_base_uri(schema: &Value, accepted: &Value) {
        let registry = registry_of_items();
        let options = || crate::options().with_registry(&registry);
        let map = options().build_map(schema).expect("Should build the map");
        let bundled = options().bundle(schema).expect("Should bundle");
        let dereferenced = options().dereference(schema).expect("Should dereference");
        let canonical = crate::canonical::options()
            .with_registry(&registry)
            .canonicalize(schema)
            .expect("Should canonicalize")
            .to_json_schema();
        let instances = [json!(null), json!("a"), json!(1)];
        let read = |validator: &crate::Validator| {
            instances
                .iter()
                .filter(|instance| validator.is_valid(instance))
                .collect::<Vec<_>>()
        };
        let build = |schema| options().build(schema).expect("Should build validator");
        assert_eq!(read(&build(schema)), [accepted]);
        assert_eq!(read(map.get("#").expect("The root compiles")), [accepted]);
        assert_eq!(read(&build(&bundled)), [accepted]);
        assert_eq!(read(&build(&dereferenced)), [accepted]);
        assert_eq!(read(&build(&canonical)), [accepted]);
    }

    // The root wins over a registry resource at the URI its `$id` names.
    #[test_case(&json!({"$id": "own/", "$ref": "#/$defs/a", "$defs": {"a": {"type": "string"}}}); "pointer")]
    #[test_case(&json!({"$id": "own/", "$ref": "#a", "$defs": {"a": {"$anchor": "a", "type": "string"}}}); "anchor")]
    #[test_case(&json!({"$id": "own/", "$ref": "/own/#/$defs/a", "$defs": {"a": {"type": "string"}}}); "absolute path")]
    fn relative_root_id_over_a_registry_resource(schema: &Value) {
        let registry = Registry::new()
            .add(
                "json-schema:///own/",
                json!({"$defs": {"a": {"$anchor": "a", "type": "integer"}}}),
            )
            .expect("Should accept schema")
            .prepare()
            .expect("Should create registry");
        let validator = crate::options()
            .with_registry(&registry)
            .build(schema)
            .expect("Should build validator");

        assert!(validator.is_valid(&json!("a")));
        assert!(!validator.is_valid(&json!(1)));
    }

    struct ItemRetriever;

    impl Retrieve for ItemRetriever {
        fn retrieve(
            &self,
            uri: &Uri<String>,
        ) -> Result<Value, Box<dyn std::error::Error + Send + Sync>> {
            match uri.as_str() {
                "json-schema:///own/item.json" => Ok(json!({"type": "string"})),
                _ => Err(format!("No resource at {uri}").into()),
            }
        }
    }

    #[test]
    fn relative_root_id_retrieves_from_its_directory() {
        let schema = json!({"$id": "own/", "$ref": "item.json"});
        let validator = crate::options()
            .with_retriever(ItemRetriever)
            .build(&schema)
            .expect("Should build validator");
        let canonical = crate::canonical::options()
            .with_retriever(ItemRetriever)
            .canonicalize(&schema)
            .expect("Should canonicalize")
            .to_json_schema();
        let canonical = validator_for(&canonical).expect("Should build validator");

        for validator in [validator, canonical] {
            assert!(validator.is_valid(&json!("a")));
            assert!(!validator.is_valid(&json!(1)));
        }
    }

    #[test]
    fn build_at_retrieved_resource_with_base_uri() {
        let validator = crate::options()
            .with_retriever(ApiRetriever)
            .with_base_uri("https://example.com/")
            .build_at("api.json", "/x-schemas/User")
            .expect("Should build validator");

        assert!(validator.is_valid(&json!({"id": 1})));
        assert!(!validator.is_valid(&json!({"id": "1"})));
    }

    struct CustomMetaSchemaRetriever;

    impl Retrieve for CustomMetaSchemaRetriever {
        fn retrieve(
            &self,
            uri: &Uri<String>,
        ) -> Result<Value, Box<dyn std::error::Error + Send + Sync>> {
            match uri.as_str() {
                "https://example.com/draft7" => {
                    Ok(json!({"$schema": "http://json-schema.org/draft-07/schema#"}))
                }
                "https://example.com/draft4" => {
                    Ok(json!({"$schema": "http://json-schema.org/draft-04/schema#"}))
                }
                "https://example.com/draft6" => {
                    Ok(json!({"$schema": "http://json-schema.org/draft-06/schema#"}))
                }
                "https://example.com/draft2019-09" => {
                    Ok(json!({"$schema": "https://json-schema.org/draft/2019-09/schema"}))
                }
                "https://example.com/draft2020-12" => {
                    Ok(json!({"$schema": "https://json-schema.org/draft/2020-12/schema"}))
                }
                "https://example.com/built-on-draft7" => {
                    Ok(json!({"$schema": "https://example.com/draft7"}))
                }
                "https://example.com/built-on-missing" => {
                    Ok(json!({"$schema": "https://example.com/missing"}))
                }
                "https://example.com/missing-reference" => {
                    Ok(json!({"$schema": DRAFT7, "$ref": "https://example.com/missing"}))
                }
                "https://example.com/itself" => {
                    Ok(json!({"$schema": "https://example.com/itself"}))
                }
                "https://example.com/built-on-part" => {
                    Ok(json!({"$schema": "https://json-schema.org/draft/2020-12/meta/validation"}))
                }
                "https://example.com/no-validation" => Ok(json!({
                    "$schema": "https://json-schema.org/draft/2020-12/schema",
                    "$vocabulary": {
                        "https://json-schema.org/draft/2020-12/vocab/core": true,
                        "https://json-schema.org/draft/2020-12/vocab/applicator": true
                    }
                })),
                "https://example.com/tuple.json" => Ok(json!({"items": [{"type": "string"}]})),
                "https://example.com/beside-ref.json" => Ok(json!({
                    "$ref": "#/definitions/any",
                    "minimum": 5,
                    "definitions": {"any": {}}
                })),
                // `minimum` beside `$ref` does not count in Draft 7
                "https://example.com/number.json" => Ok(json!({
                    "$schema": "https://example.com/draft7",
                    "definitions": {"any": {}},
                    "$ref": "#/definitions/any",
                    "minimum": 5
                })),
                // `id` is the identifier in Draft 4
                "https://example.com/string.json" => Ok(json!({
                    "$schema": "https://example.com/draft4",
                    "id": "https://example.com/nested/",
                    "allOf": [{"$ref": "item.json"}]
                })),
                "https://example.com/nested/item.json" => Ok(json!({"type": "string"})),
                _ => Err(format!("No resource at {uri}").into()),
            }
        }
    }

    #[test_matrix(
        ["https://spec.openapis.org/oas/3.1/dialect/base", "https://spec.openapis.org/oas/3.2/dialect/2025-09-17"],
        [DRAFT202012, DRAFT7]
    )]
    fn openapi_dialect_reads_as_draft_2020_12_without_retrieval(dialect: &str, outer: &str) {
        let pair = json!({"$schema": dialect, "prefixItems": [{"type": "string"}], "items": false});
        let holder = json!({"$schema": outer, "allOf": [pair]});
        let referencing = json!({"$schema": outer, "$ref": "https://example.com/pair"});
        let registry = Registry::new()
            .add("https://example.com/pair", &pair)
            .expect("Should accept the schema")
            .prepare()
            .expect("Should create registry");
        let options = || crate::options().with_registry(&registry).offline();

        for schema in [&pair, &holder, &referencing] {
            assert!(crate::meta::is_valid(schema));
            let bundled = options().bundle(schema).expect("Should bundle");
            let dereferenced = options().dereference(schema).expect("Should dereference");
            for schema in [schema, &bundled, &dereferenced] {
                let validator = options().build(schema).expect("Should build validator");
                assert!(validator.is_valid(&json!(["a"])));
                assert!(!validator.is_valid(&json!([1])));
                assert!(!validator.is_valid(&json!(["a", "b"])));
            }
            let canonical = crate::canonical::options()
                .with_registry(&registry)
                .offline()
                .canonicalize(schema)
                .expect("Should canonicalize");
            let expected =
                crate::canonicalize(&json!({"prefixItems": [{"type": "string"}], "items": false}))
                    .expect("Should canonicalize");
            assert!(matches!(
                canonical.covers(&expected),
                Ok(crate::canonical::Containment::Yes)
            ));
            assert!(matches!(
                expected.covers(&canonical),
                Ok(crate::canonical::Containment::Yes)
            ));
        }
    }

    #[test_case("built-on-draft7", &json!({"$ref": "https://example.com/tuple.json", "minItems": 5}), &json!(["a"]), true; "draft 7 keyword beside ref")]
    #[test_case("draft4", &json!({"id": "https://example.com/nested/", "allOf": [{"$ref": "item.json"}]}), &json!(1), false; "draft 4 identifier")]
    #[test_case("no-validation", &json!({"allOf": [{"minimum": 5}]}), &json!(1), true; "vocabularies")]
    fn schema_object_reads_as_the_draft_of_its_custom_meta_schema(
        meta_schema: &str,
        schema: &Value,
        instance: &Value,
        expected: bool,
    ) {
        let uri = format!("https://example.com/{meta_schema}");
        let mut declaring = schema.clone();
        declaring["$schema"] = json!(uri);

        let is_valid = |document: Value| {
            let registry = Registry::new()
                .retriever(CustomMetaSchemaRetriever)
                .add(OPENAPI_URI, OpenApi::document(&document))
                .expect("Should accept the document")
                .prepare()
                .expect("Should create registry");
            let validator = crate::options()
                .with_registry(&registry)
                .build(&json!({"$ref": format!("{OPENAPI_URI}#/components/schemas/Item")}))
                .expect("Should build validator");
            validator.is_valid(instance)
        };

        let declared_by_schema =
            json!({"openapi": "3.1.0", "components": {"schemas": {"Item": declaring}}});
        let declared_by_document = json!({
            "openapi": "3.1.0",
            "jsonSchemaDialect": uri,
            "components": {"schemas": {"Item": schema}}
        });
        assert_eq!(is_valid(declared_by_schema), expected);
        assert_eq!(is_valid(declared_by_document), expected);
    }

    // The dialect builds on Draft 2020-12, so its meta-schema rejects what that draft's does.
    #[test]
    fn openapi_dialect_rejects_an_invalid_schema() {
        let schema =
            json!({"$schema": "https://spec.openapis.org/oas/3.1/dialect/base", "minLength": -1});
        assert!(!crate::meta::is_valid(&schema));
        let error = crate::options()
            .offline()
            .build(&schema)
            .expect_err("Should reject");
        assert_eq!(error.to_string(), "-1 is less than the minimum of 0");
    }

    #[test_case("https://example.com/number.json", &json!(1), true; "keyword beside ref in draft 7")]
    #[test_case("https://example.com/string.json", &json!("a"), true; "draft 4 identifier")]
    #[test_case("https://example.com/string.json", &json!(1), false; "draft 4 identifier rejects")]
    fn referenced_document_reads_as_the_draft_of_its_custom_meta_schema(
        uri: &str,
        instance: &Value,
        expected: bool,
    ) {
        let validator = crate::options()
            .with_retriever(CustomMetaSchemaRetriever)
            .build(&json!({"$ref": uri}))
            .expect("Should build validator");

        assert_eq!(validator.is_valid(instance), expected);
    }

    #[test_case("draft4", &json!({"minimum": 1, "exclusiveMinimum": true}), &json!(1), false; "draft 4 exclusive minimum")]
    #[test_case("draft4", &json!({"id": "https://example.com/nested/", "allOf": [{"$ref": "item.json"}]}), &json!(1), false; "draft 4 identifier")]
    #[test_case("draft4", &json!({"$id": "https://example.com/other/", "allOf": [{"$ref": "tuple.json"}]}), &json!([1]), false; "draft 4 identifier of a later draft")]
    #[test_case("draft6", &json!({"contains": {"type": "string"}}), &json!([1]), false; "draft 6 contains")]
    #[test_case("draft7", &json!({"$ref": "#/definitions/any", "minimum": 5, "definitions": {"any": {}}}), &json!(1), true; "draft 7 keyword beside ref")]
    #[test_case("draft7", &json!({"allOf": [{"$ref": "beside-ref.json"}]}), &json!(1), true; "draft 7 document without a meta-schema")]
    #[test_case("built-on-draft7", &json!({"items": [{"type": "string"}]}), &json!([1]), false; "draft 7 through another meta-schema")]
    #[test_case("draft2019-09", &json!({"items": [{"type": "string"}]}), &json!([1]), false; "draft 2019-09 items")]
    #[test_case("draft2020-12", &json!({"contains": {"type": "string"}, "minContains": 2}), &json!(["a", 1]), false; "draft 2020-12 contains")]
    #[test_case("nested/item.json", &json!({"contains": {"type": "string"}, "minContains": 2}), &json!(["a", 1]), false; "meta-schema without a meta-schema")]
    fn root_reads_as_the_draft_of_its_custom_meta_schema(
        meta_schema: &str,
        keywords: &Value,
        instance: &Value,
        expected: bool,
    ) {
        let uri = format!("https://example.com/{meta_schema}");
        let mut schema = keywords.clone();
        schema["$schema"] = json!(uri);
        let options = || {
            crate::options()
                .with_retriever(CustomMetaSchemaRetriever)
                .with_base_uri("https://example.com/")
        };
        let registry = Registry::new()
            .retriever(CustomMetaSchemaRetriever)
            .add(
                &uri,
                CustomMetaSchemaRetriever
                    .retrieve(&from_str(&uri).expect("Valid URI"))
                    .expect("Known"),
            )
            .expect("Should accept the meta-schema")
            .prepare()
            .expect("Should create registry");
        let unrelated = Registry::new().prepare().expect("Should create registry");
        let dereferenced = options().dereference(&schema).expect("Should dereference");
        let map = options()
            .build_map(&schema)
            .expect("Should build validators");

        for validator in [
            &options().build(&schema).expect("Should build validator"),
            &options()
                .with_registry(&registry)
                .build(&schema)
                .expect("Should build validator"),
            &options()
                .with_registry(&unrelated)
                .build(&schema)
                .expect("Should build validator"),
            &options()
                .build(&dereferenced)
                .expect("Should build validator"),
            &map["#"],
        ] {
            assert_eq!(validator.is_valid(instance), expected);
        }
    }

    // The meta-schema has no `$schema`, so only the registry tells its draft
    #[test_case("https://example.com/undeclared"; "directly")]
    #[test_case("https://example.com/extended"; "through another meta-schema")]
    fn root_reads_as_the_draft_a_registry_gives_its_meta_schema(meta_schema: &str) {
        let registry = Registry::new()
            .add(
                "https://example.com/undeclared",
                Draft::Draft7.create_resource(json!({})),
            )
            .expect("Should accept the meta-schema")
            .add(
                "https://example.com/extended",
                json!({"$schema": "https://example.com/undeclared"}),
            )
            .expect("Should accept the meta-schema")
            .prepare()
            .expect("Should create registry");
        let schema = json!({"$schema": meta_schema, "items": [{"type": "string"}]});
        let validator = crate::options()
            .with_registry(&registry)
            .build(&schema)
            .expect("Should build validator");

        assert_eq!(validator.draft(), Draft::Draft7);
        assert!(validator.is_valid(&json!(["a", 1])));
        assert!(!validator.is_valid(&json!([1])));
    }

    #[test_case("draft4", "id"; "draft 4")]
    #[test_case("draft4", "$id"; "draft 4 with the identifier of a later draft")]
    #[test_case("draft7", "$id"; "draft 7")]
    fn root_with_a_custom_meta_schema_has_a_fragment_identifier(
        meta_schema: &str,
        identifier: &str,
    ) {
        let schema = json!({
            "$schema": format!("https://example.com/{meta_schema}"),
            identifier: "#root",
            "type": "string"
        });
        let validator = crate::options()
            .with_retriever(CustomMetaSchemaRetriever)
            .build(&schema)
            .expect("Should build validator");

        assert!(validator.is_valid(&json!("a")));
        assert!(!validator.is_valid(&json!(1)));
    }

    #[test]
    fn bundle_embeds_into_the_definitions_of_the_draft_of_a_custom_meta_schema() {
        let schema = json!({
            "$schema": "https://example.com/draft7",
            "allOf": [{"$ref": "https://example.com/tuple.json"}]
        });
        let bundled = crate::options()
            .with_retriever(CustomMetaSchemaRetriever)
            .bundle(&schema)
            .expect("Should bundle");

        assert_eq!(
            bundled,
            json!({
                "$schema": "https://example.com/draft7",
                "allOf": [{"$ref": "https://example.com/tuple.json"}],
                "definitions": {
                    "https://example.com/draft7": {
                        "$schema": "http://json-schema.org/draft-07/schema#",
                        "$id": "https://example.com/draft7"
                    },
                    "https://example.com/tuple.json": {
                        "$schema": "http://json-schema.org/draft-07/schema#",
                        "$id": "https://example.com/tuple.json",
                        "items": [{"type": "string"}]
                    }
                }
            })
        );
    }

    #[test_case("http://json-schema.org/draft-04/schema#", "id", "definitions"; "draft 4")]
    #[test_case("http://json-schema.org/draft-07/schema#", "$id", "definitions"; "draft 7")]
    #[test_case("http://json-schema.org/draft-07/schema#", "$id", "$defs"; "draft 7 under defs")]
    #[test_case("https://json-schema.org/draft/2019-09/schema", "$id", "$defs"; "draft 2019-09")]
    fn root_defines_its_custom_meta_schema(draft: &str, identifier: &str, keyword: &str) {
        let uri = "https://example.com/own";
        let schema = json!({
            "$schema": uri,
            keyword: {"own": {"$schema": draft, identifier: uri}},
            "items": [{"type": "string"}]
        });
        let validator = crate::options()
            .offline()
            .build(&schema)
            .expect("Should build validator");

        assert!(validator.is_valid(&json!(["a", 1])));
        assert!(!validator.is_valid(&json!([1])));
    }

    #[test_case(DRAFT202012, "draft4", &json!({"minimum": 1, "exclusiveMinimum": true}), &json!(1), false; "draft 4 exclusive minimum")]
    #[test_case(DRAFT202012, "draft4", &json!({"id": "https://example.com/nested/", "allOf": [{"$ref": "item.json"}]}), &json!(1), false; "draft 4 identifier")]
    #[test_case(DRAFT202012, "draft4", &json!({"$id": "https://example.com/other/", "allOf": [{"$ref": "string.json"}]}), &json!(1), false; "draft 4 identifier of a later draft")]
    #[test_case(DRAFT202012, "draft6", &json!({"items": [{"type": "string"}], "additionalItems": false}), &json!(["a", 1]), false; "draft 6 additional items")]
    #[test_case(DRAFT202012, "draft7", &json!({"$ref": "#/$defs/any", "minimum": 5}), &json!(1), true; "draft 7 keyword beside ref")]
    #[test_case(DRAFT202012, "draft7", &json!({"$id": "https://example.com/embedded", "items": [{"type": "string"}]}), &json!([1]), false; "draft 7 embedded resource")]
    #[test_case(DRAFT202012, "draft7", &json!({"allOf": [{"items": [{"type": "string"}]}]}), &json!([1]), false; "draft 7 below the subschema")]
    #[test_case(DRAFT202012, "built-on-draft7", &json!({"items": [{"type": "string"}]}), &json!([1]), false; "draft 7 through another meta-schema")]
    #[test_case(DRAFT202012, "draft2019-09", &json!({"items": [{"type": "string"}]}), &json!([1]), false; "draft 2019-09 items")]
    #[test_case(DRAFT7, "draft2020-12", &json!({"contains": {"type": "string"}, "minContains": 2}), &json!(["a", 1]), false; "draft 2020-12 contains")]
    #[test_case(DRAFT202012, "nested/item.json", &json!({"contains": {"type": "string"}, "minContains": 2}), &json!(["a", 1]), false; "meta-schema without a meta-schema")]
    #[test_case("https://example.com/draft7", "draft4", &json!({"minimum": 1, "exclusiveMinimum": true}), &json!(1), false; "draft 4 below another custom meta-schema")]
    fn subschema_reads_as_the_draft_of_its_custom_meta_schema(
        draft: &str,
        meta_schema: &str,
        keywords: &Value,
        instance: &Value,
        expected: bool,
    ) {
        let uri = format!("https://example.com/{meta_schema}");
        let mut subschema = keywords.clone();
        subschema["$schema"] = json!(uri);
        let schema = json!({
            "$schema": draft,
            "$defs": {"any": {}},
            "definitions": {"any": {}},
            "properties": {"value": subschema},
            "additionalProperties": {"$ref": "#/properties/value"}
        });
        let options = || {
            crate::options()
                .with_retriever(CustomMetaSchemaRetriever)
                .with_base_uri("https://example.com/")
        };
        let registry = Registry::new()
            .retriever(CustomMetaSchemaRetriever)
            .add("https://example.com/schema", schema.clone())
            .expect("Should accept the schema")
            .prepare()
            .expect("Should create registry");
        let dereferenced = options().dereference(&schema).expect("Should dereference");
        let bundled = options().bundle(&schema).expect("Should bundle");
        let map = options()
            .build_map(&schema)
            .expect("Should build validators");

        assert_eq!(map["#/properties/value"].is_valid(instance), expected);
        assert_eq!(
            options()
                .with_registry(&registry)
                .build_at("https://example.com/schema", "/properties/value")
                .expect("Should build validator")
                .is_valid(instance),
            expected
        );
        for validator in [
            &options().build(&schema).expect("Should build validator"),
            &options()
                .with_registry(&registry)
                .build(&schema)
                .expect("Should build validator"),
            &options()
                .with_registry(&registry)
                .build(&json!({"$ref": "https://example.com/schema"}))
                .expect("Should build validator"),
            &options()
                .build(&dereferenced)
                .expect("Should build validator"),
            &options().build(&bundled).expect("Should build validator"),
            &map["#"],
        ] {
            assert_eq!(validator.is_valid(&json!({"value": instance})), expected);
            assert_eq!(validator.is_valid(&json!({"other": instance})), expected);
        }
    }

    // The meta-schemas of other drafts reject a boolean in `exclusiveMinimum`
    #[test_case(|subschema| json!({"items": {"$schema": DRAFT7, "items": subschema}}); "below a subschema in another draft")]
    #[test_case(|subschema| json!({"items": {"$schema": "https://example.com/draft7", "items": subschema}}); "below another custom meta-schema")]
    #[test_case(|subschema| json!({"items": {"items": subschema}}); "below the root")]
    fn schema_is_checked_in_the_draft_of_a_custom_meta_schema(place: fn(Value) -> Value) {
        let schema = place(json!({
            "$schema": "https://example.com/draft4",
            "minimum": 1,
            "exclusiveMinimum": true
        }));
        let validator = crate::options()
            .with_retriever(CustomMetaSchemaRetriever)
            .build(&schema)
            .expect("Should build validator");
        crate::canonical::options()
            .with_retriever(CustomMetaSchemaRetriever)
            .canonicalize(&schema)
            .expect("Should canonicalize");

        assert!(validator.is_valid(&json!([[2]])));
        assert!(!validator.is_valid(&json!([[1]])));
    }

    #[test]
    fn canonicalize_checks_a_subschema_in_the_draft_of_its_custom_meta_schema() {
        let error = crate::canonical::options()
            .with_retriever(CustomMetaSchemaRetriever)
            .canonicalize(&json!({
                "items": {
                    "$schema": "https://example.com/draft4",
                    "minimum": 1,
                    "exclusiveMinimum": 1
                }
            }))
            .expect_err("Should fail");

        assert_eq!(
            error.to_string(),
            "schema validation failed: 1 is not of type \"boolean\""
        );
    }

    #[test_case(&json!({"own": {"$schema": DRAFT4, "id": "https://example.com/own"}}); "draft 4")]
    #[test_case(&json!({"own": {"$schema": DRAFT7, "$id": "https://example.com/own"}}); "draft 7")]
    #[test_case(&json!({"own": {"$schema": DRAFT201909, "$id": "https://example.com/own"}}); "draft 2019-09")]
    #[test_case(&json!({"own": {"$schema": "https://example.com/base", "id": "https://example.com/own"}, "base": {"$schema": DRAFT4, "id": "https://example.com/base"}}); "draft 4 through another meta-schema")]
    fn document_defines_the_custom_meta_schema_of_a_subschema(definitions: &Value) {
        let schema = json!({
            "$defs": definitions,
            "properties": {
                "value": {"$schema": "https://example.com/own", "items": [{"type": "string"}]}
            }
        });
        let validator = crate::options()
            .offline()
            .build(&schema)
            .expect("Should build validator");

        assert!(validator.is_valid(&json!({"value": ["a", 1]})));
        assert!(!validator.is_valid(&json!({"value": [1]})));
    }

    #[test_case(|subschema| json!({"unevaluatedProperties": false, "allOf": [subschema]}); "in a branch")]
    #[test_case(|subschema| json!({"unevaluatedProperties": false, "$ref": "#/$defs/a", "$defs": {"a": subschema}}); "behind a reference")]
    #[test_case(|subschema| json!({"unevaluatedProperties": false, "$ref": "#/x/a", "x": {"a": subschema}}); "behind a reference under an unknown keyword")]
    #[test_case(|subschema| json!({"unevaluatedProperties": false, "if": subschema}); "in a condition")]
    fn unevaluated_properties_read_the_draft_of_a_custom_meta_schema(place: fn(Value) -> Value) {
        // `properties` beside `$ref` does not count in Draft 7
        let mut schema = place(json!({
            "$schema": "https://example.com/draft7",
            "$ref": "#/$defs/any",
            "properties": {"a": {}}
        }));
        schema["$defs"]["any"] = json!({});
        let validator = crate::options()
            .with_retriever(CustomMetaSchemaRetriever)
            .build(&schema)
            .expect("Should build validator");

        assert!(validator.is_valid(&json!({})));
        assert!(!validator.is_valid(&json!({"a": 1})));
    }

    #[test_case(|subschema| json!({"unevaluatedItems": false, "allOf": [subschema]}); "in a branch")]
    #[test_case(|subschema| json!({"unevaluatedItems": false, "$ref": "#/x/a", "x": {"a": subschema}}); "behind a reference under an unknown keyword")]
    #[test_case(|subschema| json!({"unevaluatedItems": false, "if": subschema}); "in a condition")]
    fn unevaluated_items_read_the_draft_of_a_custom_meta_schema(place: fn(Value) -> Value) {
        // Before Draft 2020-12, an array in `items` covers only the items it lists
        let validator = crate::options()
            .with_retriever(CustomMetaSchemaRetriever)
            .build(&place(json!({
                "$schema": "https://example.com/draft7",
                "items": [{"type": "string"}]
            })))
            .expect("Should build validator");

        assert!(validator.is_valid(&json!(["a"])));
        assert!(!validator.is_valid(&json!(["a", 1])));
    }

    // A retrieved resource without `$schema` reads as the draft the options name
    #[test]
    fn build_at_retrieved_resource_with_draft() {
        let validator = crate::options()
            .with_retriever(ApiRetriever)
            .with_draft(Draft::Draft4)
            .build_at("https://example.com/draft4.json", "/x-schemas/Positive")
            .expect("Should build validator");

        assert!(validator.is_valid(&json!(1)));
        assert!(!validator.is_valid(&json!(0)));
    }

    // A registry resource reaches the references under a location no keyword leads to
    #[test]
    fn build_at_registry_resource_with_external_reference() {
        let registry = Registry::new()
            .add(
                "https://example.com/doc.json",
                json!({"x-id": {"schema": {"$ref": "common.json#/$defs/Id"}}}),
            )
            .expect("Should accept schema")
            .prepare()
            .expect("Should create registry");
        let validator = crate::options()
            .with_registry(&registry)
            .with_retriever(ApiRetriever)
            .build_at("https://example.com/doc.json", "/x-id/schema")
            .expect("Should build validator");

        assert!(validator.is_valid(&json!(1)));
        assert!(!validator.is_valid(&json!("1")));
    }

    #[test]
    fn build_at_retrieved_resource_beside_registry() {
        let registry = Registry::new()
            .add("https://example.com/other.json", json!({"type": "string"}))
            .expect("Should accept schema")
            .prepare()
            .expect("Should create registry");
        let validator = crate::options()
            .with_registry(&registry)
            .with_retriever(ApiRetriever)
            .build_at("https://example.com/api.json", "/x-schemas/User")
            .expect("Should build validator");

        assert!(validator.is_valid(&json!({"id": 1})));
        assert!(!validator.is_valid(&json!({"id": "1"})));
    }

    #[test_case("https://example.com/missing.json", "/x-schemas/User", "Resource 'https://example.com/missing.json' is not present in a registry and retrieving it failed: No resource at https://example.com/missing.json" ; "resource the retriever does not have")]
    #[test_case("https://example.com/api.json", "/x-schemas/Missing", "Pointer '/x-schemas/Missing' does not exist" ; "missing pointer")]
    #[test_case("https://example.com/a b.json", "/x-schemas/User", "Invalid URI reference 'https://example.com/a b.json': unexpected character at index 21" ; "invalid uri")]
    #[test_case("https://example.com/api.json#/x-schemas/User", "", "URI 'https://example.com/api.json#/x-schemas/User' has a fragment. Pass the location within the resource as the JSON Pointer" ; "uri with a fragment")]
    fn build_at_retrieval_error(uri: &str, pointer: &str, message: &str) {
        let error = crate::options()
            .with_retriever(ApiRetriever)
            .build_at(uri, pointer)
            .expect_err("Should not build validator");

        assert_eq!(error.to_string(), message);
    }

    #[test]
    fn build_at_offline() {
        let error = crate::options()
            .offline()
            .build_at("https://example.com/api.json", "/x-schemas/User")
            .expect_err("Should not build validator");

        assert_eq!(
            error.to_string(),
            "Resource 'https://example.com/api.json' is not present in a registry and retrieving it failed: Retrieval is disabled, cannot fetch https://example.com/api.json"
        );
    }

    #[test]
    fn build_at_retrieved_resource_error_locations() {
        let validator = crate::options()
            .with_retriever(ApiRetriever)
            .build_at("https://example.com/api.json", "/x-schemas/User")
            .expect("Should build validator");
        let instance = json!({});
        let error = validator
            .validate(&instance)
            .expect_err("Should reject the instance");

        assert_eq!(
            (
                error.schema_path().as_str(),
                error.evaluation_path().as_str(),
                error.absolute_keyword_location().map(ToString::to_string),
            ),
            (
                "/x-schemas/User/required",
                "/required",
                Some("https://example.com/api.json#/x-schemas/User/required".to_string())
            )
        );
    }

    #[test]
    fn build_at_error_locations() {
        let document = users_openapi_document();
        let registry = Registry::new()
            .add(OPENAPI_URI, OpenApi::document(&document))
            .expect("Should accept document")
            .prepare()
            .expect("Should create registry");
        let validator = crate::options()
            .with_registry(&registry)
            .build_at(OPENAPI_URI, "/components/schemas/User")
            .expect("Should build validator");
        let instance = json!({});
        let error = validator
            .validate(&instance)
            .expect_err("Should reject the instance");

        assert_eq!(
            (
                error.schema_path().as_str(),
                error.evaluation_path().as_str(),
                error.absolute_keyword_location().map(ToString::to_string),
            ),
            (
                "/components/schemas/User/required",
                "/required",
                Some(
                    "https://example.com/openapi.json#/components/schemas/User/required"
                        .to_string()
                )
            )
        );
    }

    #[test]
    fn nested_dialect_declares_vocabularies() {
        let registry = dialect_registry(&format_assertion_dialect(true));
        let validator = crate::options()
            .with_draft(Draft::Draft4)
            .with_registry(&registry)
            .build(&json!({
                "properties": {
                    "address": {"$schema": "https://example.com/dialect", "format": "ipv4"}
                }
            }))
            .expect("Should build validator");

        assert!(!validator.is_valid(&json!({"address": "not-an-ipv4"})));
    }

    #[test_case("https://json-schema.org/draft/2020-12/meta/format-assertion", |schema| schema ; "2020-12 format-assertion")]
    #[test_case("https://json-schema.org/draft/2019-09/meta/format", |schema| schema ; "2019-09 format")]
    #[test_case("https://json-schema.org/draft/2020-12/meta/format-assertion", |schema| json!({"not": {"not": schema}}) ; "2020-12 format-assertion of a subschema")]
    #[test_case("https://json-schema.org/draft/2019-09/meta/format", |schema| json!({"not": {"not": schema}}) ; "2019-09 format of a subschema")]
    fn bundled_format_meta_schema_asserts(meta_schema: &str, place: fn(Value) -> Value) {
        let validator = crate::options()
            .build(&place(json!({
                "$schema": meta_schema,
                "format": "ipv4"
            })))
            .expect("Should build validator");

        assert!(validator.is_valid(&json!("127.0.0.1")));
        assert!(!validator.is_valid(&json!("not-an-ipv4")));
    }

    #[test]
    fn format_annotation_vocabulary_does_not_assert() {
        let registry = dialect_registry(&json!({
            "https://json-schema.org/draft/2020-12/vocab/core": true,
            "https://json-schema.org/draft/2020-12/vocab/format-annotation": true,
        }));
        let validator = crate::options()
            .with_registry(&registry)
            .build(&json!({
                "$schema": "https://example.com/dialect",
                "format": "date-time"
            }))
            .expect("Should build validator");

        assert!(validator.is_valid(&json!("not-a-date")));
    }

    const UNKNOWN_VOCABULARY_ERROR: &str = "Unknown vocabulary: 'https://example.com/vocab/made-up' is required by the meta-schema. Adjust configuration to declare support for it";

    #[test_case("https://example.com/vocab/made-up", true, false, Some(UNKNOWN_VOCABULARY_ERROR) ; "required undeclared")]
    #[test_case("https://example.com/vocab/made-up", false, false, None ; "optional undeclared")]
    #[test_case("https://example.com/vocab/made-up", true, true, None ; "required declared")]
    #[test_case("https://Example.COM/vocab/made-up", true, true, None ; "declared uppercase host")]
    #[test_case("https://example.com/vocab/./made-up", true, true, None ; "declared dot segment")]
    #[test_case("https://example.com/vocab/made%2Dup", true, true, None ; "declared percent-encoded unreserved")]
    fn unknown_vocabulary(uri: &str, required: bool, declared: bool, expected: Option<&str>) {
        let registry = dialect_registry(&json!({
            "https://json-schema.org/draft/2020-12/vocab/core": true,
            uri: required,
        }));
        let mut options = crate::options().with_registry(&registry);
        if declared {
            options = options.with_vocabulary(uri);
        }

        // `Clone` keeps the declarations.
        let error = options
            .clone()
            .build(&json!({"$schema": "https://example.com/dialect"}))
            .err()
            .map(|error| error.to_string());

        assert_eq!(error.as_deref(), expected);
    }

    // `$vocabulary` is a keyword since Draft 2019-09, so the meta-schema requires nothing
    #[test_case(DRAFT4, |schema| schema; "draft 4 root")]
    #[test_case(DRAFT6, |schema| json!({"items": schema}); "draft 6 subschema")]
    #[test_case(DRAFT7, |schema| json!({"$ref": "#/unknown", "unknown": schema}); "draft 7 behind a reference")]
    fn vocabularies_of_a_meta_schema_before_2019_09_are_ignored(
        draft: &str,
        place: fn(Value) -> Value,
    ) {
        let registry = Registry::new()
            .add(
                "https://example.com/dialect",
                json!({
                    "$schema": draft,
                    "$vocabulary": {
                        "https://example.com/vocab/made-up": true,
                        "https://json-schema.org/draft/2020-12/vocab/format-assertion": true
                    }
                }),
            )
            .expect("Should accept meta-schema")
            .prepare()
            .expect("Should create registry");

        // An unknown `format` is an error only when the vocabulary asserts formats
        crate::options()
            .with_registry(&registry)
            .build(&place(json!({
                "$schema": "https://example.com/dialect",
                "format": "made-up"
            })))
            .expect("Should build validator");
    }

    #[test_case("$ref", "https://example.com/inner" ; "ref to resource")]
    #[test_case("$ref", "https://example.com/inner#/$defs/leaf" ; "ref into resource")]
    #[test_case("$dynamicRef", "https://example.com/inner" ; "dynamic ref to resource")]
    fn required_unknown_vocabulary_is_rejected_behind_reference(keyword: &str, target: &str) {
        let registry = Registry::new()
            .add(
                "https://example.com/dialect",
                json!({
                    "$schema": "https://json-schema.org/draft/2020-12/schema",
                    "$id": "https://example.com/dialect",
                    "$vocabulary": {
                        "https://json-schema.org/draft/2020-12/vocab/core": true,
                        "https://example.com/vocab/made-up": true,
                    },
                }),
            )
            .expect("Should accept meta-schema")
            .add(
                "https://example.com/inner",
                json!({
                    "$schema": "https://example.com/dialect",
                    "$id": "https://example.com/inner",
                    "type": "string",
                    "$defs": {"leaf": {"type": "string"}},
                }),
            )
            .expect("Should accept inner schema")
            .prepare()
            .expect("Should create registry");
        let error = crate::options()
            .with_registry(&registry)
            .build(&json!({keyword: target}))
            .expect_err("Should reject required unknown vocabulary");

        assert_eq!(error.to_string(), UNKNOWN_VOCABULARY_ERROR);
    }

    #[test_case(|inner| json!({"properties": {"a": inner}}) ; "in properties")]
    #[test_case(|inner| json!({"anyOf": [{"type": "integer"}, inner]}) ; "in a branch of anyOf")]
    #[test_case(|inner| json!({"items": {"not": inner}}) ; "two levels deep")]
    #[test_case(|inner| json!({"unevaluatedProperties": inner}) ; "in unevaluatedProperties")]
    fn required_unknown_vocabulary_is_rejected_below_the_root(place: fn(Value) -> Value) {
        let registry = dialect_registry(&json!({
            "https://json-schema.org/draft/2020-12/vocab/core": true,
            "https://example.com/vocab/made-up": true,
        }));
        let schema = place(json!({
            "$id": "https://example.com/inner",
            "$schema": "https://example.com/dialect",
        }));
        let options = crate::options().with_registry(&registry);

        let error = options
            .build(&schema)
            .expect_err("Should reject required unknown vocabulary");
        assert_eq!(error.to_string(), UNKNOWN_VOCABULARY_ERROR);

        assert!(options
            .with_vocabulary("https://example.com/vocab/made-up")
            .build(&schema)
            .is_ok());
    }

    #[test]
    fn strict_meta_schema_catches_typos() {
        // A meta-schema with `unevaluatedProperties: false` rejects unknown keywords, top-level
        // and nested.

        let strict_meta = json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "$id": "https://json-schema.org/draft/2020-12/strict",
            "$dynamicAnchor": "meta",
            "$ref": "https://json-schema.org/draft/2020-12/schema",
            "unevaluatedProperties": false
        });

        let registry = Registry::new()
            .add("https://json-schema.org/draft/2020-12/strict", strict_meta)
            .expect("Should accept strict meta-schema")
            .prepare()
            .expect("Should create registry");

        // Valid schema - all keywords are recognized
        let valid_schema = json!({
            "$schema": "https://json-schema.org/draft/2020-12/strict",
            "type": "object",
            "properties": {
                "name": {"type": "string", "minLength": 1}
            }
        });

        assert!(crate::meta::options()
            .with_registry(&registry)
            .is_valid(&valid_schema));

        // Invalid schema - top-level typo "typ" instead of "type"
        let invalid_schema_top_level = json!({
            "$schema": "https://json-schema.org/draft/2020-12/strict",
            "typ": "string"  // Typo
        });

        assert!(!crate::meta::options()
            .with_registry(&registry)
            .is_valid(&invalid_schema_top_level));

        // Invalid schema - nested invalid keyword "minSize" (not a real JSON Schema keyword)
        let invalid_schema_nested = json!({
            "$schema": "https://json-schema.org/draft/2020-12/strict",
            "type": "object",
            "properties": {
                "name": {"type": "string", "minSize": 1}  // Invalid keyword in nested schema
            }
        });

        assert!(!crate::meta::options()
            .with_registry(&registry)
            .is_valid(&invalid_schema_nested));
    }

    #[test]
    fn custom_meta_schema_preserves_underlying_draft_behavior() {
        // A custom meta-schema written against Draft 7 keeps Draft 7 rules: `$ref` siblings are
        // ignored.

        let custom_meta_draft7 = json!({
            "$id": "http://example.com/meta/draft7-custom",
            "$schema": "http://json-schema.org/draft-07/schema#",
            "type": "object",
            "properties": {
                "customKeyword": {"type": "string"}
            }
        });

        let registry = Registry::new()
            .add("http://example.com/meta/draft7-custom", custom_meta_draft7)
            .expect("Should accept meta-schema")
            .prepare()
            .expect("Should create registry");

        let schema = json!({
            "$id": "http://example.com/subject",
            "$schema": "http://example.com/meta/draft7-custom",
            "$ref": "#/$defs/positiveNumber",
            "maximum": 5,
            "$defs": {
                "positiveNumber": {
                    "type": "number",
                    "minimum": 0
                }
            }
        });

        let validator = crate::options()
            .without_schema_validation()
            .with_registry(&registry)
            .build(&schema)
            .expect("Should build validator");

        // In Draft 7: siblings of $ref are ignored, so maximum: 5 has no effect
        // In Draft 2020-12: siblings are evaluated, so maximum: 5 would apply
        assert!(validator.is_valid(&json!(10)));
    }

    mod meta_options_tests {
        use super::*;
        use crate::Registry;
        use test_case::test_case;

        #[test]
        fn test_meta_options_with_registry_valid_schema() {
            let custom_meta = json!({
                "$schema": "https://json-schema.org/draft/2020-12/schema",
                "type": "object",
                "properties": {
                    "$schema": { "type": "string" },
                    "type": { "type": "string" },
                    "maxLength": { "type": "integer" }
                },
                "additionalProperties": false
            });

            let registry = Registry::new()
                .add("http://example.com/meta", custom_meta)
                .unwrap()
                .prepare()
                .unwrap();

            let schema = json!({
                "$schema": "http://example.com/meta",
                "type": "string",
                "maxLength": 10
            });

            assert!(crate::meta::options()
                .with_registry(&registry)
                .is_valid(&schema));

            assert!(crate::meta::options()
                .with_registry(&registry)
                .validate(&schema)
                .is_ok());
        }

        #[test]
        fn test_meta_options_with_registry_invalid_schema() {
            let custom_meta = json!({
                "$schema": "https://json-schema.org/draft/2020-12/schema",
                "type": "object",
                "properties": {
                    "type": { "type": "string" }
                },
                "additionalProperties": false
            });

            let registry = Registry::new()
                .add("http://example.com/meta", custom_meta)
                .unwrap()
                .prepare()
                .unwrap();

            // Schema has disallowed property
            let schema = json!({
                "$schema": "http://example.com/meta",
                "type": "string",
                "maxLength": 10  // Not allowed by custom meta-schema
            });

            assert!(!crate::meta::options()
                .with_registry(&registry)
                .is_valid(&schema));

            assert!(crate::meta::options()
                .with_registry(&registry)
                .validate(&schema)
                .is_err());
        }

        #[test]
        fn test_meta_options_with_registry_chain() {
            // Create a chain: custom-meta -> draft2020-12
            let custom_meta = json!({
                "$schema": "https://json-schema.org/draft/2020-12/schema",
                "type": "object"
            });

            let registry = Registry::new()
                .add("http://example.com/custom", custom_meta)
                .unwrap()
                .prepare()
                .unwrap();

            let schema = json!({
                "$schema": "http://example.com/custom",
                "type": "string"
            });

            assert!(crate::meta::options()
                .with_registry(&registry)
                .is_valid(&schema));
        }

        #[test]
        fn test_meta_options_with_registry_multi_level_chain() {
            // Create chain: schema -> meta-level-2 -> meta-level-1 -> draft2020-12
            let meta_level_1 = json!({
                "$id": "http://example.com/meta/level1",
                "$schema": "https://json-schema.org/draft/2020-12/schema",
                "type": "object",
                "properties": {
                    "customProp": { "type": "boolean" }
                }
            });

            let meta_level_2 = json!({
                "$id": "http://example.com/meta/level2",
                "$schema": "http://example.com/meta/level1",
                "type": "object",
                "customProp": true
            });

            let registry = Registry::new()
                .extend([
                    ("http://example.com/meta/level1", meta_level_1),
                    ("http://example.com/meta/level2", meta_level_2),
                ])
                .unwrap()
                .prepare()
                .unwrap();

            let schema = json!({
                "$schema": "http://example.com/meta/level2",
                "type": "string",
                "customProp": true
            });

            assert!(crate::meta::options()
                .with_registry(&registry)
                .is_valid(&schema));
        }

        #[test]
        fn test_meta_options_with_registry_multi_document_meta_schema() {
            let shared_constraints = json!({
                "$id": "http://example.com/meta/shared",
                "$schema": "https://json-schema.org/draft/2020-12/schema",
                "type": "object",
                "properties": {
                    "maxLength": { "type": "integer", "minimum": 0 }
                }
            });

            let root_meta = json!({
                "$id": "http://example.com/meta/root",
                "$schema": "https://json-schema.org/draft/2020-12/schema",
                "type": "object",
                "properties": {
                    "$schema": { "type": "string" },
                    "type": { "type": "string" }
                },
                "allOf": [
                    { "$ref": "http://example.com/meta/shared" }
                ]
            });

            let registry = Registry::new()
                .extend([
                    ("http://example.com/meta/root", root_meta),
                    ("http://example.com/meta/shared", shared_constraints),
                ])
                .unwrap()
                .prepare()
                .unwrap();

            let schema = json!({
                "$schema": "http://example.com/meta/root",
                "type": "string",
                "maxLength": 5
            });

            let result = crate::meta::options()
                .with_registry(&registry)
                .validate(&schema);

            assert!(
                result.is_ok(),
                "meta validation failed even though registry contains all meta-schemas: {}",
                result.unwrap_err()
            );

            assert!(crate::meta::options()
                .with_registry(&registry)
                .is_valid(&schema));
        }

        #[test]
        fn test_meta_options_without_registry_unknown_metaschema() {
            let schema = json!({
                "$schema": "http://0.0.0.0/nonexistent",
                "type": "string"
            });

            // Without registry, should fail to resolve
            let result = crate::meta::options().validate(&schema);
            assert!(result.is_err());
        }

        #[test]
        #[should_panic(expected = "Failed to resolve meta-schema")]
        fn test_meta_options_is_valid_panics_on_missing_metaschema() {
            let schema = json!({
                "$schema": "http://0.0.0.0/nonexistent",
                "type": "string"
            });

            // is_valid() should panic if meta-schema cannot be resolved
            let _ = crate::meta::options().is_valid(&schema);
        }

        #[test]
        fn test_meta_options_with_registry_missing_metaschema() {
            let custom_meta = json!({
                "$schema": "https://json-schema.org/draft/2020-12/schema",
                "type": "object"
            });

            let registry = Registry::new()
                .add("http://example.com/meta1", custom_meta)
                .unwrap()
                .prepare()
                .unwrap();

            // Schema references a different meta-schema not in registry
            let schema = json!({
                "$schema": "http://example.com/meta2",
                "type": "string"
            });

            let result = crate::meta::options()
                .with_registry(&registry)
                .validate(&schema);

            assert!(result.is_err());
        }

        #[test]
        fn test_meta_options_circular_reference_detection() {
            // Create a circular reference: meta1 -> meta2 -> meta1
            let meta1 = json!({
                "$id": "http://example.com/meta1",
                "$schema": "http://example.com/meta2",
                "type": "object"
            });

            let meta2 = json!({
                "$id": "http://example.com/meta2",
                "$schema": "http://example.com/meta1",
                "type": "object"
            });

            let registry = Registry::new()
                .extend([
                    ("http://example.com/meta1", meta1),
                    ("http://example.com/meta2", meta2),
                ])
                .unwrap()
                .prepare()
                .unwrap();

            let schema = json!({
                "$schema": "http://example.com/meta1",
                "type": "string"
            });

            let result = crate::meta::options()
                .with_registry(&registry)
                .validate(&schema);

            assert!(result.is_err());
            // Check it's specifically a circular error
            let err = result.unwrap_err();
            assert!(err.to_string().contains("Circular"));
        }

        #[test_case(&json!({"type": "object"}) => Err("Unknown meta-schema: 'http://example.com/meta'. Custom meta-schemas must be registered in the registry before use".to_string()); "no draft")]
        #[test_case(&json!({"$schema": "http://json-schema.org/draft-07/schema#"}) => Ok(()); "draft in its `$schema`")]
        fn test_meta_options_meta_schema_added_with_an_unknown_draft(
            meta_schema: &Value,
        ) -> Result<(), String> {
            let registry = Registry::new()
                .add(
                    "http://example.com/meta",
                    Draft::Unknown.create_resource_ref(meta_schema),
                )
                .expect("Should accept the meta-schema")
                .prepare()
                .expect("Should create registry");

            crate::meta::options()
                .with_registry(&registry)
                .validate(&json!({"$schema": "http://example.com/meta"}))
                .map_err(|error| error.to_string())
        }

        #[test]
        fn test_meta_options_standard_drafts_without_registry() {
            // Standard drafts should work without registry
            let schemas = vec![
                json!({ "$schema": "http://json-schema.org/draft-04/schema#", "type": "string" }),
                json!({ "$schema": "http://json-schema.org/draft-06/schema#", "type": "string" }),
                json!({ "$schema": "http://json-schema.org/draft-07/schema#", "type": "string" }),
                json!({ "$schema": "https://json-schema.org/draft/2019-09/schema", "type": "string" }),
                json!({ "$schema": "https://json-schema.org/draft/2020-12/schema", "type": "string" }),
            ];

            for schema in schemas {
                assert!(
                    crate::meta::options().is_valid(&schema),
                    "Failed for schema: {schema}"
                );
            }
        }

        #[test]
        fn test_meta_options_validate_returns_specific_errors() {
            let custom_meta = json!({
                "$schema": "https://json-schema.org/draft/2020-12/schema",
                "type": "object",
                "required": ["type"]
            });

            let registry = Registry::new()
                .add("http://example.com/meta", custom_meta)
                .unwrap()
                .prepare()
                .unwrap();

            // Schema missing required property
            let schema = json!({
                "$schema": "http://example.com/meta",
                "properties": {
                    "name": { "type": "string" }
                }
            });

            let result = crate::meta::options()
                .with_registry(&registry)
                .validate(&schema);

            assert!(result.is_err());
            let err = result.unwrap_err();
            assert!(err.to_string().contains("required") || err.to_string().contains("type"));
        }

        #[test]
        fn test_meta_options_builds_validator_with_resolved_draft() {
            let custom_meta = json!({
                "$id": "http://example.com/meta/draft7-based",
                "$schema": "http://json-schema.org/draft-07/schema#",
                "type": "object",
                "properties": {
                    "$schema": { "type": "string" },
                    "type": { "type": "string" },
                    "minLength": { "type": "integer" }
                },
                "additionalProperties": false
            });

            let registry = Registry::new()
                .add("http://example.com/meta/draft7-based", custom_meta)
                .unwrap()
                .prepare()
                .unwrap();

            let schema = json!({
                "$schema": "http://example.com/meta/draft7-based",
                "type": "string",
                "minLength": 5
            });

            let result = crate::meta::options()
                .with_registry(&registry)
                .validate(&schema);

            assert!(result.is_ok());
        }

        #[test]
        fn test_meta_options_validator_uses_correct_draft() {
            let custom_meta_draft6 = json!({
                "$id": "http://example.com/meta/draft6-based",
                "$schema": "http://json-schema.org/draft-06/schema#",
                "type": "object",
                "properties": {
                    "$schema": { "type": "string" },
                    "type": { "type": "string" },
                    "exclusiveMinimum": { "type": "number" }
                },
                "additionalProperties": false
            });

            let registry = Registry::new()
                .add("http://example.com/meta/draft6-based", custom_meta_draft6)
                .unwrap()
                .prepare()
                .unwrap();

            let schema_valid_for_draft6 = json!({
                "$schema": "http://example.com/meta/draft6-based",
                "type": "number",
                "exclusiveMinimum": 0
            });

            let result = crate::meta::options()
                .with_registry(&registry)
                .validate(&schema_valid_for_draft6);

            assert!(result.is_ok());
        }

        #[test]
        fn test_meta_options_without_schema_validation_in_built_validator() {
            let custom_meta = json!({
                "$id": "http://example.com/meta/custom",
                "$schema": "https://json-schema.org/draft/2020-12/schema",
                "type": "object",
                "properties": {
                    "$schema": { "type": "string" },
                    "type": { "type": "string" }
                },
                "additionalProperties": false
            });

            let registry = Registry::new()
                .add("http://example.com/meta/custom", custom_meta)
                .unwrap()
                .prepare()
                .unwrap();

            let schema = json!({
                "$schema": "http://example.com/meta/custom",
                "type": "string"
            });

            let result = crate::meta::options()
                .with_registry(&registry)
                .validate(&schema);

            assert!(result.is_ok());
        }

        #[test]
        fn test_meta_validation_uses_resolved_draft_from_chain() {
            // Chain: user-schema -> custom-meta -> Draft 4
            // Validator should use Draft 4 rules to validate the schema
            let custom_meta = json!({
                "$id": "http://example.com/meta/draft4-based",
                "$schema": "http://json-schema.org/draft-04/schema#",
                "type": "object",
                "properties": {
                    "$schema": { "type": "string" },
                    "type": { "type": "string" },
                    "enum": { "type": "array" },
                    "const": { "type": "string" }
                },
                "additionalProperties": false
            });

            let registry = Registry::new()
                .add("http://example.com/meta/draft4-based", custom_meta)
                .unwrap()
                .prepare()
                .unwrap();

            let schema = json!({
                "$schema": "http://example.com/meta/draft4-based",
                "type": "string",
                "const": "foo"
            });

            let result = crate::meta::options()
                .with_registry(&registry)
                .validate(&schema);

            assert!(result.is_ok());
        }

        #[test]
        fn test_meta_validation_multi_level_chain_uses_resolved_draft() {
            // Multi-level chain: user-schema -> meta-2 -> meta-1 -> Draft 4
            let meta_level_1 = json!({
                "$id": "http://example.com/meta/level1",
                "$schema": "http://json-schema.org/draft-04/schema#",
                "type": "object",
                "properties": {
                    "customKeyword": { "type": "boolean" }
                }
            });

            let meta_level_2 = json!({
                "$id": "http://example.com/meta/level2",
                "$schema": "http://example.com/meta/level1",
                "type": "object",
                "properties": {
                    "$schema": { "type": "string" },
                    "type": { "type": "string" },
                    "minimum": { "type": "number" },
                    "exclusiveMinimum": { "type": "boolean" }
                },
                "customKeyword": true,
                "additionalProperties": false
            });

            let registry = Registry::new()
                .extend([
                    ("http://example.com/meta/level1", meta_level_1),
                    ("http://example.com/meta/level2", meta_level_2),
                ])
                .unwrap()
                .prepare()
                .unwrap();

            let schema = json!({
                "$schema": "http://example.com/meta/level2",
                "type": "number",
                "minimum": 5,
                "exclusiveMinimum": true
            });

            let result = crate::meta::options()
                .with_registry(&registry)
                .validate(&schema);

            assert!(result.is_ok());
        }
    }

    #[test]
    fn test_meta_validator_for_valid_schema() {
        let schema = json!({
            "type": "string",
            "maxLength": 5
        });

        let validator = crate::meta::validator_for(&schema).expect("Valid meta-schema");
        assert!(validator.is_valid(&schema));
    }

    #[test]
    fn test_meta_validator_for_invalid_schema() {
        let schema = json!({
            "type": "invalid_type"
        });

        let validator = crate::meta::validator_for(&schema).expect("Valid meta-schema");
        assert!(!validator.is_valid(&schema));
    }

    #[test]
    fn test_meta_validator_for_evaluate_api() {
        let schema = json!({
            "type": "string",
            "maxLength": 5
        });

        let validator = crate::meta::validator_for(&schema).expect("Valid meta-schema");
        let evaluation = validator.evaluate(&schema);

        let flag = evaluation.flag();
        assert!(flag.valid);
    }

    #[test]
    fn test_meta_validator_for_evaluate_api_invalid() {
        let schema = json!({
            "type": "invalid_type",
            "minimum": "not a number"
        });

        let validator = crate::meta::validator_for(&schema).expect("Valid meta-schema");
        let evaluation = validator.evaluate(&schema);

        let flag = evaluation.flag();
        assert!(!flag.valid);
    }

    #[test]
    fn test_meta_validator_for_all_drafts() {
        let schemas = vec![
            json!({ "$schema": "http://json-schema.org/draft-04/schema#", "type": "string" }),
            json!({ "$schema": "http://json-schema.org/draft-06/schema#", "type": "string" }),
            json!({ "$schema": "http://json-schema.org/draft-07/schema#", "type": "string" }),
            json!({ "$schema": "https://json-schema.org/draft/2019-09/schema", "type": "string" }),
            json!({ "$schema": "https://json-schema.org/draft/2020-12/schema", "type": "string" }),
        ];

        for schema in schemas {
            let validator = crate::meta::validator_for(&schema).unwrap();
            assert!(validator.is_valid(&schema));
        }
    }

    #[test]
    fn test_meta_validator_for_iter_errors() {
        let schema = json!({
            "type": "invalid_type",
            "minimum": "not a number"
        });

        let validator = crate::meta::validator_for(&schema).expect("Valid meta-schema");
        let errors: Vec<_> = validator.iter_errors(&schema).collect();
        assert!(!errors.is_empty());
    }

    #[test]
    #[cfg(all(not(target_arch = "wasm32"), feature = "resolve-file"))]
    fn test_custom_meta_validator_iter_errors() {
        let file = tempfile::NamedTempFile::new().expect("Failed to create temp file");
        let meta_schema = json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "properties": {"title": {"maxLength": 3}},
            "required": ["description"]
        });
        std::fs::write(file.path(), meta_schema.to_string()).expect("Failed to write a file");
        let schema = json!({
            "$schema": crate::retriever::path_to_uri(file.path()),
            "title": "Person"
        });
        let validator = crate::meta::validator_for(&schema).expect("Valid meta-schema");
        let errors: Vec<_> = validator
            .iter_errors(&schema)
            .map(|error| {
                (
                    error.schema_path().to_string(),
                    error.instance_path().to_string(),
                )
            })
            .collect();
        assert_eq!(
            errors,
            vec![
                ("/required".to_owned(), String::new()),
                (
                    "/properties/title/maxLength".to_owned(),
                    "/title".to_owned()
                ),
            ]
        );
    }

    #[test_case(
        "http://json-schema.org/draft-04/schema#",
        "http://json-schema.org/draft-04/schema#/definitions/positiveInteger/minimum",
        "/definitions/positiveInteger/minimum";
        "draft 4"
    )]
    #[test_case(
        "http://json-schema.org/draft-06/schema#",
        "http://json-schema.org/draft-06/schema#/definitions/nonNegativeInteger/minimum",
        "/definitions/nonNegativeInteger/minimum";
        "draft 6"
    )]
    #[test_case(
        "http://json-schema.org/draft-07/schema#",
        "http://json-schema.org/draft-07/schema#/definitions/nonNegativeInteger/minimum",
        "/definitions/nonNegativeInteger/minimum";
        "draft 7"
    )]
    #[test_case(
        "https://json-schema.org/draft/2019-09/schema",
        "https://json-schema.org/draft/2019-09/meta/validation#/$defs/nonNegativeInteger/minimum",
        "/$defs/nonNegativeInteger/minimum";
        "draft 2019-09"
    )]
    #[test_case(
        "https://json-schema.org/draft/2020-12/schema",
        "https://json-schema.org/draft/2020-12/meta/validation#/$defs/nonNegativeInteger/minimum",
        "/$defs/nonNegativeInteger/minimum";
        "draft 2020-12"
    )]
    fn test_meta_validator_for_reports_negative_length(
        dialect: &str,
        schema_location: &str,
        schema_path: &str,
    ) {
        const NEGATIVE: &str = "-1 is less than the minimum of 0";
        let schema = json!({"$schema": dialect, "minLength": -1});
        let validator = crate::meta::validator_for(&schema).expect("Valid meta-schema");

        let evaluation = validator.evaluate(&schema);
        let evaluated: Vec<_> = evaluation
            .iter_errors()
            .map(|entry| {
                (
                    entry.instance_location.as_str().to_string(),
                    entry.schema_location.to_string(),
                    entry.error.to_string(),
                )
            })
            .collect();
        let errors: Vec<_> = validator
            .iter_errors(&schema)
            .map(|error| {
                (
                    error.to_string(),
                    error.instance_path().to_string(),
                    error.schema_path().to_string(),
                )
            })
            .collect();
        assert_eq!(
            (evaluation.flag().valid, evaluated, errors),
            (
                false,
                vec![(
                    "/minLength".to_string(),
                    schema_location.to_string(),
                    NEGATIVE.to_string()
                )],
                vec![(
                    NEGATIVE.to_string(),
                    "/minLength".to_string(),
                    schema_path.to_string()
                )]
            )
        );
    }
}

#[cfg(all(test, feature = "resolve-async", not(target_family = "wasm")))]
mod async_tests {
    use std::{collections::HashMap, sync::Arc};

    use serde_json::{json, Value};
    use test_case::test_case;

    use crate::{AsyncRetrieve, Draft, Registry, Retrieve, Uri};

    #[derive(Clone)]
    struct TestRetriever {
        schemas: HashMap<String, serde_json::Value>,
    }

    impl TestRetriever {
        fn new() -> Self {
            let mut schemas = HashMap::new();
            schemas.insert(
                "https://example.com/user.json".to_string(),
                json!({
                    "type": "object",
                    "properties": {
                        "name": {"type": "string"},
                        "age": {"type": "integer", "minimum": 0}
                    },
                    "required": ["name"]
                }),
            );
            Self { schemas }
        }
    }

    #[cfg_attr(target_family = "wasm", async_trait::async_trait(?Send))]
    #[cfg_attr(not(target_family = "wasm"), async_trait::async_trait)]
    impl AsyncRetrieve for TestRetriever {
        async fn retrieve(
            &self,
            uri: &Uri<String>,
        ) -> Result<serde_json::Value, Box<dyn std::error::Error + Send + Sync>> {
            self.schemas
                .get(uri.as_str())
                .cloned()
                .ok_or_else(|| "Schema not found".into())
        }
    }

    impl Retrieve for TestRetriever {
        fn retrieve(
            &self,
            uri: &Uri<String>,
        ) -> Result<Value, Box<dyn std::error::Error + Send + Sync>> {
            self.schemas
                .get(uri.as_str())
                .cloned()
                .ok_or_else(|| "Schema not found".into())
        }
    }

    #[tokio::test]
    async fn root_reads_as_the_draft_of_its_custom_meta_schema() {
        let uri = "https://example.com/draft7";
        let retriever = TestRetriever {
            schemas: HashMap::from([(
                uri.to_string(),
                json!({"$schema": "http://json-schema.org/draft-07/schema#"}),
            )]),
        };
        let schema = json!({"$schema": uri, "items": [{"type": "string"}]});
        let options = || crate::async_options().with_retriever(retriever.clone());
        let dereferenced = options()
            .dereference(&schema)
            .await
            .expect("Should dereference");
        let map = options()
            .build_map(&schema)
            .await
            .expect("Should build validators");

        for validator in [
            &options()
                .build(&schema)
                .await
                .expect("Should build validator"),
            &options()
                .build(&dereferenced)
                .await
                .expect("Should build validator"),
            &map["#"],
        ] {
            assert!(validator.is_valid(&json!(["a", 1])));
            assert!(!validator.is_valid(&json!([1])));
        }
    }

    #[tokio::test]
    async fn subschema_reads_as_the_draft_of_its_custom_meta_schema() {
        let uri = "https://example.com/draft7";
        let retriever = TestRetriever {
            schemas: HashMap::from([
                (
                    uri.to_string(),
                    json!({"$schema": "http://json-schema.org/draft-07/schema#"}),
                ),
                (
                    "https://example.com/item.json".to_string(),
                    json!({"type": "string"}),
                ),
            ]),
        };
        // In Draft 7 the `$id` beside `$ref` does not count, so `item.json` is next to the document
        let schema = json!({
            "$id": "https://example.com/schema",
            "properties": {
                "a": {
                    "$schema": uri,
                    "items": [{"$id": "https://example.com/other/", "$ref": "item.json"}]
                }
            }
        });
        let options = || crate::async_options().with_retriever(retriever.clone());
        let dereferenced = options()
            .dereference(&schema)
            .await
            .expect("Should dereference");
        let map = options()
            .build_map(&schema)
            .await
            .expect("Should build validators");

        for validator in [
            &options()
                .build(&schema)
                .await
                .expect("Should build validator"),
            &options()
                .build(&dereferenced)
                .await
                .expect("Should build validator"),
            &map["#"],
        ] {
            assert!(validator.is_valid(&json!({"a": ["a", 1]})));
            assert!(!validator.is_valid(&json!({"a": [1]})));
        }
    }

    #[tokio::test]
    async fn test_async_validator_for() {
        let schema = json!({
            "$ref": "https://example.com/user.json"
        });

        let validator = crate::async_options()
            .with_retriever(TestRetriever::new())
            .build(&schema)
            .await
            .unwrap();

        // Valid instance
        assert!(validator.is_valid(&json!({
            "name": "John Doe",
            "age": 30
        })));

        // Invalid instances
        assert!(!validator.is_valid(&json!({
            "age": -5
        })));
        assert!(!validator.is_valid(&json!({
            "name": 123,
            "age": 30
        })));
    }

    #[tokio::test]
    async fn test_async_options_with_draft() {
        let schema = json!({
            "$ref": "https://example.com/user.json"
        });

        let validator = crate::async_options()
            .with_draft(Draft::Draft202012)
            .with_retriever(TestRetriever::new())
            .build(&schema)
            .await
            .unwrap();

        assert!(validator.is_valid(&json!({
            "name": "John Doe",
            "age": 30
        })));
    }

    #[tokio::test]
    async fn test_async_retrieval_failure() {
        let schema = json!({
            "$ref": "https://example.com/nonexistent.json"
        });

        let result = crate::async_options()
            .with_retriever(TestRetriever::new())
            .build(&schema)
            .await;

        assert!(result.is_err());
        assert!(result.unwrap_err().to_string().contains("Schema not found"));
    }

    // A `$ref` into a resource the registry holds, to a location no keyword leads to, reaches
    // the references nested under its target
    #[tokio::test]
    async fn test_async_ref_into_registry_resource_outside_keywords() {
        let registry = Registry::new()
            .add(
                "https://example.com/doc.json",
                json!({"x-user": {"schema": {"$ref": "user.json"}}}),
            )
            .expect("Should accept the resource")
            .prepare()
            .expect("Should create registry");

        let validator = crate::async_options()
            .with_registry(&registry)
            .with_retriever(TestRetriever::new())
            .build(&json!({"$ref": "https://example.com/doc.json#/x-user/schema"}))
            .await
            .expect("Should build validator");

        assert!(validator.is_valid(&json!({"name": "John Doe"})));
        assert!(!validator.is_valid(&json!({"age": 30})));
    }

    #[test_case(json!({"$id": "urn:example:root", "$ref": "#/x-user/schema", "x-user": {"schema": {"$ref": "https://example.com/user.json"}}}); "absolute reference")]
    #[test_case(json!({"$schema": "http://json-schema.org/draft-04/schema#", "id": "urn:example:root", "allOf": [{"$ref": "#/x-user/schema"}], "x-user": {"schema": {"$ref": "https://example.com/user.json"}}}); "absolute reference in draft 4")]
    #[test_case(json!({"$id": "urn:example:root", "$ref": "#/x-user/schema", "x-user": {"schema": {"allOf": [{"$id": "https://example.com/nested.json", "$ref": "user.json"}]}}}); "relative reference under a nested id")]
    #[test_case(json!({"$id": "urn:example:root", "$ref": "#/x-user/schema", "x-user": {"schema": {"$ref": "https://example.com/user.json", "$defs": {"x": {"$ref": "user.json"}}}}}); "relative reference that validation does not follow")]
    #[test_case(json!({"$id": "urn:example:root", "$ref": "#/then", "then": {"$ref": "https://example.com/user.json", "$defs": {"x": {"$ref": "user.json"}}}}); "relative reference that validation does not follow in a branch without a condition")]
    #[tokio::test]
    async fn test_what_reference_targets_need_under_a_urn(schema: Value) {
        let blocking = crate::options()
            .with_retriever(TestRetriever::new())
            .build(&schema)
            .expect("Should build validator");
        let non_blocking = crate::async_options()
            .with_retriever(TestRetriever::new())
            .build(&schema)
            .await
            .expect("Should build validator");
        for validator in [blocking, non_blocking] {
            assert!(validator.is_valid(&json!({"name": "John Doe"})));
            assert!(!validator.is_valid(&json!({"age": 30})));
        }
    }

    #[test_case("x-user"; "unknown keyword")]
    #[test_case("$defs"; "definitions")]
    #[tokio::test]
    async fn test_followed_relative_reference_under_a_urn(keyword: &str) {
        let schema = json!({
            "$id": "urn:example:root",
            "$ref": format!("#/{keyword}/schema"),
            keyword: {"schema": {"$ref": "user.json"}}
        });
        let blocking = crate::options()
            .with_retriever(TestRetriever::new())
            .build(&schema)
            .expect_err("Should fail");
        let non_blocking = crate::async_options()
            .with_retriever(TestRetriever::new())
            .build(&schema)
            .await
            .expect_err("Should fail");
        for error in [blocking, non_blocking] {
            assert_eq!(
                error.to_string(),
                "Failed to resolve 'user.json' against 'urn:example:root': when base has a rootless path and no authority, reference should either have scheme, be empty or start with '#'"
            );
        }
    }

    // Whatever a target of a reference into a retrieved document identifies is found, whichever
    // reference retrieves the document
    #[test_case(&["#/x/a", "#/x/b"]; "two targets")]
    #[test_case(&["#/x/b", "#/x/a"]; "two targets reversed")]
    #[test_case(&["#/x/a", "#/x/b", "#a", "#b"]; "targets and anchors in them")]
    #[test_case(&["#b", "#a", "#/x/b", "#/x/a"]; "targets and anchors in them reversed")]
    #[test_case(&["", "#/x/a", "#/x/b"]; "whole document and targets")]
    #[test_case(&["#/x/a", "other.json"]; "targets in different documents")]
    #[test_case(&["other.json", "#/x/a"]; "targets in different documents reversed")]
    #[test_case(&["#/x/a", "indirect.json"]; "target two documents away")]
    #[test_case(&["other.json", "indirect.json"]; "one target in two documents")]
    #[test_case(&["#/x/c", "#/x/a", "ids.json"]; "ids of targets")]
    #[test_case(&["#/x/d", "#/x/d/allOf/0"]; "target in another target")]
    #[test_case(&["#/x/d/allOf/0", "#/x/d"]; "target in another target reversed")]
    #[test_case(&["#/x/e", "#/x/e/then"]; "ignored branch of another target")]
    #[test_case(&["#/x/f", "#/x/f/then/properties"]; "keyword value in an ignored branch of another target")]
    #[test_case(&["plain.json#/x/a", "plain.json#/x/b"]; "targets in a document without an id")]
    #[test_case(&["plain.json#b", "plain.json#a", "plain.json#/x/a", "plain.json#/x/b"]; "targets and anchors in a document without an id")]
    #[test_case(&["urn.json#/x/a", "urn.json#/x/b"]; "relative reference beside a reference under a URN")]
    #[tokio::test]
    async fn test_references_into_one_retrieved_document(references: &[&str]) {
        const DOCUMENT: &str = "https://example.com/document.json";
        let integer = json!({"type": "integer"});
        let retriever = TestRetriever {
            schemas: HashMap::from([
                (
                    DOCUMENT.to_string(),
                    json!({
                        "$id": "https://example.com/own/document.json",
                        "x": {
                            "a": {"$ref": "#a", "$defs": {"a": {"$anchor": "a", "type": "integer"}}},
                            "b": {"$ref": "#b", "$defs": {"b": {"$anchor": "b", "type": "integer"}}},
                            "c": {"$id": "https://example.com/c.json", "type": "integer"},
                            "d": {"allOf": [{"$id": "nested/", "allOf": [{"$ref": "leaf.json"}]}]},
                            "e": {"type": "integer", "then": {"$ref": "leaf.json"}},
                            "f": {
                                "type": "integer",
                                "then": {"properties": {"items": {"$ref": "leaf.json"}}}
                            }
                        }
                    }),
                ),
                (
                    "https://example.com/plain.json".to_string(),
                    json!({
                        "x": {
                            "a": {"$ref": "#a", "$defs": {"a": {"$anchor": "a", "type": "integer"}}},
                            "b": {"$ref": "#b", "$defs": {"b": {"$anchor": "b", "type": "integer"}}}
                        }
                    }),
                ),
                (
                    "https://example.com/urn.json".to_string(),
                    json!({
                        "$schema": "http://json-schema.org/draft-07/schema#",
                        "$id": "urn:example:document",
                        "x": {
                            "a": {"type": "integer"},
                            "b": {"$ref": "#/x/a", "items": {"$ref": "leaf.json"}}
                        }
                    }),
                ),
                (
                    "https://example.com/other.json".to_string(),
                    json!({"$ref": "document.json#/x/b"}),
                ),
                (
                    "https://example.com/indirect.json".to_string(),
                    json!({"$ref": "other.json"}),
                ),
                (
                    "https://example.com/ids.json".to_string(),
                    json!({"$ref": "c.json"}),
                ),
                (
                    "https://example.com/own/leaf.json".to_string(),
                    integer.clone(),
                ),
                (
                    "https://example.com/own/nested/leaf.json".to_string(),
                    integer,
                ),
            ]),
        };
        let branches: Vec<_> = references
            .iter()
            .map(|reference| {
                if reference.is_empty() || reference.starts_with('#') {
                    json!({"$ref": format!("{DOCUMENT}{reference}")})
                } else {
                    json!({"$ref": format!("https://example.com/{reference}")})
                }
            })
            .collect();
        let schema = json!({"allOf": branches});

        let blocking = crate::options()
            .with_retriever(retriever.clone())
            .build(&schema)
            .expect("Should build validator");
        let non_blocking = crate::async_options()
            .with_retriever(retriever)
            .build(&schema)
            .await
            .expect("Should build validator");
        for validator in [blocking, non_blocking] {
            assert!(validator.is_valid(&json!(1)));
            assert!(!validator.is_valid(&json!("string")));
        }
    }

    // What the target of a reference identifies is found, whatever leads to the target
    #[test_case(json!({"$ref": "https://example.com/document.json#/x/local"}); "local reference in another document")]
    #[test_case(json!({"allOf": [{"$ref": "https://example.com/document.json#/x/a"}, {"$ref": "https://example.com/document.json#/x/b"}]}); "two references into another document")]
    #[test_case(json!({"$ref": "https://example.com/document.json#/x/id"}); "id of an embedded resource")]
    #[test_case(json!({"$ref": "https://example.com/document.json#/x/ignored"}); "anchor in an ignored branch")]
    #[test_case(json!({"$ref": "https://example.com/document.json#/x/dynamic"}); "dynamic anchor")]
    #[test_case(json!({"$ref": "https://example.com/document.json#/$defs/embedded"}); "local reference in a resource embedded in another document")]
    #[test_case(json!({"$ref": "https://example.com/document.json#/$defs/embedded/x/b"}); "target inside a resource embedded in another document")]
    #[test_case(json!({"$ref": "#/x/a", "x": {"a": {"$ref": "#a", "$defs": {"a": {"$anchor": "a", "type": "integer"}}}}}); "local reference in the schema")]
    #[test_case(json!({"$schema": "http://json-schema.org/draft-07/schema#", "allOf": [{"$ref": "#/x/a"}], "x": {"a": {"allOf": [{"$ref": "#a"}, {"$id": "#a", "type": "integer"}]}}}); "local reference in a draft 7 schema")]
    #[test_case(json!({"$ref": "#/x/a", "x": {"a": {"$ref": "#a", "then": {"$anchor": "a", "$ref": "https://example.com/integer.json"}}}}); "anchor in an ignored branch of the schema")]
    #[test_case(json!({"allOf": [{"$id": "https://example.com/embedded.json", "$ref": "#/x/a", "x": {"a": {"$ref": "#a", "$defs": {"a": {"$anchor": "a", "type": "integer"}}}}}]}); "local reference in an embedded resource")]
    #[tokio::test]
    async fn test_what_reference_targets_identify(schema: Value) {
        let documents = HashMap::from([
            (
                "https://example.com/document.json".to_string(),
                json!({
                    "$id": "https://example.com/own/document.json",
                    "$defs": {
                        "embedded": {
                            "$id": "https://example.com/embedded.json",
                            "$ref": "#/x/a",
                            "x": {
                                "a": {"$ref": "#a", "$defs": {"a": {"$anchor": "a", "type": "integer"}}},
                                "b": {"$ref": "#/x/c"},
                                "c": {"$ref": "#c", "$defs": {"c": {"$anchor": "c", "type": "integer"}}}
                            }
                        }
                    },
                    "x": {
                        "local": {"$ref": "#/x/a"},
                        "a": {"$ref": "#a", "$defs": {"a": {"$anchor": "a", "type": "integer"}}},
                        "b": {"$ref": "#b", "$defs": {"b": {"$anchor": "b", "type": "integer"}}},
                        "id": {
                            "$ref": "https://example.com/id.json",
                            "$defs": {"id": {"$id": "https://example.com/id.json", "type": "integer"}}
                        },
                        "ignored": {"$ref": "#then", "then": {"$anchor": "then", "$ref": "../integer.json"}},
                        "dynamic": {
                            "$dynamicRef": "#dynamic",
                            "$defs": {"dynamic": {"$dynamicAnchor": "dynamic", "type": "integer"}}
                        }
                    }
                }),
            ),
            (
                "https://example.com/integer.json".to_string(),
                json!({"type": "integer"}),
            ),
        ]);
        let registry = Registry::new()
            .extend(documents.clone())
            .expect("Should accept the resources")
            .prepare()
            .expect("Should create registry");
        let retriever = TestRetriever { schemas: documents };
        let missing = TestRetriever {
            schemas: HashMap::new(),
        };

        let validators = [
            crate::options()
                .with_retriever(retriever.clone())
                .build(&schema),
            crate::async_options()
                .with_retriever(retriever)
                .build(&schema)
                .await,
            crate::options()
                .with_registry(&registry)
                .with_retriever(missing.clone())
                .build(&schema),
            crate::async_options()
                .with_registry(&registry)
                .with_retriever(missing)
                .build(&schema)
                .await,
        ];
        for validator in validators {
            let validator = validator.expect("Should build validator");
            assert!(validator.is_valid(&json!(1)));
            assert!(!validator.is_valid(&json!("string")));
        }
    }

    #[tokio::test]
    async fn test_async_meta_schema_formats_follow_the_build() {
        let schema = json!({"definitions": {"x": {"pattern": "["}}});
        crate::async_options()
            .with_draft(Draft::Draft7)
            .should_validate_formats(false)
            .build(&schema)
            .await
            .expect("Should build without formats");
        let map = crate::async_options()
            .with_draft(Draft::Draft7)
            .should_validate_formats(false)
            .build_map(&schema)
            .await
            .expect("Should build without formats");
        assert!(map.get("#/definitions/x").is_none());
        let error = crate::async_options()
            .with_draft(Draft::Draft7)
            .build(&schema)
            .await
            .expect_err("Draft 7 asserts formats by default");
        assert_eq!(error.to_string(), "\"[\" is not a \"regex\"");
    }

    #[tokio::test]
    async fn test_async_relative_root_id_without_base_uri() {
        let registry = Registry::new()
            .extend([
                ("json-schema:///own/item.json", json!({"type": "string"})),
                (
                    "json-schema:///own/own/item.json",
                    json!({"type": "integer"}),
                ),
            ])
            .expect("Should accept the resources")
            .prepare()
            .expect("Should create registry");
        let schema = json!({"$id": "own/", "$ref": "item.json"});
        let options = || {
            crate::async_options()
                .with_registry(&registry)
                .with_retriever(TestRetriever::new())
        };
        let validator = options().build(&schema).await.expect("Should build");
        let map = options().build_map(&schema).await.expect("Should build");
        let bundled = options().bundle(&schema).await.expect("Should bundle");
        let bundled = options().build(&bundled).await.expect("Should build");

        for validator in [
            &validator,
            map.get("#").expect("The root compiles"),
            &bundled,
        ] {
            assert!(validator.is_valid(&json!("a")));
            assert!(!validator.is_valid(&json!(1)));
        }
        assert_eq!(
            options()
                .dereference(&schema)
                .await
                .expect("Should dereference"),
            json!({"$id": "own/", "type": "string"})
        );
    }

    #[tokio::test]
    async fn test_async_build_at_retrieved_resource() {
        let validator = crate::async_options()
            .with_retriever(TestRetriever::new())
            .build_at("https://example.com/user.json", "/properties/age")
            .await
            .expect("Should build validator");

        assert!(validator.is_valid(&json!(30)));
        assert!(!validator.is_valid(&json!(-5)));
    }

    #[tokio::test]
    async fn test_async_build_at_registry_resource() {
        let registry = Registry::new()
            .add(
                "https://example.com/doc.json",
                json!({"x-user": {"schema": {"$ref": "user.json"}}}),
            )
            .expect("Should accept the resource")
            .prepare()
            .expect("Should create registry");
        let validator = crate::async_options()
            .with_registry(&registry)
            .with_retriever(TestRetriever::new())
            .build_at("https://example.com/doc.json", "/x-user/schema")
            .await
            .expect("Should build validator");

        assert!(validator.is_valid(&json!({"name": "John Doe"})));
        assert!(!validator.is_valid(&json!({"age": 30})));
    }

    #[tokio::test]
    async fn test_async_build_at_resource_named_by_its_relative_id() {
        let registry = Registry::new()
            .extend([
                (
                    "https://example.com/root.json",
                    json!({"$id": "own/", "$ref": "item.json", "$defs": {"nested": {"$id": "own/"}}}),
                ),
                ("https://example.com/own/item.json", json!({"type": "string"})),
                (
                    "https://example.com/own/own/item.json",
                    json!({"type": "integer"}),
                ),
            ])
            .expect("Should accept the resources")
            .prepare()
            .expect("Should create registry");
        let validator = crate::async_options()
            .with_registry(&registry)
            .with_retriever(TestRetriever::new())
            .build_at("https://example.com/own/", "")
            .await
            .expect("Should build validator");

        assert!(validator.is_valid(&json!("a")));
        assert!(!validator.is_valid(&json!(1)));
    }

    #[tokio::test]
    async fn test_async_nested_references() {
        let mut retriever = TestRetriever::new();
        retriever.schemas.insert(
            "https://example.com/nested.json".to_string(),
            json!({
                "type": "object",
                "properties": {
                    "user": { "$ref": "https://example.com/user.json" }
                }
            }),
        );

        let schema = json!({
            "$ref": "https://example.com/nested.json"
        });

        let validator = crate::async_options()
            .with_retriever(retriever)
            .build(&schema)
            .await
            .unwrap();

        // Valid nested structure
        assert!(validator.is_valid(&json!({
            "user": {
                "name": "John Doe",
                "age": 30
            }
        })));

        // Invalid nested structure
        assert!(!validator.is_valid(&json!({
            "user": {
                "age": -5
            }
        })));
    }

    #[tokio::test]
    async fn test_async_with_registry_uses_async_retriever_for_inline_only_refs() {
        let registry = crate::Registry::new().prepare().unwrap();
        let schema = json!({
            "$ref": "https://example.com/user.json"
        });

        let validator = crate::async_options()
            .with_registry(&registry)
            .with_retriever(TestRetriever::new())
            .build(&schema)
            .await
            .unwrap();

        assert!(validator.is_valid(&json!({
            "name": "John Doe",
            "age": 30
        })));
        assert!(!validator.is_valid(&json!({
            "age": -5
        })));
    }

    // Meta-schemas that name each other tell no draft, wherever they come from
    #[test_case(json!({"$schema": "https://example.com/first"}), "first", false; "root")]
    #[test_case(json!({"$schema": "https://example.com/first"}), "first", true; "root with a registry")]
    #[test_case(json!({"$schema": "https://example.com/third"}), "first", false; "root through another meta-schema")]
    #[test_case(json!({"$schema": "https://example.com/third"}), "first", true; "root through another meta-schema with a registry")]
    #[test_case(json!({"$schema": "https://example.com/with-fragment"}), "with-fragment", false; "empty fragments")]
    #[test_case(json!({"$schema": "https://example.com/with-fragment"}), "with-fragment", true; "empty fragments with a registry")]
    #[test_case(json!({"$schema": "https://example.com/own"}), "own", false; "meta-schema of itself")]
    #[test_case(json!({"$schema": "https://example.com/own"}), "own", true; "meta-schema of itself with a registry")]
    #[test_case(json!({"items": {"$schema": "https://example.com/first"}}), "first", false; "subschema")]
    #[test_case(json!({"items": {"$schema": "https://example.com/first"}}), "first", true; "subschema with a registry")]
    #[test_case(json!({"$defs": {"a": {"$schema": "https://example.com/third"}}}), "first", false; "subschema through another meta-schema")]
    #[test_case(json!({"$defs": {"a": {"$schema": "https://example.com/third"}}}), "first", true; "subschema through another meta-schema with a registry")]
    #[test_case(json!({"$ref": "https://example.com/document"}), "first", false; "referenced document")]
    #[test_case(json!({"$ref": "https://example.com/document"}), "first", true; "referenced document with a registry")]
    #[tokio::test]
    async fn test_circular_meta_schemas(schema: Value, repeated: &str, with_registry: bool) {
        let meta_schema = |name: &str, own: &str| {
            (
                format!("https://example.com/{name}"),
                json!({"$schema": format!("https://example.com/{own}")}),
            )
        };
        let documents = HashMap::from([
            meta_schema("first", "second"),
            meta_schema("second", "first"),
            meta_schema("own", "own"),
            meta_schema("with-fragment", "with-fragment#"),
        ]);
        let registry = Registry::new()
            .extend(documents.clone())
            .expect("Should accept the resources")
            .prepare()
            .expect("Should create registry");
        let mut retriever = TestRetriever { schemas: documents };
        retriever.schemas.extend([
            meta_schema("third", "first"),
            meta_schema("document", "first"),
        ]);

        let mut blocking = crate::options().with_retriever(retriever.clone());
        let mut non_blocking = crate::async_options().with_retriever(retriever);
        if with_registry {
            blocking = blocking.with_registry(&registry);
            non_blocking = non_blocking.with_registry(&registry);
        }
        let errors = [
            blocking.build(&schema).map(drop).map_err(|e| e.to_string()),
            blocking
                .bundle(&schema)
                .map(drop)
                .map_err(|e| e.to_string()),
            blocking
                .dereference(&schema)
                .map(drop)
                .map_err(|e| e.to_string()),
            non_blocking
                .build(&schema)
                .await
                .map(drop)
                .map_err(|e| e.to_string()),
            non_blocking
                .bundle(&schema)
                .await
                .map(drop)
                .map_err(|e| e.to_string()),
            non_blocking
                .dereference(&schema)
                .await
                .map(drop)
                .map_err(|e| e.to_string()),
        ];
        let expected =
            format!("Circular meta-schema reference detected at 'https://example.com/{repeated}'");
        assert_eq!(errors, std::array::from_fn(|_| Err(expected.clone())));
    }

    #[tokio::test]
    async fn test_async_validator_for_basic() {
        let schema = json!({"type": "integer"});

        let validator = crate::async_validator_for(&schema).await.unwrap();

        assert!(validator.is_valid(&json!(42)));
        assert!(!validator.is_valid(&json!("abc")));
    }

    #[tokio::test]
    async fn test_async_build_future_is_send() {
        let schema = Arc::new(json!({
            "$ref": "https://example.com/user.json"
        }));
        let retriever = TestRetriever::new();

        let handle = tokio::spawn({
            let schema = Arc::clone(&schema);
            let retriever = retriever.clone();
            async move {
                crate::async_options()
                    .with_retriever(retriever)
                    .build(&schema)
                    .await
            }
        });

        let validator = handle.await.unwrap().unwrap();
        assert!(validator.is_valid(&json!({
            "name": "John Doe",
            "age": 30
        })));
    }
}
