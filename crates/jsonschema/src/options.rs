use crate::{
    compiler,
    content_encoding::{
        ContentEncodingCheckType, ContentEncodingConverterType,
        DEFAULT_CONTENT_ENCODING_CHECKS_AND_CONVERTERS,
    },
    content_media_type::{ContentMediaTypeCheckType, DEFAULT_CONTENT_MEDIA_TYPE_CHECKS},
    hash::{AHashMap, AHashSet},
    keywords::{
        custom::KeywordFactory,
        format::{builtin_format, builtin_formats, CustomFormat},
    },
    meta::{validator_for_draft, validator_for_with_retriever, MetaValidator},
    paths::Location,
    regex::{Compiled, CustomMatcher, LazyRegex, PatternCompiler, SequenceMatcher},
    retriever::DefaultRetriever,
    Json, Keyword, SerdeJson, ValidationError, Validator,
};
use email_address::Options as EmailAddressOptions;
use referencing::{Draft, Retrieve};
use serde_json::{Number, Value};
use std::{
    fmt,
    marker::PhantomData,
    sync::{Arc, Mutex, PoisonError},
};

/// Configuration options for JSON Schema validation.
///
/// `F` selects the JSON representation the built validator accepts.
pub struct ValidationOptions<'i, R = Arc<dyn Retrieve>, F: Json = SerdeJson> {
    pub(crate) draft: Option<Draft>,
    content_media_type_checks: AHashMap<&'static str, Option<ContentMediaTypeCheckType>>,
    content_encoding_checks_and_converters:
        AHashMap<&'static str, Option<(ContentEncodingCheckType, ContentEncodingConverterType)>>,
    pub(crate) base_uri: Option<String>,
    pub(crate) retriever: R,
    pub(crate) registry: Option<&'i referencing::Registry<'i>>,
    formats: AHashMap<String, CustomFormat>,
    validate_formats: Option<bool>,
    pub(crate) validate_schema: bool,
    ignore_unknown_formats: bool,
    keywords: AHashMap<String, Arc<dyn KeywordFactory<F>>>,
    vocabularies: AHashSet<String>,
    pattern_options: PatternEngineOptions,
    pub(crate) pattern_compiler: Option<Arc<PatternCompiler>>,
    pattern_cache: Option<PatternCache>,
    email_options: Option<EmailAddressOptions>,
    representation: PhantomData<F>,
}

// Manual: deriving would demand `F: Clone`, and representations are marker types.
impl<R: Clone, F: Json> Clone for ValidationOptions<'_, R, F> {
    fn clone(&self) -> Self {
        ValidationOptions {
            draft: self.draft,
            content_media_type_checks: self.content_media_type_checks.clone(),
            content_encoding_checks_and_converters: self
                .content_encoding_checks_and_converters
                .clone(),
            base_uri: self.base_uri.clone(),
            retriever: self.retriever.clone(),
            registry: self.registry,
            formats: self.formats.clone(),
            validate_formats: self.validate_formats,
            validate_schema: self.validate_schema,
            ignore_unknown_formats: self.ignore_unknown_formats,
            keywords: self.keywords.clone(),
            vocabularies: self.vocabularies.clone(),
            pattern_options: self.pattern_options,
            pattern_compiler: self.pattern_compiler.clone(),
            pattern_cache: self.pattern_cache.clone(),
            email_options: self.email_options,
            representation: PhantomData,
        }
    }
}

impl<F: Json> Default for ValidationOptions<'_, Arc<dyn Retrieve>, F> {
    fn default() -> Self {
        ValidationOptions {
            draft: None,
            content_media_type_checks: AHashMap::default(),
            content_encoding_checks_and_converters: AHashMap::default(),
            base_uri: None,
            retriever: Arc::new(DefaultRetriever),
            registry: None,
            formats: AHashMap::default(),
            validate_formats: None,
            validate_schema: true,
            ignore_unknown_formats: true,
            keywords: AHashMap::default(),
            vocabularies: AHashSet::default(),
            pattern_options: PatternEngineOptions::default(),
            pattern_compiler: None,
            pattern_cache: None,
            email_options: None,
            representation: PhantomData,
        }
    }
}

#[cfg(feature = "resolve-async")]
impl<F: Json> Default for ValidationOptions<'_, Arc<dyn referencing::AsyncRetrieve>, F> {
    fn default() -> Self {
        ValidationOptions {
            draft: None,
            content_media_type_checks: AHashMap::default(),
            content_encoding_checks_and_converters: AHashMap::default(),
            base_uri: None,
            retriever: Arc::new(DefaultRetriever),
            registry: None,
            formats: AHashMap::default(),
            validate_formats: None,
            validate_schema: true,
            ignore_unknown_formats: true,
            keywords: AHashMap::default(),
            vocabularies: AHashSet::default(),
            pattern_options: PatternEngineOptions::default(),
            pattern_compiler: None,
            pattern_cache: None,
            email_options: None,
            representation: PhantomData,
        }
    }
}

impl<'i, R, F: Json> ValidationOptions<'i, R, F> {
    pub(crate) fn compiler_pattern_options(&self) -> PatternEngineOptions {
        self.pattern_options
    }

    pub(crate) fn compiler_pattern_cache(&self) -> Option<&PatternCache> {
        self.pattern_cache.as_ref()
    }

    pub(crate) fn compiler_email_options(&self) -> Option<&EmailAddressOptions> {
        self.email_options.as_ref()
    }

    pub(crate) fn resolve_draft_from_registry(
        uri: &str,
        registry: &referencing::Registry<'_>,
    ) -> Result<Draft, referencing::Error> {
        let uri = uri.trim_end_matches('#');
        let draft = crate::meta::walk_meta_schema_chain(uri, |current_uri| {
            let uri = referencing::uri::from_str(current_uri)?;
            let resolver = registry.resolver(uri);
            let resolved = resolver.lookup("")?;
            Ok(resolved.contents().clone())
        });
        match draft {
            // The schema itself or the retriever may have the meta-schema
            Err(referencing::Error::Unretrievable { .. }) => Ok(Draft::Unknown),
            result => result,
        }
    }

    /// Sets the JSON Schema draft version.
    ///
    /// The schema's `$schema` URI is then not retrieved: a custom meta-schema's `$vocabulary`
    /// applies only when the meta-schema is in the registry given to
    /// [`with_registry`](Self::with_registry).
    ///
    /// ```rust
    /// use jsonschema::Draft;
    ///
    /// let options = jsonschema::options()
    ///     .with_draft(Draft::Draft4);
    /// ```
    ///
    /// # Panics
    ///
    /// Panics if `Draft::Unknown` is provided. `Draft::Unknown` is internal-only
    /// and represents custom meta-schemas that are resolved automatically from
    /// the registry.
    #[inline]
    #[must_use]
    pub fn with_draft(mut self, draft: Draft) -> Self {
        assert!(
            draft != Draft::Unknown,
            "Draft::Unknown is internal-only and cannot be explicitly set. \
             Custom meta-schemas are resolved automatically when registered in the Registry."
        );
        self.draft = Some(draft);
        self
    }

    pub(crate) fn get_content_media_type_check(
        &self,
        media_type: &str,
    ) -> Option<ContentMediaTypeCheckType> {
        if let Some(value) = self.content_media_type_checks.get(media_type) {
            *value
        } else {
            DEFAULT_CONTENT_MEDIA_TYPE_CHECKS.get(media_type).copied()
        }
    }
    /// Add support for a custom content media type validation.
    ///
    /// # Example
    ///
    /// ```rust
    /// fn check_custom_media_type(instance_string: &str) -> bool {
    ///     instance_string.starts_with("custom:")
    /// }
    ///
    /// let options = jsonschema::options()
    ///     .with_content_media_type("application/custom", check_custom_media_type);
    /// ```
    #[must_use]
    pub fn with_content_media_type(
        mut self,
        media_type: &'static str,
        media_type_check: ContentMediaTypeCheckType,
    ) -> Self {
        self.content_media_type_checks
            .insert(media_type, Some(media_type_check));
        self
    }
    /// Remove support for a specific content media type validation.
    #[must_use]
    pub fn without_content_media_type_support(mut self, media_type: &'static str) -> Self {
        self.content_media_type_checks.insert(media_type, None);
        self
    }

    #[inline]
    fn content_encoding_check_and_converter(
        &self,
        content_encoding: &str,
    ) -> Option<(ContentEncodingCheckType, ContentEncodingConverterType)> {
        if let Some(value) = self
            .content_encoding_checks_and_converters
            .get(content_encoding)
        {
            *value
        } else {
            DEFAULT_CONTENT_ENCODING_CHECKS_AND_CONVERTERS
                .get(content_encoding)
                .copied()
        }
    }

    pub(crate) fn content_encoding_check(
        &self,
        content_encoding: &str,
    ) -> Option<ContentEncodingCheckType> {
        if let Some((check, _)) = self.content_encoding_check_and_converter(content_encoding) {
            Some(check)
        } else {
            None
        }
    }

