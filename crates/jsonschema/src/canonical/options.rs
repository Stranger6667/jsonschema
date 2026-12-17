//! Configuration and entry points for canonicalization.

use std::{
    collections::{BTreeMap, BTreeSet},
    iter,
    sync::{Arc, Mutex, OnceLock},
};

use ahash::{AHashMap, AHashSet};
use jsonschema_value::{Mixed, MixedNode, NodeIdentity, Reborrow};
use referencing::{DocumentNode, Draft, OpenApi, Registry, Resolver, ResourceRef, Retrieve, Uri};
use serde_json::{json, Value};

use crate::{
    canonical::{
        built::{Built, BuiltNode, BuiltObject, Members, Rewriting},
        context::{CanonicalizationContext, IntegerRule, SharedRegexes},
        draft4, emptiness,
        ir::{RawJson, RawReason, Schema, SchemaKind},
        parse::{self, InputIn, JsonOf, Seed},
        ref_merge,
        schema::CanonicalSchema,
        CanonicalizationError, DefinitionMap, ROOT_DEFINITION_KEY,
    },
    compiler::{
        formats_are_assertions_by_default, normalize_base_uri, resolve_base_uri, validate_schema,
    },
    json::{Array, Json, Node, Object},
    meta,
    options::{PatternEngineOptions, PatternOptions},
    paths::Location,
    JsonType, ValidationError,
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
    /// The group's keywords present at `pointer`, such as `minimum` and `maximum`; empty for a
    /// whole subschema.
    pub keywords: Vec<String>,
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
    ignore_unknown_formats: bool,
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
    /// Takes precedence over the root `$id`.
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
        self.ignore_unknown_formats = enabled;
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

    /// Run canonicalization on a schema held in a custom JSON representation
    /// ([`json`](crate::json)).
    ///
    /// # Errors
    ///
    /// Same as [`crate::canonicalize`].
    // By value, as every entry point taking a node.
    #[allow(clippy::needless_pass_by_value)]
    pub fn canonicalize_for<F: Reborrow>(
        self,
        schema: F::Node<'_>,
    ) -> Result<CanonicalSchema, CanonicalizationError> {
        prepare_node::<F>(F::reborrow(schema), &self)?.canonicalize()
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
    /// Same as [`canonicalize`](Self::canonicalize), for the document itself.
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

impl PreparedOpenApi<'_> {
    /// Canonicalize the schema at `pointer`, in the document's context.
    ///
    /// # Errors
    ///
    /// Same as [`crate::canonicalize`], plus [`CanonicalizationError::PointerNotFound`] when
    /// `pointer` names nothing and [`CanonicalizationError::OutsideSchemaObjects`] when it names
    /// what is not in a Schema Object.
    pub fn canonicalize_at(&self, pointer: &str) -> Result<CanonicalSchema, CanonicalizationError> {
        let prepared = &self.document.prepared;
        let target = referencing::pointer(prepared.document, pointer)
            .ok_or_else(|| CanonicalizationError::PointerNotFound(pointer.to_string()))?;
        if !OpenApi::document(prepared.document).has_schema_object_at(pointer) {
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
            .map_or(prepared.draft, |(_, draft)| *draft);
        validate_schema(draft, target, prepared.format_assertion)?;
        prepared.reduce(&target, resource)
    }

    /// A resolver for references written in the document, at its base URI.
    ///
    /// # Panics
    ///
    /// Never: an Open API document is always prepared with a registry.
    #[must_use]
    pub fn resolver(&self) -> Resolver<'_> {
        let (registry, base_uri) = self
            .document
            .prepared
            .resolution
            .as_ref()
            .expect("an Open API document is prepared with a registry");
        registry.resolver(base_uri.clone())
    }
}

/// A document indexed once, ready to canonicalize any number of its subschemas.
///
/// Built by [`CanonicalizeOptions::prepare`].
pub struct PreparedDocument<'a> {
    prepared: Prepared<'a, &'a Value>,
}

