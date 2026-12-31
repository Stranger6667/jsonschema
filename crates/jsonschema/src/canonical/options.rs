//! Configuration and entry points for canonicalization.

use std::{
    cmp::Ordering,
    collections::{btree_map, BTreeMap, BTreeSet, VecDeque},
    convert::Infallible,
    iter, slice,
    sync::{Arc, Mutex, OnceLock},
};

use ahash::{AHashMap, AHashSet};
use referencing::{Draft, OpenApi, Registry, Resolver, Retrieve, Uri};
use serde_json::Value;

use crate::{
    canonical::{
        always_valid::{self, AlwaysValid},
        context::{
            CanonicalizationContext, CheckedValues, Dialect, FormatSettings, IntegerRule,
            SharedRegexes,
        },
        draft4, emptiness,
        ir::{RawJson, RawReason, Schema, SchemaKind},
        keywords,
        parse::{
            self,
            branches::Explainer,
            schema_objects::{self, SchemaRoot},
            Assumptions, ParseOutput, Pruning, Seed,
        },
        ref_merge,
        schema::CanonicalSchema,
        CanonicalizationError, DefinitionMap, ROOT_DEFINITION_KEY,
    },
    compiler::{
        formats_are_assertions_by_default, normalize_base_uri, resolve_base_uri,
        validate_before_registry, validate_schema, MetaSchemaCheck, SchemaScan,
    },
    options::{PatternEngineOptions, PatternOptions},
};

/// Build a [`CanonicalizeOptions`] for configurable canonicalization.
#[must_use]
pub fn options() -> CanonicalizeOptions<'static> {
    CanonicalizeOptions::default()
}

/// Why a subschema accepts no value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UnsatisfiableReason {
    /// Written as `false`.
    Literal,
    /// One part accepts no value by itself. A part that is a subschema has its own entry under its
    /// pointer.
    Empty(Cause),
    /// Each part accepts some value; no value satisfies all of them together.
    Conflict(Vec<Cause>),
}

/// One keyword group of a schema object, or one of its subschemas.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Cause {
    /// JSON Pointer of the schema object holding `keywords`, or of the subschema itself.
    pub pointer: String,
    /// The group's keywords that constrain values at `pointer`, such as `minimum` and `maximum`;
    /// empty for a whole subschema.
    pub keywords: Vec<String>,
}

impl Cause {
    /// Whether what it names accepts every value.
    fn accepts_all(&self, always_valid: &AlwaysValid) -> bool {
        if self.keywords.is_empty() {
            return always_valid.subschemas.contains(&self.pointer);
        }
        self.keywords.iter().all(|keyword| {
            always_valid
                .keywords
                .contains(&format!("{}/{keyword}", self.pointer))
        })
    }

    /// Leave out the keywords in `accepting`, which accept every value, but for one that a keyword
    /// left here says nothing without.
    fn leave_out(&mut self, accepting: &BTreeSet<String>) {
        let (accepting, constraining): (Vec<_>, Vec<_>) = self
            .keywords
            .iter()
            .partition(|keyword| accepting.contains(&format!("{}/{keyword}", self.pointer)));
        if accepting.is_empty() || constraining.is_empty() {
            return;
        }
        let needed: Vec<_> = constraining
            .iter()
            .filter_map(|keyword| keywords::needed_by(keyword))
            .collect();
        self.keywords = self
            .keywords
            .iter()
            .filter(|keyword| constraining.contains(keyword) || needed.contains(&keyword.as_str()))
            .cloned()
            .collect();
    }
}

/// Configurable canonicalization entry point. Construct via [`options`].
#[derive(Default)]
pub struct CanonicalizeOptions<'r> {
    registry: Option<&'r Registry<'r>>,
    retriever: Option<Arc<dyn Retrieve>>,
    base_uri: Option<String>,
    pattern_options: PatternEngineOptions,
    draft: Option<Draft>,
    validate_formats: Option<bool>,
    formats: FormatSettings,
}

impl<'r> CanonicalizeOptions<'r> {
    /// Use a pre-built [`Registry`] for dialect and `$ref` resolution.
    #[must_use]
    pub fn with_registry(mut self, registry: &'r Registry<'r>) -> Self {
        self.registry = Some(registry);
        self
    }

    /// Fetch external resources that are not present in the registry.
    #[must_use]
    pub fn with_retriever(mut self, retriever: impl Retrieve + 'static) -> Self {
        self.retriever = Some(Arc::new(retriever));
        self
    }

    /// Refuse to fetch any reference that is not already in the registry.
    #[must_use]
    pub fn offline(mut self) -> Self {
        self.retriever = Some(Arc::new(crate::retriever::OfflineRetriever));
        self
    }

    /// Use this URI as the base for resolving relative references in the root schema.
    ///
    /// The root `$id` is resolved against it, so an absolute one replaces it.
    #[must_use]
    pub fn with_base_uri(mut self, base_uri: impl Into<String>) -> Self {
        self.base_uri = Some(base_uri.into());
        self
    }

    /// Use this draft for canonicalization, overriding `$schema` detection.
    #[must_use]
    pub fn with_draft(mut self, draft: Draft) -> Self {
        self.draft = Some(draft);
        self
    }

    /// Set whether canonicalization treats `format` as a validation assertion.
    ///
    /// Left unset, it follows the draft default (Draft 4/6/7 assert known formats; 2019-09/2020-12 annotate).
    /// Asserting lets incompatible format intersections like `date`/`uuid` collapse to `false`.
    #[must_use]
    pub fn should_validate_formats(mut self, enabled: bool) -> Self {
        self.validate_formats = Some(enabled);
        self
    }

    /// Set whether a `format` without a built-in check asserts nothing. Off by default.
    ///
    /// Left off, a custom check may reject any string under such a format, so a comparison that
    /// depends on one stays undecided. Turn it on when nothing checks those formats.
    #[must_use]
    pub fn should_ignore_unknown_formats(mut self, enabled: bool) -> Self {
        self.formats.ignores_unknown = enabled;
        self
    }

    /// Name a `format` that a check of your own reads strings of, one registered with
    /// [`ValidationOptions::with_format`](crate::ValidationOptions::with_format).
    ///
    /// The check may reject any string, so what depends on it stays undecided, also with
    /// [`should_ignore_unknown_formats`](Self::should_ignore_unknown_formats) on. It replaces the
    /// built-in check of that name. A schema whose canonical form has no place for the check, such
    /// as one with a `const` beside it, is kept as
    /// [`CanonicalKind::Raw`](crate::canonical::CanonicalKind::Raw).
    ///
    /// ```
    /// use jsonschema::canonical::options;
    /// use serde_json::json;
    ///
    /// let document = json!({
    ///     "properties": {"id": {"format": "snowflake"}, "color": {"format": "color"}}
    /// });
    /// let found = options()
    ///     .should_validate_formats(true)
    ///     .should_ignore_unknown_formats(true)
    ///     .with_custom_format("snowflake")
    ///     .prepare(&document)?
    ///     .always_valid();
    /// assert!(found.keywords.iter().eq(["/properties/color/format"]));
    /// # Ok::<(), Box<dyn std::error::Error>>(())
    /// ```
    #[must_use]
    pub fn with_custom_format(mut self, name: impl Into<String>) -> Self {
        self.formats.add_custom(name.into(), CheckedValues::Strings);
        self
    }

    /// Name a `format` that a check of your own reads numbers of, one registered with
    /// [`ValidationOptions::with_number_format`](crate::ValidationOptions::with_number_format).
    ///
    /// The check may reject any number, and a canonical form has no place for that: a schema with
    /// the format on numbers is kept as [`CanonicalKind::Raw`](crate::canonical::CanonicalKind::Raw).
    #[must_use]
    pub fn with_custom_number_format(mut self, name: impl Into<String>) -> Self {
        self.formats.add_custom(name.into(), CheckedValues::Numbers);
        self
    }

    /// Select the regular-expression engine used for `pattern` compilation and membership.
    #[must_use]
    #[allow(clippy::needless_pass_by_value)]
    pub fn with_pattern_options<E>(mut self, options: PatternOptions<E>) -> Self {
        self.pattern_options = options.inner;
        self
    }

    /// Run canonicalization with the configured options.
    ///
    /// # Errors
    ///
    /// Same as [`crate::canonicalize`].
    pub fn canonicalize(self, value: &Value) -> Result<CanonicalSchema, CanonicalizationError> {
        self.prepare(value)?.canonicalize()
    }