    pub(crate) fn get_content_encoding_convert(
        &self,
        content_encoding: &str,
    ) -> Option<ContentEncodingConverterType> {
        if let Some((_, converter)) = self.content_encoding_check_and_converter(content_encoding) {
            Some(converter)
        } else {
            None
        }
    }
    /// Add support for a custom content encoding.
    ///
    /// # Arguments
    ///
    /// * `encoding`: Name of the content encoding (e.g., "base64")
    /// * `check`: Validates the input string (return `true` if valid)
    /// * `converter`: Converts the input string, returning:
    ///   - `Err(ValidationError)`: If the input decodes to unreadable content, such as non-UTF-8
    ///     bytes; validation reports this error as is
    ///   - `Ok(None)`: If input is invalid
    ///   - `Ok(Some(content))`: If valid, with decoded content
    ///
    /// # Example
    ///
    /// ```rust
    /// use jsonschema::ValidationError;
    ///
    /// fn check(s: &str) -> bool {
    ///     s.starts_with("valid:")
    /// }
    ///
    /// fn convert(s: &str) -> Result<Option<String>, ValidationError<'static>> {
    ///     if s.starts_with("valid:") {
    ///         Ok(Some(s[6..].to_string()))
    ///     } else {
    ///         Ok(None)
    ///     }
    /// }
    ///
    /// let options = jsonschema::options()
    ///     .with_content_encoding("custom", check, convert);
    /// ```
    #[must_use]
    pub fn with_content_encoding(
        mut self,
        encoding: &'static str,
        check: ContentEncodingCheckType,
        converter: ContentEncodingConverterType,
    ) -> Self {
        self.content_encoding_checks_and_converters
            .insert(encoding, Some((check, converter)));
        self
    }
    /// Remove support for a specific content encoding.
    ///
    /// # Example
    ///
    /// ```rust
    /// let options = jsonschema::options()
    ///     .without_content_encoding_support("base64");
    /// ```
    #[must_use]
    pub fn without_content_encoding_support(mut self, content_encoding: &'static str) -> Self {
        self.content_encoding_checks_and_converters
            .insert(content_encoding, None);
        self
    }
    /// Set the base URI that relative references in the schema resolve against, for schemas loaded
    /// without one.
    ///
    /// # Example
    ///
    /// ```rust
    /// # use serde_json::json;
    /// # fn main() -> Result<(), Box<dyn std::error::Error>> {
    ///
    /// let validator = jsonschema::options()
    ///     .with_base_uri("https://example.com/schemas/")
    ///     .build(&json!({
    ///         "$id": "relative-schema.json",
    ///         "type": "object"
    ///     }))?;
    ///
    /// // Relative URIs in the schema will now resolve against "https://example.com/schemas/".
    /// # Ok(())
    /// # }
    /// ```
    #[inline]
    #[must_use]
    pub fn with_base_uri(mut self, base_uri: impl Into<String>) -> Self {
        self.base_uri = Some(base_uri.into());
        self
    }
    #[must_use]
    pub fn with_registry(mut self, registry: &'i referencing::Registry<'i>) -> Self {
        self.registry = Some(registry);
        self
    }
    /// Register a custom format validator.
    ///
    /// # Example
    ///
    /// ```rust
    /// # use serde_json::json;
    /// fn my_format(s: &str) -> bool {
    ///    s.ends_with("42!")
    /// }
    /// let schema = json!({"type": "string", "format": "custom"});
    /// let validator = jsonschema::options()
    ///     .with_format("custom", my_format)
    ///     .should_validate_formats(true)
    ///     .build(&schema)
    ///     .expect("Valid schema");
    ///
    /// assert!(!validator.is_valid(&json!("foo")));
    /// assert!(validator.is_valid(&json!("foo42!")));
    /// ```
    #[must_use]
    pub fn with_format<N, Check>(mut self, name: N, format: Check) -> Self
    where
        N: Into<String>,
        Check: Fn(&str) -> bool + Send + Sync + 'static,
    {
        self.formats
            .insert(name.into(), CustomFormat::String(Arc::new(format)));
        self
    }
    /// Register a custom format validator that checks numbers; instances of other types pass it.
    ///
    /// # Example
    ///
    /// ```rust
    /// # use serde_json::{json, Number};
    /// fn int32(number: &Number) -> bool {
    ///     number.as_i64().is_some_and(|value| i32::try_from(value).is_ok())
    /// }
    /// let validator = jsonschema::options()
    ///     .with_number_format("int32", int32)
    ///     .should_validate_formats(true)
    ///     .build(&json!({"format": "int32"}))
    ///     .expect("Valid schema");
    ///
    /// assert!(validator.is_valid(&json!(42)));
    /// assert!(!validator.is_valid(&json!(2_147_483_648_i64)));
    /// assert!(validator.is_valid(&json!("42")));
    /// ```
    #[must_use]
    pub fn with_number_format<N, Check>(mut self, name: N, format: Check) -> Self
    where
        N: Into<String>,
        Check: Fn(&Number) -> bool + Send + Sync + 'static,
    {
        self.formats
            .insert(name.into(), CustomFormat::Number(Arc::new(format)));
        self
    }
    pub(crate) fn get_format(&self, format: &str) -> Option<(&String, &CustomFormat)> {
        self.formats.get_key_value(format)
    }

    /// Whether `name` has a check under `draft`, registered here or built in.
    ///
    /// Whether a `format` asserts depends on the draft, the meta-schema and
    /// [`ValidationOptions::should_validate_formats`].
    #[must_use]
    pub fn is_known_format(&self, draft: Draft, name: &str) -> bool {
        self.get_format(name).is_some() || builtin_format(draft, name).is_some()
    }
    /// The names of the formats with a check under `draft`, sorted and without duplicates.
    ///
    /// Lists the built-in formats and those registered here, with
    /// [`with_format`](Self::with_format) or [`with_number_format`](Self::with_number_format).
    /// `idn-email` and `idn-hostname` appear only with the `idna` feature.
    ///
    /// Whether a `format` asserts depends on the draft, the meta-schema and
    /// [`ValidationOptions::should_validate_formats`], as for
    /// [`is_known_format`](Self::is_known_format).
    ///
    /// # Example
    ///
    /// ```rust
    /// use jsonschema::Draft;
    ///
    /// assert!(jsonschema::options()
    ///     .known_formats(Draft::Draft202012)
    ///     .contains(&"iri"));
    /// ```
    #[must_use]
    pub fn known_formats(&self, draft: Draft) -> Vec<&str> {
        let mut names: Vec<&str> = builtin_formats(draft).collect();
        names.extend(self.formats.keys().map(String::as_str));
        names.sort_unstable();
        names.dedup();
        names
    }
    /// Disable schema validation during compilation.
    ///
    /// Used internally to prevent infinite recursion when validating meta-schemas.
    /// The build still fails on errors it finds itself, such as an invalid `pattern`.
    #[inline]
    #[must_use]
    pub(crate) fn without_schema_validation(mut self) -> Self {
        self.validate_schema = false;
        self
    }
    /// Set whether to validate formats.
    ///
    /// Default behavior depends on the draft version. This method overrides
    /// the default, enabling or disabling format validation regardless of draft.
    ///
    /// With `false`, the build's check of the schema against its meta-schema leaves formats
    /// unchecked too.
    #[inline]
    #[must_use]
    pub fn should_validate_formats(mut self, yes: bool) -> Self {
        self.validate_formats = Some(yes);
        self
    }
    pub(crate) fn validate_formats(&self) -> Option<bool> {
        self.validate_formats
    }
    /// Set whether to ignore unknown formats.
    ///
    /// By default, unknown formats are ignored. With format validation on, `false` makes `build`
    /// fail on a `format` it has no check for.
    ///
    /// A meta-schema that asserts formats rejects unrecognized ones regardless of this setting.
    #[must_use]
    pub fn should_ignore_unknown_formats(mut self, yes: bool) -> Self {
        self.ignore_unknown_formats = yes;
        self
    }

    /// Declare support for a vocabulary this crate does not implement itself.
    ///
    /// A meta-schema that requires an unknown vocabulary is rejected. Use this together with
    /// [`ValidationOptions::with_keyword`] to declare that the vocabulary's keywords are covered.
    ///
    /// ```rust
    /// let options = jsonschema::options()
    ///     .with_vocabulary("https://example.com/vocab/data");
    /// ```
    #[must_use]
    pub fn with_vocabulary(mut self, uri: impl Into<String>) -> Self {
        let uri = uri.into();
        // Meta-schemas report their vocabularies normalized; an unparsable URI can never match one.
        let normalized = referencing::uri::from_str(&uri).map_or(uri, |uri| uri.to_string());
        self.vocabularies.insert(normalized);
        self
    }

    pub(crate) fn declares_vocabulary(&self, uri: &str) -> bool {
        self.vocabularies.contains(uri)
    }

    pub(crate) const fn are_unknown_formats_ignored(&self) -> bool {
        self.ignore_unknown_formats
    }
    /// Register a custom keyword validator.
    ///
    /// ## Example
    ///
    /// ```rust
    /// # use jsonschema::{paths::Location, Keyword, ValidationError};
    /// # use serde_json::{json, Map, Value};
    ///
    /// struct MyCustomValidator;
    ///
    /// impl<'i> Keyword<'i> for MyCustomValidator {
    ///     fn validate(&self, instance: &'i Value) -> Result<(), ValidationError<'i>> {
    ///         if !instance.is_object() {
    ///             return Err(ValidationError::custom("expected an object"));
    ///         }
    ///         Ok(())
    ///     }
    ///
    ///     fn is_valid(&self, instance: &'i Value) -> bool {
    ///         instance.is_object()
    ///     }
    /// }
    ///
    /// fn custom_validator_factory<'a>(
    ///     _parent: &'a Map<String, Value>,
    ///     _value: &'a Value,
    ///     _path: Location,
    /// ) -> Result<Box<dyn for<'i> Keyword<'i>>, ValidationError<'a>> {
    ///     Ok(Box::new(MyCustomValidator))
    /// }
    ///
    /// let validator = jsonschema::options()
    ///     .with_keyword("my-type", custom_validator_factory)
    ///     .with_keyword("my-type-with-closure", |_, _, _| Ok(Box::new(MyCustomValidator)))
    ///     .build(&json!({ "my-type": "my-schema"}))
    ///     .expect("A valid schema");
    ///
    /// assert!(validator.is_valid(&json!({ "a": "b"})));
    /// ```
    #[must_use]
    pub fn with_keyword<N, Factory>(mut self, name: N, factory: Factory) -> Self
    where
        N: Into<String>,
        Factory: for<'a> Fn(
                &'a serde_json::Map<String, Value>,
                &'a Value,
                Location,
            )
                -> Result<Box<dyn for<'instance> Keyword<'instance, F>>, ValidationError<'a>>
            + Send
            + Sync
            + 'static,
    {
        self.keywords.insert(name.into(), Arc::new(factory));
        self
    }

    pub(crate) fn get_keyword_factory(&self, name: &str) -> Option<&Arc<dyn KeywordFactory<F>>> {
        self.keywords.get(name)
    }
}