/// A document indexed once, held in any representation.
struct Prepared<'a, N: DocumentNode> {
    document: InputIn<'a, N>,
    draft: Draft,
    pattern_options: PatternEngineOptions,
    validate_formats: bool,
    /// What the caller said about asserting `format`, if anything.
    format_assertion: Option<bool>,
    ignore_unknown_formats: bool,
    // `None` when the draft is unknown: nothing resolves, and every selection stays verbatim.
    resolution: Option<(Registry<'a, N>, Uri<String>)>,
    regexes: SharedRegexes,
    /// The definition bodies the reads of this document have parsed so far, which its later reads
    /// reuse. Grown out of those reads, so a document read once pays nothing for it.
    seed: Mutex<Option<Arc<Seed>>>,
    /// The address of every node of the document, which tells a definition written inside it from
    /// a retrieved one whatever subschema a read selects.
    nodes: OnceLock<AHashSet<NodeIdentity>>,
}

impl<'a> PreparedDocument<'a> {
    /// The draft the document was read under.
    #[must_use]
    pub fn draft(&self) -> Draft {
        self.prepared.draft
    }

    /// Canonicalize the document itself.
    ///
    /// # Errors
    ///
    /// Same as [`crate::canonicalize`].
    pub fn canonicalize(&self) -> Result<CanonicalSchema, CanonicalizationError> {
        self.prepared.reduce(&self.prepared.document, None)
    }

    /// Canonicalize the subschema at `pointer`, in the document's context.
    ///
    /// # Errors
    ///
    /// Same as [`crate::canonicalize`], plus [`CanonicalizationError::PointerNotFound`] when
    /// `pointer` names nothing.
    pub fn canonicalize_at(&self, pointer: &str) -> Result<CanonicalSchema, CanonicalizationError> {
        let target = referencing::pointer(self.prepared.document, pointer)
            .ok_or_else(|| CanonicalizationError::PointerNotFound(pointer.to_string()))?;
        match target {
            Value::Bool(_) | Value::Object(_) => self
                .prepared
                .reduce(&target, self.resource_of(pointer, target)),
            other @ (Value::Null | Value::Number(_) | Value::String(_) | Value::Array(_)) => {
                Err(CanonicalizationError::InvalidSchemaType(other.to_string()))
            }
        }
    }

    /// Where `target`, the schema at `pointer`, resolves its references from, and the draft of the
    /// resource it belongs to. A resource embedded in the document has its own of both.
    fn resource_of(
        &self,
        pointer: &str,
        target: &Value,
    ) -> Option<(Resolver<'_, &'a Value>, Draft)> {
        let (registry, base_uri) = self.prepared.resolution.as_ref()?;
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
        let Some((registry, base_uri)) = &self.prepared.resolution else {
            return Ok(BTreeMap::new());
        };
        let resolver = registry.resolver(base_uri.clone());
        let mut context = self.prepared.context();
        let Some(mut parsed) =
            parse::parse_tracking_nodes(self.prepared.document, &context, &resolver)?
        else {
            return Ok(BTreeMap::new());
        };
        // A Draft 4 resource may accept `1.0` alone, which the document's own rule reads as
        // nothing.
        if parsed.reads_draft4_under_a_later_draft {
            context = self
                .prepared
                .context()
                .reading_integers(IntegerRule::WrittenWithoutFraction);
            let Some(reread) =
                parse::parse_tracking_nodes(self.prepared.document, &context, &resolver)?
            else {
                return Ok(BTreeMap::new());
            };
            parsed = reread;
        }
        // A node holding a reference may still simplify to `false` once every body is known, as
        // `canonicalize` simplifies it; it is resolved and named the same way here.
        let mut resolved_reasons = AHashMap::default();
        if !parsed.with_reference.is_empty() {
            if let Some(resolved) = ref_merge::MergedDocument::of(&parsed, &context) {
                for (key, body) in resolved.definitions() {
                    if matches!(body.kind(), SchemaKind::False) {
                        parsed
                            .parsed_definitions
                            .insert(Arc::clone(key), parse::ParsedBody::Unsatisfiable);
                    }
                }
                let unresolved: AHashMap<NodeIdentity, &Schema> = parsed
                    .with_reference
                    .iter()
                    .map(|(address, schema)| (*address, schema))
                    .collect();
                resolve_nodes(
                    self.prepared.document,
                    &unresolved,
                    &resolved,
                    &parsed.kept(),
                    &mut resolved_reasons,
                );
            }
        }
        let mut named = AHashSet::default();
        let reasons = parsed
            .parsed_nodes
            .values()
            .filter_map(|node| match node {
                parse::ParsedNode::Unsatisfiable(reason) => Some(reason),
                parse::ParsedNode::Reference(_) => None,
            })
            .chain(resolved_reasons.values());
        for reason in reasons {
            reason.for_each_node(&mut |address| {
                named.insert(address);
            });
        }
        let mut empties = Vec::new();
        let mut located = AHashMap::default();
        locate_unsatisfiable(
            self.prepared.document,
            &mut String::new(),
            &parsed,
            &resolved_reasons,
            &named,
            &mut empties,
            &mut located,
        );
        Ok(empties
            .into_iter()
            .map(|(pointer, value, reason)| {
                let reason = resolve_reason(reason, &pointer, value, &located);
                (pointer, reason)
            })
            .collect())
    }
}