    /// Prepare `value` for canonicalizing its subschemas.
    ///
    /// The document decides the draft, the base URI and what `#` means, so a subschema selected
    /// from a prepared document resolves its references as it does in place. Resolving the draft,
    /// validating the document and indexing it depends only on the document, so preparing once
    /// pays for it once however many subschemas are then selected.
    ///
    /// # Examples
    ///
    /// ```
    /// use jsonschema::canonical::options;
    /// use serde_json::json;
    ///
    /// let document = json!({
    ///     "$defs": {
    ///         "Named": {"type": "object", "required": ["name"]},
    ///         "Pet": {"allOf": [
    ///             {"$ref": "#/$defs/Named"},
    ///             {"properties": {"age": {"type": "integer", "minimum": 0}}}
    ///         ]}
    ///     }
    /// });
    ///
    /// let prepared = options().prepare(&document)?;
    /// assert_eq!(
    ///     prepared.canonicalize_at("/$defs/Pet")?.to_json_schema(),
    ///     json!({
    ///         "$schema": "https://json-schema.org/draft/2020-12/schema",
    ///         "type": "object",
    ///         "properties": {"age": {"type": "integer", "minimum": 0}},
    ///         "required": ["name"]
    ///     })
    /// );
    /// # Ok::<(), Box<dyn std::error::Error>>(())
    /// ```
    ///
    /// # Errors
    ///
    /// Same as [`canonicalize`](Self::canonicalize), for the document itself. A value that breaks only
    /// a `format` of the meta-schema, such as an invalid `pattern`, is reported by the methods of the
    /// prepared document that return an error.
    pub fn prepare<'a>(
        self,
        value: &'a Value,
    ) -> Result<PreparedDocument<'a>, CanonicalizationError>
    where
        'r: 'a,
    {
        prepare(value, &self)
    }

    /// Index an Open API document, to canonicalize any number of its Schema Objects.
    ///
    /// A reference to an `$id` or `$anchor` declared in one of its Schema Objects resolves.
    ///
    /// ```
    /// use jsonschema::canonical::{options, Containment};
    /// use serde_json::json;
    ///
    /// let document = json!({
    ///     "openapi": "3.1.0",
    ///     "components": {"schemas": {
    ///         "Name": {"$anchor": "name", "type": "string"},
    ///         "User": {"properties": {"name": {"$ref": "#name"}}}
    ///     }}
    /// });
    /// let prepared = options()
    ///     .with_base_uri("https://example.com/openapi.json")
    ///     .prepare_openapi(&document)?;
    /// let user = prepared.canonicalize_at("/components/schemas/User")?;
    /// let expected = jsonschema::canonicalize(&json!({"properties": {"name": {"type": "string"}}}))?;
    /// assert!(matches!(user.covers(&expected)?, Containment::Yes));
    /// # Ok::<(), Box<dyn std::error::Error>>(())
    /// ```
    ///
    /// # Errors
    ///
    /// [`CanonicalizationError::InvalidSchemaType`] when `document` is not an object, and the
    /// errors of [`canonicalize`](Self::canonicalize) about references.
    pub fn prepare_openapi<'a>(
        self,
        document: &'a Value,
    ) -> Result<PreparedOpenApi<'a>, CanonicalizationError>
    where
        'r: 'a,
    {
        prepare_openapi(document, &self)
    }
}

/// An Open API document indexed once, ready to canonicalize any number of its Schema Objects.
///
/// Built by [`CanonicalizeOptions::prepare_openapi`].
pub struct PreparedOpenApi<'a> {
    document: PreparedDocument<'a>,
}

/// What to find out about the subschemas that accept no value.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Explain {
    Subschemas,
    /// Also why the branches of an `anyOf` or `oneOf` fail.
    Branches,
}

/// The subschemas of a document that accept no value, by pointer.
#[derive(Default)]
struct Report {
    reasons: BTreeMap<String, UnsatisfiableReason>,
    /// Why the branches behind a reason fail, by the pointer of the branch.
    branches: BTreeMap<String, BTreeMap<String, UnsatisfiableReason>>,
}

impl Report {
    /// Whether a reason names enough to be left with one when a part of it accepts every value.
    fn may_name_accepting(&self) -> bool {
        let branches = self.branches.values().flat_map(BTreeMap::values);
        self.reasons
            .values()
            .chain(branches)
            .any(|reason| match reason {
                UnsatisfiableReason::Literal => false,
                UnsatisfiableReason::Empty(cause) => cause.keywords.len() > 1,
                UnsatisfiableReason::Conflict(causes) => {
                    causes.len() > 2 || causes.iter().any(|cause| cause.keywords.len() > 1)
                }
            })
    }

    /// Add the subschemas that only `other` reports.
    fn add(&mut self, mut other: Report) {
        for (pointer, reason) in other.reasons {
            if let btree_map::Entry::Vacant(entry) = self.reasons.entry(pointer) {
                if let Some(branches) = other.branches.remove(entry.key()) {
                    self.branches.insert(entry.key().clone(), branches);
                }
                entry.insert(reason);
            }
        }
    }

    /// Leave the causes and keywords that accept every value out of the reasons.
    fn leave_out(&mut self, always_valid: &AlwaysValid) {
        let branches = self.branches.values_mut().flat_map(BTreeMap::values_mut);
        for reason in self.reasons.values_mut().chain(branches) {
            match reason {
                UnsatisfiableReason::Literal => {}
                UnsatisfiableReason::Empty(cause) => cause.leave_out(&always_valid.keywords),
                UnsatisfiableReason::Conflict(causes) => {
                    causes.retain(|cause| !cause.accepts_all(always_valid));
                    debug_assert!(
                        !causes.is_empty(),
                        "some part of a conflict rejects a value"
                    );
                    for cause in causes.iter_mut() {
                        cause.leave_out(&always_valid.keywords);
                    }
                    // The others accept every value, so the one left accepts none.
                    if let [cause] = causes.as_slice() {
                        *reason = UnsatisfiableReason::Empty(cause.clone());
                    }
                }
            }
        }
    }
}

/// A schema in a Schema Object, with where it resolves its references from and its draft.
struct SchemaObject<'v> {
    schema: &'v Value,
    resource: Option<(Resolver<'v>, Draft)>,
}

impl PreparedOpenApi<'_> {
    fn registry(&self) -> (&Registry<'_>, &Uri<String>) {
        let (registry, base_uri) = self
            .document
            .resolution
            .as_ref()
            .expect("an Open API document is prepared with a registry");
        (registry, base_uri)
    }

    /// Canonicalize the schema at `pointer`, in the document's context.
    ///
    /// # Errors
    ///
    /// Same as [`crate::canonicalize`], plus [`CanonicalizationError::PointerNotFound`] when
    /// `pointer` names nothing and [`CanonicalizationError::OutsideSchemaObjects`] when it names
    /// what is not in a Schema Object.
    pub fn canonicalize_at(&self, pointer: &str) -> Result<CanonicalSchema, CanonicalizationError> {
        let SchemaObject { schema, resource } = self.schema_object(pointer)?;
        self.document.reduce(schema, resource)
    }

    /// The valid schema at `pointer`, which leads to a Schema Object or into one.
    fn schema_object(&self, pointer: &str) -> Result<SchemaObject<'_>, CanonicalizationError> {
        let target = referencing::pointer(self.document.document, pointer)
            .ok_or_else(|| CanonicalizationError::PointerNotFound(pointer.to_string()))?;
        if !OpenApi::document(self.document.document).has_schema_object_at(pointer) {
            return Err(CanonicalizationError::OutsideSchemaObjects(
                pointer.to_string(),
            ));
        }
        if !(target.is_boolean() || target.is_object()) {
            return Err(CanonicalizationError::InvalidSchemaType(target.to_string()));
        }
        let resource = self.document.resource_of(pointer, target);
        let draft = resource
            .as_ref()
            .map_or(self.document.draft, |(_, draft)| *draft);
        let (registry, _) = self.registry();
        validate_schema(draft, target, self.document.format_assertion, registry)?;
        Ok(SchemaObject {
            schema: target,
            resource,
        })
    }

    /// The subschemas in Schema Objects that accept no value, by pointer from the document root,
    /// each with why.
    ///
    /// A pointer left out is not proven satisfiable. A Schema Object left out as a whole is one with
    /// an unmodeled construct or one that [`canonicalize_at`](Self::canonicalize_at) fails on.
    ///
    /// ```
    /// use jsonschema::canonical::options;
    /// use serde_json::json;
    ///
    /// let document = json!({
    ///     "openapi": "3.1.0",
    ///     "components": {"schemas": {
    ///         "Name": {"type": "string"},
    ///         "User": {"properties": {
    ///             "name": {"$ref": "#/components/schemas/Name", "type": "integer"}
    ///         }}
    ///     }}
    /// });
    /// let prepared = options().prepare_openapi(&document)?;
    /// assert_eq!(
    ///     prepared.unsatisfiable().keys().collect::<Vec<_>>(),
    ///     ["/components/schemas/User/properties/name"]
    /// );
    /// # Ok::<(), Box<dyn std::error::Error>>(())
    /// ```
    #[must_use]
    pub fn unsatisfiable(&self) -> BTreeMap<String, UnsatisfiableReason> {
        self.report(Explain::Subschemas).reasons
    }

    /// Why the branches of an `anyOf` or `oneOf` fail, for the subschemas in Schema Objects that
    /// accept no value because of one.
    ///
    /// Same as [`PreparedDocument::unsatisfiable_branches`], with pointers from the document root.
    #[must_use]
    pub fn unsatisfiable_branches(
        &self,
    ) -> BTreeMap<String, BTreeMap<String, UnsatisfiableReason>> {
        self.report(Explain::Branches).branches
    }

    fn report(&self, explain: Explain) -> Report {
        let (registry, base_uri) = self.registry();
        let resolver = registry.resolver(base_uri.clone());
        let roots = self.schema_roots(&resolver);
        let Ok(report) = self.document.report_under::<Infallible>(
            &roots,
            &resolver,
            explain,
            |context, assumptions, _| {
                Ok(schema_objects::parse_schemas(
                    self.document.document,
                    &roots,
                    context,
                    &resolver,
                    assumptions,
                ))
            },
        );
        report
    }

    /// Every valid Schema Object. `resolver` is at the base URI of the document.
    fn schema_roots<'v>(&'v self, resolver: &Resolver<'v>) -> Vec<SchemaRoot<'v>> {
        OpenApi::document(self.document.document)
            .schema_objects()
            .filter_map(|(pointer, _)| {
                let SchemaObject { schema, resource } = self.schema_object(&pointer).ok()?;
                let (resolver, draft) =
                    resource.unwrap_or_else(|| (resolver.clone(), self.document.draft));
                Some(SchemaRoot {
                    pointer,
                    schema,
                    resolver,
                    draft,
                })
            })
            .collect()
    }

    /// A resolver for references written in the document, at its base URI.
    ///
    /// # Panics
    ///
    /// Never: an Open API document is always prepared with a registry.
    #[must_use]
    pub fn resolver(&self) -> Resolver<'_> {
        let (registry, base_uri) = self.registry();
        registry.resolver(base_uri.clone())
    }

    /// The subschemas and keywords of its Schema Objects that accept every value.
    ///
    /// Same as [`PreparedDocument::always_valid`], for every Schema Object of the document. The
    /// Schema Objects are not validated: a malformed keyword is not listed, and neither is a schema
    /// whose verdict depends on one.
    #[must_use]
    pub fn always_valid(&self) -> AlwaysValid {
        let roots: Vec<_> = OpenApi::document(self.document.document)
            .schema_objects()
            .filter_map(|(pointer, schema)| {
                let (resolver, draft) = self.document.resource_of(&pointer, schema)?;
                Some(SchemaRoot {
                    pointer,
                    schema,
                    resolver,
                    draft,
                })
            })
            .collect();
        self.document.always_valid_under(&roots)
    }
}