impl<F: Json> ValidationOptions<'_, Arc<dyn referencing::Retrieve>, F> {
    /// Build a validator for the schema at the JSON Pointer `pointer` of the resource at `uri`.
    ///
    /// The resource comes from the registry set via [`with_registry`](Self::with_registry), or
    /// from the retriever when no registry holds it, as for an external `$ref`. A relative `uri`
    /// is resolved against [`with_base_uri`](Self::with_base_uri).
    ///
    /// A retrieved Open API document is read as a plain schema. Add it to a registry with
    /// [`OpenApi::document`](crate::OpenApi::document) to have its Schema Objects read as such.
    ///
    /// The schema resolves its references as it does in place, so a Schema Object of an Open API
    /// document is validated against without taking it out of the document. An empty `pointer`
    /// is the whole resource. Errors of the validator report schema locations in the resource,
    /// such as `/components/schemas/User/required`, and evaluation paths from the schema, such as
    /// `/required`.
    ///
    /// # Example
    ///
    /// ```rust
    /// use jsonschema::{OpenApi, Registry};
    /// use serde_json::json;
    ///
    /// let document = json!({
    ///     "openapi": "3.1.0",
    ///     "paths": {"/users/{id}": {"get": {"responses": {"200": {
    ///         "content": {"application/json": {"schema": {"$ref": "#/components/schemas/User"}}}
    ///     }}}}},
    ///     "components": {"schemas": {"User": {"type": "object", "required": ["name"]}}}
    /// });
    /// let registry = Registry::new()
    ///     .add("https://example.com/openapi.json", OpenApi::document(&document))?
    ///     .prepare()?;
    /// let validator = jsonschema::options()
    ///     .with_registry(&registry)
    ///     .build_at(
    ///         "https://example.com/openapi.json",
    ///         "/paths/~1users~1{id}/get/responses/200/content/application~1json/schema",
    ///     )?;
    ///
    /// assert!(validator.is_valid(&json!({"name": "Alice"})));
    /// assert!(!validator.is_valid(&json!({})));
    /// # Ok::<(), Box<dyn std::error::Error>>(())
    /// ```
    ///
    /// # Errors
    ///
    /// Returns an error if the resource at `uri` cannot be retrieved, if `pointer` names nothing
    /// or what is not in a Schema Object of an Open API document, or if the schema is invalid for
    /// its draft.
    ///
    /// # Panics
    ///
    /// This method **must not** be called from within an async runtime if the resource or its
    /// references require network requests, or it will panic when attempting to block. Use
    /// `async_options` and its async `build_at` method for async contexts.
    pub fn build_at(
        &self,
        uri: &str,
        pointer: &str,
    ) -> Result<Validator<F>, ValidationError<'static>> {
        compiler::build_validator_at(self, uri, pointer)
    }

    /// Build a JSON Schema validator using the current options.
    ///
    /// If no draft is set via [`with_draft`](Self::with_draft), the draft is auto-detected
    /// from the schema's `$schema` field, identical to [`validator_for`](crate::validator_for).
    ///
    /// # Example
    ///
    /// ```rust
    /// use serde_json::json;
    ///
    /// let schema = json!({"type": "string"});
    /// let validator = jsonschema::options()
    ///     .build(&schema)
    ///     .expect("A valid schema");
    ///
    /// assert!(validator.is_valid(&json!("Hello")));
    /// assert!(!validator.is_valid(&json!(42)));
    /// ```
    ///
    /// # Errors
    ///
    /// Returns an error if `schema` is invalid for the selected draft or if referenced resources
    /// cannot be retrieved or resolved.
    ///
    /// # Panics
    ///
    /// This method **must not** be called from within an async runtime if the schema contains
    /// external references that require network requests, or it will panic when attempting to block.
    /// Use `async_options` and its async `build` method for async contexts, or run this
    /// in a separate blocking thread via `tokio::task::spawn_blocking`.
    pub fn build(&self, schema: &Value) -> Result<Validator<F>, ValidationError<'static>> {
        compiler::build_validator(self, schema)
    }

    /// Build a [`ValidatorMap`](crate::ValidatorMap) — a map of compiled validators keyed by
    /// URI-fragment JSON pointer — from a schema document.
    ///
    /// Every reachable subschema is compiled eagerly. The root schema is always
    /// present under the key `"#"`.
    ///
    /// # Errors
    ///
    /// Returns an error if `schema` is invalid for the selected draft or if referenced
    /// resources cannot be retrieved or resolved.
    ///
    /// # Panics
    ///
    /// This method **must not** be called from within an async runtime if the schema contains
    /// external references that require network requests, or it will panic when attempting to block.
    /// Use `async_options` and its async `build_map` method for async contexts, or run this
    /// in a separate blocking thread via `tokio::task::spawn_blocking`.
    pub fn build_map(
        &self,
        schema: &Value,
    ) -> Result<crate::ValidatorMap<F>, ValidationError<'static>> {
        compiler::build_validator_map(self, schema)
    }

    /// Bundle a JSON Schema into a Compound Schema Document.
    ///
    /// All externally-referenced schemas reachable via `$ref` or `$dynamicRef` are embedded in a
    /// draft-appropriate container (`definitions` for Draft 4/6/7, `$defs` for
    /// Draft 2019-09/2020-12). The bundled document validates identically.
    /// A `$ref` stays as written, except one that names a resource by a URI other than its `$id`:
    /// it points at that `$id`.
    /// An embedded Draft 4, 6 or 7 document that is a `$ref` holds it, with the keywords beside it,
    /// under `allOf`, and references to those keywords point there.
    ///
    /// An embedded resource of another draft has both `id` and `$id`, so its own draft and
    /// the root's both find it, and a `$schema` that names its draft.
    ///
    /// The root gets the base URI in the options as its `$id` when a reference needs it to resolve.
    /// The custom meta-schemas that schemas in the bundle name in `$schema` are embedded too.
    ///
    /// # Errors
    ///
    /// Returns an error if the meta-schema or an external reference cannot be resolved,
    /// or if the bundle would embed an Open API document, which is not a schema.
    ///
    /// # Panics
    ///
    /// This method **must not** be called from within an async runtime if the schema contains
    /// external references that require network requests, or it will panic when attempting to block.
    /// Use `async_options` and its async `bundle` method for async contexts, or run this
    /// in a separate blocking thread via `tokio::task::spawn_blocking`.
    pub fn bundle(&self, schema: &Value) -> Result<Value, referencing::Error> {
        crate::bundler::bundle_with_options(self, schema)
    }

    /// Dereference a JSON Schema by recursively replacing all `$ref` values
    /// with the schemas they point to.
    ///
    /// Circular references are left in place as `$ref` strings.
    ///
    /// # Errors
    ///
    /// Returns an error if the meta-schema, a referenced resource or a `$ref` cannot be resolved,
    /// or if the output is too large or nested too deep.
    ///
    /// # Panics
    ///
    /// This method **must not** be called from within an async runtime if the schema contains
    /// external references that require network requests, or it will panic when attempting to block.
    /// Use `async_options` and its async `dereference` method for async contexts, or run this
    /// in a separate blocking thread via `tokio::task::spawn_blocking`.
    pub fn dereference(&self, schema: &Value) -> Result<Value, referencing::Error> {
        crate::dereferencer::dereference_with_options(self, schema)
    }

    /// The meta-schema validator for `schema`, by the draft and retriever of these options.
    #[doc(hidden)]
    pub fn meta_validator_for(
        &self,
        schema: &Value,
    ) -> Result<MetaValidator<'static>, ValidationError<'static>> {
        match self.draft {
            Some(draft) => Ok(validator_for_draft(draft)),
            None => validator_for_with_retriever(schema, &self.retriever),
        }
    }

    pub(crate) fn draft_for(&self, contents: &Value) -> Result<Draft, referencing::Error> {
        // Preference:
        //  - Explicitly set
        //  - Autodetected (with registry resolution for custom meta-schemas)
        //  - Default
        if let Some(draft) = self.draft {
            Ok(draft)
        } else {
            let default = Draft::default();
            let detected = default.detect(contents);

            // If detected draft is Unknown (custom meta-schema), try to resolve it.
            if detected == Draft::Unknown {
                if let Some(registry) = self.registry {
                    if let Some(meta_schema_uri) = contents
                        .as_object()
                        .and_then(|obj| obj.get("$schema"))
                        .and_then(|s| s.as_str())
                    {
                        return Self::resolve_draft_from_registry(meta_schema_uri, registry);
                    }
                }
            }

            Ok(detected)
        }
    }

    /// Set a retriever to fetch external resources.
    #[must_use]
    pub fn with_retriever(mut self, retriever: impl Retrieve + 'static) -> Self {
        self.retriever = Arc::new(retriever);
        self
    }
    /// Refuse to fetch any reference that is not already in the registry.
    ///
    /// # Examples
    ///
    /// ```rust
    /// use serde_json::json;
    ///
    /// let schema = json!({"$ref": "https://example.com/schema.json"});
    /// assert!(jsonschema::options().offline().build(&schema).is_err());
    /// ```
    #[must_use]
    pub fn offline(mut self) -> Self {
        self.retriever = Arc::new(crate::retriever::OfflineRetriever);
        self
    }
    /// Configure HTTP client options for the built-in HTTP retriever.
    ///
    /// This creates an [`HttpRetriever`](crate::HttpRetriever) with the provided options
    /// and configures it as the retriever for external schemas.
    ///
    /// **Note:** If both `connect_timeout` and `timeout` are set, the `timeout` acts as an
    /// upper bound on the total request time, including connection. If `timeout < connect_timeout`,
    /// the connection may be aborted before the connect timeout is reached.
    ///
    /// # Example
    ///
    /// ```rust,no_run
    /// use std::time::Duration;
    /// use serde_json::json;
    /// use jsonschema::HttpOptions;
    ///
    /// let schema = json!({"$ref": "https://example.com/schema.json"});
    /// let http_options = HttpOptions::new()
    ///     .connect_timeout(Duration::from_secs(10))
    ///     .timeout(Duration::from_secs(30));
    /// let validator = jsonschema::options()
    ///     .with_http_options(&http_options)
    ///     .expect("Failed to create HTTP retriever")
    ///     .build(&schema);
    /// ```
    ///
    /// # Errors
    ///
    /// Returns an error if:
    /// - The certificate file cannot be read
    /// - The certificate is not valid PEM
    /// - The HTTP client cannot be built
    #[cfg(all(feature = "resolve-http", not(target_arch = "wasm32")))]
    pub fn with_http_options(
        self,
        options: &crate::HttpOptions,
    ) -> Result<Self, crate::HttpRetrieverError> {
        let retriever = crate::retriever::HttpRetriever::new(options)?;
        Ok(self.with_retriever(retriever))
    }
    /// Configure the regular expression engine used during validation for keywords like `pattern`
    /// or `patternProperties`.
    ///
    /// The default engine is [fancy-regex](https://docs.rs/fancy-regex), which supports advanced
    /// features (e.g., backreferences, look-around). Be aware that using these may lead to exponential
    /// runtime due to backtracking. For simpler regexes without these features, [regex](https://docs.rs/regex)
    /// provides linear time performance.
    ///
    /// # Example
    ///
    /// ```rust
    /// use serde_json::json;
    /// use jsonschema::PatternOptions;
    ///
    /// let schema = json!({"type": "string"});
    ///
    /// let validator = jsonschema::options()
    ///     .with_pattern_options(
    ///         PatternOptions::fancy_regex()
    ///             .backtrack_limit(20000)
    ///     )
    ///     .build(&schema)
    ///     .expect("A valid schema");
    /// ```
    #[must_use]
    #[allow(clippy::needless_pass_by_value)]
    pub fn with_pattern_options<E>(mut self, options: PatternOptions<E>) -> Self {
        self.pattern_options = options.inner;
        self.pattern_compiler = None;
        self
    }

    /// Compile each distinct `pattern` or `patternProperties` key once per build.
    ///
    /// `compile` receives the original pattern and returns a predicate, or `None` for an invalid
    /// pattern. This replaces [`with_pattern_options`](Self::with_pattern_options). Custom matchers
    /// bypass the shared [`PatternCache`] and leave `format: regex` at its default.
    ///
    /// ```rust
    /// let validator = jsonschema::options()
    ///     .with_pattern_compiler(|pattern| {
    ///         let re = regex::Regex::new(pattern).ok()?;
    ///         Some(move |text: &str| re.is_match(text))
    ///     })
    ///     .build(&serde_json::json!({"pattern": r"^\d+$"}))
    ///     .unwrap();
    /// assert!(validator.is_valid(&serde_json::json!("٣")));
    /// ```
    #[must_use]
    pub fn with_pattern_compiler<C, M>(mut self, compile: C) -> Self
    where
        C: Fn(&str) -> Option<M> + Send + Sync + 'static,
        M: Fn(&str) -> bool + Send + Sync + 'static,
    {
        self.pattern_options = PatternEngineOptions::default();
        self.pattern_compiler = Some(Arc::new(move |pattern| {
            compile(pattern).map(|matcher| CustomMatcher(Arc::new(matcher)))
        }));
        self
    }

    /// Share compiled regular expressions with every other build given the same [`PatternCache`].
    ///
    /// Each build compiles a `pattern` once however often its schema repeats it. Building many
    /// validators whose schemas share patterns compiles each of them once across all builds.
    ///
    /// # Example
    ///
    /// ```rust
    /// use serde_json::json;
    /// use jsonschema::PatternCache;
    ///
    /// let cache = PatternCache::new();
    /// for schema in [json!({"pattern": "^[a-z]+$"}), json!({"items": {"pattern": "^[a-z]+$"}})] {
    ///     let validator = jsonschema::options()
    ///         .with_pattern_cache(cache.clone())
    ///         .build(&schema)
    ///         .expect("A valid schema");
    /// }
    /// ```
    #[must_use]
    pub fn with_pattern_cache(mut self, cache: PatternCache) -> Self {
        self.pattern_cache = Some(cache);
        self
    }

    /// Configure how `format: email` checks addresses.
    ///
    /// # Example
    ///
    /// ```rust
    /// use jsonschema::EmailOptions;
    ///
    /// let schema = serde_json::json!({"format": "email", "type": "string"});
    /// let validator = jsonschema::options()
    ///     .with_email_options(EmailOptions::default())
    ///     .should_validate_formats(true)
    ///     .build(&schema)
    ///     .expect("A valid schema");
    /// ```
    #[must_use]
    #[allow(clippy::needless_pass_by_value)]
    pub fn with_email_options(mut self, options: EmailOptions) -> Self {
        self.email_options = Some(options.inner);
        self
    }
}