impl<'a, N: DocumentNode + 'a> Prepared<'a, N> {
    /// `resolution` is `None` for a document of an unknown dialect: nothing resolves, and every
    /// selection stays verbatim.
    fn new(
        document: InputIn<'a, N>,
        draft: Draft,
        options: &CanonicalizeOptions<'_>,
        resolution: Option<(Registry<'a, N>, Uri<String>)>,
    ) -> Self {
        Self {
            document,
            draft,
            pattern_options: options.pattern_options,
            validate_formats: options
                .validate_formats
                .unwrap_or_else(|| formats_are_assertions_by_default(draft)),
            format_assertion: options.validate_formats,
            ignore_unknown_formats: options.ignore_unknown_formats,
            resolution,
            regexes: SharedRegexes::default(),
            seed: Mutex::new(None),
            nodes: OnceLock::new(),
        }
    }

    /// Canonicalize the document itself.
    fn canonicalize(&self) -> Result<CanonicalSchema, CanonicalizationError> {
        self.reduce(&JsonOf::<N>::reborrow(self.document.clone()), None)
    }

    fn context(&self) -> CanonicalizationContext {
        CanonicalizationContext::new(self.draft, self.pattern_options, self.validate_formats)
            .asserting_formats_as_told(self.format_assertion)
            .ignoring_unknown_formats(self.ignore_unknown_formats)
            .sharing_regexes(Arc::clone(&self.regexes))
    }

    /// A context for reading a schema of this document out of a resource written in `draft`.
    fn selecting(&self, draft: Option<Draft>) -> CanonicalizationContext {
        match draft {
            Some(draft) => self.context().selecting_from(draft),
            None => self.context(),
        }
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

    fn reduce<'r>(
        &'r self,
        target: &InputIn<'r, N>,
        resource: Option<(Resolver<'r, N>, Draft)>,
    ) -> Result<CanonicalSchema, CanonicalizationError> {
        let opaque = |target: &InputIn<'r, N>, reason: RawReason, pointer: Option<Arc<str>>| {
            CanonicalSchema::new(
                Schema::new(SchemaKind::Raw(RawJson::new(
                    target.to_value().into_owned(),
                    reason,
                    pointer,
                ))),
                self.draft,
                IntegerRule::of(self.draft),
                self.pattern_options,
                self.validate_formats,
                self.ignore_unknown_formats,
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
                .and_then(|address| pointer_to::<N>(target, &mut String::new(), address));
            opaque(target, reason, pointer)
        };
        let simplified = |parsed: parse::ParseOutput, context: &CanonicalizationContext| {
            let parsed =
                emptiness::simplify_definitions(parsed, target.clone(), context, &resolver)?;
            // Simplified with every body known, so this entry point and the set operations agree.
            Ok::<_, CanonicalizationError>(ref_merge::through_targets(parsed, context))
        };
        let context = self.selecting(selected_from);
        let seed = self.seed();
        let (parsed, grown) = parse::parse(target.clone(), &context, &resolver, seed.as_deref())?;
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
            let (reread, _) = parse::parse(target.clone(), &as_draft4, &resolver, None)?;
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
                    .get_or_init(|| parse::node_identities::<N>(&self.document))
            })),
        );
        Ok(CanonicalSchema::new(
            inner,
            self.draft,
            integers,
            self.pattern_options,
            self.validate_formats,
            self.ignore_unknown_formats,
            definitions,
            local,
        ))
    }
}