/// A document indexed once, ready to canonicalize any number of its subschemas.
///
/// Built by [`CanonicalizeOptions::prepare`].
pub struct PreparedDocument<'a> {
    document: &'a Value,
    draft: Draft,
    pattern_options: PatternEngineOptions,
    validate_formats: bool,
    /// What the caller said about asserting `format`, if anything.
    format_assertion: Option<bool>,
    formats: FormatSettings,
    // `None` when the draft is unknown: nothing resolves, and every selection stays verbatim.
    resolution: Option<(Registry<'a>, Uri<String>)>,
    /// Whether the document breaks a `format` of its meta-schema and nothing else.
    has_invalid_format: bool,
    regexes: SharedRegexes,
    /// The definition bodies the reads of this document have parsed so far, which its later reads
    /// reuse. Grown out of those reads, so a document read once pays nothing for it.
    seed: Mutex<Option<Arc<Seed>>>,
    /// The address of every node of the document, which tells a definition written inside it from
    /// a retrieved one whatever subschema a read selects.
    nodes: OnceLock<AHashSet<usize>>,
}

impl<'a> PreparedDocument<'a> {
    fn new(
        document: &'a Value,
        draft: Draft,
        options: &CanonicalizeOptions<'_>,
        resolution: Option<(Registry<'a>, Uri<String>)>,
    ) -> Self {
        Self {
            document,
            draft,
            pattern_options: options.pattern_options,
            validate_formats: options
                .validate_formats
                .unwrap_or_else(|| formats_are_assertions_by_default(draft)),
            format_assertion: options.validate_formats,
            formats: options.formats.clone(),
            resolution,
            has_invalid_format: false,
            regexes: SharedRegexes::default(),
            seed: Mutex::new(None),
            nodes: OnceLock::new(),
        }
    }
}

impl PreparedDocument<'_> {
    fn context(&self) -> CanonicalizationContext {
        CanonicalizationContext::new(self.draft, self.pattern_options, self.validate_formats)
            .asserting_formats_as_told(self.format_assertion)
            .reading_formats(self.formats.clone())
            .sharing_regexes(Arc::clone(&self.regexes))
    }

    /// A context for reading a schema of this document out of a resource written in `draft`.
    fn selecting(&self, draft: Option<Draft>) -> CanonicalizationContext {
        match draft {
            Some(draft) => self.context().selecting_from(draft),
            None => self.context(),
        }
    }

    /// The error of a document that breaks a `format` of its meta-schema.
    fn check_formats(&self) -> Result<(), CanonicalizationError> {
        if let (true, Some((registry, _))) = (self.has_invalid_format, &self.resolution) {
            validate_schema(self.draft, self.document, self.format_assertion, registry)?;
        }
        Ok(())
    }

    /// The draft the document was read under.
    #[must_use]
    pub fn draft(&self) -> Draft {
        self.draft
    }

    /// Canonicalize the document itself.
    ///
    /// # Errors
    ///
    /// Same as [`crate::canonicalize`].
    pub fn canonicalize(&self) -> Result<CanonicalSchema, CanonicalizationError> {
        self.check_formats()?;
        self.reduce(self.document, None)
    }

    /// Canonicalize the subschema at `pointer`, in the document's context.
    ///
    /// # Errors
    ///
    /// Same as [`crate::canonicalize`], plus [`CanonicalizationError::PointerNotFound`] when
    /// `pointer` names nothing.
    pub fn canonicalize_at(&self, pointer: &str) -> Result<CanonicalSchema, CanonicalizationError> {
        self.check_formats()?;
        let target = referencing::pointer(self.document, pointer)
            .ok_or_else(|| CanonicalizationError::PointerNotFound(pointer.to_string()))?;
        match target {
            Value::Bool(_) | Value::Object(_) => {
                self.reduce(target, self.resource_of(pointer, target))
            }
            other @ (Value::Null | Value::Number(_) | Value::String(_) | Value::Array(_)) => {
                Err(CanonicalizationError::InvalidSchemaType(other.to_string()))
            }
        }
    }

    /// The subschemas and keywords that accept every value.
    ///
    /// A pointer left out is not proven to reject a value. A reference that leads nowhere and an
    /// invalid pattern only leave out what depends on them, and a document of an unknown draft
    /// lists nothing.
    ///
    /// ```
    /// use jsonschema::canonical::options;
    /// use serde_json::json;
    ///
    /// let document = json!({
    ///     "type": "object",
    ///     "properties": {"name": {"type": "string", "minLength": 0}, "extra": {}}
    /// });
    /// let found = options().prepare(&document)?.always_valid();
    ///
    /// assert!(found.keywords.iter().eq(["/properties/name/minLength"]));
    /// assert!(found.subschemas.iter().eq(["/properties/extra"]));
    /// # Ok::<(), Box<dyn std::error::Error>>(())
    /// ```
    #[must_use]
    pub fn always_valid(&self) -> AlwaysValid {
        let Some((registry, base_uri)) = &self.resolution else {
            return AlwaysValid::default();
        };
        let root = self.root(registry.resolver(base_uri.clone()));
        self.always_valid_under(&[root])
    }