#[cfg(feature = "resolve-async")]
impl<F: Json> ValidationOptions<'_, Arc<dyn referencing::AsyncRetrieve>, F> {
    /// Build a JSON Schema validator using the current async options.
    ///
    /// # Errors
    ///
    /// Returns an error if `schema` is invalid for the selected draft or if referenced resources
    /// cannot be retrieved or resolved.
    pub async fn build(&self, schema: &Value) -> Result<Validator<F>, ValidationError<'static>> {
        compiler::build_validator_async(self, schema).await
    }

    /// Build a validator for the schema at the JSON Pointer `pointer` of the resource at `uri`.
    ///
    /// The resource comes from the registry set via [`with_registry`](Self::with_registry), or
    /// from the retriever when no registry holds it, as for an external `$ref`. A relative `uri`
    /// is resolved against [`with_base_uri`](Self::with_base_uri).
    ///
    /// A retrieved Open API document is read as a plain schema. Add it to a registry with
    /// [`OpenApi::document`](crate::OpenApi::document) to have its Schema Objects read as such.
    ///
    /// # Errors
    ///
    /// Returns an error if the resource at `uri` cannot be retrieved, if `pointer` names nothing
    /// or what is not in a Schema Object of an Open API document, or if the schema is invalid for
    /// its draft.
    pub async fn build_at(
        &self,
        uri: &str,
        pointer: &str,
    ) -> Result<Validator<F>, ValidationError<'static>> {
        compiler::build_validator_at_async(self, uri, pointer).await
    }

    /// Refuse to fetch any reference that is not already in the registry.
    #[must_use]
    pub fn offline(mut self) -> Self {
        self.retriever = Arc::new(crate::retriever::OfflineRetriever);
        self
    }

    /// Build a [`ValidatorMap`](crate::ValidatorMap) using async retrieval for external references.
    ///
    /// Async counterpart to [`ValidationOptions::build_map`].
    ///
    /// # Errors
    ///
    /// Returns an error if `schema` is invalid for the selected draft or if referenced
    /// resources cannot be retrieved or resolved.
    pub async fn build_map(
        &self,
        schema: &Value,
    ) -> Result<crate::ValidatorMap<F>, ValidationError<'static>> {
        compiler::build_validator_map_async(self, schema).await
    }

    /// Bundle a JSON Schema using async retrieval for external references.
    ///
    /// Async counterpart to [`ValidationOptions::bundle`].
    ///
    /// # Errors
    ///
    /// Returns an error if the meta-schema or an external reference cannot be resolved,
    /// or if the bundle would embed an Open API document, which is not a schema.
    pub async fn bundle(&self, schema: &Value) -> Result<Value, referencing::Error> {
        crate::bundler::bundle_with_options_async(self, schema).await
    }

    /// Dereference a JSON Schema using async retrieval for external references.
    ///
    /// Async counterpart to [`ValidationOptions::dereference`].
    ///
    /// # Errors
    ///
    /// Returns an error if any `$ref` cannot be resolved, or if the output is too large or nested too deep.
    pub async fn dereference(&self, schema: &Value) -> Result<Value, referencing::Error> {
        crate::dereferencer::dereference_with_options_async(self, schema).await
    }

    #[must_use]
    pub fn with_retriever(mut self, retriever: impl referencing::AsyncRetrieve + 'static) -> Self {
        self.retriever = Arc::new(retriever);
        self
    }
    #[allow(clippy::unused_async, clippy::unused_async_trait_impl)]
    pub(crate) async fn draft_for(&self, contents: &Value) -> Result<Draft, referencing::Error> {
        // Preference:
        //  - Explicitly set
        //  - Autodetected (with registry resolution for custom meta-schemas)
        //  - Default
        if let Some(draft) = self.draft {
            Ok(draft)
        } else {
            let default = Draft::default();
            let detected = default.detect(contents);
            // If detected draft is Unknown (custom meta-schema), try to resolve it.
            if detected == Draft::Unknown {
                if let Some(registry) = self.registry {
                    if let Some(meta_schema_uri) = contents
                        .as_object()
                        .and_then(|obj| obj.get("$schema"))
                        .and_then(|s| s.as_str())
                    {
                        return Self::resolve_draft_from_registry(meta_schema_uri, registry);
                    }
                }
            }
            Ok(detected)
        }
    }
}

impl<R, F: Json> fmt::Debug for ValidationOptions<'_, R, F> {
    fn fmt(&self, fmt: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt.debug_struct("CompilationConfig")
            .field("draft", &self.draft)
            .field("content_media_type", &self.content_media_type_checks.keys())
            .field(
                "content_encoding",
                &self.content_encoding_checks_and_converters.keys(),
            )
            .finish()
    }
}

/// Configuration for how regular expressions are handled in schema keywords like `pattern` and `patternProperties`.
#[derive(Debug, Clone)]
pub struct PatternOptions<E> {
    pub(crate) inner: PatternEngineOptions,
    _marker: PhantomData<E>,
}

#[derive(Debug, Clone, Copy, Hash, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum PatternEngineOptions {
    FancyRegex {
        backtrack_limit: Option<usize>,
        size_limit: Option<usize>,
        dfa_size_limit: Option<usize>,
        syntax: PatternSyntax,
    },
    Regex {
        size_limit: Option<usize>,
        dfa_size_limit: Option<usize>,
        syntax: PatternSyntax,
    },
}

/// The syntax `pattern` and `patternProperties` keys are written in.
#[derive(Debug, Clone, Copy, Default, Hash, PartialEq, Eq, PartialOrd, Ord)]
#[non_exhaustive]
pub enum PatternSyntax {
    /// ECMA 262, translated for the engine.
    #[default]
    Ecma262,
    /// The syntax of the selected engine, [`regex`](https://docs.rs/regex/latest/regex/#syntax)
    /// or [`fancy-regex`](https://docs.rs/fancy-regex/latest/fancy_regex/#syntax). Patterns reach
    /// the engine unchanged.
    Engine,
}

/// Compiled regular expressions shared between validator builds, see
/// [`ValidationOptions::with_pattern_cache`].
///
/// Clones share one cache. It also remembers patterns that failed to compile, so they fail without
/// compiling again. Entries are keyed by pattern and [`PatternOptions`], and live as long as any
/// clone does.
#[derive(Debug, Clone, Default)]
pub struct PatternCache {
    inner: Arc<Mutex<CompiledPatterns>>,
}

/// Compile results by engine options, then by pattern. `Err` records a failed compile.
type CompiledByOptions<R> = AHashMap<PatternEngineOptions, AHashMap<Arc<str>, Result<Arc<R>, ()>>>;

#[derive(Debug, Default)]
struct CompiledPatterns {
    fancy: CompiledByOptions<Compiled<fancy_regex::Regex>>,
    standard: CompiledByOptions<Compiled<regex::Regex>>,
    /// The same for every engine option. `Err` records a pattern that is not a sequence.
    sequences: AHashMap<Arc<str>, Result<Arc<SequenceMatcher<LazyRegex>>, ()>>,
}

impl PatternCache {
    /// Create an empty cache.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, CompiledPatterns> {
        self.inner.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The `fancy-regex` compile of `pattern`, or `None` when it was never compiled.
    pub(crate) fn fancy(
        &self,
        options: PatternEngineOptions,
        pattern: &str,
    ) -> Option<Result<Arc<Compiled<fancy_regex::Regex>>, ()>> {
        self.lock().fancy.get(&options)?.get(pattern).cloned()
    }

    pub(crate) fn insert_fancy(
        &self,
        options: PatternEngineOptions,
        pattern: &str,
        regex: Result<Arc<Compiled<fancy_regex::Regex>>, ()>,
    ) {
        self.lock()
            .fancy
            .entry(options)
            .or_default()
            .insert(Arc::from(pattern), regex);
    }

    /// The `regex` compile of `pattern`, or `None` when it was never compiled.
    pub(crate) fn standard(
        &self,
        options: PatternEngineOptions,
        pattern: &str,
    ) -> Option<Result<Arc<Compiled<regex::Regex>>, ()>> {
        self.lock().standard.get(&options)?.get(pattern).cloned()
    }

    pub(crate) fn insert_standard(
        &self,
        options: PatternEngineOptions,
        pattern: &str,
        regex: Result<Arc<Compiled<regex::Regex>>, ()>,
    ) {
        self.lock()
            .standard
            .entry(options)
            .or_default()
            .insert(Arc::from(pattern), regex);
    }

    /// The sequence compile of `pattern`, or `None` when it was never attempted.
    pub(crate) fn sequence(
        &self,
        pattern: &str,
    ) -> Option<Result<Arc<SequenceMatcher<LazyRegex>>, ()>> {
        self.lock().sequences.get(pattern).cloned()
    }

    pub(crate) fn insert_sequence(
        &self,
        pattern: &str,
        sequence: Result<Arc<SequenceMatcher<LazyRegex>>, ()>,
    ) {
        self.lock().sequences.insert(Arc::from(pattern), sequence);
    }

    /// Engine compiles held, failed ones included.
    #[cfg(test)]
    pub(crate) fn len(&self) -> usize {
        let compiled = self.lock();
        compiled.fancy.values().map(AHashMap::len).sum::<usize>()
            + compiled.standard.values().map(AHashMap::len).sum::<usize>()
    }
}

impl PatternEngineOptions {
    pub(crate) fn translate(self, pattern: &str) -> Result<std::borrow::Cow<'_, str>, ()> {
        match self {
            Self::FancyRegex { .. } => jsonschema_regex::to_rust_regex(pattern),
            Self::Regex { .. } => jsonschema_regex::to_standard_regex(pattern),
        }
    }

    pub(crate) fn has_limits(self) -> bool {
        match self {
            Self::FancyRegex {
                backtrack_limit,
                size_limit,
                dfa_size_limit,
                ..
            } => backtrack_limit.is_some() || size_limit.is_some() || dfa_size_limit.is_some(),
            Self::Regex {
                size_limit,
                dfa_size_limit,
                ..
            } => size_limit.is_some() || dfa_size_limit.is_some(),
        }
    }

    pub(crate) fn syntax(self) -> PatternSyntax {
        match self {
            Self::FancyRegex { syntax, .. } | Self::Regex { syntax, .. } => syntax,
        }
    }
}