/// What a JSON Pointer escapes to stand in a URI fragment a lookup decodes.
const POINTER_IN_FRAGMENT: &percent_encoding::AsciiSet = &percent_encoding::CONTROLS.add(b'%');

/// Validate the document and index it for reference resolution.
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
        return Ok(PreparedDocument {
            prepared: Prepared::new(value, draft, options, None),
        });
    }
    validate_schema(draft, value, options.validate_formats)?;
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
    let base_uri = normalize_base_uri(&registry, &base_uri);
    Ok(PreparedDocument {
        prepared: Prepared::new(value, draft, options, Some((registry, base_uri))),
    })
}

/// [`prepare`] for a schema held in the representation `F`, read in place.
fn prepare_node<'a, 'r: 'a, F: Reborrow>(
    schema: F::Node<'a>,
    options: &CanonicalizeOptions<'r>,
) -> Result<Prepared<'a, MixedNode<'a, F>>, CanonicalizationError> {
    // Only a boolean or object is a schema document.
    if !matches!(schema.json_type(), JsonType::Boolean | JsonType::Object) {
        return Err(CanonicalizationError::InvalidSchemaType(
            schema.to_value().to_string(),
        ));
    }
    let document = MixedNode::<F>::Native(schema.clone());
    // Only `$schema` decides the draft, so it alone is read out of the document.
    let declared = match schema
        .as_object()
        .and_then(|map| map.member("$schema"))
        .and_then(|declared| declared.as_string())
    {
        Some(declared) => json!({ "$schema": declared }),
        None => json!({}),
    };
    let draft = detect_draft(&declared, options.draft, options.registry)?;
    if draft == Draft::Unknown {
        return Ok(Prepared::new(document, draft, options, None));
    }
    if options.validate_formats == Some(false) {
        // The meta-schema validators with `format`s unchecked read `serde_json` values.
        validate_schema(draft, &schema.to_value(), options.validate_formats)?;
    } else {
        validate_schema_for::<F>(draft, &schema)?;
    }
    let id = ResourceRef::<F>::from_node(schema, draft).node_id();
    let base_uri = resolve_base_uri(options.base_uri.as_ref(), id.as_deref())?;
    let mut builder = match options.registry {
        Some(registry) => registry.extend(iter::empty::<(&str, &Value)>())?,
        None => Registry::new(),
    };
    if let Some(retriever) = &options.retriever {
        builder = builder.retriever(Arc::clone(retriever));
    }
    let registry = builder
        .draft(draft)
        .prepare_with::<Mixed<F>>([(base_uri.as_str(), document.clone())])?;
    let base_uri = normalize_base_uri(&registry, &base_uri);
    Ok(Prepared::new(
        document,
        draft,
        options,
        Some((registry, base_uri)),
    ))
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
        document: PreparedDocument {
            prepared: Prepared::new(document, draft, options, Some((registry, base_uri))),
        },
    })
}

/// [`validate_schema`] for a schema held in the representation `F`.
fn validate_schema_for<F: Json>(
    draft: Draft,
    schema: &F::Node<'_>,
) -> Result<(), ValidationError<'static>> {
    if schema.as_object().is_none_or(|map| map.is_empty()) {
        return Ok(());
    }
    let mut nested = Vec::new();
    if declares_nested_schema::<F>(schema) {
        collect_nested_dialects::<F>(draft, draft, schema, &mut nested);
    }
    if nested.is_empty() {
        return meta::validate_with_draft::<F>(draft, schema.clone())
            .map_err(ValidationError::to_owned);
    }
    // Each subschema whose `$schema` names another draft is validated against that draft's
    // meta-schema, so the enclosing one sees it as `{}`.
    let mut subschemas = Vec::with_capacity(nested.len());
    let enclosing =
        without_nested_dialects::<F>(schema, &nested, &Location::new(), &mut subschemas)
            .unwrap_or_else(|| BuiltNode::Input(schema.clone()));
    meta::validate_with_draft::<Built<F>>(draft, enclosing).map_err(ValidationError::to_owned)?;
    for (location, draft, contents) in subschemas {
        validate_schema_for::<F>(draft, &contents)
            .map_err(|error| error.with_instance_path_prefix(&location))?;
    }
    Ok(())
}