    fn always_valid_under(&self, roots: &[SchemaRoot<'_>]) -> AlwaysValid {
        always_valid::find(roots, &|draft| self.selecting(Some(draft)))
    }

    /// The document as a schema. `resolver` is at its base URI.
    fn root<'v>(&'v self, resolver: Resolver<'v>) -> SchemaRoot<'v> {
        SchemaRoot {
            pointer: String::new(),
            schema: self.document,
            resolver,
            draft: self.draft,
        }
    }

    /// Where `target`, the schema at `pointer`, resolves its references from, and the draft of the
    /// resource it belongs to. A resource embedded in the document has its own of both.
    fn resource_of(&self, pointer: &str, target: &Value) -> Option<(Resolver<'_>, Draft)> {
        let (registry, base_uri) = self.resolution.as_ref()?;
        let fragment = format!(
            "#{}",
            percent_encoding::utf8_percent_encode(pointer, POINTER_IN_FRAGMENT)
        );
        let (found, resolver, draft) = registry
            .resolver(base_uri.clone())
            .lookup(&fragment)
            .ok()?
            .into_inner();
        std::ptr::eq(found, target).then_some((resolver, draft))
    }

    /// The subschemas that accept no value, by pointer, each with why.
    ///
    /// A pointer left out is not proven satisfiable: an unmodeled document reports nothing, like
    /// [`Satisfiability::Unknown`](crate::canonical::Satisfiability).
    ///
    /// # Errors
    ///
    /// Same as [`crate::canonicalize`], for the document itself.
    pub fn unsatisfiable(
        &self,
    ) -> Result<BTreeMap<String, UnsatisfiableReason>, CanonicalizationError> {
        Ok(self.report(Explain::Subschemas)?.reasons)
    }

    /// Why the branches of an `anyOf` or `oneOf` fail, for the subschemas that accept no value
    /// because of one.
    ///
    /// The outer key is the pointer of the subschema, as [`unsatisfiable`](Self::unsatisfiable)
    /// reports it, and the inner one the pointer of the branch, with those of the unions inside a
    /// branch beside it. [`UnsatisfiableReason::Conflict`] names what in the branch conflicts with
    /// the schema around it. [`UnsatisfiableReason::Empty`] naming the branch itself means the branch
    /// accepts no value anywhere and has its own entry in [`unsatisfiable`](Self::unsatisfiable).
    ///
    /// A branch left out is not proven to fail. Those of a `oneOf` may accept the same values, which
    /// leaves none that exactly one branch accepts.
    ///
    /// ```
    /// use jsonschema::canonical::{options, UnsatisfiableReason};
    /// use serde_json::json;
    ///
    /// let document = json!({"type": "string", "anyOf": [{"type": "integer"}, {"type": "null"}]});
    /// let branches = options().prepare(&document)?.unsatisfiable_branches()?;
    /// let UnsatisfiableReason::Conflict(causes) = &branches[""]["/anyOf/0"] else {
    ///     panic!("the branch accepts integers by itself");
    /// };
    /// assert_eq!(causes[0].pointer, "");
    /// assert_eq!(causes[1].pointer, "/anyOf/0");
    /// # Ok::<(), Box<dyn std::error::Error>>(())
    /// ```
    ///
    /// # Errors
    ///
    /// Same as [`unsatisfiable`](Self::unsatisfiable).
    pub fn unsatisfiable_branches(
        &self,
    ) -> Result<BTreeMap<String, BTreeMap<String, UnsatisfiableReason>>, CanonicalizationError>
    {
        Ok(self.report(Explain::Branches)?.branches)
    }

    fn report(&self, explain: Explain) -> Result<Report, CanonicalizationError> {
        self.check_formats()?;
        let Some((registry, base_uri)) = &self.resolution else {
            return Ok(Report::default());
        };
        let resolver = registry.resolver(base_uri.clone());
        let root = self.root(resolver.clone());
        self.report_under(
            &[root],
            &resolver,
            explain,
            |context, assumptions, pruning| {
                parse::parse_tracking_nodes(self.document, context, &resolver, assumptions, pruning)
            },
        )
    }

    /// What is reported of the subschemas under `roots`, as `parse` reads them.
    fn report_under<'v, E>(
        &'v self,
        roots: &[SchemaRoot<'v>],
        resolver: &Resolver<'v>,
        explain: Explain,
        parse: impl Fn(
            &CanonicalizationContext,
            &Assumptions,
            Pruning,
        ) -> Result<Option<ParseOutput>, E>,
    ) -> Result<Report, E> {
        let nothing = Assumptions::default();
        let mut context = self.context();
        let Some(mut parsed) = parse(&context, &nothing, Pruning::Prune)? else {
            return Ok(Report::default());
        };
        // A Draft 4 resource may accept `1.0` alone, which the document's own rule reads as
        // nothing.
        if parsed.reads_draft4_under_a_later_draft {
            context = self
                .context()
                .reading_integers(IntegerRule::WrittenWithoutFraction);
            let Some(reread) = parse(&context, &nothing, Pruning::Prune)? else {
                return Ok(Report::default());
            };
            parsed = reread;
        }
        // A recursive definition may accept nothing only because of the references back to it.
        let proofs_context = context.fresh();
        let resolved = emptiness::resolve_definitions(&parsed, nothing, |assumptions, pruning| {
            parse(&proofs_context, assumptions, pruning)
        })?;
        let mut report = Self::report_of(&mut parsed, roots, resolver, explain, &context);
        let settled = match resolved.simplified {
            Some(mut simplified) => {
                report.add(Self::report_of(
                    &mut simplified,
                    roots,
                    resolver,
                    explain,
                    &context.fresh(),
                ));
                simplified
            }
            None => parsed,
        };
        // Or only once the bodies it reads are merged, as `canonicalize` reads them. Merging closes
        // no cycle, so a document without one has nothing more to resolve.
        let may_have_cycles =
            settled.has_references && resolved.order.as_ref().is_none_or(|order| order.has_cycles);
        let merged = if may_have_cycles {
            ref_merge::resolve_merged(
                settled,
                resolved.order,
                resolved.assumptions,
                &proofs_context,
                |assumptions, pruning| parse(&proofs_context, assumptions, pruning),
            )?
            .resolved
        } else {
            None
        };
        if let Some(mut resolved) = merged {
            report.add(Self::report_of(
                &mut resolved,
                roots,
                resolver,
                explain,
                &context.fresh(),
            ));
        }
        if report.may_name_accepting() {
            report.leave_out(&self.always_valid_under(roots));
        }
        Ok(report)
    }

    /// What `parsed` says of the subschemas under `roots`.
    fn report_of<'v>(
        parsed: &mut ParseOutput,
        roots: &[SchemaRoot<'v>],
        resolver: &Resolver<'v>,
        explain: Explain,
        context: &CanonicalizationContext,
    ) -> Report {
        let schemas: Vec<&Value> = roots.iter().map(|root| root.schema).collect();
        if explain == Explain::Branches {
            let mut parsed_nodes = std::mem::take(&mut parsed.parsed_nodes);
            Explainer {
                roots: &schemas,
                accepted: &parsed.union_branches,
                kept: parsed.kept(),
                ctx: context,
                resolved: None,
            }
            .explain(
                parsed_nodes
                    .iter_mut()
                    .flat_map(|(node, readings)| {
                        readings.iter_mut().map(|reading| (*node, reading))
                    })
                    .filter_map(|(node, reading)| match &mut reading.value {
                        parse::ParsedNode::Unsatisfiable(reason) => {
                            let scope = reading.scope;
                            Some((parse::NodeReading { node, scope }, reason))
                        }
                        parse::ParsedNode::Reference(_) | parse::ParsedNode::Undecided => None,
                    }),
            );
            parsed.parsed_nodes = parsed_nodes;
        }
        // A node holding a reference may still simplify to `false` once every body is known, as
        // `canonicalize` simplifies it; it is resolved and named the same way here.
        let mut resolved_reasons = AHashMap::default();
        if !parsed.with_reference.is_empty() {
            let mut unresolved: AHashMap<usize, Vec<parse::InScope<&Schema>>> = AHashMap::default();
            for (reading, schema) in &parsed.with_reference {
                let schemas = unresolved.entry(reading.node).or_default();
                parse::set_in_scope(schemas, reading.scope, schema);
            }
            let whole = (!parsed.is_isolated)
                .then(|| ref_merge::MergedDocument::of(parsed, context))
                .flatten();
            // The first pass gives up on a document it could only approximate, and lacks the bodies
            // only a node simplified away names. The second resolves every
            // subschema that reaches no recursive body, but none that names one or the document
            // root.
            let is_partial =
                whole.is_none() || parsed.definitions.len() < parsed.read_definitions.len();
            let partial = is_partial
                .then(|| ref_merge::MergedDocument::of_mergeable(parsed, context, roots.len()));
            for resolved in whole.iter().chain(&partial) {
                for (key, body) in resolved.definitions() {
                    if matches!(body.kind(), SchemaKind::False) {
                        parsed
                            .parsed_definitions
                            .insert(Arc::clone(key), parse::ParsedBody::Unsatisfiable);
                    }
                }
                let kept = parsed.kept();
                let mut found = AHashMap::default();
                for schema in &schemas {
                    resolve_nodes(schema, &unresolved, resolved, &kept, &mut found);
                }
                for (node, readings) in &mut unresolved {
                    readings.retain(|reading| {
                        !found.contains_key(&parse::NodeReading {
                            node: *node,
                            scope: reading.scope,
                        })
                    });
                }
                if explain == Explain::Branches {
                    Explainer {
                        roots: &schemas,
                        accepted: &parsed.union_branches,
                        kept,
                        ctx: resolved.context(),
                        resolved: Some(resolved),
                    }
                    .explain(found.iter_mut().map(|(node, reason)| (*node, reason)));
                }
                resolved_reasons.extend(found);
            }
        }
        for (reading, reason) in resolved_reasons {
            parse::set_in_scope(
                parsed.parsed_nodes.entry(reading.node).or_default(),
                reading.scope,
                parse::ParsedNode::Unsatisfiable(reason),
            );
        }
        let mut named = AHashSet::default();
        for reading in parsed.parsed_nodes.values().flatten() {
            if let parse::ParsedNode::Unsatisfiable(reason) = &reading.value {
                reason.for_each_node(&mut |address| {
                    named.insert(address);
                });
            }
        }
        let mut empties = Vec::new();
        let mut located = AHashMap::default();
        let reasons = Reasons {
            named: &named,
            resolver,
            format_assertion: context.format_assertion(),
        };
        let mut bodies = ReferencedBodies::new(parsed);
        for root in roots {
            locate_unsatisfiable(
                root.schema,
                &mut root.pointer.clone(),
                context
                    .root_dialect()
                    .of_resource(root.draft, context.format_assertion()),
                &reasons,
                &mut bodies,
                &mut empties,
                &mut located,
            );
        }
        let mut report = Report::default();
        for (node, reasons) in empties {
            let Some((reason, branches)) = choose_reason(reasons, &node, &located) else {
                continue;
            };
            if !branches.is_empty() {
                report.branches.insert(node.pointer.clone(), branches);
            }
            report.reasons.insert(node.pointer, reason);
        }
        report
    }

    /// The definition bodies earlier reads of this document parsed. A poisoned cache reads as
    /// empty: a body is only ever a parse this document would repeat.
    fn seed(&self) -> Option<Arc<Seed>> {
        self.seed.lock().ok()?.clone()
    }

    /// Keep the bodies a read reached, so however many subschemas are selected next, each body is
    /// parsed once for the document rather than once per read.
    fn grow_seed(&self, grown: Seed) {
        if let Ok(mut seed) = self.seed.lock() {
            *seed = Some(Arc::new(grown));
        }
    }

    fn reduce(
        &self,
        target: &Value,
        resource: Option<(Resolver<'_>, Draft)>,
    ) -> Result<CanonicalSchema, CanonicalizationError> {
        let opaque = |target: &Value, reason: RawReason, pointer: Option<Arc<str>>| {
            CanonicalSchema::new(
                Schema::new(SchemaKind::Raw(RawJson::new(
                    target.clone(),
                    reason,
                    pointer,
                ))),
                self.draft,
                IntegerRule::of(self.draft),
                self.pattern_options,
                self.validate_formats,
                self.formats.clone(),
                Arc::new(DefinitionMap::new()),
                Arc::new(BTreeSet::new()),
            )
        };
        let Some((registry, base_uri)) = &self.resolution else {
            return Ok(opaque(target, RawReason::UnknownDialect, None));
        };
        let (resolver, selected_from) = match resource {
            Some((resolver, draft)) => (resolver, Some(draft)),
            None => (registry.resolver(base_uri.clone()), None),
        };
        let unmodeled = |context: &CanonicalizationContext| {
            let reason = raw_reason(context);
            // Only an unmodeled construct sits at one node; a run out of allowance gave up on the
            // document as a whole.
            let pointer = (reason == RawReason::Unmodeled)
                .then(|| context.declined_at())
                .flatten()
                .and_then(|address| pointer_to(target, &mut String::new(), address));
            opaque(target, reason, pointer)
        };
        // Simplified with every body known, so this entry point and the set operations agree.
        let simplified = |parsed: parse::ParseOutput, context: &CanonicalizationContext| {
            ref_merge::simplified(parsed, target, context, &resolver)
        };
        let context = self.selecting(selected_from);
        let seed = self.seed();
        let (parsed, grown) = parse::parse(target, &context, &resolver, seed.as_deref())?;
        if let Some(grown) = grown {
            self.grow_seed(grown);
        }
        let Some(parsed) = parsed else {
            return Ok(unmodeled(&context));
        };
        let mut integers = IntegerRule::of(self.draft);
        let parsed = if parsed.reads_draft4_under_a_later_draft {
            // The run read `integer` in the Draft 4 resource as the document's draft does. Read
            // as Draft 4 does, the document either tells `1` from `1.0` somewhere and holds that
            // rule, or accepts both alike, which is what the first run made of it.
            let as_draft4 = self
                .selecting(selected_from)
                .reading_integers(IntegerRule::WrittenWithoutFraction);
            let (reread, _) = parse::parse(target, &as_draft4, &resolver, None)?;
            let Some(reread) = reread else {
                return Ok(unmodeled(&as_draft4));
            };
            let reread = simplified(reread, &as_draft4)?;
            if iter::once(&reread.root)
                .chain(reread.definitions.values())
                .any(draft4::tells_integers_apart_anywhere)
            {
                integers = IntegerRule::WrittenWithoutFraction;
                reread
            } else {
                simplified(parsed, &context)?
            }
        } else {
            simplified(parsed, &context)?
        };
        let (inner, definitions, local) = (
            parsed.root,
            Arc::new(parsed.definitions),
            Arc::new(parsed.definition_origins.local(|| {
                self.nodes
                    .get_or_init(|| parse::node_addresses(self.document))
            })),
        );
        Ok(CanonicalSchema::new(
            inner,
            self.draft,
            integers,
            self.pattern_options,
            self.validate_formats,
            self.formats.clone(),
            definitions,
            local,
        ))
    }
}

/// What a JSON Pointer escapes to stand in a URI fragment a lookup decodes.
const POINTER_IN_FRAGMENT: &percent_encoding::AsciiSet = &percent_encoding::CONTROLS.add(b'%');

/// Index the document for reference resolution and validate it. A `format` of the meta-schema that
/// the document breaks is left to the reads that fail on it.
fn prepare<'a, 'r: 'a>(
    value: &'a Value,
    options: &CanonicalizeOptions<'r>,
) -> Result<PreparedDocument<'a>, CanonicalizationError> {
    // Only a boolean or object is a schema document.
    match value {
        Value::Bool(_) | Value::Object(_) => {}
        other @ (Value::Null | Value::Number(_) | Value::String(_) | Value::Array(_)) => {
            return Err(CanonicalizationError::InvalidSchemaType(other.to_string()))
        }
    }
    let draft = detect_draft(value, options.draft, options.registry)?;
    if draft == Draft::Unknown {
        return Ok(PreparedDocument::new(value, draft, options, None));
    }
    let error = match index(value, draft, options, options.validate_formats) {
        Ok(resolution) => {
            return Ok(PreparedDocument::new(
                value,
                draft,
                options,
                Some(resolution),
            ))
        }
        Err(error @ CanonicalizationError::ValidationError(_)) => error,
        Err(error) => return Err(error),
    };
    let Ok(resolution) = index(value, draft, options, Some(false)) else {
        return Err(error);
    };
    let mut prepared = PreparedDocument::new(value, draft, options, Some(resolution));
    prepared.has_invalid_format = true;
    Ok(prepared)
}