/// Marker for using the `fancy-regex` engine that includes advanced features like lookarounds.
pub struct FancyRegex;
/// Marker for using the `regex` engine, that has fewer features than `fancy-regex` but guarantees
/// linear time performance.
pub struct Regex;

impl<E> PatternOptions<E> {
    /// Set the syntax patterns are written in. Default is [`PatternSyntax::Ecma262`].
    #[must_use]
    pub fn syntax(mut self, value: PatternSyntax) -> Self {
        match &mut self.inner {
            PatternEngineOptions::FancyRegex { syntax, .. }
            | PatternEngineOptions::Regex { syntax, .. } => *syntax = value,
        }
        self
    }
}

impl PatternOptions<FancyRegex> {
    /// Create a pattern configuration based on the `fancy-regex` engine.
    #[must_use]
    pub fn fancy_regex() -> PatternOptions<FancyRegex> {
        PatternOptions {
            inner: PatternEngineOptions::FancyRegex {
                backtrack_limit: None,
                size_limit: None,
                dfa_size_limit: None,
                syntax: PatternSyntax::Ecma262,
            },
            _marker: PhantomData,
        }
    }
    /// Limit backtracking steps per match. A match past it has no result, and validation fails
    /// with an error only when the result depends on it.
    ///
    /// Default is `1_000_000`.
    #[must_use]
    pub fn backtrack_limit(mut self, limit: usize) -> Self {
        if let PatternEngineOptions::FancyRegex {
            ref mut backtrack_limit,
            ..
        } = self.inner
        {
            *backtrack_limit = Some(limit);
        }
        self
    }
    /// Set the approximate size limit, in bytes, of the compiled regex.
    #[must_use]
    pub fn size_limit(mut self, limit: usize) -> Self {
        if let PatternEngineOptions::FancyRegex {
            ref mut size_limit, ..
        } = self.inner
        {
            *size_limit = Some(limit);
        }
        self
    }
    /// Set the approximate capacity, in bytes, of the cache of transitions used by the lazy DFA.
    #[must_use]
    pub fn dfa_size_limit(mut self, limit: usize) -> Self {
        if let PatternEngineOptions::FancyRegex {
            ref mut dfa_size_limit,
            ..
        } = self.inner
        {
            *dfa_size_limit = Some(limit);
        }
        self
    }
}

impl PatternOptions<Regex> {
    /// Create a pattern configuration based on the `regex` engine.
    #[must_use]
    pub fn regex() -> PatternOptions<Regex> {
        PatternOptions {
            inner: PatternEngineOptions::Regex {
                size_limit: None,
                dfa_size_limit: None,
                syntax: PatternSyntax::Ecma262,
            },
            _marker: PhantomData,
        }
    }
    /// Set the approximate size limit, in bytes, of the compiled regex.
    #[must_use]
    pub fn size_limit(mut self, limit: usize) -> Self {
        if let PatternEngineOptions::Regex {
            ref mut size_limit, ..
        } = self.inner
        {
            *size_limit = Some(limit);
        }
        self
    }
    /// Set the approximate capacity, in bytes, of the cache of transitions used by the lazy DFA.
    #[must_use]
    pub fn dfa_size_limit(mut self, limit: usize) -> Self {
        if let PatternEngineOptions::Regex {
            ref mut dfa_size_limit,
            ..
        } = self.inner
        {
            *dfa_size_limit = Some(limit);
        }
        self
    }
}

impl Default for PatternEngineOptions {
    fn default() -> Self {
        PatternEngineOptions::FancyRegex {
            backtrack_limit: None,
            size_limit: None,
            dfa_size_limit: None,
            syntax: PatternSyntax::Ecma262,
        }
    }
}

/// Options for `format: email`, such as rejecting addresses without a top-level domain like
/// `missing@domain`.
///
/// # Example
///
/// ```rust
/// use jsonschema::EmailOptions;
/// use serde_json::json;
///
/// let schema = json!({"format": "email", "type": "string"});
/// let validator = jsonschema::options()
///     .with_email_options(
///         EmailOptions::default()
///             .with_required_tld()
///             .without_display_text()
///     )
///     .should_validate_formats(true)
///     .build(&schema)
///     .expect("A valid schema");
///
/// // Stricter validation rejects addresses without TLD
/// assert!(!validator.is_valid(&json!("user@localhost")));
/// // And rejects display text
/// assert!(!validator.is_valid(&json!("Name <user@example.com>")));
/// // But accepts valid emails with TLD
/// assert!(validator.is_valid(&json!("user@example.com")));
/// ```
#[derive(Debug, Clone, Default)]
pub struct EmailOptions {
    pub(crate) inner: EmailAddressOptions,
}

impl EmailOptions {
    /// Set the minimum number of domain segments an accepted address has.
    ///
    /// # Example
    ///
    /// ```rust
    /// use jsonschema::EmailOptions;
    /// use serde_json::json;
    ///
    /// let schema = json!({"format": "email", "type": "string"});
    /// let validator = jsonschema::options()
    ///     .with_email_options(EmailOptions::default().with_minimum_sub_domains(3))
    ///     .should_validate_formats(true)
    ///     .build(&schema)
    ///     .expect("A valid schema");
    ///
    /// // Requires 3+ domain segments
    /// assert!(!validator.is_valid(&json!("user@example.com")));
    /// assert!(validator.is_valid(&json!("user@sub.example.com")));
    /// ```
    #[must_use]
    pub const fn with_minimum_sub_domains(mut self, min: usize) -> Self {
        self.inner = self.inner.with_minimum_sub_domains(min);
        self
    }

    /// Set the minimum number of domain segments to zero, allowing single-segment domains like "localhost".
    ///
    /// # Example
    ///
    /// ```rust
    /// use jsonschema::EmailOptions;
    /// use serde_json::json;
    ///
    /// let schema = json!({"format": "email", "type": "string"});
    /// let validator = jsonschema::options()
    ///     .with_email_options(EmailOptions::default().with_no_minimum_sub_domains())
    ///     .should_validate_formats(true)
    ///     .build(&schema)
    ///     .expect("A valid schema");
    ///
    /// // Allows single-segment domains
    /// assert!(validator.is_valid(&json!("user@localhost")));
    /// assert!(validator.is_valid(&json!("user@example.com")));
    /// ```
    #[must_use]
    pub const fn with_no_minimum_sub_domains(mut self) -> Self {
        self.inner = self.inner.with_no_minimum_sub_domains();
        self
    }

    /// Require a domain name with a top-level domain (TLD).
    ///
    /// This sets the minimum number of domain segments to two: `user@example.com` passes,
    /// `user@localhost` does not.
    ///
    /// # Example
    ///
    /// ```rust
    /// use jsonschema::EmailOptions;
    /// use serde_json::json;
    ///
    /// let schema = json!({"format": "email", "type": "string"});
    /// let validator = jsonschema::options()
    ///     .with_email_options(EmailOptions::default().with_required_tld())
    ///     .should_validate_formats(true)
    ///     .build(&schema)
    ///     .expect("A valid schema");
    ///
    /// // Requires TLD
    /// assert!(!validator.is_valid(&json!("user@localhost")));
    /// assert!(validator.is_valid(&json!("user@example.com")));
    /// ```
    #[must_use]
    pub const fn with_required_tld(mut self) -> Self {
        self.inner = self.inner.with_required_tld();
        self
    }

    /// Allow domain literals (e.g., `email@[127.0.0.1]` or `email@[IPv6:2001:db8::1]`).
    ///
    /// This is enabled by default.
    ///
    /// # Example
    ///
    /// ```rust
    /// use jsonschema::EmailOptions;
    /// use serde_json::json;
    ///
    /// let schema = json!({"format": "email", "type": "string"});
    /// let validator = jsonschema::options()
    ///     .with_email_options(EmailOptions::default().with_domain_literal())
    ///     .should_validate_formats(true)
    ///     .build(&schema)
    ///     .expect("A valid schema");
    ///
    /// // Domain literals are allowed
    /// assert!(validator.is_valid(&json!("email@[127.0.0.1]")));
    /// assert!(validator.is_valid(&json!("user@example.com")));
    /// ```
    #[must_use]
    pub const fn with_domain_literal(mut self) -> Self {
        self.inner = self.inner.with_domain_literal();
        self
    }

    /// Disallow domain literals, requiring regular domain names only.
    ///
    /// # Example
    ///
    /// ```rust
    /// use jsonschema::EmailOptions;
    /// use serde_json::json;
    ///
    /// let schema = json!({"format": "email", "type": "string"});
    /// let validator = jsonschema::options()
    ///     .with_email_options(EmailOptions::default().without_domain_literal())
    ///     .should_validate_formats(true)
    ///     .build(&schema)
    ///     .expect("A valid schema");
    ///
    /// // Domain literals are rejected
    /// assert!(!validator.is_valid(&json!("email@[127.0.0.1]")));
    /// assert!(validator.is_valid(&json!("user@example.com")));
    /// ```
    #[must_use]
    pub const fn without_domain_literal(mut self) -> Self {
        self.inner = self.inner.without_domain_literal();
        self
    }

    /// Allow display text (e.g., `Simon <simon@example.com>`).
    ///
    /// This is enabled by default.
    ///
    /// # Example
    ///
    /// ```rust
    /// use jsonschema::EmailOptions;
    /// use serde_json::json;
    ///
    /// let schema = json!({"format": "email", "type": "string"});
    /// let validator = jsonschema::options()
    ///     .with_email_options(EmailOptions::default().with_display_text())
    ///     .should_validate_formats(true)
    ///     .build(&schema)
    ///     .expect("A valid schema");
    ///
    /// // Display text is allowed
    /// assert!(validator.is_valid(&json!("Simon <simon@example.com>")));
    /// assert!(validator.is_valid(&json!("simon@example.com")));
    /// ```
    #[must_use]
    pub const fn with_display_text(mut self) -> Self {
        self.inner = self.inner.with_display_text();
        self
    }

    /// Disallow display text, requiring plain email addresses only.
    ///
    /// # Example
    ///
    /// ```rust
    /// use jsonschema::EmailOptions;
    /// use serde_json::json;
    ///
    /// let schema = json!({"format": "email", "type": "string"});
    /// let validator = jsonschema::options()
    ///     .with_email_options(EmailOptions::default().without_display_text())
    ///     .should_validate_formats(true)
    ///     .build(&schema)
    ///     .expect("A valid schema");
    ///
    /// // Display text is rejected
    /// assert!(!validator.is_valid(&json!("Simon <simon@example.com>")));
    /// assert!(validator.is_valid(&json!("simon@example.com")));
    /// ```
    #[must_use]
    pub const fn without_display_text(mut self) -> Self {
        self.inner = self.inner.without_display_text();
        self
    }
}