/// Subschemas below `schema` whose `$schema` names a draft other than `meta_draft`, the draft whose
/// meta-schema the enclosing schema is validated against.
fn collect_nested_dialects<'a, F: Json>(
    draft: Draft,
    meta_draft: Draft,
    schema: &F::Node<'a>,
    nested: &mut Vec<(F::Node<'a>, Draft)>,
) {
    for subschema in draft.subresource_nodes::<F>(schema) {
        let subschema_draft = draft.detect_node::<F>(&subschema);
        if subschema_draft != meta_draft && subschema_draft != Draft::Unknown {
            nested.push((subschema, subschema_draft));
        } else {
            collect_nested_dialects::<F>(subschema_draft, meta_draft, &subschema, nested);
        }
    }
}

/// `value` with every `nested` subschema replaced by `{}`, which every draft accepts; `None` where
/// nothing below it is replaced. The replaced subschemas are recorded with their location.
fn without_nested_dialects<'a, F: Json>(
    value: &F::Node<'a>,
    nested: &[(F::Node<'a>, Draft)],
    location: &Location,
    replaced: &mut Vec<(Location, Draft, F::Node<'a>)>,
) -> Option<BuiltNode<'a, F>> {
    if let Some((_, draft)) = nested.iter().find(|(subschema, _)| {
        subschema.identity().is_some() && subschema.identity() == value.identity()
    }) {
        replaced.push((location.clone(), *draft, value.clone()));
        return Some(Members::default().into_node());
    }
    if let Some(map) = value.as_object() {
        let mut members: Option<Members<'a, F>> = None;
        for (key, child) in map.members() {
            if let Some(child) =
                without_nested_dialects::<F>(&child, nested, &location.join(key.as_ref()), replaced)
            {
                members
                    .get_or_insert_with(|| {
                        Members::of(
                            &BuiltNode::<F>::Input(value.clone())
                                .as_object()
                                .expect("checked to be an object"),
                        )
                    })
                    .insert(key.as_ref(), child);
            }
        }
        return members.map(Members::into_node);
    }
    if let Some(items) = value.as_array() {
        let mut elements: Vec<BuiltNode<'a, F>> = Vec::with_capacity(items.len());
        let mut changed = false;
        for (index, child) in items.elements().enumerate() {
            match without_nested_dialects::<F>(&child, nested, &location.join(index), replaced) {
                Some(child) => {
                    elements.push(child);
                    changed = true;
                }
                None => elements.push(BuiltNode::Input(child)),
            }
        }
        return changed.then(|| BuiltNode::array(elements));
    }
    None
}

/// Whether some subschema below the root of `schema` writes `$schema`.
fn declares_nested_schema<F: Json>(schema: &F::Node<'_>) -> bool {
    let mut pending: Vec<F::Node<'_>> = match schema.as_object() {
        Some(map) => map.values().collect(),
        None => return false,
    };
    while let Some(node) = pending.pop() {
        if let Some(map) = node.as_object() {
            if map.len() <= F::MEMBERS_PER_PROPERTY {
                for (key, member) in map.members() {
                    if key.as_ref() == "$schema" {
                        return true;
                    }
                    pending.push(member);
                }
            } else if map.member("$schema").is_some() {
                return true;
            } else {
                pending.extend(map.values());
            }
        } else if let Some(items) = node.as_array() {
            pending.extend(items.elements());
        }
    }
    false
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
    options
        .draft_for(value)
        .map_err(CanonicalizationError::from)
}