/// Validate the document against the meta-schema of `draft` and index it.
fn index<'a, 'r: 'a>(
    value: &'a Value,
    draft: Draft,
    options: &CanonicalizeOptions<'r>,
    validate_formats: Option<bool>,
) -> Result<(Registry<'a>, Uri<String>), CanonicalizationError> {
    let check = validate_before_registry(draft, value, SchemaScan::of(value), validate_formats)?;
    let resource = draft.create_resource_ref(value);
    let base_uri = resolve_base_uri(options.base_uri.as_ref(), resource.id())?;
    let mut builder = match options.registry {
        Some(registry) => registry.add(base_uri.as_str(), resource)?,
        None => Registry::new().add(base_uri.as_str(), resource)?,
    };
    if let Some(retriever) = &options.retriever {
        builder = builder.retriever(Arc::clone(retriever));
    }
    let registry = builder.draft(draft).prepare()?;
    if check == MetaSchemaCheck::NeedsRegistry {
        validate_schema(draft, value, validate_formats, &registry)?;
    }
    let mut base_uri = normalize_base_uri(&registry, &base_uri);
    if resource.id().is_some() {
        let resolver = registry.resolver(base_uri).in_subresource(resource)?;
        base_uri = (*resolver.base_uri()).clone();
    }
    Ok((registry, base_uri))
}

/// Index an Open API document for reference resolution. Its Schema Objects are validated when
/// they are canonicalized.
fn prepare_openapi<'a, 'r: 'a>(
    document: &'a Value,
    options: &CanonicalizeOptions<'r>,
) -> Result<PreparedOpenApi<'a>, CanonicalizationError> {
    if !document.is_object() {
        return Err(CanonicalizationError::InvalidSchemaType(
            document.to_string(),
        ));
    }
    let draft = options.draft.unwrap_or_default();
    let base_uri = resolve_base_uri(options.base_uri.as_ref(), None)?;
    let resource = OpenApi::document(document);
    let mut builder = match options.registry {
        Some(registry) => registry.add(base_uri.as_str(), resource)?,
        None => Registry::new().add(base_uri.as_str(), resource)?,
    };
    if let Some(retriever) = &options.retriever {
        builder = builder.retriever(Arc::clone(retriever));
    }
    if let Some(draft) = options.draft {
        builder = builder.draft(draft);
    }
    let registry = builder.prepare()?;
    let base_uri = normalize_base_uri(&registry, &base_uri);
    Ok(PreparedOpenApi {
        document: PreparedDocument::new(document, draft, options, Some((registry, base_uri))),
    })
}

/// Resolve the draft: an explicit override, else detected from `$schema`.
fn detect_draft<'r>(
    value: &Value,
    draft: Option<Draft>,
    registry: Option<&'r Registry<'r>>,
) -> Result<Draft, CanonicalizationError> {
    let mut options = crate::options();
    if let Some(draft) = draft {
        options = options.with_draft(draft);
    }
    if let Some(registry) = registry {
        options = options.with_registry(registry);
    }
    Ok(options.draft_for(value)?)
}

/// The parsed bodies that references name.
struct ReferencedBodies<'a> {
    parsed: &'a parse::ParseOutput,
    /// Whether each body read so far is unsatisfiable.
    unsatisfiable: AHashMap<&'a str, bool>,
}

impl<'a> ReferencedBodies<'a> {
    fn new(parsed: &'a parse::ParseOutput) -> Self {
        Self {
            parsed,
            unsatisfiable: AHashMap::default(),
        }
    }