impl From<EmailAddressOptions> for EmailOptions {
    fn from(options: EmailAddressOptions) -> Self {
        Self { inner: options }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use referencing::{Registry, Resource, Retrieve, Uri};
    use serde_json::{json, Number, Value};
    use std::{collections::HashMap, sync::Mutex};
    use test_case::{test_case, test_matrix};

    fn custom(s: &str) -> bool {
        s.ends_with("42!")
    }

    // An explicit `with_draft` replaces the declared `$schema`, so the vocabularies must come
    // from the draft actually in use, not from the declaration it overrides.
    #[test_case("http://json-schema.org/draft-04/schema#", Draft::Draft202012)]
    #[test_case("http://json-schema.org/draft-06/schema#", Draft::Draft202012)]
    #[test_case("http://json-schema.org/draft-07/schema#", Draft::Draft202012)]
    #[test_case("https://json-schema.org/draft/2019-09/schema", Draft::Draft202012)]
    #[test_case("http://json-schema.org/draft-04/schema#", Draft::Draft201909)]
    #[test_case("http://json-schema.org/draft-06/schema#", Draft::Draft201909)]
    #[test_case("http://json-schema.org/draft-07/schema#", Draft::Draft201909)]
    fn test_explicit_draft_keeps_keywords(declared: &str, forced: Draft) {
        let schema = json!({"$schema": declared, "type": "string", "minLength": 5});
        let validator = crate::options()
            .with_draft(forced)
            .build(&schema)
            .expect("a valid schema");
        assert!(!validator.is_valid(&json!(42)));
        assert!(!validator.is_valid(&json!("ab")));
        assert!(validator.is_valid(&json!("abcde")));
    }

    #[test_case(Draft::Draft7, "duration", false; "a format the draft does not carry")]
    #[test_case(Draft::Draft201909, "duration", true; "a format the draft carries")]
    #[test_case(Draft::Draft4, "json-pointer", false; "a pointer format below the draft that added it")]
    #[test_case(Draft::Draft202012, "date-time", true; "a format every draft carries")]
    #[test_case(Draft::Draft4, "hostname", true; "the draft 4 hostname check")]
    #[test_case(Draft::Draft202012, "unix-time", false; "a name no check answers to")]
    fn test_known_builtin_format(draft: Draft, name: &str, known: bool) {
        assert_eq!(crate::options().is_known_format(draft, name), known);
    }

    #[test]
    fn test_a_registered_format_is_known() {
        let options = crate::options().with_format("ends-with-42", custom);
        assert!(options.is_known_format(Draft::Draft202012, "ends-with-42"));
        assert!(!crate::options().is_known_format(Draft::Draft202012, "ends-with-42"));
    }

    #[cfg(feature = "idna")]
    #[test]
    fn test_an_international_format_is_known_with_its_feature() {
        assert!(crate::options().is_known_format(Draft::Draft7, "idn-email"));
    }

    #[cfg(not(feature = "idna"))]
    #[test]
    fn test_an_international_format_is_unknown_without_its_feature() {
        assert!(!crate::options().is_known_format(Draft::Draft7, "idn-email"));
    }

    #[test_case(Draft::Draft7, "duration", false; "a format the draft does not carry")]
    #[test_case(Draft::Draft7, "uuid", false; "a format added after the draft")]
    #[test_case(Draft::Draft202012, "duration", true; "a format the draft carries")]
    #[test_case(Draft::Draft202012, "uuid", true; "a format added by the draft")]
    fn test_known_formats_follow_the_draft(draft: Draft, name: &str, listed: bool) {
        assert_eq!(
            crate::options().known_formats(draft).contains(&name),
            listed
        );
    }

    #[test]
    fn test_known_formats_are_sorted_unique_and_known() {
        const CANDIDATES: [&str; 19] = [
            "date",
            "date-time",
            "duration",
            "email",
            "hostname",
            "idn-email",
            "idn-hostname",
            "ipv4",
            "ipv6",
            "iri",
            "iri-reference",
            "json-pointer",
            "regex",
            "relative-json-pointer",
            "time",
            "uri",
            "uri-reference",
            "uri-template",
            "uuid",
        ];
        for draft in [
            Draft::Draft4,
            Draft::Draft6,
            Draft::Draft7,
            Draft::Draft201909,
            Draft::Draft202012,
        ] {
            let options = crate::options();
            let names = options.known_formats(draft);
            assert!(
                names.windows(2).all(|pair| pair[0] < pair[1]),
                "{draft:?}: {names:?} is not sorted and unique"
            );
            assert_eq!(names.iter().filter(|name| **name == "hostname").count(), 1);
            for name in &names {
                assert!(options.is_known_format(draft, name), "{draft:?}: {name}");
            }
            for name in CANDIDATES {
                assert_eq!(
                    names.contains(&name),
                    options.is_known_format(draft, name),
                    "{draft:?}: {name}"
                );
            }
        }
    }

    #[test]
    fn test_a_registered_format_is_listed() {
        let options = crate::options().with_format("ends-with-42", custom);
        assert!(options
            .known_formats(Draft::Draft202012)
            .contains(&"ends-with-42"));
        assert!(!crate::options()
            .known_formats(Draft::Draft202012)
            .contains(&"ends-with-42"));
    }

    #[cfg(feature = "idna")]
    #[test]
    fn test_the_international_formats_are_listed_with_their_feature() {
        let options = crate::options();
        let names = options.known_formats(Draft::Draft202012);
        assert!(names.contains(&"idn-hostname"));
        assert!(names.contains(&"idn-email"));
    }

    #[test]
    fn test_offline_refuses_remote_references() {
        let schema = json!({"$ref": "https://example.com/schema.json"});
        let error = crate::options()
            .offline()
            .build(&schema)
            .expect_err("must refuse to fetch");
        assert_eq!(
            error.to_string(),
            "Resource 'https://example.com/schema.json' is not present in a registry \
             and retrieving it failed: Retrieval is disabled, cannot fetch \
             https://example.com/schema.json"
        );
    }

    #[test_matrix([Draft::Draft7, Draft::Draft201909, Draft::Draft202012], ["then", "else"])]
    fn test_offline_ignores_branches_without_if(draft: Draft, keyword: &str) {
        let schema = json!({(keyword): {"$ref": "https://example.invalid/schema"}});
        let validator = crate::options()
            .with_draft(draft)
            .offline()
            .build(&schema)
            .unwrap();
        assert!(validator.is_valid(&json!(0)));
    }

    #[test_matrix([Draft::Draft7, Draft::Draft201909, Draft::Draft202012], ["then", "else"])]
    fn test_offline_bundle_dereference_and_map_ignore_branches_without_if(
        draft: Draft,
        keyword: &str,
    ) {
        let schema = json!({(keyword): {"$ref": "https://example.invalid/schema"}});
        let options = crate::options().with_draft(draft).offline();
        assert_eq!(options.bundle(&schema).unwrap(), schema);
        assert_eq!(options.dereference(&schema).unwrap(), schema);
        assert!(options.build_map(&schema).unwrap()["#"].is_valid(&json!(0)));
    }

    #[test_case(true, "then")]
    #[test_case(false, "else")]
    fn test_offline_refuses_remote_references_in_conditional_branches(
        condition: bool,
        keyword: &str,
    ) {
        let uri = "https://example.invalid/schema";
        let schema = json!({"if": condition, (keyword): {"$ref": uri}});
        let error = crate::options().offline().build(&schema).unwrap_err();
        assert_eq!(
            error.to_string(),
            format!(
                "Resource '{uri}' is not present in a registry and retrieving it failed: \
                 Retrieval is disabled, cannot fetch {uri}"
            )
        );
    }

    #[test]
    fn test_offline_ignores_branches_below_pointer_target() {
        let schema = json!({
            "$ref": "#/then",
            "then": {"type": "integer", "else": {"$ref": "https://example.invalid/schema"}}
        });
        let validator = crate::options().offline().build(&schema).unwrap();
        assert!(validator.is_valid(&json!(0)));
        assert!(!validator.is_valid(&json!("string")));
    }

    #[test_case("child/", json!({"$id": "child/"}), "https://example.invalid/child/dependency")]
    #[test_case("#branch", json!({"$anchor": "branch"}), "https://example.invalid/dependency")]
    #[test_case("https://example.invalid/root#/then", json!({}), "https://example.invalid/dependency")]
    #[test_case("#/then", json!({}), "https://example.invalid/dependency")]
    fn test_reference_can_select_an_ignored_branch(reference: &str, mut branch: Value, uri: &str) {
        branch["allOf"] = json!([{"$ref": "dependency"}]);
        let mut schema = json!({"$id": "https://example.invalid/root"});
        schema["then"] = branch;
        let validator = crate::options().offline().build(&schema).unwrap();
        assert!(validator.is_valid(&json!("string")));

        schema["$ref"] = json!(reference);
        let retriever = RecordingRetriever::default();
        let validator = crate::options()
            .with_retriever(retriever.clone())
            .build(&schema)
            .unwrap();
        assert_eq!(retriever.retrieved(), [uri]);
        assert!(validator.is_valid(&json!(0)));
    }

    #[test_case("#/then", json!({}))]
    #[test_case("#branch", json!({"$anchor": "branch"}))]
    fn test_bundle_keeps_references_of_a_selected_ignored_branch(
        reference: &str,
        mut branch: Value,
    ) {
        let uri = "https://example.invalid/dependency";
        branch["allOf"] = json!([{"$ref": "dependency"}]);
        let schema =
            json!({"$id": "https://example.invalid/root", "$ref": reference, "then": branch});
        let options = crate::options()
            .with_retriever(RecordingRetriever::serving(uri, json!({"type": "integer"})));
        let bundled = options.bundle(&schema).unwrap();
        assert_eq!(
            bundled["$defs"],
            json!({(uri): {"$id": uri, "type": "integer"}})
        );
        let dereferenced = options.dereference(&schema).unwrap();
        let validator = crate::options().offline().build(&dereferenced).unwrap();
        assert!(validator.is_valid(&json!(0)));
        assert!(!validator.is_valid(&json!("string")));
    }

    #[test]
    fn test_dynamic_reference_can_select_an_ignored_branch() {
        let schema = json!({
            "$id": "https://example.invalid/root",
            "$dynamicRef": "#branch",
            "then": {"$dynamicAnchor": "branch", "allOf": [{"$ref": "dependency"}]}
        });
        let retriever = RecordingRetriever::default();
        let validator = crate::options()
            .with_retriever(retriever.clone())
            .build(&schema)
            .unwrap();
        assert_eq!(
            retriever.retrieved(),
            ["https://example.invalid/dependency"]
        );
        assert!(validator.is_valid(&json!(0)));
    }

    #[test_case(
        json!({"$dynamicRef": "dependency"}),
        &["https://example.invalid/dependency"];
        "document"
    )]
    #[test_case(
        json!({"$dynamicRef": "dependency#/$defs/node"}),
        &["https://example.invalid/dependency"];
        "pointer in a document"
    )]
    #[test_case(
        json!({"$dynamicRef": "dependency#node"}),
        &["https://example.invalid/dependency"];
        "dynamic anchor in a document"
    )]
    #[test_case(
        json!({"$dynamicRef": "#/x-parts/number", "x-parts": {"number": {"$ref": "dependency"}}}),
        &["https://example.invalid/dependency"];
        "local target below an unknown keyword"
    )]
    #[test_case(
        json!({"allOf": [{"$ref": "#/x-parts/number"}], "x-parts": {"number": {"$dynamicRef": "dependency"}}}),
        &["https://example.invalid/dependency"];
        "in the target of a local reference"
    )]
    #[test_case(
        json!({"$dynamicRef": "#/then", "then": {"$ref": "dependency"}}),
        &["https://example.invalid/dependency"];
        "local target in a branch without if"
    )]
    // `$dynamicRef` is not a keyword before 2020-12
    #[test_case(
        json!({"$schema": "https://json-schema.org/draft/2019-09/schema", "$dynamicRef": "dependency", "type": "integer"}),
        &[];
        "draft 2019-09"
    )]
    fn test_dynamic_reference_retrieval(mut schema: Value, expected: &[&str]) {
        schema["$id"] = json!("https://example.invalid/root");
        let retriever = RecordingRetriever::serving(
            "https://example.invalid/dependency",
            json!({"type": "integer", "$defs": {"node": {"$dynamicAnchor": "node", "type": "integer"}}}),
        );
        let validator = crate::options()
            .with_retriever(retriever.clone())
            .build(&schema)
            .expect("Validator should build");
        assert_eq!(retriever.retrieved(), expected);
        assert!(validator.is_valid(&json!(0)));
        assert!(!validator.is_valid(&json!("string")));
    }

    #[test_case("https://json-schema.org/draft/2020-12/schema"; "absolute")]
    #[test_case("/draft/2020-12/schema"; "relative")]
    fn test_dynamic_reference_to_a_bundled_meta_schema(reference: &str) {
        let schema = json!({"$id": "https://json-schema.org/custom", "$dynamicRef": reference});
        let retriever = RecordingRetriever::default();
        let validator = crate::options()
            .with_retriever(retriever.clone())
            .build(&schema)
            .expect("Validator should build");
        assert_eq!(retriever.retrieved(), Vec::<String>::new());
        assert!(validator.is_valid(&json!({"type": "string"})));
        assert!(!validator.is_valid(&json!({"type": "unknown"})));
    }

    // A schema nested deeper than the crawl recursion limit, with `$ref` at the bottom.
    fn nested_reference(depth: usize, reference: &str) -> Value {
        let mut schema = json!({"$ref": reference});
        for _ in 0..depth {
            schema = json!({"properties": {"nested": schema}});
        }
        schema
    }

    #[test_case(
        json!({"then": {"$ref": "dependency"}}),
        &["https://example.invalid/document"];
        "ignored branch"
    )]
    #[test_case(
        json!({"then": nested_reference(150, "dependency")}),
        &["https://example.invalid/document"];
        "deeply nested ignored branch"
    )]
    #[test_case(
        json!({"$ref": "#/then", "then": {"$ref": "dependency"}}),
        &["https://example.invalid/document", "https://example.invalid/dependency"];
        "referenced branch"
    )]
    fn test_retrieved_document_with_branch_without_if(document: Value, expected: &[&str]) {
        let retriever = RecordingRetriever::serving("https://example.invalid/document", document);
        let schema = json!({"$ref": "https://example.invalid/document"});
        let validator = crate::options()
            .with_retriever(retriever.clone())
            .build(&schema)
            .unwrap();
        assert_eq!(retriever.retrieved(), expected);
        assert!(validator.is_valid(&json!(0)));
    }

    // `$dynamicAnchor` is not a keyword before 2020-12, so it does not select the branch.
    #[test]
    fn test_offline_ignores_dynamic_anchor_before_2020_12() {
        let schema = json!({
            "$schema": "https://json-schema.org/draft/2019-09/schema",
            "then": {
                "$anchor": "branch",
                "$dynamicAnchor": "branch",
                "$ref": "https://example.invalid/schema"
            }
        });
        let validator = crate::options().offline().build(&schema).unwrap();
        assert!(validator.is_valid(&json!(0)));
    }

    const ROOT_DRAFTS: [(Draft, &str); 5] = [
        (Draft::Draft4, "http://json-schema.org/draft-04/schema#"),
        (Draft::Draft6, "http://json-schema.org/draft-06/schema#"),
        (Draft::Draft7, "http://json-schema.org/draft-07/schema#"),
        (
            Draft::Draft201909,
            "https://json-schema.org/draft/2019-09/schema",
        ),
        (
            Draft::Draft202012,
            "https://json-schema.org/draft/2020-12/schema",
        ),
    ];

    // Every root draft, set with `with_draft`, declared with `$schema`, or left to the default
    fn meta_schema_reference_roots(target: &str) -> Vec<(Option<Draft>, Value)> {
        let mut roots = vec![(None, json!({"$ref": target}))];
        for (draft, uri) in ROOT_DRAFTS {
            roots.push((Some(draft), json!({"$ref": target})));
            roots.push((None, json!({"$schema": uri, "$ref": target})));
        }
        roots
    }

    #[test_case("http://json-schema.org/draft-04/schema#")]
    #[test_case("http://json-schema.org/draft-06/schema#")]
    #[test_case("http://json-schema.org/draft-07/schema#")]
    #[test_case("https://json-schema.org/draft/2019-09/schema")]
    #[test_case("https://json-schema.org/draft/2019-09/meta/validation")]
    #[test_case("https://json-schema.org/draft/2020-12/schema")]
    #[test_case("https://json-schema.org/draft/2020-12/meta/validation")]
    fn test_bundled_meta_schema_reference_resolves(target: &str) {
        for (draft, schema) in meta_schema_reference_roots(target) {
            for offline in [false, true] {
                let mut options = crate::options();
                if let Some(draft) = draft {
                    options = options.with_draft(draft);
                }
                if offline {
                    options = options.offline();
                }
                let validator = options.build(&schema).unwrap_or_else(|error| {
                    panic!("{schema} (draft {draft:?}, offline {offline}): {error}")
                });
                assert!(validator.is_valid(&json!({"type": "string"})));
                assert!(!validator.is_valid(&json!({"type": 12})));
            }
        }
    }

    #[test_case(
        "http://json-schema.org/draft-03/schema#",
        "http://json-schema.org/draft-03/schema"
    )]
    #[test_case(
        "http://json-schema.org/draft-07/hyper-schema#",
        "http://json-schema.org/draft-07/hyper-schema"
    )]
    #[test_case(
        "https://json-schema.org/draft/2020-12/output/schema",
        "https://json-schema.org/draft/2020-12/output/schema"
    )]
    #[test_case(
        "https://json-schema.org/draft/next/schema",
        "https://json-schema.org/draft/next/schema"
    )]
    #[test_case(
        "https://json-schema.org/draft/2019-09/meta/format-annotation",
        "https://json-schema.org/draft/2019-09/meta/format-annotation"
    )]
    fn test_offline_refuses_unbundled_meta_schema_reference(target: &str, uri: &str) {
        let error = crate::options()
            .offline()
            .build(&json!({"$ref": target}))
            .expect_err("must refuse to fetch");
        assert_eq!(
            error.to_string(),
            format!(
                "Resource '{uri}' is not present in a registry and retrieving it failed: \
                 Retrieval is disabled, cannot fetch {uri}"
            )
        );
    }

    // The `$ref` sits in a registry resource, prepared under its own draft
    #[test_case(
        Draft::Draft202012,
        "https://example.com/meta",
        "http://json-schema.org/draft-04/schema#"
    )]
    #[test_case(
        Draft::Draft202012,
        "https://example.com/meta",
        "https://json-schema.org/draft/2019-09/meta/validation"
    )]
    #[test_case(
        Draft::Draft7,
        "https://example.com/meta",
        "https://json-schema.org/draft/2020-12/schema"
    )]
    #[test_case(Draft::Draft7, "https://json-schema.org/draft/2020-12/alias", "schema"; "relative reference")]
    #[test_case(Draft::Draft7, "https://json-schema.org/draft/2020-12/schema", "meta/validation"; "replaced bundled meta-schema")]
    fn test_bundled_meta_schema_reference_resolves_with_registry(
        registry_draft: Draft,
        uri: &str,
        target: &str,
    ) {
        let registry = Registry::new()
            .draft(registry_draft)
            .add(uri, json!({"$ref": target}))
            .expect("a valid URI")
            .prepare()
            .expect("a valid registry");
        for (draft, schema) in meta_schema_reference_roots(uri) {
            let mut options = crate::options().with_registry(&registry).offline();
            if let Some(draft) = draft {
                options = options.with_draft(draft);
            }
            let validator = options
                .build(&schema)
                .unwrap_or_else(|error| panic!("{schema} (draft {draft:?}): {error}"));
            assert!(validator.is_valid(&json!({"type": "string"})));
            assert!(!validator.is_valid(&json!({"type": 12})));
        }
    }

    #[test_case(Draft::Draft7, "https://json-schema.org/draft/2020-12/schema")]
    #[test_case(Draft::Draft202012, "http://json-schema.org/draft-07/schema#")]
    fn test_bundled_meta_schema_reference_resolves_in_validator_map(draft: Draft, target: &str) {
        let schema = json!({"properties": {"meta": {"$ref": target}}});
        let map = crate::options()
            .with_draft(draft)
            .offline()
            .build_map(&schema)
            .expect("a valid schema");
        let validator = map.get("#/properties/meta").expect("a subschema");
        assert!(validator.is_valid(&json!({"type": "string"})));
        assert!(!validator.is_valid(&json!({"type": 12})));
    }

    #[cfg(all(feature = "resolve-async", not(target_family = "wasm")))]
    #[tokio::test]
    async fn test_async_offline_refuses_remote_references() {
        let schema = json!({"$ref": "https://example.com/schema.json"});
        let error = crate::async_options()
            .offline()
            .build(&schema)
            .await
            .expect_err("must refuse to fetch");
        assert_eq!(
            error.to_string(),
            "Resource 'https://example.com/schema.json' is not present in a registry \
             and retrieving it failed: Retrieval is disabled, cannot fetch \
             https://example.com/schema.json"
        );
    }

    #[cfg(all(feature = "resolve-async", not(target_family = "wasm")))]
    #[tokio::test]
    async fn test_async_offline_ignores_branches_without_if() {
        let schema = json!({
            "then": {"$ref": "https://example.invalid/then"},
            "else": {"$ref": "https://example.invalid/else"}
        });
        let validator = crate::async_options()
            .offline()
            .build(&schema)
            .await
            .unwrap();
        assert!(validator.is_valid(&json!(0)));
    }

    #[test_case("user@example.com", true ; "with a top-level domain")]
    #[test_case("user@localhost", false ; "without a top-level domain")]
    fn email_options_from_email_address_options(email: &str, expected: bool) {
        let options = EmailOptions::from(EmailAddressOptions::default().with_required_tld());
        let validator = crate::options()
            .with_email_options(options)
            .should_validate_formats(true)
            .build(&json!({"format": "email"}))
            .expect("Valid schema");
        assert_eq!(validator.is_valid(&json!(email)), expected);
    }

    #[test]
    fn custom_format() {
        let schema = json!({"type": "string", "format": "custom"});
        let validator = crate::options()
            .with_format("custom", custom)
            .should_validate_formats(true)
            .build(&schema)
            .expect("Valid schema");
        assert!(!validator.is_valid(&json!("foo")));
        assert!(validator.is_valid(&json!("foo42!")));
    }

    fn int32(number: &Number) -> bool {
        number
            .as_i64()
            .is_some_and(|value| i32::try_from(value).is_ok())
    }

    #[test_case(&json!(42), true ; "integer in range")]
    #[test_case(&json!(2_147_483_648_i64), false ; "integer out of range")]
    #[test_case(&json!(1.5), false ; "fraction")]
    #[test_case(&json!("text"), true ; "string")]
    #[test_case(&json!([2_147_483_648_i64]), true ; "array")]
    fn number_format(instance: &Value, valid: bool) {
        let validator = crate::options()
            .with_number_format("int32", int32)
            .should_validate_formats(true)
            .build(&json!({"format": "int32"}))
            .expect("Valid schema");
        assert_eq!(validator.is_valid(instance), valid);
        assert_eq!(validator.validate(instance).is_ok(), valid);
        assert_eq!(validator.iter_errors(instance).next().is_none(), valid);
        assert_eq!(validator.evaluate(instance).flag().valid, valid);
    }

    #[test]
    fn number_format_error() {
        let validator = crate::options()
            .with_number_format("int32", int32)
            .should_validate_formats(true)
            .build(&json!({"format": "int32"}))
            .expect("Valid schema");
        let instance = json!(2_147_483_648_i64);
        let error = validator.validate(&instance).expect_err("Out of range");
        assert_eq!(error.to_string(), r#"2147483648 is not a "int32""#);
    }

    #[test]
    fn with_registry() {
        let registry = Registry::new()
            .add("urn:name-schema", json!({"type": "string"}))
            .expect("Invalid URI")
            .prepare()
            .expect("Registry should prepare");
        let schema = json!({
            "properties": {
                "name": { "$ref": "urn:name-schema" }
            }
        });
        let validator = crate::options()
            .with_registry(&registry)
            .build(&schema)
            .expect("Invalid schema");
        assert!(validator.is_valid(&json!({ "name": "Valid String" })));
        assert!(!validator.is_valid(&json!({ "name": 123 })));
    }

    struct InlineOnlyRetriever;

    impl Retrieve for InlineOnlyRetriever {
        fn retrieve(
            &self,
            uri: &Uri<String>,
        ) -> Result<Value, Box<dyn std::error::Error + Send + Sync>> {
            if uri.as_str() == "https://example.com/string.json" {
                Ok(json!({"type": "string"}))
            } else {
                Err(format!("unexpected retrieval for {}", uri.as_str()).into())
            }
        }
    }

    #[derive(Clone, Default)]
    struct RecordingRetriever {
        retrieved: Arc<Mutex<Vec<String>>>,
        documents: Arc<HashMap<String, Value>>,
    }

    impl RecordingRetriever {
        fn serving(uri: &str, document: Value) -> Self {
            Self {
                documents: Arc::new(HashMap::from([(uri.to_string(), document)])),
                ..Self::default()
            }
        }

        fn retrieved(&self) -> Vec<String> {
            self.retrieved.lock().expect("Lock is poisoned").clone()
        }
    }

    impl Retrieve for RecordingRetriever {
        fn retrieve(
            &self,
            uri: &Uri<String>,
        ) -> Result<Value, Box<dyn std::error::Error + Send + Sync>> {
            self.retrieved
                .lock()
                .expect("Lock is poisoned")
                .push(uri.as_str().to_string());
            Ok(self.documents.get(uri.as_str()).cloned().unwrap_or_else(
                || json!({"$schema": "https://json-schema.org/draft/2020-12/schema"}),
            ))
        }
    }

    // A fixed draft makes the `$schema` URI irrelevant, so it is never fetched.
    #[test_case(Some(Draft::Draft4), &[])]
    #[test_case(Some(Draft::Draft6), &[])]
    #[test_case(Some(Draft::Draft7), &[])]
    #[test_case(Some(Draft::Draft201909), &[])]
    #[test_case(Some(Draft::Draft202012), &[])]
    #[test_case(None, &["https://example.com/dialect"])]
    fn explicit_draft_does_not_retrieve_unknown_meta_schema(
        draft: Option<Draft>,
        expected: &[&str],
    ) {
        let schema = json!({"$schema": "https://example.com/dialect", "type": "string"});
        let retriever = RecordingRetriever::default();
        let mut options = crate::options().with_retriever(retriever.clone());
        if let Some(draft) = draft {
            options = options.with_draft(draft);
        }
        let validator = options.build(&schema).expect("Validator should build");
        assert_eq!(retriever.retrieved(), expected);
        assert!(validator.is_valid(&json!("foo")));
        assert!(!validator.is_valid(&json!(1)));
    }

    #[cfg(all(feature = "resolve-async", not(target_family = "wasm")))]
    #[async_trait::async_trait]
    impl referencing::AsyncRetrieve for RecordingRetriever {
        async fn retrieve(
            &self,
            uri: &Uri<String>,
        ) -> Result<Value, Box<dyn std::error::Error + Send + Sync>> {
            Retrieve::retrieve(self, uri)
        }
    }

    #[cfg(all(feature = "resolve-async", not(target_family = "wasm")))]
    #[test_case(Some(Draft::Draft202012), &[])]
    #[test_case(None, &["https://example.com/dialect"])]
    #[tokio::test]
    async fn async_explicit_draft_does_not_retrieve_unknown_meta_schema(
        draft: Option<Draft>,
        expected: &[&str],
    ) {
        let schema = json!({"$schema": "https://example.com/dialect", "type": "string"});
        let retriever = RecordingRetriever::default();
        let mut options = crate::async_options().with_retriever(retriever.clone());
        if let Some(draft) = draft {
            options = options.with_draft(draft);
        }
        let validator = options
            .build(&schema)
            .await
            .expect("Validator should build");
        assert_eq!(retriever.retrieved(), expected);
        assert!(validator.is_valid(&json!("foo")));
        assert!(!validator.is_valid(&json!(1)));
    }

    // Relative references resolve against the base URI set before the retriever.
    #[cfg(all(feature = "resolve-async", not(target_family = "wasm")))]
    #[tokio::test]
    async fn async_with_retriever_keeps_base_uri() {
        let retriever = RecordingRetriever::default();
        crate::async_options()
            .with_base_uri("https://example.com/root/")
            .with_retriever(retriever.clone())
            .build(&json!({"$ref": "other.json"}))
            .await
            .expect("Validator should build");
        assert_eq!(
            retriever.retrieved(),
            ["https://example.com/root/other.json"]
        );
    }

    // A meta-schema already in the registry still supplies the vocabularies.
    #[test]
    fn explicit_draft_uses_registered_meta_schema_vocabularies() {
        let registry = Registry::new()
            .add(
                "https://example.com/dialect",
                json!({
                    "$schema": "https://json-schema.org/draft/2020-12/schema",
                    "$vocabulary": {
                        "https://json-schema.org/draft/2020-12/vocab/core": true,
                        "https://json-schema.org/draft/2020-12/vocab/applicator": true
                    }
                }),
            )
            .expect("Invalid URI")
            .prepare()
            .expect("Registry should prepare");
        let schema = json!({"$schema": "https://example.com/dialect", "minimum": 10});
        let retriever = RecordingRetriever::default();
        let validator = crate::options()
            .with_draft(Draft::Draft202012)
            .with_registry(&registry)
            .with_retriever(retriever.clone())
            .build(&schema)
            .expect("Validator should build");
        assert_eq!(retriever.retrieved(), Vec::<String>::new());
        assert!(validator.is_valid(&json!(1)));
    }

    #[test]
    fn with_registry_uses_validation_options_retriever_for_inline_only_refs() {
        let shared = Registry::new().prepare().expect("Registry should prepare");
        let schema = json!({"$ref": "https://example.com/string.json"});
        let validator = crate::options()
            .with_registry(&shared)
            .with_retriever(InlineOnlyRetriever)
            .build(&schema)
            .expect("Validator should build using the options retriever");

        assert!(validator.is_valid(&json!("Valid String")));
        assert!(!validator.is_valid(&json!(123)));
    }

    #[test]
    fn test_fancy_regex_options_builder() {
        let options = PatternOptions::fancy_regex()
            .backtrack_limit(1_000_000)
            .size_limit(10_000)
            .dfa_size_limit(5000);

        if let PatternEngineOptions::FancyRegex {
            backtrack_limit,
            size_limit,
            dfa_size_limit,
            ..
        } = options.inner
        {
            assert_eq!(backtrack_limit, Some(1_000_000));
            assert_eq!(size_limit, Some(10_000));
            assert_eq!(dfa_size_limit, Some(5000));
        } else {
            panic!("Expected FancyRegex variant");
        }
    }

    #[test]
    fn debug_lists_custom_content_checks() {
        let options = crate::options()
            .with_draft(Draft::Draft7)
            .with_content_media_type("application/x-a", |content: &str| content == "a");
        assert_eq!(
            format!("{options:?}"),
            "CompilationConfig { draft: Some(Draft7), content_media_type: [\"application/x-a\"], content_encoding: [] }"
        );
    }

    #[test]
    #[should_panic(expected = "Draft::Unknown is internal-only and cannot be explicitly set")]
    fn with_draft_rejects_unknown() {
        let _options = crate::options().with_draft(Draft::Unknown);
    }

    #[test]
    fn test_regex_options_builder() {
        let options = PatternOptions::regex()
            .size_limit(20_000)
            .dfa_size_limit(8000);

        if let PatternEngineOptions::Regex {
            size_limit,
            dfa_size_limit,
            ..
        } = options.inner
        {
            assert_eq!(size_limit, Some(20_000));
            assert_eq!(dfa_size_limit, Some(8000));
        } else {
            panic!("Expected Regex variant");
        }
    }

    #[test]
    fn test_validate_against_definition() {
        let root_schema = json!({
            "$id": "https://example.com/root",
            "definitions": {
                "User": {
                    "type": "object",
                    "properties": {
                        "name": {"type": "string"},
                        "age": {"type": "integer", "minimum": 0}
                    },
                    "required": ["name"]
                },
                "Product": {
                    "type": "object",
                    "properties": {
                        "id": {"type": "integer"},
                        "title": {"type": "string"}
                    },
                    "required": ["id", "title"]
                }
            }
        });

        let user_schema = json!({"$ref": "https://example.com/root#/definitions/User"});

        let registry = Registry::new()
            .add(
                "https://example.com/root",
                Resource::from_contents(root_schema),
            )
            .unwrap()
            .prepare()
            .unwrap();
        let validator = crate::options()
            .with_registry(&registry)
            .build(&user_schema)
            .expect("Valid schema");

        assert!(validator.is_valid(&json!({"name": "Alice", "age": 30})));
        assert!(validator.is_valid(&json!({"name": "Bob"})));

        // Invalid: missing required field
        assert!(!validator.is_valid(&json!({"age": 25})));

        // Invalid: wrong type for age
        assert!(!validator.is_valid(&json!({"name": "Charlie", "age": "thirty"})));
    }
}