/// Whether the body `key` names is unsatisfiable, reading through a chain of pointers as
/// [`CanonicalSchema::satisfiability`] does.
fn names_unsatisfiable_body(parsed: &parse::ParseOutput, key: &str) -> bool {
    let mut key = key;
    let mut walked: Vec<&str> = Vec::new();
    loop {
        if walked.contains(&key) {
            return false;
        }
        walked.push(key);
        match parsed.parsed_definitions.get(key) {
            Some(parse::ParsedBody::Unsatisfiable) => return true,
            Some(parse::ParsedBody::Reference(next)) => {
                key = next.as_ref();
                continue;
            }
            None => {}
        }
        let body = if key == ROOT_DEFINITION_KEY {
            &parsed.root
        } else {
            match parsed.definitions.get(key) {
                Some(body) => body,
                None => return false,
            }
        };
        match body.kind() {
            SchemaKind::False => return true,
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
            | SchemaKind::Raw(_) => return false,
        }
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
fn pointer_to<N: DocumentNode>(
    value: &InputIn<'_, N>,
    pointer: &mut String,
    address: NodeIdentity,
) -> Option<Arc<str>> {
    if value.identity() == Some(address) {
        return Some(Arc::from(pointer.as_str()));
    }
    let restore = pointer.len();
    if let Some(map) = value.as_object() {
        for (key, child) in map.members() {
            pointer.push('/');
            referencing::write_escaped_str(pointer, key.as_ref());
            if let Some(found) = pointer_to::<N>(&child, pointer, address) {
                return Some(found);
            }
            pointer.truncate(restore);
        }
    } else if let Some(items) = value.as_array() {
        let mut index_buffer = itoa::Buffer::new();
        for (index, child) in items.elements().enumerate() {
            pointer.push('/');
            pointer.push_str(index_buffer.format(index));
            if let Some(found) = pointer_to::<N>(&child, pointer, address) {
                return Some(found);
            }
            pointer.truncate(restore);
        }
    }
    None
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
    unresolved: &AHashMap<NodeIdentity, &Schema>,
    resolved: &ref_merge::MergedDocument,
    kept: &parse::Kept<'_>,
    out: &mut AHashMap<NodeIdentity, parse::RecordedReason>,
) {
    let address = parse::value_address(value);
    if let (Some(schema), Value::Object(map)) = (unresolved.get(&address), value) {
        let simplifies_to_false = resolved
            .merge(schema)
            .is_some_and(|simplified| matches!(simplified.kind(), SchemaKind::False));
        if simplifies_to_false {
            let sides: Vec<(parse::PartKind, Schema)> = kept
                .parts
                .get(&address)
                .expect("an unresolved node kept its sides")
                .iter()
                .map(|(kind, side)| (*kind, resolved.merge(side).unwrap_or_else(|| side.clone())))
                .collect();
            out.insert(
                address,
                parse::attribute::<parse::ReadAs<&Value, Rewriting>>(
                    address,
                    &BuiltObject::Input(map),
                    &sides,
                    resolved.context(),
                    kept,
                ),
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

/// Walk `value` alongside what the parse made of each node, collecting the empty nodes and the
/// pointer of every node a recorded cause names.
fn locate_unsatisfiable<'v>(
    value: &'v Value,
    pointer: &mut String,
    parsed: &'v parse::ParseOutput,
    resolved: &'v AHashMap<NodeIdentity, parse::RecordedReason>,
    named: &AHashSet<NodeIdentity>,
    empties: &mut Vec<(String, &'v Value, Emptiness<'v>)>,
    located: &mut AHashMap<NodeIdentity, (String, &'v Value)>,
) {
    let address = parse::value_address(value);
    if named.contains(&address) {
        located.insert(address, (pointer.clone(), value));
    }
    if let Some(reason) = resolved.get(&address) {
        empties.push((pointer.clone(), value, Emptiness::Recorded(reason)));
    } else {
        match parsed.parsed_nodes.get(&address) {
            Some(parse::ParsedNode::Unsatisfiable(reason)) => {
                empties.push((pointer.clone(), value, Emptiness::Recorded(reason)));
            }
            Some(parse::ParsedNode::Reference(key)) if names_unsatisfiable_body(parsed, key) => {
                empties.push((pointer.clone(), value, Emptiness::ReferenceBody));
            }
            Some(parse::ParsedNode::Reference(_)) | None => {}
        }
    }
    let restore = pointer.len();
    match value {
        Value::Object(map) => {
            for (key, child) in map {
                pointer.push('/');
                referencing::write_escaped_str(pointer, key);
                locate_unsatisfiable(child, pointer, parsed, resolved, named, empties, located);
                pointer.truncate(restore);
            }
        }
        Value::Array(items) => {
            let mut index_buffer = itoa::Buffer::new();
            for (index, child) in items.iter().enumerate() {
                pointer.push('/');
                pointer.push_str(index_buffer.format(index));
                locate_unsatisfiable(child, pointer, parsed, resolved, named, empties, located);
                pointer.truncate(restore);
            }
        }
        Value::Null | Value::Bool(_) | Value::Number(_) | Value::String(_) => {}
    }
}

fn resolve_reason(
    reason: Emptiness<'_>,
    pointer: &str,
    value: &Value,
    located: &AHashMap<NodeIdentity, (String, &Value)>,
) -> UnsatisfiableReason {
    match reason {
        Emptiness::Recorded(parse::RecordedReason::Literal) => UnsatisfiableReason::Literal,
        Emptiness::Recorded(parse::RecordedReason::Empty(cause)) => {
            UnsatisfiableReason::Empty(resolve_cause(cause, pointer, value, located))
        }
        Emptiness::Recorded(parse::RecordedReason::Conflict(causes)) => {
            UnsatisfiableReason::Conflict(
                causes
                    .iter()
                    .map(|cause| resolve_cause(cause, pointer, value, located))
                    .collect(),
            )
        }
        Emptiness::ReferenceBody => UnsatisfiableReason::Empty(Cause {
            pointer: pointer.to_string(),
            keywords: family_keywords(parse::PartKind::Reference, value),
        }),
    }
}

/// A cause naming a node the document does not hold (a rewritten object's child) falls back to
/// what it was narrowed from, and past that to the keyword holding it at the empty node itself.
fn resolve_cause(
    cause: &parse::RecordedCause,
    enclosing: &str,
    enclosing_value: &Value,
    located: &AHashMap<NodeIdentity, (String, &Value)>,
) -> Cause {
    match located.get(&cause.node) {
        Some((pointer, value)) => Cause {
            pointer: pointer.clone(),
            keywords: cause
                .kind
                .map_or_else(Vec::new, |kind| family_keywords(kind, value)),
        },
        None => match &cause.origin {
            Some(origin) => resolve_cause(origin, enclosing, enclosing_value, located),
            None => Cause {
                pointer: enclosing.to_string(),
                keywords: family_keywords(
                    cause.kind.unwrap_or(parse::PartKind::Branch),
                    enclosing_value,
                ),
            },
        },
    }
}

/// The family's keywords the object holds, in family order.
fn family_keywords(kind: parse::PartKind, value: &Value) -> Vec<String> {
    let map = value.as_object().expect("a cause names a schema object");
    kind.keywords()
        .iter()
        .filter(|keyword| map.contains_key(**keyword))
        .map(|keyword| (*keyword).to_string())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::{options, parse, CanonicalizationContext, PreparedDocument};
    use serde_json::{json, Map, Value};
    use test_case::test_case;

    /// Whether the parse of `document` modeled it, and how many intersections it took.
    fn parse_cost(document: &Value) -> (bool, u64) {
        parse_cost_within(document, None)
    }

    /// [`parse_cost`] with the run allowed `budget` intersections in place of a whole document's.
    fn parse_cost_within(document: &Value, budget: Option<u64>) -> (bool, u64) {
        let prepared = options().prepare(document).expect("prepares");
        let (registry, base_uri) = prepared
            .prepared
            .resolution
            .as_ref()
            .expect("a known dialect");
        let resolver = registry.resolver(base_uri.clone());
        let mut context = CanonicalizationContext::new(
            prepared.prepared.draft,
            prepared.prepared.pattern_options,
            prepared.prepared.validate_formats,
        );
        if let Some(budget) = budget {
            context = context.within(budget);
        }
        let (parsed, _) = parse::parse(document, &context, &resolver, None).expect("parses");
        (parsed.is_some(), context.intersections_taken())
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