    /// Whether the body `key` names is unsatisfiable, reading through a chain of pointers as
    /// [`CanonicalSchema::satisfiability`] does.
    fn is_unsatisfiable(&mut self, key: &'a str) -> bool {
        let mut key = key;
        let mut walked: Vec<&str> = Vec::new();
        let is_unsatisfiable = loop {
            if let Some(known) = self.unsatisfiable.get(key) {
                break *known;
            }
            // A chain that comes back here holds no unsatisfiable body.
            self.unsatisfiable.insert(key, false);
            walked.push(key);
            match self.parsed.parsed_definitions.get(key) {
                Some(parse::ParsedBody::Unsatisfiable) => break true,
                Some(parse::ParsedBody::Reference(next)) => {
                    key = next.as_ref();
                    continue;
                }
                None => {}
            }
            let body = if key == ROOT_DEFINITION_KEY {
                &self.parsed.root
            } else {
                match self.parsed.definitions.get(key) {
                    Some(body) => body,
                    None => break false,
                }
            };
            match body.kind() {
                SchemaKind::False => break true,
                SchemaKind::Reference(next) => key = next.as_ref(),
                SchemaKind::MultiType(_)
                | SchemaKind::TypedGroup { .. }
                | SchemaKind::String(_)
                | SchemaKind::Integer(_)
                | SchemaKind::Number(_)
                | SchemaKind::Array(_)
                | SchemaKind::Object(_)
                | SchemaKind::Const(_)
                | SchemaKind::Enum(_)
                | SchemaKind::Not(_)
                | SchemaKind::AllOf(_)
                | SchemaKind::AnyOf(_)
                | SchemaKind::OneOf(_)
                | SchemaKind::True
                | SchemaKind::Raw(_) => break false,
            }
        };
        if is_unsatisfiable {
            for key in walked {
                self.unsatisfiable.insert(key, true);
            }
        }
        is_unsatisfiable
    }
}

/// What stopped the run, read off the context the parse left behind. An exhausted allowance also
/// records an approximation, so it is asked about first.
fn raw_reason(context: &CanonicalizationContext) -> RawReason {
    if context.outgrew_distribution() {
        RawReason::OutgrewIntersections
    } else if context.saw_inexact_intersection() {
        RawReason::InexactIntersection
    } else if context.outgrew_cases() {
        RawReason::OutgrewCases
    } else {
        RawReason::Unmodeled
    }
}

/// The pointer naming the node at `address`, or `None` where the parse declined on a schema it
/// rewrote, which the document does not hold.
fn pointer_to(value: &Value, pointer: &mut String, address: usize) -> Option<Arc<str>> {
    if std::ptr::from_ref(value) as usize == address {
        return Some(Arc::from(pointer.as_str()));
    }
    let restore = pointer.len();
    let mut children = |children: Box<dyn Iterator<Item = (String, &Value)> + '_>| {
        for (segment, child) in children {
            pointer.push('/');
            pointer.push_str(&segment);
            if let Some(found) = pointer_to(child, pointer, address) {
                return Some(found);
            }
            pointer.truncate(restore);
        }
        None
    };
    match value {
        Value::Object(map) => children(Box::new(map.iter().map(|(key, child)| {
            let mut segment = String::new();
            referencing::write_escaped_str(&mut segment, key);
            (segment, child)
        }))),
        Value::Array(items) => children(Box::new(
            items
                .iter()
                .enumerate()
                .map(|(index, child)| (index.to_string(), child)),
        )),
        Value::Null | Value::Bool(_) | Value::Number(_) | Value::String(_) => None,
    }
}

/// An empty node as the walk found it: the recorded reason, or a pointer whose body is empty.
#[derive(Clone, Copy)]
enum Emptiness<'p> {
    Recorded(&'p parse::RecordedReason),
    ReferenceBody,
}

/// Walk `value`, resolving every node the parse left holding a reference and naming why the ones
/// that simplify to `false` accept no value.
fn resolve_nodes(
    value: &Value,
    unresolved: &AHashMap<usize, Vec<parse::InScope<&Schema>>>,
    resolved: &ref_merge::MergedDocument,
    kept: &parse::Kept<'_>,
    out: &mut AHashMap<parse::NodeReading, parse::RecordedReason>,
) {
    let node = std::ptr::from_ref(value) as usize;
    for entry in unresolved.get(&node).into_iter().flatten() {
        let schema = entry.value;
        let reading = parse::NodeReading {
            node,
            scope: entry.scope,
        };
        let Value::Object(map) = value else {
            continue;
        };
        if out.contains_key(&reading) {
            continue;
        }
        let simplifies_to_false = resolved
            .merge(schema)
            .is_some_and(|simplified| matches!(simplified.kind(), SchemaKind::False));
        if simplifies_to_false {
            let sides: Vec<(parse::PartKind, Schema)> = kept
                .parts
                .get(&reading)
                .expect("an unresolved node kept its sides")
                .iter()
                .map(|(kind, side)| (*kind, resolved.merge(side).unwrap_or_else(|| side.clone())))
                .collect();
            out.insert(
                reading,
                parse::attribute(reading, map, &sides, resolved.context(), kept),
            );
        }
    }
    match value {
        Value::Object(map) => {
            for child in map.values() {
                resolve_nodes(child, unresolved, resolved, kept, out);
            }
        }
        Value::Array(items) => {
            for child in items {
                resolve_nodes(child, unresolved, resolved, kept, out);
            }
        }
        Value::Null | Value::Bool(_) | Value::Number(_) | Value::String(_) => {}
    }
}

/// What the walk over the document reads at each node.
struct Reasons<'p> {
    named: &'p AHashSet<usize>,
    resolver: &'p Resolver<'p>,
    format_assertion: Option<bool>,
}

/// A node of the document.
struct Located<'v> {
    pointer: String,
    value: &'v Value,
    /// What the resource holding the node is read under.
    dialect: Dialect,
}

impl Located<'_> {
    /// The keywords of the family that constrain values at this node, in family order.
    fn keywords_of(&self, kind: parse::PartKind) -> Vec<String> {
        let map = self
            .value
            .as_object()
            .expect("a cause names a schema object");
        kind.keywords_of(map, self.dialect)
    }
}

/// Walk `value` alongside what the parse made of each node, collecting the nodes empty under every
/// dynamic scope that reads them, with why under each, and every node a recorded cause names.
fn locate_unsatisfiable<'v>(
    value: &'v Value,
    pointer: &mut String,
    around: Dialect,
    reasons: &Reasons<'v>,
    bodies: &mut ReferencedBodies<'v>,
    empties: &mut Vec<(Located<'v>, Vec<Emptiness<'v>>)>,
    located: &mut AHashMap<usize, Located<'v>>,
) {
    let address = std::ptr::from_ref(value) as usize;
    let draft = reasons.resolver.detect_draft(around.draft, value);
    let dialect = around.of_resource(draft, reasons.format_assertion);
    let node = || Located {
        pointer: pointer.clone(),
        value,
        dialect,
    };
    if reasons.named.contains(&address) {
        located.insert(address, node());
    }
    if let Some(readings) = bodies.parsed.parsed_nodes.get(&address) {
        let emptiness: Option<Vec<_>> = readings
            .iter()
            .map(|reading| match &reading.value {
                parse::ParsedNode::Unsatisfiable(reason) => Some(Emptiness::Recorded(reason)),
                parse::ParsedNode::Reference(key) => bodies
                    .is_unsatisfiable(key)
                    .then_some(Emptiness::ReferenceBody),
                parse::ParsedNode::Undecided => None,
            })
            .collect();
        if let Some(emptiness) = emptiness {
            empties.push((node(), emptiness));
        }
    }
    let restore = pointer.len();
    match value {
        Value::Object(map) => {
            for (key, child) in map {
                pointer.push('/');
                referencing::write_escaped_str(pointer, key);
                locate_unsatisfiable(child, pointer, dialect, reasons, bodies, empties, located);
                pointer.truncate(restore);
            }
        }
        Value::Array(items) => {
            let mut index_buffer = itoa::Buffer::new();
            for (index, child) in items.iter().enumerate() {
                pointer.push('/');
                pointer.push_str(index_buffer.format(index));
                locate_unsatisfiable(child, pointer, dialect, reasons, bodies, empties, located);
                pointer.truncate(restore);
            }
        }
        Value::Null | Value::Bool(_) | Value::Number(_) | Value::String(_) => {}
    }
}

/// The order that picks one reason for a node with another under each dynamic scope, whatever order
/// the document reads them in: a part accepting nothing by itself first, then by the causes.
fn compare_reasons(left: &UnsatisfiableReason, right: &UnsatisfiableReason) -> Ordering {
    let is_conflict = |reason: &_| matches!(reason, UnsatisfiableReason::Conflict(_));
    is_conflict(left)
        .cmp(&is_conflict(right))
        .then_with(|| causes_of(left).cmp(causes_of(right)))
}

/// The pointer and keywords of every cause `reason` names.
fn causes_of(reason: &UnsatisfiableReason) -> impl Iterator<Item = (&str, &[String])> {
    let causes = match reason {
        UnsatisfiableReason::Literal => &[],
        UnsatisfiableReason::Empty(cause) => slice::from_ref(cause),
        UnsatisfiableReason::Conflict(causes) => causes.as_slice(),
    };
    causes
        .iter()
        .map(|cause| (cause.pointer.as_str(), cause.keywords.as_slice()))
}

fn resolve_reason(
    reason: Emptiness<'_>,
    node: &Located<'_>,
    located: &AHashMap<usize, Located<'_>>,
) -> UnsatisfiableReason {
    match reason {
        Emptiness::Recorded(reason) => resolve_recorded(reason, node, located),
        Emptiness::ReferenceBody => UnsatisfiableReason::Empty(Cause {
            pointer: node.pointer.clone(),
            keywords: node.keywords_of(parse::PartKind::Reference),
        }),
    }
}

fn resolve_recorded(
    reason: &parse::RecordedReason,
    node: &Located<'_>,
    located: &AHashMap<usize, Located<'_>>,
) -> UnsatisfiableReason {
    match reason {
        parse::RecordedReason::Literal => UnsatisfiableReason::Literal,
        parse::RecordedReason::Empty(cause) => {
            UnsatisfiableReason::Empty(resolve_cause(cause, node, located))
        }
        parse::RecordedReason::Conflict(causes) => UnsatisfiableReason::Conflict(
            causes
                .iter()
                .map(|cause| resolve_cause(cause, node, located))
                .collect(),
        ),
    }
}

/// Why a branch fails under one dynamic scope.
struct FailedBranch {
    reason: UnsatisfiableReason,
    /// Whether it is inside a `oneOf`, which accepts nothing either where two of its branches accept
    /// the same values.
    is_in_one_of: bool,
}

/// Why the branches of the unions `reason` names fail, those of the outer unions first. A branch that
/// two others lead to through references keeps the first reason.
fn resolve_branches(
    reason: &parse::RecordedReason,
    node: &Located<'_>,
    located: &AHashMap<usize, Located<'_>>,
) -> BTreeMap<String, FailedBranch> {
    let mut failed = BTreeMap::new();
    let mut pending = VecDeque::from([(reason, false)]);
    while let Some((reason, is_in_one_of)) = pending.pop_front() {
        for cause in reason.causes() {
            let is_in_one_of = is_in_one_of || cause.kind == Some(parse::PartKind::OneOf);
            for (branch, reason) in &cause.branches {
                failed
                    .entry(located[branch].pointer.clone())
                    .or_insert_with(|| FailedBranch {
                        reason: resolve_recorded(reason, node, located),
                        is_in_one_of,
                    });
                pending.push_back((reason, is_in_one_of));
            }
        }
    }
    failed
}

/// The reason to report for a node with one under each dynamic scope, and why the branches fail there.
/// Every branch of an `anyOf` fails under the others too, as the node accepts nothing; that of a
/// `oneOf` has to be explained under each.
fn choose_reason(
    reasons: Vec<Emptiness<'_>>,
    node: &Located<'_>,
    located: &AHashMap<usize, Located<'_>>,
) -> Option<(UnsatisfiableReason, BTreeMap<String, UnsatisfiableReason>)> {
    let mut found: Vec<_> = reasons
        .into_iter()
        .map(|reason| {
            let branches = match reason {
                Emptiness::Recorded(recorded) => resolve_branches(recorded, node, located),
                Emptiness::ReferenceBody => BTreeMap::new(),
            };
            (resolve_reason(reason, node, located), branches)
        })
        .collect();
    let chosen = (0..found.len()).min_by(|left, right| {
        let (left_reason, left_branches) = &found[*left];
        let (right_reason, right_branches) = &found[*right];
        compare_reasons(left_reason, right_reason)
            .then_with(|| compare_branches(left_branches, right_branches))
    })?;
    let (reason, branches) = found.swap_remove(chosen);
    let branches = branches
        .into_iter()
        .filter(|(pointer, branch)| {
            !branch.is_in_one_of || found.iter().all(|(_, others)| others.contains_key(pointer))
        })
        .map(|(pointer, branch)| (pointer, branch.reason))
        .collect();
    Some((reason, branches))
}

/// The order that picks between equal reasons: the one with more branches explained first, then by why
/// they fail.
fn compare_branches(
    left: &BTreeMap<String, FailedBranch>,
    right: &BTreeMap<String, FailedBranch>,
) -> Ordering {
    let by_reason = || {
        left.iter()
            .zip(right)
            .map(|((left_pointer, left), (right_pointer, right))| {
                left_pointer
                    .cmp(right_pointer)
                    .then_with(|| compare_reasons(&left.reason, &right.reason))
            })
            .find(|order| order.is_ne())
            .unwrap_or(Ordering::Equal)
    };
    right.len().cmp(&left.len()).then_with(by_reason)
}

/// A cause naming a node the document does not hold (a rewritten object's child) falls back to
/// what it was narrowed from, and past that to the keyword holding it at the empty node itself.
fn resolve_cause(
    cause: &parse::RecordedCause,
    enclosing: &Located<'_>,
    located: &AHashMap<usize, Located<'_>>,
) -> Cause {
    match located.get(&cause.node.node) {
        Some(node) => Cause {
            pointer: node.pointer.clone(),
            keywords: cause
                .kind
                .map_or_else(Vec::new, |kind| node.keywords_of(kind)),
        },
        None => match &cause.origin {
            Some(origin) => resolve_cause(origin, enclosing, located),
            None => Cause {
                pointer: enclosing.pointer.clone(),
                keywords: enclosing.keywords_of(cause.kind.unwrap_or(parse::PartKind::Branch)),
            },
        },
    }
}

#[cfg(test)]
mod tests {
    use super::{
        options, parse, schema_objects, Assumptions, CanonicalizationContext, PreparedDocument,
    };
    use serde_json::{json, Map, Value};
    use test_case::test_case;

    /// Whether the parse of `document` modeled it, and how many intersections it took.
    fn parse_cost(document: &Value) -> (bool, u64) {
        parse_cost_within(document, None)
    }

    /// [`parse_cost`] with the run allowed `budget` intersections in place of a whole document's.
    fn parse_cost_within(document: &Value, budget: Option<u64>) -> (bool, u64) {
        let prepared = options().prepare(document).expect("prepares");
        let (registry, base_uri) = prepared.resolution.as_ref().expect("a known dialect");
        let resolver = registry.resolver(base_uri.clone());
        let mut context = CanonicalizationContext::new(
            prepared.draft,
            prepared.pattern_options,
            prepared.validate_formats,
        );
        if let Some(budget) = budget {
            context = context.within(budget);
        }
        let (parsed, _) = parse::parse(document, &context, &resolver, None).expect("parses");
        (parsed.is_some(), context.intersections_taken())
    }

    /// An Open API document with `count` components that each reference one of `size` properties
    /// besides `last`.
    fn components_sharing_one(count: usize, size: usize, last: &Value) -> Value {
        let mut properties: Map<_, _> = (0..size)
            .map(|index| {
                let property = json!({"allOf": [
                    {"type": "string", "minLength": index},
                    {"maxLength": index + 5}
                ]});
                (format!("p{index}"), property)
            })
            .collect();
        properties.insert("z".to_string(), last.clone());
        let mut schemas = Map::new();
        schemas.insert(
            "Shared".to_string(),
            json!({"type": "object", "properties": properties}),
        );
        for index in 0..count {
            schemas.insert(
                format!("Uses{index}"),
                json!({"type": "object", "properties": {
                    "shared": {"$ref": "#/components/schemas/Shared"},
                    "never": {"allOf": [{"type": "string"}, {"type": "integer"}]}
                }}),
            );
        }
        json!({"openapi": "3.1.0", "components": {"schemas": schemas}})
    }

    /// How many intersections parsing every Schema Object of `document` took.
    fn schema_objects_cost(document: &Value) -> u64 {
        let prepared = options().prepare_openapi(document).expect("prepares");
        let resolver = prepared.resolver();
        let roots = prepared.schema_roots(&resolver);
        let context = prepared.document.context();
        schema_objects::parse_schemas(
            document,
            &roots,
            &context,
            &resolver,
            &Assumptions::default(),
        )
        .expect("reads a known draft");
        context.intersections_taken()
    }

    // Each further component costs its own size, not that of the component it references.
    #[test_case(&json!({}); "with a form")]
    #[test_case(&json!({"dependencies": {}, "unevaluatedProperties": false}); "without a form")]
    fn a_component_shared_by_schema_objects_is_parsed_once(last: &Value) {
        let cost = |count, size| schema_objects_cost(&components_sharing_one(count, size, last));
        let added_beside_small = cost(20, 10) - cost(10, 10);
        let added_beside_large = cost(20, 200) - cost(10, 200);
        assert!(added_beside_small > 0);
        assert_eq!(added_beside_small, added_beside_large);
    }

    fn all_of_two_way_unions(count: usize) -> Value {
        json!({"allOf": (0..count)
            .map(|index| json!({"anyOf": [
                {"required": [format!("a{index}")]},
                {"required": [format!("b{index}")]}
            ]}))
            .collect::<Vec<_>>()})
    }

    fn all_of_conditionals(count: usize) -> Value {
        json!({"allOf": (0..count)
            .map(|index| json!({
                "if": {"required": [format!("a{index}")]},
                "then": {"required": [format!("b{index}")]},
                "else": {"required": [format!("c{index}")]}
            }))
            .collect::<Vec<_>>()})
    }

    // Allowed 20,000 intersections, a row of 12 two-way unions fits and a row of 13 does not. The
    // product that would outrun the allowance is refused before any of it is taken, so the longer
    // row gives up having spent what the shorter one did, rather than the whole allowance.
    #[test]
    fn a_product_too_wide_to_fit_gives_up_early() {
        let (modeled, fitting) = parse_cost_within(&all_of_two_way_unions(12), Some(20_000));
        assert!(modeled);
        let (modeled, spent) = parse_cost_within(&all_of_two_way_unions(13), Some(20_000));
        assert!(!modeled);
        assert!(
            spent < fitting + 100,
            "spent {spent} intersections, {fitting} fit"
        );
    }

    // A conditional row runs out inside the products it can still afford, so it ends where it did.
    #[test]
    fn a_row_of_conditionals_still_canonicalizes_up_to_the_allowance() {
        assert!(parse_cost_within(&all_of_conditionals(7), Some(50_000)).0);
        assert_eq!(
            parse_cost_within(&all_of_conditionals(8), Some(50_000)),
            (false, 50_000)
        );
    }

    fn overlapping_open_objects(count: usize) -> Value {
        json!({"type": "array", "items": {"anyOf": (0..count)
            .map(|index| json!({
                "type": "object",
                "properties": {format!("p{index}"): {"type": "integer"}}
            }))
            .collect::<Vec<_>>()}})
    }

    // Each branch accepts the empty object, so every branch overlaps every other.
    #[test]
    fn overlapping_open_object_branches_are_minimized_in_quadratic_work() {
        let (modeled, spent) = parse_cost(&overlapping_open_objects(64));
        assert!(modeled);
        assert!(spent < 64 * 64 * 8, "spent {spent} intersections");
    }

    fn dependency_chain(count: usize) -> Value {
        let mut dependencies = Map::new();
        for index in 0..count {
            dependencies.insert(format!("f{index}"), json!([format!("f{}", index + 1)]));
        }
        json!({"type": "object", "dependentRequired": dependencies})
    }

    fn dependency_cycle(count: usize) -> Value {
        let mut dependencies = Map::new();
        for index in 0..count {
            dependencies.insert(
                format!("f{index}"),
                json!([format!("f{}", (index + 1) % count)]),
            );
        }
        json!({"type": "object", "dependentRequired": dependencies})
    }

    // Taken along the links, the dependencies stay as wide as the chain is long.
    #[test_case(&dependency_chain(48); "a chain")]
    #[test_case(&dependency_cycle(48); "a cycle")]
    fn linked_dependencies_stay_modeled(document: &Value) {
        let (modeled, spent) = parse_cost(document);
        assert!(modeled);
        assert!(spent < 48 * 48 * 48 * 2, "spent {spent} intersections");
    }

    /// Every pointer in `document`, deepest first.
    fn every_pointer(document: &Value) -> Vec<String> {
        fn walk(value: &Value, pointer: &str, out: &mut Vec<String>) {
            match value {
                Value::Object(map) => {
                    for (key, child) in map {
                        walk(child, &format!("{pointer}/{key}"), out);
                    }
                }
                Value::Array(items) => {
                    for (index, child) in items.iter().enumerate() {
                        walk(child, &format!("{pointer}/{index}"), out);
                    }
                }
                Value::Null | Value::Bool(_) | Value::Number(_) | Value::String(_) => {}
            }
            out.push(pointer.to_string());
        }
        let mut out = Vec::new();
        walk(document, "", &mut out);
        out
    }

    /// A prepared document holding no bodies yet, whose first read parses every definition itself.
    fn unseeded(document: &Value) -> PreparedDocument<'_> {
        options().prepare(document).expect("prepares")
    }

    fn documents() -> Vec<Value> {
        vec![
            json!({
                "$defs": {"Named": {"type": "object", "required": ["name"]}},
                "properties": {"a": {"$ref": "#/$defs/Named"}},
                "allOf": [{"$ref": "#/$defs/Named"}]
            }),
            // A body reached only through another body.
            json!({
                "$defs": {
                    "Inner": {"type": "integer", "minimum": 5},
                    "Outer": {"allOf": [{"$ref": "#/$defs/Inner"}, {"maximum": 3}]}
                },
                "properties": {"a": {"$ref": "#/$defs/Outer"}}
            }),
            // A cycle, which takes rounds over the definitions to resolve.
            json!({
                "$defs": {"Node": {
                    "type": "object",
                    "properties": {"next": {"$ref": "#/$defs/Node"}}
                }},
                "$ref": "#/$defs/Node"
            }),
            // A subresource with its own `$id`, so keys are generated against another base.
            json!({
                "$defs": {"Sub": {
                    "$id": "https://example.com/sub",
                    "$defs": {"Leaf": {"type": "string"}},
                    "properties": {"leaf": {"$ref": "#/$defs/Leaf"}}
                }},
                "properties": {"s": {"$ref": "https://example.com/sub"}}
            }),
            // A dynamic reference, where a key is specialized by the scope it was reached through.
            json!({
                "$defs": {"Items": {
                    "$dynamicAnchor": "T",
                    "type": "array",
                    "items": {"$dynamicRef": "#T"}
                }},
                "properties": {"a": {"$ref": "#/$defs/Items"}}
            }),
            // A definition the document's own root stops referencing once it is simplified.
            json!({
                "$defs": {"Dead": {"allOf": [{"type": "string"}, {"type": "integer"}]}},
                "properties": {"a": {"$ref": "#/$defs/Dead"}}
            }),
            // Two bodies on one cycle, so reading either one reaches a body pointing back at it.
            json!({
                "$defs": {
                    "Policy": {"properties": {"package": {"$ref": "#/$defs/Package"}}},
                    "Package": {"properties": {"policies": {"items": {"$ref": "#/$defs/Policy"}}}}
                },
                "properties": {"policy": {"$ref": "#/$defs/Policy"}}
            }),
            // A body pointing back at the document's own root.
            json!({
                "$defs": {"Wrapper": {"properties": {"back": {"$ref": "#"}}}},
                "properties": {"wrapper": {"$ref": "#/$defs/Wrapper"}}
            }),
        ]
    }

    #[test]
    fn a_seeded_selection_reads_the_same_as_one_that_parses_its_own_definitions() {
        for document in documents() {
            let seeded = options().prepare(&document).expect("prepares");
            // Primed by reading the whole document, which leaves every body it reached behind.
            let _ = seeded.canonicalize();
            for pointer in every_pointer(&document) {
                let left = seeded.canonicalize_at(&pointer).map(|s| s.to_json_schema());
                // Prepared afresh, so this read holds no body and parses each one it reaches.
                let right = unseeded(&document)
                    .canonicalize_at(&pointer)
                    .map(|s| s.to_json_schema());
                assert_eq!(
                    left.as_ref().ok(),
                    right.as_ref().ok(),
                    "{pointer} of {document}"
                );
                assert_eq!(left.is_err(), right.is_err(), "{pointer} of {document}");
            }
        }
    }

    #[test]
    fn a_seeded_document_reads_the_same_as_one_that_parses_it_alone() {
        for document in documents() {
            let seeded = options().prepare(&document).expect("prepares");
            // Primed by reading every subschema, so the bodies the document read reuses were
            // parsed for another target.
            for pointer in every_pointer(&document) {
                let _ = seeded.canonicalize_at(&pointer);
            }
            assert_eq!(
                seeded
                    .canonicalize()
                    .expect("canonicalizes")
                    .to_json_schema(),
                unseeded(&document)
                    .canonicalize()
                    .expect("canonicalizes")
                    .to_json_schema(),
                "{document}"
            );
        }
    }

    #[test]
    fn reading_the_same_subschema_again_reads_the_same() {
        for document in documents() {
            let prepared = options().prepare(&document).expect("prepares");
            for pointer in every_pointer(&document) {
                let first = prepared
                    .canonicalize_at(&pointer)
                    .map(|s| s.to_json_schema());
                let again = prepared
                    .canonicalize_at(&pointer)
                    .map(|s| s.to_json_schema());
                assert_eq!(first.ok(), again.ok(), "{pointer} of {document}");
            }
        }
    }

    #[test]
    fn a_selection_reads_the_same_after_two_other_selections() {
        for document in documents() {
            let pointers = every_pointer(&document);
            let fresh: Vec<_> = pointers
                .iter()
                .map(|pointer| {
                    unseeded(&document)
                        .canonicalize_at(pointer)
                        .map(|s| s.to_json_schema())
                        .ok()
                })
                .collect();
            // Two reads before, so the second can store bodies the first one left out.
            for first in &pointers {
                for second in &pointers {
                    let seeded = options().prepare(&document).expect("prepares");
                    let _ = seeded.canonicalize_at(first);
                    let _ = seeded.canonicalize_at(second);
                    for (pointer, right) in pointers.iter().zip(&fresh) {
                        let left = seeded
                            .canonicalize_at(pointer)
                            .map(|s| s.to_json_schema())
                            .ok();
                        assert_eq!(
                            &left, right,
                            "{pointer} after {first} and {second} of {document}"
                        );
                    }
                }
            }
        }
    }
}
