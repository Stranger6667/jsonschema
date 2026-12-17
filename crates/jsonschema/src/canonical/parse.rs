//! Parsing schema documents into structural IR; anything not modeled stays `Raw`.
use std::{
    borrow::Cow, collections::BTreeSet, marker::PhantomData, mem, ops::Deref, rc::Rc, sync::Arc,
    vec,
};

use ahash::{AHashMap, AHashSet};

use jsonschema_value::{Array, Json, JsonNumber, Node, NodeIdentity, Object, Reborrow};
use referencing::{DocumentNode, Draft, Resolver, ResourceRef};
use serde_json::{Number, Value};

use crate::{
    canonical::{
        algebra,
        built::{built, equal, Built, BuiltNode, Direct, Members, Rewriting, Writes},
        context::{CanonicalizationContext, Dialect},
        draft4, emit, emptiness,
        ir::{
            canonicalize_value_set, type_set_schema, typed_group, ArrayLeaf, BoundCardinality,
            BoundNumber, BoundRational, CanonicalJson, ContainsConstraint, Distinctness, Divisors,
            ExcludedDivisors, IntegerLeaf, LengthBounds, NumberLeaf, ObjectLeaf, PropertyMap,
            Schema, SchemaKind, Side, StringFormat, StringLeaf,
        },
        negate, rename, CanonicalizationError, DefinitionMap, CANONICAL_REFERENCE_PREFIX,
        ROOT_DEFINITION_KEY,
    },
    compiler::formats_are_assertions_by_default,
    options::PatternSyntax,
    JsonType, JsonTypeSet, SerdeJson,
};

/// The representation the document a parse reads is held in.
pub(crate) type JsonOf<N> = <N as DocumentNode>::Json;
/// A node of the document, or of a schema the parse writes itself.
/// How a parse reads nodes of `N`: as they are, or as schemas it wrote out of them.
pub(crate) type ReadOf<N> = Built<JsonOf<DocumentOf<N>>, WritesOf<N>>;
pub(crate) type NodeIn<'v, N> = <ReadOf<N> as Json>::Node<'v>;
/// An object a parse writes, of nodes read in `N`.
type WrittenMembers<'v, N> = Members<'v, JsonOf<DocumentOf<N>>, WritesOf<N>>;
/// A node of the document as it holds it.
pub(crate) type InputIn<'v, N> = <JsonOf<N> as Json>::Node<'v>;
type DocumentOf<N> = <N as Read>::Document;
type WritesOf<N> = <N as Read>::Writes;

/// A document as one parse reads it: writing schemas of its own beside its nodes, or not.
pub(crate) trait Read: Clone {
    type Document: DocumentNode;
    type Writes: Writes;
}

/// The parse of a document in `N` that writes as `M` does.
pub(crate) struct ReadAs<N, M>(PhantomData<(N, M)>);

impl<N, M> Clone for ReadAs<N, M> {
    fn clone(&self) -> Self {
        ReadAs(PhantomData)
    }
}

impl<N: DocumentNode, M: Writes> Read for ReadAs<N, M> {
    type Document = N;
    type Writes = M;
}
type ObjectIn<'v, N> = <NodeIn<'v, N> as Node<'v, ReadOf<N>>>::Object;
type ArrayIn<'v, N> = <NodeIn<'v, N> as Node<'v, ReadOf<N>>>::Array;
type NumberIn<'v, N> = <NodeIn<'v, N> as Node<'v, ReadOf<N>>>::Number;
type MembersIn<'v, N> = <ObjectIn<'v, N> as Object<'v, ReadOf<N>>>::MembersIter;
type ElementsIn<'v, N> = <ArrayIn<'v, N> as Array<'v, ReadOf<N>>>::ElementsIter;

/// A node by its JSON type, to match keywords on.
enum Shape<'v, N: Read> {
    Null,
    Bool(bool),
    Number(NumberIn<'v, N>),
    String(Cow<'v, str>),
    Array(ArrayIn<'v, N>),
    Object(ObjectIn<'v, N>),
}

fn shape<'v, N: Read>(node: &NodeIn<'v, N>) -> Shape<'v, N> {
    const TYPED: &str = "a node reads as its own JSON type";
    // Most nodes a parse reads are objects, which one read tells apart.
    if let Some(map) = node.as_object() {
        return Shape::Object(map);
    }
    match node.json_type() {
        JsonType::Null => Shape::Null,
        JsonType::Boolean => Shape::Bool(node.as_boolean().expect(TYPED)),
        JsonType::Integer | JsonType::Number => Shape::Number(node.as_number().expect(TYPED)),
        JsonType::String => Shape::String(node.as_string().expect(TYPED)),
        JsonType::Array => Shape::Array(node.as_array().expect(TYPED)),
        JsonType::Object => Shape::Object(node.as_object().expect(TYPED)),
    }
}

/// The key a parse names a node by.
pub(crate) fn address(identity: Option<NodeIdentity>) -> NodeIdentity {
    identity.expect("a schema node has an identity")
}

/// The key a parse names a `serde_json` node by.
pub(crate) fn value_address(value: &Value) -> NodeIdentity {
    address(Node::<SerdeJson>::identity(&value))
}

/// Root IR plus every symbolic `$ref` target parsed during canonicalization.
pub(crate) struct ParseOutput {
    pub(crate) root: Schema,
    pub(crate) definitions: DefinitionMap,
    /// Whether any `$ref` resolved during this parse. `reference_to_definition` is the only
    /// producer of `SchemaKind::Reference`, so `false` means the emptiness pass has no graph to
    /// build.
    pub(crate) has_references: bool,
    /// Whether some resource read is written in Draft 4 under a later document. Its `integer`
    /// was read by the rule of the run, which a run under the document's own rule gets wrong.
    pub(crate) reads_draft4_under_a_later_draft: bool,
    /// The choices between pointers left undecided for want of a body still being parsed.
    pub(crate) pending_choices: Vec<Vec<Schema>>,
    /// Which keys name a body written inside this document rather than a resource retrieved from
    /// outside it. Only these may be renamed apart when two documents are merged: two documents
    /// binding one *external* resource to different bodies disagree about the resource itself.
    pub(crate) definition_origins: DefinitionOrigins,
    /// What this parse made of each node it read, for the nodes that can be unsatisfiable.
    pub(crate) parsed_nodes: AHashMap<NodeIdentity, ParsedNode>,
    /// The same for each definition body, kept whether or not the final IR still reads it.
    pub(crate) parsed_definitions: AHashMap<Arc<str>, ParsedBody>,
    /// The sides of the nodes `drill` may look into, `base` first. Filled only when recording.
    pub(crate) kept_parts: AHashMap<NodeIdentity, Vec<(PartKind, Schema)>>,
    /// The target each definition key was generated for. Filled only when recording.
    pub(crate) sources: AHashMap<Arc<str>, NodeIdentity>,
    /// Nodes whose form holds a reference, with that form: once every body is known they may
    /// still reduce to `false`. Filled only when recording.
    pub(crate) with_reference: Vec<(NodeIdentity, Schema)>,
}

impl ParseOutput {
    pub(crate) fn kept(&self) -> Kept<'_> {
        Kept {
            parts: &self.kept_parts,
            sources: &self.sources,
        }
    }
}

/// The definition bodies the reads of one document have parsed, for reuse by its later reads.
///
/// A body follows from the document, so selecting a different subschema out of the same document
/// reaches the same bodies; without this each selection parses every one of them again. Grown out
/// of the reads a caller asks for, so holding it costs no parse of its own.
pub(crate) struct Seed {
    definitions: DefinitionMap,
    /// Each key mapped to the bodies pointing at it, so a read finds what reaches its own root
    /// without walking every body.
    referrers: Referrers,
    /// Addresses, never read through: a source is only ever compared for identity, and keeping
    /// them as references would tie the seed to the borrow that produced it.
    sources: AHashMap<Arc<str>, NodeIdentity>,
    /// Whether some body was read from a Draft 4 resource under a later document.
    reads_draft4_under_a_later_draft: bool,
}

type Referrers = AHashMap<Arc<str>, Vec<Arc<str>>>;

impl Seed {
    /// What `seed` becomes once a parse of `root` that reached `definitions` is merged in; `None`
    /// when that parse reached no body the seed does not already hold.
    fn grown(
        seed: Option<&Seed>,
        root: NodeIdentity,
        parsed_root: &Schema,
        definitions: &DefinitionMap,
        sources: AHashMap<Arc<str>, NodeIdentity>,
        reads_draft4_under_a_later_draft: bool,
    ) -> Option<Seed> {
        // Only bodies the seed lacks: the ones it holds point at no `#`.
        let mut added: DefinitionMap = definitions
            .iter()
            .filter(|(key, _)| seed.is_none_or(|seed| !seed.definitions.contains_key(*key)))
            .map(|(key, body)| (Arc::clone(key), body.clone()))
            .collect();
        // `#` names the root of this read, a different subschema in a later one. Pointing it at the
        // root's own key, with the root kept as that key's body, keeps every body valid in any read.
        let root_key = sole_key(&sources, root);
        if let Some(key) = &root_key {
            let renames = AHashMap::from_iter([(Arc::from(ROOT_DEFINITION_KEY), Arc::clone(key))]);
            for body in added.values_mut() {
                *body = rename::rename_references(body, &renames);
            }
            if seed.is_none_or(|seed| !seed.definitions.contains_key(key)) {
                added.insert(
                    Arc::clone(key),
                    rename::rename_references(parsed_root, &renames),
                );
            }
        }
        let mut referrers = Referrers::default();
        for (key, reached) in emptiness::reference_edges(&Schema::truthy(), &added) {
            for (target, _) in reached {
                referrers.entry(target).or_default().push(Arc::clone(&key));
            }
        }
        if root_key.is_none() {
            let tied = reaching(&referrers, [Arc::from(ROOT_DEFINITION_KEY)].into());
            added.retain(|key, _| !tied.contains(key));
            for keys in referrers.values_mut() {
                keys.retain(|key| !tied.contains(key));
            }
        }
        let Some(seed) = seed else {
            return Some(Seed {
                definitions: added,
                referrers,
                sources,
                reads_draft4_under_a_later_draft,
            });
        };
        // A seeded parse returns the seed's own keys too, so equal counts mean nothing new.
        if sources.len() <= seed.sources.len() && added.is_empty() {
            return None;
        }
        let mut merged = seed.definitions.clone();
        merged.extend(added);
        let mut merged_referrers = seed.referrers.clone();
        for (target, keys) in referrers {
            merged_referrers.entry(target).or_default().extend(keys);
        }
        Some(Seed {
            definitions: merged,
            referrers: merged_referrers,
            sources,
            reads_draft4_under_a_later_draft: reads_draft4_under_a_later_draft
                || seed.reads_draft4_under_a_later_draft,
        })
    }

    /// The bodies a read starting at `root` can reuse, with what points at `root` pointing at `#`,
    /// as that read writes it.
    fn definitions_for(&self, root: NodeIdentity) -> DefinitionMap {
        let keys: AHashSet<Arc<str>> = self
            .sources
            .iter()
            .filter(|(_, source)| **source == root)
            .map(|(key, _)| Arc::clone(key))
            .collect();
        if keys.is_empty() {
            return self.definitions.clone();
        }
        if let Some(key) = sole_key(&self.sources, root) {
            let mut definitions = self.definitions.clone();
            let renames = AHashMap::from_iter([(Arc::clone(&key), Arc::from(ROOT_DEFINITION_KEY))]);
            for referrer in self.referrers.get(&key).into_iter().flatten() {
                if let Some(body) = definitions.get_mut(referrer) {
                    *body = rename::rename_references(body, &renames);
                }
            }
            return definitions;
        }
        // Several keys name `root`, or a dynamic scope specializes one, and only some of them read
        // as `#`: parse again whatever reaches any.
        let tied = reaching(&self.referrers, keys);
        self.definitions
            .iter()
            .filter(|(key, _)| !tied.contains(*key))
            .map(|(key, body)| (Arc::clone(key), body.clone()))
            .collect()
    }
}

/// The key a read rooted at `root` writes as `#`: the only one naming it, unspecialized.
fn sole_key(sources: &AHashMap<Arc<str>, NodeIdentity>, root: NodeIdentity) -> Option<Arc<str>> {
    let mut keys = sources.iter().filter(|(_, source)| **source == root);
    let (key, _) = keys.next()?;
    (keys.next().is_none() && !key.contains("|dyn=")).then(|| Arc::clone(key))
}

/// `targets` plus every key whose body reaches one of them, directly or through other bodies.
fn reaching(referrers: &Referrers, targets: AHashSet<Arc<str>>) -> AHashSet<Arc<str>> {
    let mut pending: Vec<Arc<str>> = targets.iter().cloned().collect();
    let mut tied = targets;
    while let Some(key) = pending.pop() {
        for referrer in referrers.get(&key).into_iter().flatten() {
            if tied.insert(Arc::clone(referrer)) {
                pending.push(Arc::clone(referrer));
            }
        }
    }
    tied
}

/// Parse a document into structural IR when every construct is modeled; `Ok((None, _))` keeps it
/// `Raw`. Keywords the draft does not define are annotations the validator ignores, so they never
/// block modeling - except an unknown `$schema`, whose dialect semantics are unknowable.
///
/// Reuses the bodies `seed` holds and hands back the seed this parse leaves behind, for the reads
/// of the same document that follow. The bodies come from a read a caller asked for rather than
/// from a pass of their own: a read that finished parsed each body it reached exactly, or it would
/// have declined as a whole. The seed comes back `None` where the parse reached no body it lacks.
pub(crate) fn parse<'a, N: DocumentNode + 'a>(
    value: InputIn<'a, N>,
    ctx: &CanonicalizationContext,
    resolver: &Resolver<'a, N>,
    seed: Option<&Seed>,
) -> Result<(Option<ParseOutput>, Option<Seed>), CanonicalizationError> {
    let root = address(value.identity());
    let (output, sources) = parse_capturing(
        value,
        ctx,
        resolver,
        &Assumptions::default(),
        Pruning::Prune,
        Recording::Skip,
        seed,
    )?;
    let grown = output.as_ref().and_then(|output| {
        Seed::grown(
            seed,
            root,
            &output.root,
            &output.definitions,
            sources,
            output.reads_draft4_under_a_later_draft,
        )
    });
    Ok((output, grown))
}

/// [`parse`] also noting what each document node parsed to, which only
/// [`PreparedDocument::unsatisfiable`](crate::canonical::PreparedDocument::unsatisfiable)
/// reads. Recording allocates per-node maps, so every other caller skips it.
pub(crate) fn parse_tracking_nodes<'a, N: DocumentNode + 'a>(
    value: InputIn<'a, N>,
    ctx: &CanonicalizationContext,
    resolver: &Resolver<'a, N>,
) -> Result<Option<ParseOutput>, CanonicalizationError> {
    parse_inner(
        value,
        ctx,
        resolver,
        &Assumptions::default(),
        Pruning::Prune,
        Recording::Record,
        None,
    )
}

/// What a parse made of one document node: unsatisfiable, with why, or a pointer to another node.
pub(crate) enum ParsedNode {
    Unsatisfiable(RecordedReason),
    Reference(Arc<str>),
}

/// What a parse made of one definition body.
pub(crate) enum ParsedBody {
    Unsatisfiable,
    Reference(Arc<str>),
}

/// One part of the schema built from a schema object's keywords, by the keyword family that
/// produced it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PartKind {
    Base,
    String,
    Number,
    Array,
    Object,
    AnyOf,
    OneOf,
    Not,
    Conditional,
    Dependencies,
    DependentRequired,
    DependentSchemas,
    Reference,
    /// One `allOf` element; the i-th `Branch` tag of one schema object is `allOf[i]`.
    Branch,
}

impl PartKind {
    /// The keywords of the family, in the order a cause lists them. A branch that cannot be
    /// pointed at is named by the keyword holding it.
    pub(crate) fn keywords(self) -> &'static [&'static str] {
        match self {
            PartKind::Base => &["type", "enum", "const"],
            PartKind::String => &[
                "minLength",
                "maxLength",
                "pattern",
                "format",
                "contentEncoding",
                "contentMediaType",
                "contentSchema",
            ],
            PartKind::Number => &[
                "minimum",
                "maximum",
                "exclusiveMinimum",
                "exclusiveMaximum",
                "multipleOf",
            ],
            PartKind::Array => &[
                "items",
                "prefixItems",
                "additionalItems",
                "contains",
                "minContains",
                "maxContains",
                "minItems",
                "maxItems",
                "uniqueItems",
                "unevaluatedItems",
            ],
            PartKind::Object => &[
                "properties",
                "patternProperties",
                "additionalProperties",
                "required",
                "propertyNames",
                "minProperties",
                "maxProperties",
                "unevaluatedProperties",
            ],
            PartKind::AnyOf => &["anyOf"],
            PartKind::OneOf => &["oneOf"],
            PartKind::Not => &["not"],
            PartKind::Conditional => &["if", "then", "else"],
            PartKind::Dependencies => &["dependencies"],
            PartKind::DependentRequired => &["dependentRequired"],
            PartKind::DependentSchemas => &["dependentSchemas"],
            PartKind::Reference => &["$ref", "$dynamicRef", "$recursiveRef"],
            PartKind::Branch => &["allOf"],
        }
    }
}

/// A cause as the parse records it, by node address; the document walk turns it into a pointer.
#[derive(Clone)]
pub(crate) struct RecordedCause {
    pub(crate) node: NodeIdentity,
    /// `None` names the whole subschema at `node`.
    pub(crate) kind: Option<PartKind>,
    /// What this cause was narrowed from, reported instead when `node` has no pointer.
    pub(crate) origin: Option<Box<RecordedCause>>,
}

impl RecordedCause {
    fn family(node: NodeIdentity, kind: PartKind) -> Self {
        Self {
            node,
            kind: Some(kind),
            origin: None,
        }
    }

    fn whole(node: NodeIdentity) -> Self {
        Self {
            node,
            kind: None,
            origin: None,
        }
    }

    pub(crate) fn for_each_node(&self, visit: &mut impl FnMut(NodeIdentity)) {
        visit(self.node);
        if let Some(origin) = &self.origin {
            origin.for_each_node(visit);
        }
    }

    fn relabel(&mut self, from: NodeIdentity, to: NodeIdentity) {
        if self.node == from {
            self.node = to;
        }
        if let Some(origin) = &mut self.origin {
            origin.relabel(from, to);
        }
    }
}

#[derive(Clone)]
pub(crate) enum RecordedReason {
    Literal,
    Empty(RecordedCause),
    Conflict(Vec<RecordedCause>),
}

impl RecordedReason {
    /// Every address a cause names.
    pub(crate) fn for_each_node(&self, visit: &mut impl FnMut(NodeIdentity)) {
        match self {
            RecordedReason::Literal => {}
            RecordedReason::Empty(cause) => cause.for_each_node(visit),
            RecordedReason::Conflict(causes) => {
                for cause in causes {
                    cause.for_each_node(visit);
                }
            }
        }
    }

    fn relabel(&mut self, from: NodeIdentity, to: NodeIdentity) {
        match self {
            RecordedReason::Literal => {}
            RecordedReason::Empty(cause) => cause.relabel(from, to),
            RecordedReason::Conflict(causes) => {
                for cause in causes {
                    cause.relabel(from, to);
                }
            }
        }
    }
}

/// Targets a parse resolves to a fixed body rather than to a symbolic `Reference`.
#[derive(Default, Clone)]
pub(crate) struct Assumptions {
    /// Resolved as `false`.
    pub(crate) empty: AHashSet<Arc<str>>,
    /// Resolved as `true`.
    pub(crate) accepts_all: AHashSet<Arc<str>>,
    /// Bodies a finished round produced, for the decisions a target still being parsed cannot
    /// make. A body only ever narrows between rounds, so a decision made with this map stays the
    /// same.
    pub(crate) finished: DefinitionMap,
}

/// [`parse`] under `assumptions`.
///
/// One parse applies the `assumptions` of a whole round of resolving definitions, so every body
/// comes back canonicalized under them.
pub(crate) fn parse_with<'a, N: DocumentNode + 'a>(
    value: InputIn<'a, N>,
    ctx: &CanonicalizationContext,
    resolver: &Resolver<'a, N>,
    assumptions: &Assumptions,
) -> Result<Option<ParseOutput>, CanonicalizationError> {
    parse_inner(
        value,
        ctx,
        resolver,
        assumptions,
        Pruning::Prune,
        Recording::Skip,
        None,
    )
}

/// [`parse_with`] keeping every body, including those the `assumptions` made unreachable.
///
/// Replacing every reference to a key is what makes it unreachable, and resolving the definitions
/// reads that body to decide whether the assumption held - so pruning here would delete the
/// evidence.
pub(crate) fn parse_hypothesis<'a, N: DocumentNode + 'a>(
    value: InputIn<'a, N>,
    ctx: &CanonicalizationContext,
    resolver: &Resolver<'a, N>,
    assumptions: &Assumptions,
) -> Result<Option<ParseOutput>, CanonicalizationError> {
    parse_inner(
        value,
        ctx,
        resolver,
        assumptions,
        Pruning::Keep,
        Recording::Skip,
        None,
    )
}

/// Whether to note what each document node parsed to.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Recording {
    Record,
    Skip,
}

/// Whether to drop the definitions the emitted IR does not reference.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Pruning {
    Prune,
    Keep,
}

#[allow(clippy::needless_pass_by_value)] // By value, as every entry point taking a node.
fn parse_inner<'a, N: DocumentNode + 'a>(
    value: InputIn<'a, N>,
    ctx: &CanonicalizationContext,
    resolver: &Resolver<'a, N>,
    assumptions: &Assumptions,
    pruning: Pruning,
    recording: Recording,
    seed: Option<&Seed>,
) -> Result<Option<ParseOutput>, CanonicalizationError> {
    Ok(parse_capturing(value, ctx, resolver, assumptions, pruning, recording, seed)?.0)
}

/// A parse attempt beside the definition sources it generated.
type CapturedParse = (Option<ParseOutput>, AHashMap<Arc<str>, NodeIdentity>);

/// [`parse_inner`], handing back the definition sources so a document parse can seed later ones.
// By value, as every entry point taking a node.
#[allow(clippy::too_many_arguments, clippy::needless_pass_by_value)]
fn parse_capturing<'a, N: DocumentNode + 'a>(
    value: InputIn<'a, N>,
    ctx: &CanonicalizationContext,
    resolver: &Resolver<'a, N>,
    assumptions: &Assumptions,
    pruning: Pruning,
    recording: Recording,
    seed: Option<&Seed>,
) -> Result<CapturedParse, CanonicalizationError> {
    // A body that came out `false` accepts nothing, so every reference to it becomes `false` as
    // well - but `resolve_reference` can only replace a target whose body already finished parsing,
    // which makes that dependent on the order definitions were registered in. Re-parsing with the
    // empty keys added, until none are new, removes that: the result does not depend on the order.
    let mut assumed = assumptions.clone();
    let mut tracks = false;
    let mut reparsed_for_bodies = false;
    // Most documents need no schema written beside their nodes, so the first attempt reads them
    // only, and a document needing one is parsed again by a parse that writes.
    let mut writes = false;
    loop {
        let attempt = if writes {
            parse_once::<ReadAs<N, Rewriting>>(
                value.clone(),
                ctx,
                resolver,
                &assumed,
                pruning,
                tracks,
                recording,
                seed,
            )?
        } else {
            parse_once::<ReadAs<N, Direct>>(
                value.clone(),
                ctx,
                resolver,
                &assumed,
                pruning,
                tracks,
                recording,
                seed,
            )?
        };
        if attempt.needs_rewrite {
            debug_assert!(!writes, "a parse that writes never requests writing");
            writes = true;
            continue;
        }
        if attempt.needs_dynamic_scope {
            debug_assert!(!tracks, "a tracked parse never requests tracking");
            // A referenced resource has a dynamic reference the root document does not, so the
            // definitions generated so far were keyed without the environment; reparse with it
            // tracked. Untracked keys have an empty digest, the same string a tracked parse
            // generates for them, so the assumed set stays valid.
            tracks = true;
            continue;
        }
        let sources = attempt.sources;
        let Some(parsed) = attempt.output else {
            return Ok((None, sources));
        };
        let mut grew = false;
        for (key, body) in &parsed.definitions {
            if matches!(body.kind(), SchemaKind::False) {
                grew |= assumed.empty.insert(Arc::clone(key));
            }
        }
        if !grew {
            // A choice between pointers reads the bodies they name, and one still being parsed has
            // none to read - which would make the form depend on the order the targets registered
            // in. One re-parse with this round's bodies known decides every such choice: what the
            // choice reads off a body is which types it accepts, and simplifying one cannot change
            // that.
            let reparse_for_choices = !reparsed_for_bodies
                && parsed.pending_choices.iter().any(|branches| {
                    algebra::one_of_becomes_any_of(branches, &parsed.definitions, ctx)
                });
            if reparse_for_choices {
                reparsed_for_bodies = true;
                assumed.finished = parsed.definitions.clone();
                continue;
            }
            return Ok((Some(parsed), sources));
        }
    }
}

/// One parse attempt plus whether a lazily-resolved target turned out to need the dynamic scope.
struct DocumentParse {
    output: Option<ParseOutput>,
    needs_rewrite: bool,
    needs_dynamic_scope: bool,
    sources: AHashMap<Arc<str>, NodeIdentity>,
}

fn parse_once<'a, N: Read + 'a>(
    value: InputIn<'a, N::Document>,
    ctx: &CanonicalizationContext,
    resolver: &Resolver<'a, N::Document>,
    assumptions: &Assumptions,
    pruning: Pruning,
    tracks_dynamic_scope: bool,
    recording: Recording,
    seed: Option<&Seed>,
) -> Result<DocumentParse, CanonicalizationError> {
    ctx.forget_decline();
    let document = address(value.identity());
    let mut state = ParseState::new(
        document,
        resolver.base_uri().as_str(),
        assumptions,
        recording,
        seed,
    );
    if !tracks_dynamic_scope {
        state.dynamic_scope = DynamicScope::Untracked {
            needs_tracking: false,
        };
    }
    let scope = Scope::<N>::of_document(resolver.clone(), ctx);
    state.facts.reads_another_draft |= scope.reads_another_draft();
    state.facts.reads_draft4_under_a_later_draft |= scope.is_draft4_under_a_later_document();
    let parsed = if matches!(scope.draft(), Draft::Unknown) && scope.reads_another_draft() {
        None
    } else {
        parse_root(value, ctx, &scope, &mut state)?
    };
    if state.needs_rewrite {
        return Ok(DocumentParse {
            output: None,
            needs_rewrite: true,
            needs_dynamic_scope: false,
            sources: AHashMap::default(),
        });
    }
    // An intermediate intersection the IR cannot express exactly may have produced nodes, so
    // discard the whole document rather than just that pairing site. An `allOf` outgrowing what the
    // run may write out leaves the same partial nodes behind.
    if ctx.saw_inexact_intersection() || ctx.outgrew_distribution() {
        return Ok(DocumentParse {
            output: None,
            needs_rewrite: false,
            needs_dynamic_scope: state.dynamic_scope.needs_tracking(),
            sources: state.sources,
        });
    }
    let Some(root) = parsed else {
        ctx.note_declined(document);
        return Ok(DocumentParse {
            output: None,
            needs_rewrite: false,
            needs_dynamic_scope: state.dynamic_scope.needs_tracking(),
            sources: state.sources,
        });
    };
    // What a resource of another draft says may have no keyword in the draft the form is written
    // in.
    if state.facts.reads_another_draft
        && !std::iter::once(&root)
            .chain(state.definitions.values())
            .all(|schema| {
                emit::has_keywords_for(schema, scope.document.draft)
                    && (scope.document.asserts_formats
                        || emit::formats_have_an_asserting_draft(schema))
            })
    {
        ctx.note_declined(document);
        return Ok(DocumentParse {
            output: None,
            needs_rewrite: false,
            needs_dynamic_scope: state.dynamic_scope.needs_tracking(),
            sources: state.sources,
        });
    }
    state.note_parsed_node(document, Some(&root));
    let needs_dynamic_scope = state.dynamic_scope.needs_tracking();
    if pruning == Pruning::Prune {
        prune_unreachable_definitions(&root, &mut state.definitions);
    }
    let definition_origins = definition_origins(&state);
    let sources = if recording == Recording::Record {
        state.sources.clone()
    } else {
        AHashMap::default()
    };
    Ok(DocumentParse {
        output: Some(ParseOutput {
            root,
            definition_origins,
            definitions: state.definitions,
            has_references: state.facts.has_references,
            reads_draft4_under_a_later_draft: state.facts.reads_draft4_under_a_later_draft,
            pending_choices: state.facts.pending_choices,
            parsed_nodes: state.parsed_nodes,
            parsed_definitions: state.parsed_definitions,
            kept_parts: state.kept_parts,
            sources,
            with_reference: state.with_reference,
        }),
        needs_rewrite: false,
        needs_dynamic_scope,
        sources: state.sources,
    })
}

/// Canonical reference graph plus facts whose interaction is decided only after parsing the root.
struct ParseState<'b> {
    root: NodeIdentity,
    root_base_uri: Arc<str>,
    /// Whole-document facts whose interaction is only decided once the root is complete.
    facts: DocumentFacts,
    definitions: DefinitionMap,
    in_progress: AHashSet<Arc<str>>,
    /// The target each definition key was generated for, so a key cannot be reused for another one.
    sources: AHashMap<Arc<str>, NodeIdentity>,
    /// Empty on every parse outside the rounds that resolve definitions.
    assumptions: &'b Assumptions,
    dynamic_scope: DynamicScope,
    /// Entries for [`ParseOutput::parsed_nodes`].
    parsed_nodes: AHashMap<NodeIdentity, ParsedNode>,
    /// Entries for [`ParseOutput::parsed_definitions`].
    parsed_definitions: AHashMap<Arc<str>, ParsedBody>,
    recording: Recording,
    /// The reason the node being parsed came out empty, taken by `note_parsed_node`.
    pending_reason: Option<RecordedReason>,
    /// Set by a caller about to parse a node `drill` may look into; taken on entry.
    keep_next_parts: bool,
    /// The parts of the nodes `drill` may look into, `base` first.
    kept_parts: AHashMap<NodeIdentity, Vec<(PartKind, Schema)>>,
    /// Nodes whose form holds a reference, with that form.
    with_reference: Vec<(NodeIdentity, Schema)>,
    /// Set by a parse that writes nothing on reaching a schema it would write.
    needs_rewrite: bool,
}

/// Facts set anywhere in the document and read after the whole parse.
#[derive(Default)]
struct DocumentFacts {
    /// `reference_to_definition` is the only producer of `Reference`, so this gates the emptiness
    /// pass.
    has_references: bool,
    /// Whether some resource read is written in another draft than the document.
    reads_another_draft: bool,
    /// Whether some resource read is written in Draft 4 under a later document.
    reads_draft4_under_a_later_draft: bool,
    /// The choices between pointers left undecided for want of a body still being parsed.
    pending_choices: Vec<Vec<Schema>>,
}

/// How a parse attempt treats the dynamic scope.
enum DynamicScope {
    /// A dynamic reference is present: digests are computed and definition keys specialized.
    Tracked,
    /// No dynamic reference has been reached, so keys stay unspecialized until one does.
    Untracked { needs_tracking: bool },
}

impl DynamicScope {
    fn tracked(&self) -> bool {
        matches!(self, DynamicScope::Tracked)
    }

    fn needs_tracking(&self) -> bool {
        matches!(
            self,
            DynamicScope::Untracked {
                needs_tracking: true,
                ..
            }
        )
    }

    fn request_tracking(&mut self) {
        if let Self::Untracked { needs_tracking } = self {
            *needs_tracking = true;
        }
    }
}

impl<'b> ParseState<'b> {
    fn new(
        root: NodeIdentity,
        root_base_uri: &str,
        assumptions: &'b Assumptions,
        recording: Recording,
        seed: Option<&Seed>,
    ) -> Self {
        let (definitions, sources) = match seed {
            Some(seed) => (seed.definitions_for(root), seed.sources.clone()),
            None => (DefinitionMap::new(), AHashMap::default()),
        };
        Self {
            root,
            root_base_uri: Arc::from(root_base_uri),
            facts: DocumentFacts {
                reads_draft4_under_a_later_draft: seed
                    .is_some_and(|seed| seed.reads_draft4_under_a_later_draft),
                ..DocumentFacts::default()
            },
            definitions,
            in_progress: AHashSet::new(),
            sources,
            assumptions,
            dynamic_scope: DynamicScope::Tracked,
            parsed_nodes: AHashMap::default(),
            parsed_definitions: AHashMap::default(),
            recording,
            pending_reason: None,
            keep_next_parts: false,
            needs_rewrite: false,
            kept_parts: AHashMap::default(),
            with_reference: Vec::new(),
        }
    }

    /// Whether `key` is being resolved as `false` for this parse.
    fn assumes_empty(&self, key: &str) -> bool {
        self.assumptions.empty.contains(key)
    }

    /// Whether `key` is being resolved as `true` for this parse.
    fn assumes_accepts_all(&self, key: &str) -> bool {
        self.assumptions.accepts_all.contains(key)
    }

    /// Remember what `value` parsed to, when that decides whether it is unsatisfiable.
    ///
    /// Keyed by address: a rewritten schema is dropped before anything reads this, and a dead
    /// allocation cannot share an address with a node the document still holds.
    fn note_parsed_node(&mut self, node: NodeIdentity, parsed: Option<&Schema>) {
        if self.recording == Recording::Skip {
            return;
        }
        let entry = match parsed.map(Schema::kind) {
            Some(SchemaKind::False) => ParsedNode::Unsatisfiable(
                self.pending_reason
                    .take()
                    .expect("an empty parse names its reason"),
            ),
            // A pointer and the body it names accept the same values, so a body proven unsatisfiable
            // after this node was read still makes it unsatisfiable.
            Some(SchemaKind::Reference(key)) => ParsedNode::Reference(Arc::clone(key)),
            None
            | Some(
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
                | SchemaKind::Raw(_),
            ) => return,
        };
        self.parsed_nodes.insert(node, entry);
    }

    /// Remember what the body `key` names parsed to.
    fn note_parsed_definition(&mut self, key: &Arc<str>, parsed: &Schema) {
        if self.recording == Recording::Skip {
            return;
        }
        let entry = match parsed.kind() {
            SchemaKind::False => ParsedBody::Unsatisfiable,
            SchemaKind::Reference(names) => ParsedBody::Reference(Arc::clone(names)),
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
            | SchemaKind::Raw(_) => return,
        };
        self.parsed_definitions.insert(Arc::clone(key), entry);
    }

    /// The entries a rewritten object recorded under its own address belong to the document node.
    fn move_recorded(&mut self, from: NodeIdentity, to: NodeIdentity) {
        if let Some(reason) = &mut self.pending_reason {
            reason.relabel(from, to);
        }
        if let Some(parts) = self.kept_parts.remove(&from) {
            self.kept_parts.insert(to, parts);
        }
    }

    fn kept(&self) -> Kept<'_> {
        Kept {
            parts: &self.kept_parts,
            sources: &self.sources,
        }
    }

    /// Keep the sides a caller asked for, and those holding a reference: once every body is
    /// known, the node may still reduce to `false`, and is then resolved and named through them.
    fn record_sides(
        &mut self,
        node: NodeIdentity,
        sides: Vec<(PartKind, Schema)>,
        result: &Schema,
        keep: bool,
    ) {
        let holds_reference =
            !matches!(result.kind(), SchemaKind::False) && algebra::contains_reference(result);
        if holds_reference {
            self.with_reference.push((node, result.clone()));
        }
        if keep || holds_reference {
            self.kept_parts.insert(node, sides);
        }
    }

    /// The sides of a `$ref` beside assertion siblings: the reference, then the parts of the
    /// siblings, which were parsed as an object of their own that the document does not hold.
    fn record_reference_siblings<N: Read>(
        &mut self,
        node: NodeIdentity,
        map: &ObjectIn<'_, N>,
        siblings: NodeIdentity,
        combined: Schema,
        result: &Schema,
        keep: bool,
        ctx: &CanonicalizationContext,
    ) {
        // Whatever the sibling object recorded under its own address is read through the node.
        self.parsed_nodes.remove(&siblings);
        let mut sides = vec![(PartKind::Reference, combined)];
        sides.extend(
            self.kept_parts
                .remove(&siblings)
                .expect("the sibling parse kept its parts"),
        );
        if matches!(result.kind(), SchemaKind::False) {
            let reason = attribute::<N>(node, map, &sides, ctx, &self.kept());
            self.pending_reason = Some(reason);
        }
        self.record_sides(node, sides, result, keep);
    }
}

/// What `drill` reads: the parts kept for the nodes it may look into, and the target each
/// definition key names.
pub(crate) struct Kept<'k> {
    pub(crate) parts: &'k AHashMap<NodeIdentity, Vec<(PartKind, Schema)>>,
    pub(crate) sources: &'k AHashMap<Arc<str>, NodeIdentity>,
}

/// The dynamic-scope facts a target's parse can observe, derived from its resolver: for each
/// dynamic-anchor name, the outermost scope resource overriding its lexical resolution, and the
/// outermost scope resource with `$recursiveAnchor: true`. The target may reach resources of any
/// draft, so both kinds count whatever draft refers to it. Equal digests resolve every dynamic
/// reference in the target identically, so the digest disambiguates definition keys.
/// Sorted by name; the value set per name is finite, so recursion revisits a key and
/// [`ParseState::in_progress`] closes the cycle.
type DynamicEnv = Arc<[(Arc<str>, Arc<str>)]>;

/// The 2019-09 keyword binds here. `anchorString` cannot start with `$`, so no collision.
const RECURSIVE_ANCHOR_NAME: &str = "$recursiveAnchor";

fn empty_environment() -> DynamicEnv {
    static EMPTY: std::sync::OnceLock<DynamicEnv> = std::sync::OnceLock::new();
    Arc::clone(EMPTY.get_or_init(|| Arc::from([])))
}

fn dynamic_scope_digest<N: DocumentNode>(
    resolver: &Resolver<'_, N>,
) -> Result<DynamicEnv, CanonicalizationError> {
    let mut bindings: Vec<(Arc<str>, Arc<str>)> = Vec::new();
    let mut bind = |name: &str, resource: &Arc<str>| match bindings
        .iter_mut()
        .find(|(bound, _)| &**bound == name)
    {
        Some(binding) => binding.1 = Arc::clone(resource),
        None => bindings.push((Arc::from(name), Arc::clone(resource))),
    };
    // Innermost to outermost, overwriting on every match, exactly like the resolver's walks:
    // a dynamic anchor counts where the registry holds one, a recursive anchor wherever the
    // root of a scope resource says `true`.
    for uri in &resolver.dynamic_scope() {
        let resource: Arc<str> = Arc::from(uri.as_str());
        resolver.for_each_dynamic_anchor(uri, |name| bind(name, &resource));
        let (contents, _, _) = resolver.lookup(uri.as_str())?.into_inner();
        if resolver.has_recursive_anchor(contents) {
            bind(RECURSIVE_ANCHOR_NAME, &resource);
        }
    }
    if bindings.is_empty() {
        return Ok(empty_environment());
    }
    bindings.sort_by(|left, right| left.0.cmp(&right.0));
    Ok(Arc::from(bindings))
}

/// Whether this schema object has a reference whose resolver consults the dynamic scope.
fn has_dynamic_reference<N: Read>(map: &ObjectIn<'_, N>, draft: Draft) -> bool {
    (draft.is_known_keyword("$dynamicRef")
        && map
            .member("$dynamicRef")
            .is_some_and(|reference| reference.is_string()))
        || (matches!(draft, Draft::Draft201909)
            && map
                .member("$recursiveRef")
                .is_some_and(|reference| reference.is_string()))
}

/// The definition key `key` takes under `env`.
///
/// Any target reached under a binding is specialized, whether or not it has a dynamic reference
/// itself: it may only *reach* one through a `$ref`, and its canonical form still differs per
/// binding. Filtering on the target's own text instead would let a plain-keyed intermediary be
/// cached from the first path and wrongly reused for the second.
fn specialized_key(key: &Arc<str>, env: &DynamicEnv) -> Arc<str> {
    if env.is_empty() {
        return Arc::clone(key);
    }
    let decoded = match key.strip_prefix(CANONICAL_REFERENCE_PREFIX) {
        Some(encoded) => percent_encoding::percent_decode_str(encoded)
            .decode_utf8_lossy()
            .into_owned(),
        None => key.to_string(),
    };
    // Anchor names from externally registered resources bypass `anchorString` validation, so a
    // component may contain the join delimiters; escaping keeps `(key, env) -> string` injective.
    let mut key_text = match Cow::from(percent_encoding::utf8_percent_encode(
        &decoded,
        SPECIALIZATION_COMPONENT,
    )) {
        Cow::Borrowed(_) => decoded,
        Cow::Owned(escaped) => escaped,
    };
    for (name, resource) in env.iter() {
        key_text.push_str("|dyn=");
        key_text.extend(percent_encoding::utf8_percent_encode(
            name,
            SPECIALIZATION_COMPONENT,
        ));
        key_text.push('@');
        key_text.extend(percent_encoding::utf8_percent_encode(
            resource,
            SPECIALIZATION_COMPONENT,
        ));
    }
    let key_text =
        percent_encoding::utf8_percent_encode(&key_text, percent_encoding::NON_ALPHANUMERIC);
    let uri = format!("{CANONICAL_REFERENCE_PREFIX}{key_text}");
    let uri = referencing::uri::from_str(&uri).expect("a percent-encoded canonical URI is valid");
    Arc::from(uri.as_str())
}

/// The join delimiters, and `%` so the escaping is itself injective.
const SPECIALIZATION_COMPONENT: &percent_encoding::AsciiSet =
    &percent_encoding::CONTROLS.add(b'%').add(b'|').add(b'@');

/// Parse a root whose resolver already has its base URI.
///
/// A schema waits on an explicit stack while one of its subschemas or a definition it refers to
/// is parsed, so neither nesting nor a chain of references deepens the call stack.
fn parse_root<'a, N: Read + 'a>(
    value: InputIn<'a, N::Document>,
    ctx: &CanonicalizationContext,
    scope: &Scope<'a, N>,
    state: &mut ParseState<'_>,
) -> Result<Option<Schema>, CanonicalizationError> {
    let mut written = Rewrites::default();
    let mut pending = vec![PendingSchema::new(
        BuiltNode::Input(JsonOf::<N::Document>::reborrow(value)),
        true,
        scope.clone(),
        Recorded::ByCaller,
    )];
    let mut parsed = None;
    loop {
        let current = pending
            .last_mut()
            .expect("the root leaves the stack with its result");
        let step = current.advance(parsed.take(), ctx, state, &mut written, CALL_STACK_LEVELS)?;
        if state.needs_rewrite {
            return Ok(None);
        }
        match step {
            Step::Parse(schema) => pending.push(schema),
            Step::ParseBelow(schemas) => pending.extend(schemas),
            Step::Done(result) => {
                let finished = pending
                    .pop()
                    .expect("the schema that advanced is on the stack");
                finished.record(result.as_ref(), ctx, state);
                if pending.is_empty() {
                    return Ok(result);
                }
                parsed = Some(Parsed(result));
            }
        }
    }
}

/// The resource a schema node belongs to and the dialect that resource is read under.
#[derive(Clone)]
struct Scope<'a, N: Read> {
    resolver: Resolver<'a, N::Document>,
    dialect: Dialect,
    /// The dialect the document itself is read under, which its canonical form is written in.
    document: Dialect,
    /// Whether the caller said to assert `format` or not, which then holds in every resource.
    format_assertion: Option<bool>,
}

/// Whether the two drafts read the format `name` as the same check.
fn is_one_format(name: &str, left: Draft, right: Draft) -> bool {
    StringFormat::from_name(left, name) == StringFormat::from_name(right, name)
}

impl<'a, N: Read> Deref for Scope<'a, N> {
    type Target = Resolver<'a, N::Document>;

    fn deref(&self) -> &Self::Target {
        &self.resolver
    }
}

impl<'a, N: Read + 'a> Scope<'a, N> {
    fn draft(&self) -> Draft {
        self.dialect.draft
    }

    fn of_document(resolver: Resolver<'a, N::Document>, ctx: &CanonicalizationContext) -> Self {
        let document = ctx.root_dialect();
        let scope = Self {
            resolver,
            dialect: document,
            document,
            format_assertion: ctx.format_assertion(),
        };
        match ctx.selected_from() {
            Some(draft) => scope.at(scope.resolver.clone(), draft),
            None => scope,
        }
    }

    /// Whether the resource is written in another draft than the document.
    fn reads_another_draft(&self) -> bool {
        self.dialect.draft != self.document.draft
    }

    /// Whether the resource is written in Draft 4 and the document is not. Only Draft 4 tells `1`
    /// from `1.0`, which the form of a later document has no way to say.
    fn is_draft4_under_a_later_document(&self) -> bool {
        matches!(self.dialect.draft, Draft::Draft4) && !matches!(self.document.draft, Draft::Draft4)
    }

    /// The scope of `value`, a subschema of the node this one is at. Its own `$schema` names the
    /// draft it is read under.
    fn descend_into(&self, value: &NodeIn<'_, N>) -> Result<Self, CanonicalizationError> {
        let draft = self.draft().detect_node::<ReadOf<N>>(value);
        let resolver = self
            .resolver
            .descend_into(ResourceRef::<ReadOf<N>>::from_node(value.clone(), draft))?;
        Ok(self.at(resolver, draft))
    }

    /// The scope of `value`, a schema applied at the node this one is at, or `None` where it is
    /// written in another draft: what is read off it would be said in this node's terms.
    fn in_subresource(&self, value: &NodeIn<'_, N>) -> Result<Option<Self>, CanonicalizationError> {
        let draft = self.draft();
        if draft.detect_node::<ReadOf<N>>(value) != draft {
            return Ok(None);
        }
        let resolver = self
            .resolver
            .in_subresource(ResourceRef::<ReadOf<N>>::from_node(value.clone(), draft))?;
        Ok(Some(self.at(resolver, self.draft())))
    }

    /// The scope a resolver reached from this one is at, in a resource written in `draft`.
    fn at(&self, resolver: Resolver<'a, N::Document>, draft: Draft) -> Self {
        let dialect = if draft == self.document.draft {
            self.document
        } else {
            Dialect {
                draft,
                asserts_formats: self
                    .format_assertion
                    .unwrap_or_else(|| formats_are_assertions_by_default(draft)),
            }
        };
        Self {
            resolver,
            dialect,
            document: self.document,
            format_assertion: self.format_assertion,
        }
    }
}

/// The schemas a parse writes itself.
struct Rewrites<'v, N: Read> {
    /// Kept to the end of the parse, so no other node takes the address one is recorded under.
    kept: Vec<NodeIn<'v, N>>,
    /// The schemas being rewritten, outermost first. Only one inside another rewrite is held: the
    /// outermost one is seen again one level down, and most documents nest no rewrites.
    rewriting: Vec<Option<NodeIn<'v, N>>>,
}

impl<N: Read> Default for Rewrites<'_, N> {
    fn default() -> Self {
        Rewrites {
            kept: Vec::new(),
            rewriting: Vec::new(),
        }
    }
}

/// What a schema parsed to; `None` keeps the document raw.
struct Parsed(Option<Schema>);

/// What a pending schema needs next.
enum Step<'v, 'a, N: Read> {
    /// Another schema parsed first; its result comes with the next [`PendingSchema::advance`].
    Parse(PendingSchema<'v, 'a, N>),
    /// Subschemas that started on the call stack wait for the last of these schemas, each for
    /// the one after it: all go on the stack.
    ParseBelow(Vec<PendingSchema<'v, 'a, N>>),
    /// Nothing: this is its result, `None` keeping the document raw.
    Done(Option<Schema>),
}

/// How many levels of subschemas a schema taken off the explicit stack parses on the call stack.
/// Deeper ones, and those with a reference or an `unevaluated*` keyword, go on the explicit
/// stack, so the call stack stays this shallow whatever the document nests or refers to.
const CALL_STACK_LEVELS: u8 = 2;

/// What parsing a subschema came to.
enum Subschema<'v, 'a, N: Read> {
    Parsed(Option<Schema>),
    /// The parent waits; the step puts the subschema on the stack.
    Waits(Step<'v, 'a, N>),
}

/// Who records what a schema parsed to.
#[derive(Clone, Copy)]
enum Recorded {
    /// A subschema is noted under its own node, and a decline is named after it.
    AsSubschema,
    /// A root, a definition body or a rewrite is recorded by whoever asked for it.
    ByCaller,
}

/// A schema being parsed, with how far its parse has come.
struct PendingSchema<'v, 'a, N: Read> {
    value: NodeIn<'v, N>,
    is_root: bool,
    /// The base URI of the resource holding `value`.
    scope: Scope<'a, N>,
    recorded: Recorded,
    /// Whether the caller asked for the parts of this node.
    keep: bool,
    /// Whether only the keywords beside the reference keywords of `value` are read.
    beside_reference: bool,
    stage: Stage<'v, 'a, N>,
}

/// The keywords a schema object holding a reference consumes with it, which the keywords beside
/// it are read without.
const CONSUMED_WITH_REFERENCE: [&str; 5] = ["$ref", "$dynamicRef", "$recursiveRef", "$id", "id"];

enum Stage<'v, 'a, N: Read> {
    Start,
    /// The rewrite of an `unevaluated*` node is parsed in its place.
    Rewrite {
        rewritten: NodeIdentity,
        declined: Option<NodeIdentity>,
    },
    References(References<'a, N>),
    /// The assertion keywords beside a reference are parsed as a schema of their own.
    Siblings {
        combined: Schema,
        siblings: NodeIdentity,
        declined: Option<NodeIdentity>,
    },
    Keywords(Box<Keywords<'v, N>>),
    Finished,
}

/// The reference keywords of a schema object, resolved one after another.
struct References<'a, N: Read> {
    /// Index into [`REFERENCE_KEYWORDS`].
    next: usize,
    /// What the keywords before `next` resolved to.
    resolved: Vec<Schema>,
    /// The definition being parsed for the keyword before `next`.
    awaited: Option<AwaitedDefinition<'a, N>>,
}

#[derive(Clone, Copy)]
enum ReferenceKeyword {
    Ref,
    DynamicRef,
    RecursiveRef,
}

const REFERENCE_KEYWORDS: [ReferenceKeyword; 3] = [
    ReferenceKeyword::Ref,
    ReferenceKeyword::DynamicRef,
    ReferenceKeyword::RecursiveRef,
];

struct AwaitedDefinition<'a, N: Read> {
    key: Arc<str>,
    target: NodeIn<'a, N>,
}

/// What the keywords of a schema object have built so far.
struct Keywords<'v, N: Read> {
    map: ObjectIn<'v, N>,
    /// The keywords still to read.
    entries: MembersIn<'v, N>,
    reading: Reading<'v, N>,
    type_set: Option<JsonTypeSet>,
    enum_values: Option<ArrayIn<'v, N>>,
    const_value: Option<NodeIn<'v, N>>,
    /// The `additionalItems` schema, parsed only once a tuple makes it live.
    additional_items: Option<NodeIn<'v, N>>,
    /// Whether the keywords consumed with a reference are passed over.
    beside_reference: bool,
    /// Whether `unevaluated*` is read as the keyword it degrades to.
    unevaluated_in_place: bool,
    items: Option<Schema>,
    required: Vec<Arc<str>>,
    properties: PropertyMap,
    forbid_unmatched_keys: bool,
    additional_schema: Option<Schema>,
    patterns: Vec<Arc<str>>,
    formats: Vec<StringFormat>,
    content_media_types: Vec<Arc<str>>,
    content_encodings: Vec<Arc<str>>,
    // The number domain keeps each end as written: on the reals an excluded bound has no successor
    // to merge it into, unlike the integer path.
    real_minimum: Option<BoundNumber>,
    real_maximum: Option<BoundNumber>,
    parts: Vec<(PartKind, Schema)>,
    /// Allocated when the first of its keywords is read.
    rare: Option<Box<RareKeywords>>,
}

/// What the rarely used keywords have built so far.
#[derive(Default)]
struct RareKeywords {
    min_length: Option<BoundCardinality>,
    max_length: Option<BoundCardinality>,
    distinctness: Distinctness,
    min_items: Option<BoundCardinality>,
    max_items: Option<BoundCardinality>,
    contains_schema: Option<Schema>,
    min_contains: Option<BoundCardinality>,
    max_contains: Option<BoundCardinality>,
    item_prefix: Option<Vec<Schema>>,
    /// The parsed `additionalItems` of a tuple.
    tail: Option<Schema>,
    property_names: Option<Schema>,
    pattern_properties: PropertyMap,
    min_properties: Option<BoundCardinality>,
    max_properties: Option<BoundCardinality>,
    multiple_of: Divisors,
    // Draft 4 writes exclusivity as a boolean modifier on `minimum`/`maximum`, which may be read
    // before the bound it modifies, so it is applied once the whole object has been read.
    draft4_exclusive_minimum: bool,
    draft4_exclusive_maximum: bool,
    if_schema: Option<Schema>,
    then_schema: Option<Schema>,
    else_schema: Option<Schema>,
}

/// The keyword whose subschemas are being parsed, with the ones still to go.
enum Reading<'v, N: Read> {
    Nothing,
    AllOf(ElementsIn<'v, N>),
    AnyOf {
        rest: ElementsIn<'v, N>,
        branches: Vec<Schema>,
    },
    OneOf {
        rest: ElementsIn<'v, N>,
        branches: Vec<Schema>,
    },
    Items,
    /// A tuple's per-index schemas.
    Prefix {
        rest: ElementsIn<'v, N>,
        prefix: Vec<Schema>,
    },
    Contains,
    Properties {
        rest: MembersIn<'v, N>,
        /// The key whose schema is being parsed.
        key: Cow<'v, str>,
    },
    PatternProperties {
        rest: MembersIn<'v, N>,
        /// The pattern whose schema is being parsed.
        pattern: Arc<str>,
    },
    PropertyNames,
    AdditionalProperties,
    If,
    Then,
    Else,
    Dependencies {
        rest: vec::IntoIter<(Cow<'v, str>, NodeIn<'v, N>)>,
        /// The key whose schema-form dependency is being parsed.
        key: Cow<'v, str>,
    },
    DependentSchemas {
        rest: MembersIn<'v, N>,
        /// The key whose dependency is being parsed.
        key: Cow<'v, str>,
    },
    /// The body of a `not` directly under a `not`.
    DoubleNegation,
    Not,
    /// The tail of a tuple, read once every keyword is.
    AdditionalItems,
}

impl<'v, N: Read> Keywords<'v, N> {
    fn new(map: ObjectIn<'v, N>) -> Self {
        Self {
            entries: map.members(),
            map,
            reading: Reading::Nothing,
            type_set: None,
            enum_values: None,
            const_value: None,
            additional_items: None,
            beside_reference: false,
            unevaluated_in_place: false,
            items: None,
            required: Vec::new(),
            properties: PropertyMap::default(),
            forbid_unmatched_keys: false,
            additional_schema: None,
            patterns: Vec::new(),
            formats: Vec::new(),
            content_media_types: Vec::new(),
            content_encodings: Vec::new(),
            real_minimum: None,
            real_maximum: None,
            parts: Vec::new(),
            rare: None,
        }
    }

    /// The string keywords as one part.
    fn merge_string_keywords(&mut self, ctx: &CanonicalizationContext) {
        let mut lengths = LengthBounds {
            minimum: None,
            maximum: None,
        };
        if let Some(rare) = &mut self.rare {
            // `minLength: 0` is the type-default, so drop it: the leaf then compares equal to one without it.
            lengths.minimum = rare.min_length.take().filter(|bound| !bound.is_zero());
            lengths.maximum = rare.max_length.take();
        }
        if lengths.minimum.is_some()
            || lengths.maximum.is_some()
            || !self.patterns.is_empty()
            || !self.formats.is_empty()
            || !self.content_media_types.is_empty()
            || !self.content_encodings.is_empty()
        {
            let mut patterns = std::mem::take(&mut self.patterns);
            let mut formats = std::mem::take(&mut self.formats);
            let mut content_media_types = std::mem::take(&mut self.content_media_types);
            let mut content_encodings = std::mem::take(&mut self.content_encodings);
            patterns.sort();
            patterns.dedup();
            formats.sort();
            formats.dedup();
            content_media_types.sort();
            content_media_types.dedup();
            content_encodings.sort();
            content_encodings.dedup();
            let leaf = StringLeaf {
                lengths,
                patterns,
                excluded_patterns: Vec::new(),
                formats,
                excluded_formats: Vec::new(),
                content_media_types,
                content_encodings,
                excluded: Vec::new(),
            };
            self.parts
                .push((PartKind::String, string_keywords_schema(leaf, ctx)));
        }
    }

    /// The `additionalItems` schema, where a tuple makes it live.
    fn tuple_tail(&self, draft: Draft) -> Option<NodeIn<'v, N>> {
        let rare = self.rare.as_deref()?;
        if rare.item_prefix.is_some()
            && matches!(
                draft,
                Draft::Draft4 | Draft::Draft6 | Draft::Draft7 | Draft::Draft201909
            )
        {
            self.additional_items.clone()
        } else {
            None
        }
    }

    /// Read on until a subschema is to parse or a keyword keeps the document raw, both `Some`;
    /// `None` once every keyword is read. `parsed` is the result of the subschema the previous
    /// step asked for.
    fn read<'a: 'v>(
        &mut self,
        parsed: Option<Parsed>,
        is_root: bool,
        scope: &Scope<'a, N>,
        ctx: &CanonicalizationContext,
        state: &mut ParseState<'_>,
        written: &mut Rewrites<'v, N>,
        call_stack_levels: u8,
    ) -> Result<Option<Step<'v, 'a, N>>, CanonicalizationError>
    where
        N: 'a,
    {
        let recording = state.recording == Recording::Record;
        let keywords = self;
        // Every keyword passes a declined subschema on.
        let mut parsed = match parsed {
            Some(Parsed(None)) => return Ok(Some(Step::Done(None))),
            Some(Parsed(Some(schema))) => Some(schema),
            None => None,
        };
        if matches!(keywords.reading, Reading::AdditionalItems) {
            keywords.rare.get_or_insert_default().tail = Some(awaited(&mut parsed));
            return Ok(None);
        }
        // The subschema the keyword being read parses next.
        let mut upcoming: Option<NodeIn<'v, N>> = None;
        'keywords: loop {
            if let Some(value) = upcoming.take() {
                match subschema(value, scope, ctx, state, written, call_stack_levels)? {
                    Subschema::Parsed(Some(schema)) => parsed = Some(schema),
                    Subschema::Parsed(None) => return Ok(Some(Step::Done(None))),
                    Subschema::Waits(step) => return Ok(Some(step)),
                }
            }
            match &mut keywords.reading {
                Reading::Nothing => {}
                Reading::AllOf(rest) => {
                    if let Some(schema) = parsed.take() {
                        keywords.parts.push((PartKind::Branch, schema));
                    }
                    if let Some(branch) = rest.next() {
                        state.keep_next_parts = recording;
                        upcoming = Some(branch);
                        continue 'keywords;
                    }
                }
                Reading::AnyOf { rest, branches } => {
                    branches.extend(parsed.take());
                    if let Some(branch) = rest.next() {
                        upcoming = Some(branch);
                        continue 'keywords;
                    }
                    let branches = std::mem::take(branches);
                    keywords
                        .parts
                        .push((PartKind::AnyOf, algebra::union(branches, ctx)));
                }
                Reading::OneOf { rest, branches } => {
                    branches.extend(parsed.take());
                    if let Some(branch) = rest.next() {
                        upcoming = Some(branch);
                        continue 'keywords;
                    }
                    match algebra::one_of(
                        std::mem::take(branches),
                        &state.definitions,
                        &state.assumptions.finished,
                        &mut state.facts.pending_choices,
                        ctx,
                    ) {
                        Some(schema) => keywords.parts.push((PartKind::OneOf, schema)),
                        None => return Ok(Some(Step::Done(None))),
                    }
                }
                Reading::Items => keywords.items = Some(awaited(&mut parsed)),
                Reading::Prefix { rest, prefix } => {
                    prefix.extend(parsed.take());
                    if let Some(schema) = rest.next() {
                        upcoming = Some(schema);
                        continue 'keywords;
                    }
                    keywords.rare.get_or_insert_default().item_prefix =
                        Some(std::mem::take(prefix));
                }
                Reading::Contains => {
                    keywords.rare.get_or_insert_default().contains_schema =
                        Some(awaited(&mut parsed));
                }
                Reading::Properties { rest, key } => {
                    if let Some(schema) = parsed.take() {
                        keywords.properties.insert(Arc::from(&**key), schema);
                    }
                    if let Some((next, value)) = rest.next() {
                        *key = next.into();
                        upcoming = Some(value);
                        continue 'keywords;
                    }
                }
                Reading::PatternProperties { rest, pattern } => {
                    if let Some(schema) = parsed.take() {
                        keywords
                            .rare
                            .get_or_insert_default()
                            .pattern_properties
                            .insert(Arc::clone(pattern), schema);
                    }
                    if let Some((next, value)) = rest.next() {
                        *pattern = Arc::from(next.as_ref());
                        if ctx.compile_regex(pattern).is_none() {
                            return Err(CanonicalizationError::InvalidPattern {
                                pattern: pattern.to_string(),
                            });
                        }
                        upcoming = Some(value);
                        continue 'keywords;
                    }
                }
                Reading::PropertyNames => {
                    keywords.rare.get_or_insert_default().property_names =
                        Some(awaited(&mut parsed));
                }
                // A schema accepting everything says nothing about a key, so `true`/`{}` leaves no
                // trace; one accepting nothing forbids the unmatched keys, which the key constraint
                // holds; anything in between exempts the named keys and constrains the rest.
                Reading::AdditionalProperties => {
                    let schema = awaited(&mut parsed);
                    match schema.kind() {
                        SchemaKind::True => {}
                        SchemaKind::False => keywords.forbid_unmatched_keys = true,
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
                        | SchemaKind::Reference(_)
                        | SchemaKind::Raw(_) => keywords.additional_schema = Some(schema),
                    }
                }
                Reading::If => {
                    keywords.rare.get_or_insert_default().if_schema = Some(awaited(&mut parsed));
                }
                Reading::Then => {
                    keywords.rare.get_or_insert_default().then_schema = Some(awaited(&mut parsed));
                }
                Reading::Else => {
                    keywords.rare.get_or_insert_default().else_schema = Some(awaited(&mut parsed));
                }
                Reading::Dependencies { rest, key } => {
                    if let Some(schema) = parsed.take() {
                        keywords
                            .parts
                            .push((PartKind::Dependencies, schema_dependency(key, schema, ctx)));
                    }
                    for (next, entry) in rest.by_ref() {
                        match shape::<N>(&entry) {
                            Shape::Array(names)
                                if names.elements().all(|name| name.is_string()) =>
                            {
                                keywords.parts.push((
                                    PartKind::Dependencies,
                                    required_dependency::<N>(&next, &names, ctx),
                                ));
                            }
                            Shape::Object(_) | Shape::Bool(_) => {
                                *key = next;
                                upcoming = Some(entry);
                                continue 'keywords;
                            }
                            Shape::Null | Shape::Number(_) | Shape::String(_) | Shape::Array(_) => {
                                return Ok(Some(Step::Done(None)))
                            }
                        }
                    }
                }
                Reading::DependentSchemas { rest, key } => {
                    if let Some(schema) = parsed.take() {
                        keywords.parts.push((
                            PartKind::DependentSchemas,
                            schema_dependency(key, schema, ctx),
                        ));
                    }
                    if let Some((next, entry)) = rest.next() {
                        match shape::<N>(&entry) {
                            Shape::Object(_) | Shape::Bool(_) => {
                                *key = next.into();
                                upcoming = Some(entry);
                                continue 'keywords;
                            }
                            Shape::Null | Shape::Number(_) | Shape::String(_) | Shape::Array(_) => {
                                return Ok(Some(Step::Done(None)))
                            }
                        }
                    }
                }
                Reading::DoubleNegation => {
                    keywords.parts.push((PartKind::Not, awaited(&mut parsed)));
                }
                // The negation of the `not` body, when the IR can express it; an inexpressible
                // negation keeps the whole document raw.
                Reading::Not => {
                    let child = awaited(&mut parsed);
                    match negate::negate_in_place(&child, &state.definitions, ctx) {
                        Some(negation) => keywords.parts.push((PartKind::Not, negation)),
                        None => return Ok(Some(Step::Done(None))),
                    }
                }
                Reading::AdditionalItems => {
                    unreachable!("the tuple tail is read after every keyword")
                }
            }
            keywords.reading = Reading::Nothing;
            let Some((key, entry)) = keywords.entries.next() else {
                break;
            };
            if keywords.beside_reference && CONSUMED_WITH_REFERENCE.contains(&key.as_ref()) {
                continue;
            }
            let name = if keywords.unevaluated_in_place
                && matches!(key.as_ref(), "unevaluatedProperties" | "unevaluatedItems")
            {
                match unevaluated_twin::<N>(&keywords.map, key.as_ref(), &entry, scope.draft()) {
                    Some(twin) => twin,
                    None => continue,
                }
            } else {
                key.as_ref()
            };
            match (name, shape::<N>(&entry)) {
                ("$schema", Shape::String(uri)) => {
                    let declared = Draft::from_schema_uri(&uri);
                    // An unknown dialect has unknowable semantics.
                    if matches!(declared, Draft::Unknown) || (!is_root && declared != scope.draft())
                    {
                        return Ok(Some(Step::Done(None)));
                    }
                    state.facts.reads_another_draft |= scope.reads_another_draft();
                    state.facts.reads_draft4_under_a_later_draft |=
                        scope.is_draft4_under_a_later_document();
                }
                // A dynamic anchor names a resource for a later `$dynamicRef`; it accepts every value.
                // Matched against its declared value shape, so a mistyped one still keeps the doc raw.
                // A string `$recursiveRef` only reaches this loop under a draft whose validator never
                // compiles it (2019-09 consumes it as a reference above), so it asserts nothing.
                (
                    "$id" | "id" | "$anchor" | "$dynamicAnchor" | "$recursiveRef",
                    Shape::String(_),
                )
                | ("$recursiveAnchor", Shape::Bool(_))
                | ("$defs" | "definitions", Shape::Object(_)) => {}
                ("allOf", Shape::Array(branches)) => {
                    keywords.reading = Reading::AllOf(branches.elements());
                }
                ("anyOf", Shape::Array(items)) => {
                    keywords.reading = Reading::AnyOf {
                        rest: items.elements(),
                        branches: Vec::new(),
                    };
                }
                ("oneOf", Shape::Array(items)) => {
                    keywords.reading = Reading::OneOf {
                        rest: items.elements(),
                        branches: Vec::new(),
                    };
                }
                ("type", _) => match parse_type_set::<N>(&entry) {
                    Some(set) => keywords.type_set = Some(set),
                    None => return Ok(Some(Step::Done(None))),
                },
                // A `const`/`enum` number too large to expand into a plain decimal has no
                // exact runtime comparison, so such a document stays raw. Only `arbitrary-precision`
                // reaches this: the cap is a million digits, past every other build's numeric range.
                ("enum", Shape::Array(values)) if scope.draft().is_known_keyword("enum") => {
                    if !values
                        .elements()
                        .all(|value| nested_numbers_are_plain_decimals::<N>(&value))
                    {
                        return Ok(Some(Step::Done(None)));
                    }
                    keywords.enum_values = Some(values);
                }
                ("const", _) if scope.draft().is_known_keyword("const") => {
                    if !nested_numbers_are_plain_decimals::<N>(&entry) {
                        return Ok(Some(Step::Done(None)));
                    }
                    keywords.const_value = Some(entry.clone());
                }
                // In the default build a length bound past `u64` has no modeled form; keep the document raw.
                ("minLength", Shape::Number(number))
                    if scope.draft().is_known_keyword("minLength") =>
                {
                    match BoundCardinality::from_number(&number.to_number()) {
                        Some(bound) => {
                            keywords.rare.get_or_insert_default().min_length = Some(bound);
                        }
                        None => return Ok(Some(Step::Done(None))),
                    }
                }
                ("maxLength", Shape::Number(number))
                    if scope.draft().is_known_keyword("maxLength") =>
                {
                    match BoundCardinality::from_number(&number.to_number()) {
                        Some(bound) => {
                            keywords.rare.get_or_insert_default().max_length = Some(bound);
                        }
                        None => return Ok(Some(Step::Done(None))),
                    }
                }
                ("uniqueItems", Shape::Bool(flag))
                    if scope.draft().is_known_keyword("uniqueItems") =>
                {
                    keywords.rare.get_or_insert_default().distinctness = if flag {
                        Distinctness::AllDistinct
                    } else {
                        Distinctness::Unconstrained
                    };
                }
                ("minItems", Shape::Number(number))
                    if scope.draft().is_known_keyword("minItems") =>
                {
                    match BoundCardinality::from_number(&number.to_number()) {
                        Some(bound) => {
                            keywords.rare.get_or_insert_default().min_items = Some(bound);
                        }
                        None => return Ok(Some(Step::Done(None))),
                    }
                }
                ("maxItems", Shape::Number(number))
                    if scope.draft().is_known_keyword("maxItems") =>
                {
                    match BoundCardinality::from_number(&number.to_number()) {
                        Some(bound) => {
                            keywords.rare.get_or_insert_default().max_items = Some(bound);
                        }
                        None => return Ok(Some(Step::Done(None))),
                    }
                }
                // The uniform schema form constrains every element.
                ("items", Shape::Object(_) | Shape::Bool(_))
                    if scope.draft().is_known_keyword("items") =>
                {
                    keywords.reading = Reading::Items;
                    upcoming = Some(entry.clone());
                }
                // The 2020-12 tuple: each element matches the schema at its index.
                ("prefixItems", Shape::Array(schemas))
                    if scope.draft().is_known_keyword("prefixItems") =>
                {
                    keywords.reading = Reading::Prefix {
                        rest: schemas.elements(),
                        prefix: Vec::with_capacity(schemas.len()),
                    };
                }
                // Array-form `items` is the tuple in 2019-09 and earlier; 2020-12 names it `prefixItems`.
                ("items", Shape::Array(schemas))
                    if matches!(
                        scope.draft(),
                        Draft::Draft4 | Draft::Draft6 | Draft::Draft7 | Draft::Draft201909
                    ) =>
                {
                    keywords.reading = Reading::Prefix {
                        rest: schemas.elements(),
                        prefix: Vec::with_capacity(schemas.len()),
                    };
                }
                // `additionalItems` constrains the elements beyond an array-form `items` tuple, and is
                // inert when `items` is a schema or absent. Its value is held raw and parsed only once
                // a tuple makes it live. 2020-12 names the tuple `prefixItems`, which this keyword
                // never tails, and an array-form `items` there keeps the document raw.
                ("additionalItems", Shape::Object(_) | Shape::Bool(_)) => {
                    keywords.additional_items = Some(entry.clone());
                }
                ("contains", Shape::Object(_) | Shape::Bool(_))
                    if scope.draft().is_known_keyword("contains") =>
                {
                    keywords.reading = Reading::Contains;
                    upcoming = Some(entry.clone());
                }
                ("minContains", Shape::Number(number))
                    if scope.draft().is_known_keyword("minContains") =>
                {
                    match BoundCardinality::from_number(&number.to_number()) {
                        Some(bound) => {
                            keywords.rare.get_or_insert_default().min_contains = Some(bound);
                        }
                        None => return Ok(Some(Step::Done(None))),
                    }
                }
                ("maxContains", Shape::Number(number))
                    if scope.draft().is_known_keyword("maxContains") =>
                {
                    match BoundCardinality::from_number(&number.to_number()) {
                        Some(bound) => {
                            keywords.rare.get_or_insert_default().max_contains = Some(bound);
                        }
                        None => return Ok(Some(Step::Done(None))),
                    }
                }
                ("required", Shape::Array(names))
                    if scope.draft().is_known_keyword("required")
                        && names.elements().all(|name| name.is_string()) =>
                {
                    keywords.required.extend(
                        names
                            .elements()
                            .filter_map(|name| name.as_string())
                            .map(|name| Arc::from(&*name)),
                    );
                }
                ("properties", Shape::Object(entries))
                    if scope.draft().is_known_keyword("properties") =>
                {
                    keywords.reading = Reading::Properties {
                        rest: entries.members(),
                        key: Cow::Borrowed(""),
                    };
                }
                ("patternProperties", Shape::Object(entries))
                    if scope.draft().is_known_keyword("patternProperties") =>
                {
                    keywords.reading = Reading::PatternProperties {
                        rest: entries.members(),
                        pattern: Arc::from(""),
                    };
                }
                ("propertyNames", _) if scope.draft().is_known_keyword("propertyNames") => {
                    keywords.reading = Reading::PropertyNames;
                    upcoming = Some(entry.clone());
                }
                ("additionalProperties", Shape::Object(_) | Shape::Bool(_))
                    if scope.draft().is_known_keyword("additionalProperties") =>
                {
                    keywords.reading = Reading::AdditionalProperties;
                    upcoming = Some(entry.clone());
                }
                ("minProperties", Shape::Number(number))
                    if scope.draft().is_known_keyword("minProperties") =>
                {
                    match BoundCardinality::from_number(&number.to_number()) {
                        Some(bound) => {
                            keywords.rare.get_or_insert_default().min_properties = Some(bound);
                        }
                        None => return Ok(Some(Step::Done(None))),
                    }
                }
                ("maxProperties", Shape::Number(number))
                    if scope.draft().is_known_keyword("maxProperties") =>
                {
                    match BoundCardinality::from_number(&number.to_number()) {
                        Some(bound) => {
                            keywords.rare.get_or_insert_default().max_properties = Some(bound);
                        }
                        None => return Ok(Some(Step::Done(None))),
                    }
                }
                ("pattern", Shape::String(text)) if scope.draft().is_known_keyword("pattern") => {
                    let pattern: Arc<str> = Arc::from(&*text);
                    if ctx.compile_regex(&pattern).is_none() {
                        return Err(CanonicalizationError::InvalidPattern {
                            pattern: pattern.to_string(),
                        });
                    }
                    // `pattern` matches anywhere in the string, so an empty one matches every string.
                    if !pattern.is_empty() {
                        keywords.patterns.push(pattern);
                    }
                }
                // An annotation-only `format` constrains nothing, so it leaves no trace in the IR.
                ("format", Shape::String(name)) if scope.draft().is_known_keyword("format") => {
                    if scope.dialect.asserts_formats {
                        // Where the document's draft asserts formats too, the keyword is written as
                        // it is and has to name the same check there. Where it does not, the
                        // string is written as a resource of a draft that asserts them by itself.
                        let writable = if scope.document.asserts_formats {
                            is_one_format(&name, scope.draft(), scope.document.draft)
                        } else {
                            matches!(scope.draft(), Draft::Draft4 | Draft::Draft6 | Draft::Draft7)
                        };
                        if scope.reads_another_draft() && !writable {
                            return Ok(Some(Step::Done(None)));
                        }
                        keywords
                            .formats
                            .push(StringFormat::from_name(scope.draft(), &name));
                    }
                }
                // `contentEncoding`/`contentMediaType`/`contentSchema` are annotations from 2019-09 on -
                // no draft asserts them there, so they leave no trace in the IR.
                ("contentEncoding" | "contentMediaType" | "contentSchema", _)
                    if matches!(
                        scope.draft(),
                        Draft::Draft201909 | Draft::Draft202012 | Draft::Unknown
                    ) => {}
                // Together the two decode-then-check the encoded string, which the leaf's
                // independent keywords cannot express - each alone checks the string it sits beside
                // directly, so the guard only fires when both keywords share this schema object.
                // Written under another draft, both would be annotations.
                ("contentMediaType" | "contentEncoding", Shape::String(_))
                    if scope.draft() == Draft::Draft7 && scope.reads_another_draft() =>
                {
                    return Ok(Some(Step::Done(None)));
                }
                ("contentMediaType", Shape::String(name))
                    if scope.draft() == Draft::Draft7
                        && keywords.map.member("contentEncoding").is_none() =>
                {
                    keywords.content_media_types.push(Arc::from(&*name));
                }
                ("contentEncoding", Shape::String(name))
                    if scope.draft() == Draft::Draft7
                        && keywords.map.member("contentMediaType").is_none() =>
                {
                    keywords.content_encodings.push(Arc::from(&*name));
                }
                // A divisor with no `f64` form, which the validator drops, keeps the document raw.
                ("multipleOf", Shape::Number(number))
                    if scope.draft().is_known_keyword("multipleOf") =>
                {
                    match BoundRational::new(&number.to_number()) {
                        Some(step) => {
                            keywords.rare.get_or_insert_default().multiple_of = Divisors::one(step);
                        }
                        None => return Ok(Some(Step::Done(None))),
                    }
                }
                ("minimum", Shape::Number(number)) if scope.draft().is_known_keyword("minimum") => {
                    keywords.real_minimum = tighter_real(
                        keywords.real_minimum.take(),
                        &number.to_number(),
                        true,
                        Side::Lower,
                    );
                }
                ("maximum", Shape::Number(number)) if scope.draft().is_known_keyword("maximum") => {
                    keywords.real_maximum = tighter_real(
                        keywords.real_maximum.take(),
                        &number.to_number(),
                        true,
                        Side::Upper,
                    );
                }
                // Draft 6+ writes an exclusive bound as its own numeric keyword.
                ("exclusiveMinimum", Shape::Number(number))
                    if !matches!(scope.draft(), Draft::Draft4)
                        && scope.draft().is_known_keyword("exclusiveMinimum") =>
                {
                    keywords.real_minimum = tighter_real(
                        keywords.real_minimum.take(),
                        &number.to_number(),
                        false,
                        Side::Lower,
                    );
                }
                ("exclusiveMaximum", Shape::Number(number))
                    if !matches!(scope.draft(), Draft::Draft4)
                        && scope.draft().is_known_keyword("exclusiveMaximum") =>
                {
                    keywords.real_maximum = tighter_real(
                        keywords.real_maximum.take(),
                        &number.to_number(),
                        false,
                        Side::Upper,
                    );
                }
                ("exclusiveMinimum", Shape::Bool(flag))
                    if matches!(scope.draft(), Draft::Draft4) =>
                {
                    keywords
                        .rare
                        .get_or_insert_default()
                        .draft4_exclusive_minimum = flag;
                }
                ("exclusiveMaximum", Shape::Bool(flag))
                    if matches!(scope.draft(), Draft::Draft4) =>
                {
                    keywords
                        .rare
                        .get_or_insert_default()
                        .draft4_exclusive_maximum = flag;
                }
                ("if", _) if scope.draft().is_known_keyword("if") => {
                    keywords.reading = Reading::If;
                    upcoming = Some(entry.clone());
                }
                ("then", _) if scope.draft().is_known_keyword("then") => {
                    keywords.reading = Reading::Then;
                    upcoming = Some(entry.clone());
                }
                ("else", _) if scope.draft().is_known_keyword("else") => {
                    keywords.reading = Reading::Else;
                    upcoming = Some(entry.clone());
                }
                // Property dependencies: each key, when held by an object, requires its
                // consequent - more required keys in the array form, a whole-value schema in the
                // schema form. Every draft validates `dependencies`, 2019-09 onward also under its
                // split keywords.
                ("dependencies", Shape::Object(entries)) => {
                    keywords.reading = Reading::Dependencies {
                        rest: linked_order::<N>(&entries).into_iter(),
                        key: Cow::Borrowed(""),
                    };
                }
                ("dependentRequired", Shape::Object(entries))
                    if scope.draft().is_known_keyword("dependentRequired") =>
                {
                    for (key, entry) in linked_order::<N>(&entries) {
                        match shape::<N>(&entry) {
                            Shape::Array(names)
                                if names.elements().all(|name| name.is_string()) =>
                            {
                                keywords.parts.push((
                                    PartKind::DependentRequired,
                                    required_dependency::<N>(&key, &names, ctx),
                                ));
                            }
                            Shape::Null
                            | Shape::Bool(_)
                            | Shape::Number(_)
                            | Shape::String(_)
                            | Shape::Array(_)
                            | Shape::Object(_) => return Ok(Some(Step::Done(None))),
                        }
                    }
                }
                ("dependentSchemas", Shape::Object(entries))
                    if scope.draft().is_known_keyword("dependentSchemas") =>
                {
                    keywords.reading = Reading::DependentSchemas {
                        rest: entries.members(),
                        key: Cow::Borrowed(""),
                    };
                }
                // Cancel a syntactic double negation before parsing its body, so the body is never
                // negated twice through the combinators.
                ("not", Shape::Object(inner))
                    if scope.draft().is_known_keyword("not")
                        && inner.len() == 1
                        && inner.member("not").is_some() =>
                {
                    let body = inner
                        .member("not")
                        .expect("the double-negation guard found its body");
                    keywords.reading = Reading::DoubleNegation;
                    upcoming = Some(body);
                }
                ("not", _) if scope.draft().is_known_keyword("not") => {
                    keywords.reading = Reading::Not;
                    upcoming = Some(entry.clone());
                }
                // TODO(canonical): not modeled yet - every other known keyword keeps the document raw.
                (other, _) if scope.draft().is_known_keyword(other) => {
                    return Ok(Some(Step::Done(None)))
                }
                _ => {}
            }
        }

        // Merged before the tuple tail is parsed, the order the keywords combine in.
        keywords.merge_string_keywords(ctx);
        if let Some(tail) = keywords.tuple_tail(scope.draft()) {
            keywords.reading = Reading::AdditionalItems;
            match subschema(tail, scope, ctx, state, written, call_stack_levels)? {
                Subschema::Parsed(Some(schema)) => {
                    keywords.rare.get_or_insert_default().tail = Some(schema);
                }
                Subschema::Parsed(None) => return Ok(Some(Step::Done(None))),
                Subschema::Waits(step) => return Ok(Some(step)),
            }
        }
        Ok(None)
    }

    /// Combine every keyword into the schema the object `value` stands for; `None` keeps the
    /// document raw.
    fn combine(
        self,
        value: &NodeIn<'_, N>,
        keep: bool,
        scope: &Scope<'_, N>,
        ctx: &CanonicalizationContext,
        state: &mut ParseState<'_>,
    ) -> Option<Schema> {
        let recording = state.recording == Recording::Record;
        let Keywords {
            map,
            entries: _,
            reading: _,
            type_set,
            enum_values,
            const_value,
            additional_items: _,
            beside_reference: _,
            unevaluated_in_place: _,
            items,
            mut required,
            mut properties,
            forbid_unmatched_keys,
            mut additional_schema,
            patterns: _,
            formats: _,
            content_media_types: _,
            content_encodings: _,
            mut real_minimum,
            mut real_maximum,
            mut parts,
            rare,
        } = self;
        let RareKeywords {
            min_length: _,
            max_length: _,
            distinctness,
            mut min_items,
            max_items,
            contains_schema,
            min_contains,
            max_contains,
            item_prefix,
            tail: additional_items,
            mut property_names,
            mut pattern_properties,
            mut min_properties,
            max_properties,
            multiple_of,
            draft4_exclusive_minimum,
            draft4_exclusive_maximum,
            if_schema,
            then_schema,
            else_schema,
        } = rare.map(|rare| *rare).unwrap_or_default();

        if draft4_exclusive_minimum {
            real_minimum = real_minimum.map(BoundNumber::excluded);
        }
        if draft4_exclusive_maximum {
            real_maximum = real_maximum.map(BoundNumber::excluded);
        }
        // `minItems: 0` is the type-default, so drop it: the window then compares equal to one without it.
        if min_items.as_ref().is_some_and(BoundCardinality::is_zero) {
            min_items = None;
        }
        // A tuple's tail is named `additionalItems` before 2020-12 and schema-form `items` in it. A
        // schema-form `items` with no tuple constrains every element, so it is the tail of an empty
        // prefix, and `additionalItems` is then inert.
        let (prefix, tail) = match item_prefix {
            Some(prefix)
                if matches!(
                    scope.draft(),
                    Draft::Draft4 | Draft::Draft6 | Draft::Draft7 | Draft::Draft201909
                ) =>
            {
                (prefix, additional_items)
            }
            Some(prefix) => {
                debug_assert!(
                map.member("items").is_none_or(|items| items.json_type() != JsonType::Array),
                "a prefix named `prefixItems` leaves no array-form `items` for `additionalItems` to tail"
            );
                (prefix, items)
            }
            None => {
                debug_assert!(
                    map.member("items")
                        .is_none_or(|items| items.json_type() != JsonType::Array),
                    "an array-form `items` either builds a prefix or keeps the document raw"
                );
                (Vec::new(), items)
            }
        };
        // `minContains`/`maxContains` constrain the `contains` count and say nothing without it.
        let contains: Vec<ContainsConstraint> = contains_schema
            .map(|schema| ContainsConstraint {
                schema,
                minimum: min_contains,
                maximum: max_contains,
            })
            .into_iter()
            .collect();
        if min_items.is_some()
            || max_items.is_some()
            || !matches!(distinctness, Distinctness::Unconstrained)
            || !prefix.is_empty()
            || tail.is_some()
            || !contains.is_empty()
        {
            parts.push((
                PartKind::Array,
                array_keywords_schema(
                    ArrayLeaf {
                        lengths: LengthBounds {
                            minimum: min_items,
                            maximum: max_items,
                        },
                        distinctness,
                        prefix,
                        items: tail,
                        contains,
                    },
                    ctx,
                ),
            ));
        }

        // `minProperties: 0` is the type-default, so drop it: the window then compares equal to one without it.
        if min_properties
            .as_ref()
            .is_some_and(BoundCardinality::is_zero)
        {
            min_properties = None;
        }
        // A pattern matching finitely many keys names them outright, so its schema moves onto them and
        // the pattern goes. Only the patterns left pair with `additionalProperties`, which already
        // skips a named key.
        move_finite_key_patterns(&mut pattern_properties, &mut properties, ctx);
        // A pattern matching every key leaves none for `additionalProperties` to apply to or
        // forbid.
        let forbid_unmatched_keys = !move_patterns_matching_every_key(
            &mut pattern_properties,
            &mut properties,
            &mut additional_schema,
            ctx,
        ) && forbid_unmatched_keys;
        // `additionalProperties: false` forbids every key the property map does not name and no
        // pattern matches, which a key constraint states: the named keys and the patterns' keys,
        // intersected into any stored constraint.
        // e.g.  {"type": "object", "properties": {"a": {"type": "string"}}, "additionalProperties": false}
        //       =>  {"type": "object", "propertyNames": {"const": "a"}, "properties": {"a": {"type": "string"}}}
        if forbid_unmatched_keys {
            let mut allowed: Vec<Schema> =
                Vec::with_capacity(properties.len() + pattern_properties.len());
            for key in properties.keys() {
                allowed.push(Schema::new(SchemaKind::Const(CanonicalJson::from_value(
                    &Value::String(key.to_string()),
                ))));
            }
            for pattern in pattern_properties.keys() {
                allowed.push(algebra::string_leaf(
                    StringLeaf {
                        lengths: LengthBounds::default(),
                        patterns: vec![Arc::clone(pattern)],
                        excluded_patterns: Vec::new(),
                        formats: Vec::new(),
                        excluded_formats: Vec::new(),
                        content_media_types: Vec::new(),
                        content_encodings: Vec::new(),
                        excluded: Vec::new(),
                    },
                    ctx,
                ));
            }
            let allowed = algebra::union(allowed, ctx);
            property_names = Some(match property_names.take() {
                Some(names) => algebra::intersect(names, allowed, ctx),
                None => allowed,
            });
        }
        if min_properties.is_some()
            || max_properties.is_some()
            || !required.is_empty()
            || property_names.is_some()
            || !properties.is_empty()
            || !pattern_properties.is_empty()
            || additional_schema.is_some()
        {
            // Every draft marks `required` as unique, so the meta-validated list only needs ordering.
            required.sort();
            parts.push((
                PartKind::Object,
                object_keywords_schema(
                    ObjectLeaf {
                        sizes: LengthBounds {
                            minimum: min_properties,
                            maximum: max_properties,
                        },
                        required: required.into(),
                        property_names,
                        properties,
                        pattern_properties,
                        additional: additional_schema,
                        violations: Vec::new(),
                    },
                    ctx,
                ),
            ));
        }

        // A draft after 4 counts `1.0` as an integer. Read where the run does not, its `integer` is
        // every number a whole divisor accepts.
        let integers_hold_whole_numbers = !ctx.integer_valued_numbers_are_integers()
            && !matches!(scope.draft(), Draft::Draft4)
            && type_set.is_some_and(|set| {
                set.contains(JsonType::Integer) && !set.contains(JsonType::Number)
            });
        if real_minimum.is_some() || real_maximum.is_some() || !multiple_of.is_empty() {
            let leaf = NumberLeaf {
                minimum: real_minimum,
                maximum: real_maximum,
                multiple_of,
                not_multiple_of: ExcludedDivisors::default(),
                excludes_integers: false,
            };
            // The integers in the interval must be representable: the interval may still be
            // intersected with `integer` through an `allOf`, and there it is the only form left to
            // express.
            let bounds = algebra::integer_bounds_within(&leaf)?;
            if type_set == Some(JsonTypeSet::from(JsonType::Integer))
                && !integers_hold_whole_numbers
            {
                parts.push((
                    PartKind::Number,
                    algebra::integer_leaf(
                        IntegerLeaf {
                            bounds,
                            multiple_of: leaf.multiple_of,
                            not_multiple_of: ExcludedDivisors::default(),
                        },
                        ctx,
                    ),
                ));
            } else {
                parts.push((PartKind::Number, number_keywords_schema(leaf, ctx)));
            }
        }

        // `then`/`else` apply only beside a sibling `if`; either alone is an annotation with no effect.
        match (if_schema, then_schema, else_schema) {
            (None, _, _) | (Some(_), None, None) => {}
            // `not: if` or `then`: a value the condition rejects needs nothing further.
            (Some(condition), Some(then), None) => {
                let negation = negate::negate_in_place(&condition, &state.definitions, ctx)?;
                parts.push((
                    PartKind::Conditional,
                    algebra::union(vec![negation, then], ctx),
                ));
            }
            // `if` or `else`: a value the condition accepts needs nothing further, so the negation is
            // never needed - unlike every other arm here, this one cannot force the document raw.
            (Some(condition), None, Some(else_branch)) => {
                parts.push((
                    PartKind::Conditional,
                    algebra::union(vec![condition, else_branch], ctx),
                ));
            }
            // `if` and `then`, or `not: if` and `else`
            (Some(condition), Some(then), Some(else_branch)) => {
                let negation = negate::negate_in_place(&condition, &state.definitions, ctx)?;
                let holds = algebra::intersect(condition, then, ctx);
                let fails = algebra::intersect(negation, else_branch, ctx);
                parts.push((
                    PartKind::Conditional,
                    algebra::union(vec![holds, fails], ctx),
                ));
            }
        }

        let base = match (
            type_set,
            accepted_values::<N>(enum_values.as_ref(), const_value.as_ref()),
        ) {
            (None, None) => Schema::truthy(),
            (Some(set), None) if integers_hold_whole_numbers => {
                let whole = draft4::integer_valued_numbers(ctx);
                let rest = set.remove(JsonType::Integer);
                if rest.is_empty() {
                    whole
                } else {
                    algebra::union(vec![type_set_schema(rest), whole], ctx)
                }
            }
            (Some(set), None) => type_set_schema(set),
            (None, Some(values)) => canonicalize_value_set(values),
            (Some(set), Some(values)) if integers_hold_whole_numbers => {
                canonicalize_value_set(values_of_types(values, set))
            }
            (Some(set), Some(values)) => restrict_values_to_types(values, set, ctx),
        };
        // A schema object's keywords all apply to the same value at once, so combine them by intersection.
        if !recording {
            return Some(parts.into_iter().fold(base, |result, (_, part)| {
                algebra::intersect(result, part, ctx)
            }));
        }
        Some(combine_recorded::<N>(
            address(value.identity()),
            &map,
            base,
            parts,
            keep,
            ctx,
            state,
        ))
    }
}

/// The schema a keyword being read waited for.
fn awaited(parsed: &mut Option<Schema>) -> Schema {
    parsed
        .take()
        .expect("a keyword being read has its subschema parsed")
}

fn boolean_schema(accepts: bool, state: &mut ParseState<'_>) -> Schema {
    if accepts {
        return Schema::truthy();
    }
    if state.recording == Recording::Record {
        state.pending_reason = Some(RecordedReason::Literal);
    }
    Schema::falsy()
}

/// Whether reading the schema object `map` starts with its keywords: it has no reference, no
/// `unevaluated*` keyword and no `allOf` of conditionals pinning a key, which is rewritten first.
fn starts_with_keywords<N: Read>(map: &ObjectIn<'_, N>) -> bool {
    map.members().all(|(key, value)| match key.as_ref() {
        "$ref" | "$dynamicRef" | "$recursiveRef" | "unevaluatedProperties" | "unevaluatedItems" => {
            false
        }
        "allOf" => !value.as_array().is_some_and(|branches| {
            branches
                .elements()
                .any(|branch| is_pinned_case::<N>(&branch))
        }),
        _ => true,
    })
}

/// Whether `branch` is one `if`/`then` pinning a key, as [`pinned_case`] reads it.
fn is_pinned_case<N: Read>(branch: &NodeIn<'_, N>) -> bool {
    let Some(map) = branch.as_object() else {
        return false;
    };
    map.len() == 2
        && map.member("then").is_some()
        && map
            .member("if")
            .is_some_and(|condition| is_discriminator::<N>(&condition))
}

/// Whether `condition` pins one key to a constant, as [`discriminator`] reads it.
fn is_discriminator<N: Read>(condition: &NodeIn<'_, N>) -> bool {
    let Some(map) = condition.as_object() else {
        return false;
    };
    let Some(properties) = map
        .member("properties")
        .and_then(|properties| properties.as_object())
    else {
        return false;
    };
    if properties.len() != 1 {
        return false;
    }
    let Some((key, schema)) = properties.members().next() else {
        return false;
    };
    let keyed = match (map.len(), map.member("required")) {
        (1, None) => true,
        (2, Some(required)) => required.as_array().is_some_and(|required| {
            required.len() == 1
                && required
                    .elements()
                    .next()
                    .and_then(|name| name.as_string())
                    .is_some_and(|name| name == key.as_ref())
        }),
        _ => false,
    };
    keyed
        && schema.as_object().is_some_and(|schema| {
            schema.len() == 1
                && schema.member("const").is_some_and(|constant| {
                    matches!(
                        constant.json_type(),
                        JsonType::Null | JsonType::Boolean | JsonType::String
                    )
                })
        })
}

/// Parse a subschema of the schema `scope` is at: on the call stack while
/// `call_stack_levels` are left and its reading starts with its keywords, else as a step for the
/// explicit stack.
fn subschema<'v, 'a: 'v, N: Read + 'a>(
    value: NodeIn<'v, N>,
    scope: &Scope<'a, N>,
    ctx: &CanonicalizationContext,
    state: &mut ParseState<'_>,
    written: &mut Rewrites<'v, N>,
    call_stack_levels: u8,
) -> Result<Subschema<'v, 'a, N>, CanonicalizationError> {
    let scope = scope.descend_into(&value)?;
    let node = address(value.identity());
    if scope.reads_another_draft() {
        state.facts.reads_another_draft = true;
        state.facts.reads_draft4_under_a_later_draft |= scope.is_draft4_under_a_later_document();
        if matches!(scope.draft(), Draft::Unknown) {
            ctx.note_declined(node);
            state.note_parsed_node(node, None);
            return Ok(Subschema::Parsed(None));
        }
    }
    let parsed = match (call_stack_levels.checked_sub(1), shape::<N>(&value)) {
        (Some(_), Shape::Bool(accepts)) => {
            state.keep_next_parts = false;
            Some(boolean_schema(accepts, state))
        }
        (Some(call_stack_levels), Shape::Object(map)) if starts_with_keywords::<N>(&map) => {
            let recording = state.recording == Recording::Record;
            let keep = recording && std::mem::take(&mut state.keep_next_parts);
            let mut keywords = Keywords::new(map);
            match keywords.read(None, false, &scope, ctx, state, written, call_stack_levels)? {
                None => keywords.combine(&value, keep, &scope, ctx, state),
                Some(Step::Done(parsed)) => parsed,
                Some(step @ (Step::Parse(_) | Step::ParseBelow(_))) => {
                    let waiting = PendingSchema {
                        value,
                        is_root: false,
                        scope,
                        recorded: Recorded::AsSubschema,
                        keep,
                        beside_reference: false,
                        stage: Stage::Keywords(Box::new(keywords)),
                    };
                    let schemas = match step {
                        Step::Parse(schema) => vec![waiting, schema],
                        Step::ParseBelow(mut schemas) => {
                            schemas.insert(0, waiting);
                            schemas
                        }
                        Step::Done(_) => {
                            unreachable!("a finished subschema leaves nothing waiting")
                        }
                    };
                    return Ok(Subschema::Waits(Step::ParseBelow(schemas)));
                }
            }
        }
        (
            _,
            Shape::Null
            | Shape::Bool(_)
            | Shape::Number(_)
            | Shape::String(_)
            | Shape::Array(_)
            | Shape::Object(_),
        ) => {
            return Ok(Subschema::Waits(Step::Parse(PendingSchema::new(
                value,
                false,
                scope,
                Recorded::AsSubschema,
            ))))
        }
    };
    if parsed.is_none() {
        ctx.note_declined(node);
    }
    state.note_parsed_node(node, parsed.as_ref());
    Ok(Subschema::Parsed(parsed))
}

impl<'v, 'a: 'v, N: Read + 'a> PendingSchema<'v, 'a, N> {
    fn new(value: NodeIn<'v, N>, is_root: bool, scope: Scope<'a, N>, recorded: Recorded) -> Self {
        Self {
            value,
            is_root,
            scope,
            recorded,
            keep: false,
            beside_reference: false,
            stage: Stage::Start,
        }
    }

    /// The schema object as written, without the keywords consumed with a reference where only
    /// those beside it are read.
    fn written_object(&self) -> NodeIn<'v, N> {
        if !self.beside_reference {
            return self.value.clone();
        }
        let mut object = WrittenMembers::<N>::of(&self.map());
        for keyword in CONSUMED_WITH_REFERENCE {
            object.remove(keyword);
        }
        object.into_node()
    }

    fn map(&self) -> ObjectIn<'v, N> {
        self.value
            .as_object()
            .expect("only a schema object is read past its start")
    }

    fn node(&self) -> NodeIdentity {
        address(self.value.identity())
    }

    /// Record the finished parse where nobody else does.
    fn record(
        &self,
        parsed: Option<&Schema>,
        ctx: &CanonicalizationContext,
        state: &mut ParseState<'_>,
    ) {
        match self.recorded {
            Recorded::AsSubschema => {
                if parsed.is_none() {
                    ctx.note_declined(self.node());
                }
                state.note_parsed_node(self.node(), parsed);
            }
            Recorded::ByCaller => {}
        }
    }

    /// Parse on until another schema is needed or this one is done. `parsed` is the result of the
    /// schema the previous step asked for.
    fn advance(
        &mut self,
        parsed: Option<Parsed>,
        ctx: &CanonicalizationContext,
        state: &mut ParseState<'_>,
        written: &mut Rewrites<'v, N>,
        call_stack_levels: u8,
    ) -> Result<Step<'v, 'a, N>, CanonicalizationError> {
        match &self.stage {
            Stage::Start => self.start(ctx, state, written, call_stack_levels),
            Stage::Rewrite { .. } => {
                let Parsed(parsed) = parsed.expect("the rewrite is parsed");
                Ok(self.finish_rewrite(parsed, ctx, state, written))
            }
            Stage::References(_) => self.resolve_references(parsed, ctx, state),
            Stage::Siblings { .. } => {
                let Parsed(parsed) = parsed.expect("the sibling keywords are parsed");
                Ok(self.finish_siblings(parsed, ctx, state))
            }
            Stage::Keywords(_) => {
                self.read_keywords(parsed, ctx, state, written, call_stack_levels)
            }
            Stage::Finished => unreachable!("a finished schema has left the stack"),
        }
    }

    fn start(
        &mut self,
        ctx: &CanonicalizationContext,
        state: &mut ParseState<'_>,
        written: &mut Rewrites<'v, N>,
        call_stack_levels: u8,
    ) -> Result<Step<'v, 'a, N>, CanonicalizationError> {
        let recording = state.recording == Recording::Record;
        self.keep = recording && std::mem::take(&mut state.keep_next_parts);
        let map = match shape::<N>(&self.value) {
            Shape::Bool(accepts) => return Ok(Step::Done(Some(boolean_schema(accepts, state)))),
            Shape::Object(map) => map,
            // Not a schema document; the root is rejected earlier, a nested one keeps the document raw.
            Shape::Null | Shape::Number(_) | Shape::String(_) | Shape::Array(_) => {
                return Ok(Step::Done(None))
            }
        };
        // A rewrite copies referenced bodies in place, so a node reaching itself through a
        // reference is inside its own rewrite and would be rewritten without end.
        let inside_own_rewrite = |written: &Rewrites<'v, N>| {
            let mut rewriting = written.rewriting.iter().flatten().peekable();
            if rewriting.peek().is_none() {
                return false;
            }
            let current = self.written_object();
            rewriting.any(|outer| equal(outer, &current))
        };

        // Runs before the `$ref` split below, which would hide a `$ref` from the applicator check.
        let unevaluated = has_unevaluated::<N>(&map, self.scope.draft());
        let unevaluated_in_place = unevaluated
            && unevaluated_reads_in_place::<N>(&map, self.scope.draft(), self.beside_reference);
        if unevaluated && !unevaluated_in_place {
            if inside_own_rewrite(written) {
                return Ok(Step::Done(None));
            }
            if !WritesOf::<N>::WRITES {
                // Beside an unresolved applicator the rewrite keeps the node raw, writing nothing.
                state.needs_rewrite = strips_accepting_unevaluated::<N>(&map)
                    || !has_unresolved_applicator::<N>(&map);
                return Ok(Step::Done(None));
            }
            let written_node = self.written_object();
            let written_map = written_node
                .as_object()
                .expect("a schema object is written as an object");
            let Some(rewritten) = degrade_unevaluated(&written_map, ctx, &self.scope)? else {
                return Ok(Step::Done(None));
            };
            state.keep_next_parts = self.keep;
            let nested = !written.rewriting.is_empty();
            written.rewriting.push(nested.then_some(written_node));
            written.kept.push(rewritten.clone());
            self.stage = Stage::Rewrite {
                rewritten: address(rewritten.identity()),
                declined: ctx.enter_rewritten(),
            };
            return Ok(Step::Parse(PendingSchema::new(
                rewritten,
                self.is_root,
                self.scope.clone(),
                Recorded::ByCaller,
            )));
        }

        // A node inside its own rewrite is read as written, or it would be rewritten without end.
        let split = if has_pinned_cases::<N>(&map) && !inside_own_rewrite(written) {
            if WritesOf::<N>::WRITES {
                let written_node = self.written_object();
                let written_map = written_node
                    .as_object()
                    .expect("a schema object is written as an object");
                split_on_discriminating_key(&written_map, &self.scope, ctx)
                    .map(|split| (split, written_node))
            } else if pinned_cases::<N>(&map, self.scope.draft()).is_some() {
                state.needs_rewrite = true;
                return Ok(Step::Done(None));
            } else {
                None
            }
        } else {
            None
        };
        {
            if let Some((rewritten, written_node)) = split {
                state.keep_next_parts = self.keep;
                let nested = !written.rewriting.is_empty();
                written.rewriting.push(nested.then_some(written_node));
                written.kept.push(rewritten.clone());
                self.stage = Stage::Rewrite {
                    rewritten: address(rewritten.identity()),
                    declined: ctx.enter_rewritten(),
                };
                return Ok(Step::Parse(PendingSchema::new(
                    rewritten,
                    self.is_root,
                    self.scope.clone(),
                    Recorded::ByCaller,
                )));
            }
        }

        // An untracked attempt stops before resolving a dynamic reference. Re-running it with the
        // scope tracked gives every reachable target the environment-specialized key it requires.
        let has_dynamic_reference =
            !self.beside_reference && has_dynamic_reference::<N>(&map, self.scope.draft());
        if !state.dynamic_scope.tracked() && has_dynamic_reference {
            state.dynamic_scope.request_tracking();
            return Ok(Step::Done(None));
        }

        if has_dynamic_reference
            || (!self.beside_reference
                && map
                    .member("$ref")
                    .is_some_and(|reference| reference.is_string()))
        {
            self.stage = Stage::References(References {
                next: 0,
                resolved: Vec::new(),
                awaited: None,
            });
            return self.resolve_references(None, ctx, state);
        }

        // On the call stack until a subschema makes this schema wait.
        let mut keywords = Keywords::new(map);
        keywords.beside_reference = self.beside_reference;
        keywords.unevaluated_in_place = unevaluated_in_place;
        Ok(
            match keywords.read(
                None,
                self.is_root,
                &self.scope,
                ctx,
                state,
                written,
                call_stack_levels,
            )? {
                Some(step @ (Step::Parse(_) | Step::ParseBelow(_))) => {
                    self.stage = Stage::Keywords(Box::new(keywords));
                    step
                }
                Some(step @ Step::Done(_)) => step,
                None => {
                    Step::Done(keywords.combine(&self.value, self.keep, &self.scope, ctx, state))
                }
            },
        )
    }

    fn finish_rewrite(
        &mut self,
        parsed: Option<Schema>,
        ctx: &CanonicalizationContext,
        state: &mut ParseState<'_>,
        written: &mut Rewrites<'v, N>,
    ) -> Step<'v, 'a, N> {
        let Stage::Rewrite {
            rewritten,
            declined,
        } = mem::replace(&mut self.stage, Stage::Finished)
        else {
            unreachable!("only a schema waiting for its rewrite finishes one")
        };
        ctx.leave_rewritten(declined);
        written.rewriting.pop();
        if state.recording == Recording::Record {
            state.move_recorded(rewritten, self.node());
        }
        Step::Done(parsed)
    }

    fn resolve_references(
        &mut self,
        parsed: Option<Parsed>,
        ctx: &CanonicalizationContext,
        state: &mut ParseState<'_>,
    ) -> Result<Step<'v, 'a, N>, CanonicalizationError> {
        let recording = state.recording == Recording::Record;
        let map = self.map();
        let Stage::References(references) = &mut self.stage else {
            unreachable!("only a schema resolving its references gets here")
        };
        if let Some(definition) = references.awaited.take() {
            let Parsed(parsed) = parsed.expect("the awaited definition is parsed");
            if !finish_definition(
                &definition.key,
                address(definition.target.identity()),
                parsed,
                state,
            ) {
                return Ok(Step::Done(None));
            }
            references
                .resolved
                .push(reference_schema(definition.key, state));
        }
        // The reference keywords are independent and may be written together, so each contributes a
        // part of its own.
        while let Some(&keyword) = REFERENCE_KEYWORDS.get(references.next) {
            references.next += 1;
            let resolved = match keyword {
                ReferenceKeyword::Ref => {
                    let Some(reference) = map
                        .member("$ref")
                        .and_then(|reference| reference.as_string())
                    else {
                        continue;
                    };
                    resolve_reference(&reference, &self.scope, state)?
                }
                ReferenceKeyword::DynamicRef => {
                    if !self.scope.draft().is_known_keyword("$dynamicRef") {
                        continue;
                    }
                    let Some(reference) = map
                        .member("$dynamicRef")
                        .and_then(|reference| reference.as_string())
                    else {
                        continue;
                    };
                    debug_assert!(
                        state.dynamic_scope.tracked(),
                        "a dynamic reference is only resolved with the dynamic scope tracked"
                    );
                    resolve_dynamic_reference(&reference, &self.scope, state)?
                }
                // 2020-12 still lists `$recursiveRef` in its metaschema as a deprecated compatibility
                // entry, so `is_known_keyword` is true there - but the validator only compiles it
                // under 2019-09.
                ReferenceKeyword::RecursiveRef => {
                    if !matches!(self.scope.draft(), Draft::Draft201909) {
                        continue;
                    }
                    let Some(reference) = map
                        .member("$recursiveRef")
                        .and_then(|reference| reference.as_string())
                    else {
                        continue;
                    };
                    debug_assert!(
                        state.dynamic_scope.tracked(),
                        "a recursive reference is only resolved with the dynamic scope tracked"
                    );
                    // 2019-09 constrains the value to `#`; anything else is not a recursive reference.
                    if reference != "#" {
                        return Ok(Step::Done(None));
                    }
                    resolve_recursive_reference(&self.scope, state)?
                }
            };
            match resolved {
                ResolvedReference::Resolved(Some(schema)) => references.resolved.push(schema),
                ResolvedReference::Resolved(None) => return Ok(Step::Done(None)),
                ResolvedReference::Unparsed { key, target, scope } => {
                    references.awaited = Some(AwaitedDefinition {
                        key,
                        target: BuiltNode::Input(target.clone()),
                    });
                    return Ok(Step::Parse(PendingSchema::new(
                        BuiltNode::Input(JsonOf::<N::Document>::reborrow(target)),
                        false,
                        scope,
                        Recorded::ByCaller,
                    )));
                }
            }
        }
        let resolved = std::mem::take(&mut references.resolved);
        let combined = combine_references(resolved, ctx)
            .expect("a schema resolving references has a reference keyword");
        if matches!(
            self.scope.draft(),
            Draft::Draft4 | Draft::Draft6 | Draft::Draft7
        ) || !ref_has_assertion_siblings::<N>(&map, self.scope.draft())
        {
            if recording && matches!(combined.kind(), SchemaKind::False) {
                state.pending_reason = Some(RecordedReason::Empty(RecordedCause::family(
                    self.node(),
                    PartKind::Reference,
                )));
            }
            self.stage = Stage::Finished;
            return Ok(Step::Done(Some(combined)));
        }
        state.keep_next_parts = recording;
        self.stage = Stage::Siblings {
            combined,
            siblings: self.node(),
            declined: ctx.enter_rewritten(),
        };
        // Read under the scope the node already entered: its identifier applies once.
        let mut siblings = PendingSchema::new(
            self.value.clone(),
            self.is_root,
            self.scope.clone(),
            Recorded::AsSubschema,
        );
        siblings.beside_reference = true;
        Ok(Step::Parse(siblings))
    }

    fn finish_siblings(
        &mut self,
        parsed: Option<Schema>,
        ctx: &CanonicalizationContext,
        state: &mut ParseState<'_>,
    ) -> Step<'v, 'a, N> {
        let Stage::Siblings {
            combined,
            siblings,
            declined,
        } = mem::replace(&mut self.stage, Stage::Finished)
        else {
            unreachable!("only a schema waiting for its sibling keywords finishes them")
        };
        ctx.leave_rewritten(declined);
        let Some(parsed) = parsed else {
            return Step::Done(None);
        };
        let result = algebra::intersect(combined.clone(), parsed, ctx);
        if state.recording == Recording::Record {
            state.record_reference_siblings::<N>(
                self.node(),
                &self.map(),
                siblings,
                combined,
                &result,
                self.keep,
                ctx,
            );
        }
        Step::Done(Some(result))
    }

    fn read_keywords(
        &mut self,
        parsed: Option<Parsed>,
        ctx: &CanonicalizationContext,
        state: &mut ParseState<'_>,
        written: &mut Rewrites<'v, N>,
        call_stack_levels: u8,
    ) -> Result<Step<'v, 'a, N>, CanonicalizationError> {
        let Stage::Keywords(keywords) = &mut self.stage else {
            unreachable!("only a schema reading its keywords gets here")
        };
        if let Some(step) = keywords.read(
            parsed,
            self.is_root,
            &self.scope,
            ctx,
            state,
            written,
            call_stack_levels,
        )? {
            return Ok(step);
        }
        let Stage::Keywords(keywords) = mem::replace(&mut self.stage, Stage::Finished) else {
            unreachable!("only a schema reading its keywords combines them")
        };
        Ok(Step::Done(keywords.combine(
            &self.value,
            self.keep,
            &self.scope,
            ctx,
            state,
        )))
    }
}

/// `combine` under `Record`: names why the first `False` was reached, and keeps the parts a caller
/// asked for. Takes every intersection the plain combination takes, so both parses spend the same
/// budget.
fn combine_recorded<N: Read>(
    node: NodeIdentity,
    map: &ObjectIn<'_, N>,
    base: Schema,
    parts: Vec<(PartKind, Schema)>,
    keep: bool,
    ctx: &CanonicalizationContext,
    state: &mut ParseState<'_>,
) -> Schema {
    let mut sides: Vec<(PartKind, Schema)> = Vec::with_capacity(parts.len() + 1);
    sides.push((PartKind::Base, base.clone()));
    let mut result = base;
    let mut attributed = matches!(result.kind(), SchemaKind::False);
    if attributed {
        state.pending_reason = Some(RecordedReason::Empty(RecordedCause::family(
            node,
            PartKind::Base,
        )));
    }
    for (kind, part) in parts {
        result = algebra::intersect(result, part.clone(), ctx);
        sides.push((kind, part));
        if !attributed && matches!(result.kind(), SchemaKind::False) {
            attributed = true;
            let reason = attribute::<N>(node, map, &sides, ctx, &state.kept());
            state.pending_reason = Some(reason);
        }
    }
    state.record_sides(node, sides, &result, keep);
    result
}

/// Why no value satisfies every one of `sides` together, on the node `map` at `node`: the first
/// side accepting nothing by itself, else the first pair with nothing in common, else all of them.
pub(crate) fn attribute<N: Read>(
    node: NodeIdentity,
    map: &ObjectIn<'_, N>,
    sides: &[(PartKind, Schema)],
    ctx: &CanonicalizationContext,
    kept: &Kept<'_>,
) -> RecordedReason {
    let mut branches = map
        .member("allOf")
        .and_then(|branches| branches.as_array())
        .map(|branches| branches.elements());
    let mut named: Vec<(&Schema, RecordedCause)> = Vec::with_capacity(sides.len());
    for (kind, schema) in sides {
        let cause = if *kind == PartKind::Branch {
            let element = branches
                .as_mut()
                .and_then(Iterator::next)
                .expect("a branch part comes from `allOf`");
            RecordedCause::whole(address(element.identity()))
        } else {
            RecordedCause::family(node, *kind)
        };
        if matches!(schema.kind(), SchemaKind::False) {
            return RecordedReason::Empty(cause);
        }
        if !matches!(schema.kind(), SchemaKind::True) {
            named.push((schema, cause));
        }
    }
    // Pairs ending on the latest side first: at parse time that is the side the combination stopped
    // on.
    for later in (1..named.len()).rev() {
        for earlier in 0..later {
            let (first_schema, first_cause) = &named[earlier];
            let (second_schema, second_cause) = &named[later];
            if !collides(first_schema, second_schema, ctx) {
                continue;
            }
            let first = Operand {
                schema: first_schema,
                cause: first_cause.clone(),
                parts: kept_parts_for(first_cause, first_schema, kept),
            };
            let second = Operand {
                schema: second_schema,
                cause: second_cause.clone(),
                parts: kept_parts_for(second_cause, second_schema, kept),
            };
            let pair = drill(&first, &second, ctx)
                .unwrap_or_else(|| [first.cause.clone(), second.cause.clone()]);
            return RecordedReason::Conflict(pair.into());
        }
    }
    RecordedReason::Conflict(named.into_iter().map(|(_, cause)| cause).collect())
}

/// Whether no value satisfies both, decided as a side question the run never sees.
fn collides(left: &Schema, right: &Schema, ctx: &CanonicalizationContext) -> bool {
    ctx.speculate(|| {
        matches!(
            algebra::intersect(left.clone(), right.clone(), ctx).kind(),
            SchemaKind::False
        )
    })
}

/// One side of a colliding pair: what it accepts, how it is named, and the parts inside it when
/// `drill` may look.
struct Operand<'p> {
    schema: &'p Schema,
    cause: RecordedCause,
    parts: Option<(NodeIdentity, &'p [(PartKind, Schema)])>,
}

impl Operand<'_> {
    /// The parts `drill` probes, each named by its family inside the side; a branch inside a side
    /// stays the side, since `drill` goes one level down.
    fn expanded(&self) -> Vec<(&Schema, RecordedCause)> {
        let Some((node, parts)) = self.parts else {
            return vec![(self.schema, self.cause.clone())];
        };
        parts
            .iter()
            .filter(|(_, schema)| !matches!(schema.kind(), SchemaKind::True))
            .map(|(kind, schema)| {
                let cause = if *kind == PartKind::Branch {
                    self.cause.clone()
                } else {
                    RecordedCause {
                        node,
                        kind: Some(*kind),
                        origin: Some(Box::new(self.cause.clone())),
                    }
                };
                (schema, cause)
            })
            .collect()
    }
}

/// The pair of parts inside two colliding sides that collide on their own.
fn drill(
    left: &Operand<'_>,
    right: &Operand<'_>,
    ctx: &CanonicalizationContext,
) -> Option<[RecordedCause; 2]> {
    let lefts = left.expanded();
    let rights = right.expanded();
    for (left_schema, left_cause) in &lefts {
        for (right_schema, right_cause) in &rights {
            if collides(left_schema, right_schema, ctx) {
                return Some([left_cause.clone(), right_cause.clone()]);
            }
        }
    }
    None
}

/// The parts inside a side `drill` may look into: a whole branch's own, or the target's where the
/// branch or the side is a bare reference.
fn kept_parts_for<'k>(
    cause: &RecordedCause,
    schema: &Schema,
    kept: &Kept<'k>,
) -> Option<(NodeIdentity, &'k [(PartKind, Schema)])> {
    if cause.kind.is_none() {
        if let Some(parts) = kept.parts.get(&cause.node) {
            return Some((cause.node, parts.as_slice()));
        }
    } else if cause.kind != Some(PartKind::Reference) {
        return None;
    }
    kept_parts_for_reference(schema, kept)
}

/// The kept parts of the target a reference names. A target still being parsed, or one the run
/// never read, has none.
fn kept_parts_for_reference<'k>(
    schema: &Schema,
    kept: &Kept<'k>,
) -> Option<(NodeIdentity, &'k [(PartKind, Schema)])> {
    let SchemaKind::Reference(key) = schema.kind() else {
        return None;
    };
    let target = *kept.sources.get(key)?;
    kept.parts
        .get(&target)
        .map(|parts| (target, parts.as_slice()))
}

/// Move every pattern matching finitely many keys onto those keys, intersected into whatever the property
/// map already requires of each, and drop the pattern.
fn move_finite_key_patterns(
    pattern_properties: &mut PropertyMap,
    properties: &mut PropertyMap,
    ctx: &CanonicalizationContext,
) {
    pattern_properties.retain(|pattern, schema| {
        let Some(keys) = finite_pattern_keys(pattern, ctx) else {
            return true;
        };
        for key in keys {
            let merged = match properties.remove(&key) {
                Some(existing) => algebra::intersect(existing, schema.clone(), ctx),
                None => schema.clone(),
            };
            properties.insert(key, merged);
        }
        false
    });
}

/// Move the schema of every pattern matching every key onto each other entry and into
/// `additionalProperties`, which it replaces, and drop the pattern. Whether one was found.
/// e.g.  {"type": "object", "properties": {"a": {"minLength": 1}},
///        "patternProperties": {".*": {"type": "string"}}}
///       =>  {"type": "object", "properties": {"a": {"type": "string", "minLength": 1}},
///            "additionalProperties": {"type": "string"}}
fn move_patterns_matching_every_key(
    pattern_properties: &mut PropertyMap,
    properties: &mut PropertyMap,
    additional: &mut Option<Schema>,
    ctx: &CanonicalizationContext,
) -> bool {
    let mut every_key: Option<Schema> = None;
    pattern_properties.retain(|pattern, schema| {
        if !ctx.pattern_matches_every_string(pattern) {
            return true;
        }
        every_key = Some(match every_key.take() {
            Some(existing) => algebra::intersect(existing, schema.clone(), ctx),
            None => schema.clone(),
        });
        false
    });
    let Some(every_key) = every_key else {
        return false;
    };
    for entries in [properties, pattern_properties] {
        let keys: Vec<Arc<str>> = entries.keys().cloned().collect();
        for key in keys {
            if let Some(existing) = entries.remove(&key) {
                entries.insert(key, algebra::intersect(existing, every_key.clone(), ctx));
            }
        }
    }
    *additional = (!matches!(every_key.kind(), SchemaKind::True)).then_some(every_key);
    true
}

/// The keys a pattern matches when it matches finitely many; `^` and `$` anchor the whole string,
/// so an exact or alternation pattern names its keys outright.
fn finite_pattern_keys(pattern: &str, ctx: &CanonicalizationContext) -> Option<Vec<Arc<str>>> {
    // The analysis reads the pattern as ECMA 262.
    if ctx.pattern_options().syntax() == PatternSyntax::Engine {
        return None;
    }
    match jsonschema_regex::analyze_pattern(pattern)? {
        jsonschema_regex::PatternAnalysis::Exact(key) => Some(vec![Arc::from(key.as_ref())]),
        jsonschema_regex::PatternAnalysis::Alternation(keys) => {
            Some(keys.iter().map(|key| Arc::from(key.as_str())).collect())
        }
        jsonschema_regex::PatternAnalysis::Prefix(_)
        | jsonschema_regex::PatternAnalysis::NoWhitespace => None,
    }
}

/// Whether an in-place applicator sits here that no cover reads. `anyOf`/`oneOf` are absent because
/// the cover takes their branches where those agree and [`split_conditionals`] spreads them over
/// their cases otherwise, as it does `dependentSchemas` and `if`/`then`/`else`. `allOf` is absent:
/// every branch must pass, so [`property_cover`] can read its contribution off the document. `not`
/// is absent too: it succeeds only when its subschema fails, and a failure annotates nothing.
fn has_unresolved_applicator<N: Read>(map: &ObjectIn<'_, N>) -> bool {
    ["$dynamicRef", "$recursiveRef", "dependencies"]
        .iter()
        .any(|keyword| map.member(keyword).is_some())
}

/// Cases one conditional split may spread an `unevaluated*` over before the document stays raw.
/// The Open API 3.2 meta-schema needs 98 for its parameter object, the widest real document known.
const CONDITIONAL_CASE_BUDGET: usize = 128;

/// Subschemas one case may collect before the document stays raw: a body referring back to its
/// own conditional would otherwise nest without end.
const CASE_SUBSCHEMA_BUDGET: usize = 64;

enum Split<'v, N: Read> {
    /// Nothing left to split on. `neutralized` where a conditional was left in place for reaching
    /// no further than the node, so the covers still have to read past it.
    Untouched { neutralized: bool },
    /// Past a budget, or a branch or target could not be read.
    Declined,
    /// The document-scoped keywords, and one variant per case.
    Variants {
        wrapper: WrittenMembers<'v, N>,
        variants: Vec<WrittenMembers<'v, N>>,
    },
}

#[derive(Clone)]
struct IfThenElse<'v, N: Read> {
    condition: NodeIn<'v, N>,
    then: Option<NodeIn<'v, N>>,
    otherwise: Option<NodeIn<'v, N>>,
}

#[derive(Clone)]
enum Conditional<'v, N: Read> {
    Dependency {
        key: Rc<str>,
        consequent: NodeIn<'v, N>,
    },
    Condition(IfThenElse<'v, N>),
    /// An `anyOf` or `oneOf` whose branches reach different keys or indices.
    Alternatives {
        exclusive: bool,
        branches: Vec<NodeIn<'v, N>>,
    },
}

/// An `if` pinning one key to a constant. Such conditions on one key exclude each other on the
/// objects holding the key.
struct Discriminator<'v, N: Read> {
    key: Rc<str>,
    constant: NodeIn<'v, N>,
    /// Whether the condition also requires the key; one that does not holds for objects without it.
    requires_key: bool,
}

/// The key and constant an `if` of the shape `{"properties": {K: {"const": c}}}` pins, with or
/// without `"required": [K]`. Numbers alias (`1`, `1.0`).
fn discriminator<'v, N: Read>(condition: &NodeIn<'v, N>) -> Option<Discriminator<'v, N>> {
    let map = condition.as_object()?;
    let properties = map.member("properties")?.as_object()?;
    if properties.len() != 1 {
        return None;
    }
    let (key, schema) = properties.members().next()?;
    let key: Rc<str> = Rc::from(key.as_ref());
    let requires_key = match (map.len(), map.member("required")) {
        (1, None) => false,
        (2, Some(required)) => {
            let required = required.as_array()?;
            let mut names = required.elements();
            let first = names.next()?;
            if names.next().is_some() || first.as_string().as_deref() != Some(&*key) {
                return None;
            }
            true
        }
        _ => return None,
    };
    let schema = schema.as_object()?;
    if schema.len() != 1 {
        return None;
    }
    let constant = schema.member("const")?;
    if constant.is_null() || constant.as_boolean().is_some() || constant.is_string() {
        Some(Discriminator {
            key,
            constant,
            requires_key,
        })
    } else {
        None
    }
}

/// The key and constant of an `if` that pins a key it also requires.
fn required_discriminator<'v, N: Read>(
    condition: &NodeIn<'v, N>,
) -> Option<(Rc<str>, NodeIn<'v, N>)> {
    discriminator::<N>(condition)
        .filter(|pinned| pinned.requires_key)
        .map(|pinned| (pinned.key, pinned.constant))
}

/// The pinned cases of an `allOf` that [`split_on_discriminating_key`] splits on, with its other
/// branches.
struct PinnedCases<'v, N: Read> {
    key: Rc<str>,
    requires_key: bool,
    cases: Vec<(NodeIn<'v, N>, NodeIn<'v, N>)>,
    others: Vec<NodeIn<'v, N>>,
}

/// The cases of `map` that [`split_on_discriminating_key`] splits on, read without writing.
fn pinned_cases<'v, N: Read>(map: &ObjectIn<'v, N>, draft: Draft) -> Option<PinnedCases<'v, N>> {
    // A `$ref` beside other keywords overrides them before 2019-09.
    if !draft.is_known_keyword("if")
        || ["$ref", "$dynamicRef", "$recursiveRef"]
            .iter()
            .any(|keyword| map.member(keyword).is_some())
    {
        return None;
    }
    let mut shared: Option<(Rc<str>, bool)> = None;
    let mut cases: Vec<(NodeIn<'v, N>, NodeIn<'v, N>)> = Vec::new();
    let mut others = Vec::new();
    for branch in map.member("allOf")?.as_array()?.elements() {
        match pinned_case::<N>(&branch) {
            Some((pinned, then))
                if shared.as_ref().is_none_or(|(key, requires_key)| {
                    *key == pinned.key && *requires_key == pinned.requires_key
                }) && cases.iter().all(|(seen, _)| !equal(seen, &pinned.constant)) =>
            {
                shared = Some((pinned.key, pinned.requires_key));
                cases.push((pinned.constant, then));
            }
            _ => others.push(branch),
        }
    }
    let (key, requires_key) = shared?;
    // A value that is no object satisfies every condition requiring the key, which their
    // alternatives do not model.
    if cases.len() < 2
        || (requires_key
            && map
                .member("type")
                .and_then(|kind| kind.as_string())
                .as_deref()
                != Some("object"))
    {
        return None;
    }
    Some(PinnedCases {
        key,
        requires_key,
        cases,
        others,
    })
}

/// A schema whose `allOf` holds several `if`/`then` pairs pinning one key to distinct constants,
/// rewritten as one alternative per constant and one for the values pinning none. Intersected as
/// written, every pair doubles the branches; the conditions exclude each other, so the alternatives
/// are all there is.
/// ```text
/// e.g.  {"type": "object", "allOf": [
///         {"if": {"properties": {"t": {"const": "a"}}, "required": ["t"]}, "then": A},
///         {"if": {"properties": {"t": {"const": "b"}}, "required": ["t"]}, "then": B}]}
///       =>  anyOf: [{"type": "object", "allOf": [<t is "a">, A]},
///                   {"type": "object", "allOf": [<t is "b">, B]},
///                   {"type": "object", "allOf": [{"not": <t is "a" or "b">}]}]
/// ```
/// Conditions without `required` hold together for every value that is no object with the key:
/// ```text
/// e.g.  {"allOf": [
///         {"if": {"properties": {"t": {"const": "a"}}}, "then": A},
///         {"if": {"properties": {"t": {"const": "b"}}}, "then": B}]}
///       =>  anyOf: [{"allOf": [<object whose t is "a">, A]},
///                   {"allOf": [<object whose t is "b">, B]},
///                   {"allOf": [<object whose t is neither>]},
///                   {"allOf": [{"not": <object with t>}, A, B]}]
/// ```
fn split_on_discriminating_key<'v, N: Read>(
    map: &ObjectIn<'v, N>,
    scope: &Scope<'_, N>,
    ctx: &CanonicalizationContext,
) -> Option<NodeIn<'v, N>> {
    let draft = scope.draft();
    let PinnedCases {
        key,
        requires_key,
        cases,
        others,
    } = pinned_cases::<N>(map, draft)?;
    let mut wrapper = WrittenMembers::<N>::default();
    let mut base = WrittenMembers::<N>::default();
    for (keyword, value) in map.members() {
        match keyword.as_ref() {
            "allOf" => {}
            "$id" | "id" | "$schema" | "$anchor" | "$dynamicAnchor" | "$recursiveAnchor"
            | "$vocabulary" | "$defs" | "definitions" => {
                wrapper.insert(keyword.as_ref(), value);
            }
            name => {
                base.insert(name, value);
            }
        }
    }
    // Every alternative gets a copy of the node's other keywords and `allOf` branches.
    base.insert("allOf", BuiltNode::array(others.clone()));
    if !hoistable::<N>(&base.clone().into_node(), false, draft)
        || !ctx.take_variants(u64::try_from(cases.len() + 2).unwrap_or(u64::MAX))
    {
        return None;
    }
    let pinned_to = |accepted: NodeIn<'v, N>| {
        if requires_key {
            built!({"required": [(&key)], "properties": {key: accepted}})
        } else {
            built!({"type": "object", "required": [(&key)], "properties": {key: accepted}})
        }
    };
    let alternative = |extra: Vec<NodeIn<'v, N>>| {
        let mut alternative = base.clone();
        let mut branches = others.clone();
        branches.extend(extra);
        alternative.insert("allOf", BuiltNode::array(branches));
        alternative.into_node()
    };
    let constants: Vec<NodeIn<'v, N>> =
        cases.iter().map(|(constant, _)| constant.clone()).collect();
    let mut alternatives: Vec<NodeIn<'v, N>> = cases
        .iter()
        .map(|(constant, then)| {
            alternative(vec![pinned_to(built!({"const": constant})), then.clone()])
        })
        .collect();
    if requires_key {
        alternatives.push(alternative(vec![
            built!({"not": (pinned_to(built!({"enum": (constants)})))}),
        ]));
    } else {
        alternatives.push(alternative(vec![pinned_to(
            built!({"not": {"enum": (constants)}}),
        )]));
        let mut every_consequent = vec![built!({"not": {"type": "object", "required": [(&key)]}})];
        every_consequent.extend(cases.iter().map(|(_, then)| then.clone()));
        alternatives.push(alternative(every_consequent));
    }
    wrapper.insert("anyOf", BuiltNode::array(alternatives));
    Some(wrapper.into_node())
}

/// The condition and consequent of an `allOf` branch that is one `if`/`then` pinning a key.
fn pinned_case<'v, N: Read>(
    branch: &NodeIn<'v, N>,
) -> Option<(Discriminator<'v, N>, NodeIn<'v, N>)> {
    let map = branch.as_object()?;
    if map.len() != 2 {
        return None;
    }
    Some((discriminator::<N>(&map.member("if")?)?, map.member("then")?))
}

/// Whether a subschema can be copied onto the node being split: an identity keyword would register
/// twice, and a reference under a shifted base would resolve against the wrong document.
fn hoistable<N: Read>(value: &NodeIn<'_, N>, scoped: bool, draft: Draft) -> bool {
    let Some(map) = value.as_object() else {
        return true;
    };
    map.members().all(|(key, _)| match key.as_ref() {
        "$id" | "$anchor" | "$dynamicAnchor" | "$recursiveAnchor" => false,
        "$ref" | "$dynamicRef" | "$recursiveRef" => !scoped,
        _ => true,
    }) && draft
        .subresource_nodes::<ReadOf<N>>(value)
        .iter()
        .all(|subresource| hoistable::<N>(subresource, scoped, draft))
}

/// The conditionals the split left alone: whether there were any, and the node's own, which the
/// variants include because the node's conditional keywords are stripped from them.
struct Skipped<'v, N: Read> {
    any: bool,
    included: Vec<NodeIn<'v, N>>,
}

impl<N: Read> Default for Skipped<'_, N> {
    fn default() -> Self {
        Skipped {
            any: false,
            included: Vec::new(),
        }
    }
}

/// What the node evaluates without its conditionals; a conditional reaching no further keeps no case.
struct Covers {
    property: PropertyCover,
    item: ItemCover,
}

impl Covers {
    /// Whether a body reaching `property` and `item` evaluates nothing this node does not already.
    fn already_reaches(&self, property: &PropertyCover, item: &ItemCover) -> bool {
        let properties = self.property.everything
            || (!property.everything
                && property
                    .keys
                    .iter()
                    .all(|key| self.property.keys.contains(key))
                && property
                    .patterns
                    .iter()
                    .all(|pattern| self.property.patterns.contains(pattern)));
        let items = self.item.everything || (!item.everything && item.prefix <= self.item.prefix);
        properties && items
    }
}

/// The keys and indices `body` evaluates with nothing inside it split, left empty where `base`
/// already reaches all of them; `None` where the instance decides them, as under a conditional of
/// its own.
fn body_covers<N: Read>(
    body: &NodeIn<'_, N>,
    base: &Covers,
    ctx: &CanonicalizationContext,
    scope: &Scope<'_, N>,
    walk: &mut ReferenceWalk,
) -> Result<Option<(PropertyCover, ItemCover)>, CanonicalizationError> {
    let hoisted = walk.hoisted;
    walk.hoisted = false;
    let mut property = PropertyCover::default();
    let mut item = ItemCover::default();
    let properties = if base.property.everything {
        Ok(Some(()))
    } else {
        property_cover(body, ctx, scope, walk, &mut property)
    };
    let items = match &properties {
        Ok(Some(())) if base.item.everything => Ok(Some(())),
        Ok(Some(())) => item_cover(body, ctx, scope, walk, &mut item),
        _ => Ok(None),
    };
    walk.hoisted = hoisted;
    if properties?.is_none() || items?.is_none() {
        return Ok(None);
    }
    property.normalize();
    Ok(Some((property, item)))
}

/// Whether `body` running leaves the evaluated keys and indices exactly as they were.
///
/// A body with conditionals of its own has no cover to read, so it never returns `true`.
fn reaches_nothing_new<N: Read>(
    body: &NodeIn<'_, N>,
    base: &Covers,
    ctx: &CanonicalizationContext,
    scope: &Scope<'_, N>,
    walk: &mut ReferenceWalk,
) -> Result<bool, CanonicalizationError> {
    Ok(body_covers(body, base, ctx, scope, walk)?
        .is_some_and(|(property, item)| base.already_reaches(&property, &item)))
}

/// The conditionals on `map`, its `allOf` branches and its `$ref` target, recursively; `scoped`
/// marks a base other than the split node's and `node_level` the split node itself, whose own
/// conditional keywords the variants lose. One reaching no further than `base` is left out and
/// recorded in `skipped` instead. `None` where one cannot be copied or read.
#[allow(clippy::too_many_arguments)]
fn applied_conditionals<'v, 's: 'v, N: Read + 's>(
    map: &ObjectIn<'v, N>,
    ctx: &CanonicalizationContext,
    scope: &Scope<'s, N>,
    walk: &mut ReferenceWalk,
    scoped: bool,
    base: &Covers,
    node_level: bool,
    skipped: &mut Skipped<'v, N>,
    out: &mut Vec<Conditional<'v, N>>,
) -> Result<Option<()>, CanonicalizationError> {
    if let Some(entries) = map
        .member("dependentSchemas")
        .and_then(|entries| entries.as_object())
    {
        for (key, consequent) in entries.members() {
            if !hoistable::<N>(&consequent, scoped, scope.draft()) {
                return Ok(None);
            }
            // Whether it ran cannot change the cover, so it needs no case of its own.
            if reaches_nothing_new(&consequent, base, ctx, scope, walk)? {
                skipped.any = true;
                // Only the node's own conditionals are stripped from the variants; one inside a
                // branch or a target stays where it is.
                if node_level {
                    skipped
                        .included
                        .push(built!({"dependentSchemas": {key: consequent}}));
                }
                continue;
            }
            out.push(Conditional::Dependency {
                key: Rc::from(key.as_ref()),
                consequent,
            });
        }
    }
    if let Some(condition) = map.member("if") {
        let then = map.member("then");
        let otherwise = map.member("else");
        let bodies = [Some(&condition), then.as_ref(), otherwise.as_ref()];
        if !bodies
            .into_iter()
            .flatten()
            .all(|body| hoistable::<N>(body, scoped, scope.draft()))
        {
            return Ok(None);
        }
        // The condition annotates too where it holds, so it is checked beside the bodies. Where
        // every way it can go reaches what the node already does, it needs no case of its own.
        let mut neutral = true;
        for body in bodies.into_iter().flatten() {
            if !reaches_nothing_new(body, base, ctx, scope, walk)? {
                neutral = false;
                break;
            }
        }
        if neutral {
            skipped.any = true;
            if node_level {
                let mut kept = WrittenMembers::<N>::default();
                for (keyword, value) in [
                    ("if", Some(&condition)),
                    ("then", then.as_ref()),
                    ("else", otherwise.as_ref()),
                ] {
                    if let Some(value) = value {
                        kept.insert(keyword, value.clone());
                    }
                }
                skipped.included.push(kept.into_node());
            }
        } else {
            out.push(Conditional::Condition(IfThenElse {
                condition,
                then,
                otherwise,
            }));
        }
    }
    for (keyword, exclusive) in [("anyOf", false), ("oneOf", true)] {
        let Some(branches) = map
            .member(keyword)
            .filter(|branches| branches.as_array().is_some())
        else {
            continue;
        };
        let elements: Vec<NodeIn<'v, N>> = branches
            .as_array()
            .expect("checked to be an array")
            .elements()
            .collect();
        let mut covers = Vec::with_capacity(elements.len());
        for branch in &elements {
            covers.push(body_covers(branch, base, ctx, scope, walk)?);
        }
        // Branches reaching the same keys and indices leave the covers to read them in place.
        let agreeing =
            covers.iter().all(Option::is_some) && covers.windows(2).all(|pair| pair[0] == pair[1]);
        // Branches reaching no further than the node cannot change which keys count as evaluated.
        let neutral = covers.iter().all(|cover| {
            cover
                .as_ref()
                .is_some_and(|(property, item)| base.already_reaches(property, item))
        });
        if agreeing || neutral {
            // Agreement leaves out a side the node already reaches, so read past it whenever neutral.
            skipped.any |= neutral;
            if node_level {
                let mut kept = WrittenMembers::<N>::default();
                kept.insert(keyword, branches);
                skipped.included.push(kept.into_node());
            }
            continue;
        }
        if !elements
            .iter()
            .all(|branch| hoistable::<N>(branch, scoped, scope.draft()))
        {
            return Ok(None);
        }
        out.push(Conditional::Alternatives {
            exclusive,
            branches: elements,
        });
    }
    if let Some(branches) = map.member("allOf").and_then(|branches| branches.as_array()) {
        for branch in branches.elements() {
            let Some(()) =
                branch_conditionals(&branch, ctx, scope, walk, scoped, base, skipped, out)?
            else {
                return Ok(None);
            };
        }
    }
    if let Some(reference) = map
        .member("$ref")
        .and_then(|reference| reference.as_string())
    {
        let document_base = scope.base_uri();
        let Some(()) = read_reference(&reference, scope, walk, |map, target, walk| {
            let scoped = scoped || target.base_uri().as_str() != document_base.as_str();
            applied_conditionals(map, ctx, target, walk, scoped, base, false, skipped, out)
        })?
        else {
            return Ok(None);
        };
    }
    Ok(Some(()))
}

/// [`applied_conditionals`] of a branch, after the scope shift its own `$id` may cause.
#[allow(clippy::too_many_arguments)]
fn branch_conditionals<'v, 's: 'v, N: Read + 's>(
    branch: &NodeIn<'v, N>,
    ctx: &CanonicalizationContext,
    scope: &Scope<'s, N>,
    walk: &mut ReferenceWalk,
    scoped: bool,
    base: &Covers,
    skipped: &mut Skipped<'v, N>,
    out: &mut Vec<Conditional<'v, N>>,
) -> Result<Option<()>, CanonicalizationError> {
    if branch.as_boolean().is_some() {
        return Ok(Some(()));
    }
    let Some(map) = branch.as_object() else {
        return Ok(None);
    };
    let Some(scope) = scope.in_subresource(branch)? else {
        return Ok(None);
    };
    let scoped = scoped || map.member("$id").is_some();
    applied_conditionals(&map, ctx, &scope, walk, scoped, base, false, skipped, out)
}

/// A body that ran: the subschema it contributes and the conditionals inside it.
struct Ran<'v, N: Read> {
    subschema: Option<NodeIn<'v, N>>,
    nested: Vec<Conditional<'v, N>>,
}

impl<'v, N: Read> Ran<'v, N> {
    fn add_to(&self, case: &mut Vec<NodeIn<'v, N>>, pending: &mut Vec<Conditional<'v, N>>) {
        case.extend(self.subschema.iter().cloned());
        pending.extend(self.nested.iter().cloned());
    }
}

/// `None` where a branch or target inside the body cannot be read.
fn run_once<'v, 's: 'v, N: Read + 's>(
    body: Option<&NodeIn<'v, N>>,
    ctx: &CanonicalizationContext,
    scope: &Scope<'s, N>,
    walk: &mut ReferenceWalk,
    base: &Covers,
    skipped: &mut Skipped<'v, N>,
) -> Result<Option<Ran<'v, N>>, CanonicalizationError> {
    let Some(body) = body else {
        return Ok(Some(Ran {
            subschema: None,
            nested: Vec::new(),
        }));
    };
    debug_assert!(
        hoistable::<N>(body, false, scope.draft()),
        "a body reaching a case has no identity keyword"
    );
    let mut nested = Vec::new();
    let Some(()) = branch_conditionals(body, ctx, scope, walk, false, base, skipped, &mut nested)?
    else {
        return Ok(None);
    };
    Ok(Some(Ran {
        subschema: Some(body.clone()),
        nested,
    }))
}

/// One finished case in `out` per way `pending` can resolve. `None` past the case budget, or
/// where a body cannot be read.
#[allow(clippy::too_many_arguments)]
fn expand_cases<'v, 's: 'v, N: Read + 's>(
    case: Vec<NodeIn<'v, N>>,
    mut pending: Vec<Conditional<'v, N>>,
    ctx: &CanonicalizationContext,
    scope: &Scope<'s, N>,
    walk: &mut ReferenceWalk,
    base: &Covers,
    skipped: &mut Skipped<'v, N>,
    out: &mut Vec<Vec<NodeIn<'v, N>>>,
) -> Result<Option<()>, CanonicalizationError> {
    if pending.is_empty() {
        if out.len() >= CONDITIONAL_CASE_BUDGET {
            ctx.note_outgrew_cases();
            return Ok(None);
        }
        out.push(case);
        return Ok(Some(()));
    }
    // Not a count this document could come under: a body reaching its own conditional spreads
    // without end, so the node stands as the construct the form does not model.
    if case.len() > CASE_SUBSCHEMA_BUDGET {
        return Ok(None);
    }
    match pending.remove(0) {
        Conditional::Dependency { key, consequent } => {
            // A dependency triggers on objects only; `required` alone passes every other type.
            let trigger: NodeIn<'v, N> = built!({"type": "object", "required": [(&key)]});
            let mut absent = case.clone();
            absent.push(built!({"not": (&trigger)}));
            let Some(()) = expand_cases(
                absent,
                pending.clone(),
                ctx,
                scope,
                walk,
                base,
                skipped,
                out,
            )?
            else {
                return Ok(None);
            };
            let Some(ran) = run_once(Some(&consequent), ctx, scope, walk, base, skipped)? else {
                return Ok(None);
            };
            let mut held = case;
            held.push(trigger);
            let mut nested = Vec::new();
            ran.add_to(&mut held, &mut nested);
            nested.extend(pending);
            expand_cases(held, nested, ctx, scope, walk, base, skipped, out)
        }
        Conditional::Condition(first) => {
            let Some((key, _)) = required_discriminator::<N>(&first.condition) else {
                let Some(then) = run_once(first.then.as_ref(), ctx, scope, walk, base, skipped)?
                else {
                    return Ok(None);
                };
                let Some(otherwise) =
                    run_once(first.otherwise.as_ref(), ctx, scope, walk, base, skipped)?
                else {
                    return Ok(None);
                };
                let mut passed = case.clone();
                passed.push(first.condition.clone());
                let mut nested = Vec::new();
                then.add_to(&mut passed, &mut nested);
                nested.extend(pending.iter().map(Conditional::clone));
                let Some(()) = expand_cases(passed, nested, ctx, scope, walk, base, skipped, out)?
                else {
                    return Ok(None);
                };
                let mut failed = case;
                failed.push(built!({"not": (&first.condition)}));
                let mut nested = Vec::new();
                otherwise.add_to(&mut failed, &mut nested);
                nested.extend(pending);
                return expand_cases(failed, nested, ctx, scope, walk, base, skipped, out);
            };
            let pins_key = |condition: &NodeIn<'v, N>| {
                required_discriminator::<N>(condition).is_some_and(|(other, _)| other == key)
            };
            let mut members = vec![first];
            let mut rest = Vec::with_capacity(pending.len());
            for entry in pending {
                match entry {
                    Conditional::Condition(other) if pins_key(&other.condition) => {
                        members.push(other);
                    }
                    other @ (Conditional::Dependency { .. }
                    | Conditional::Condition(_)
                    | Conditional::Alternatives { .. }) => {
                        rest.push(other);
                    }
                }
            }
            pending = rest;
            debug_assert!(
                members.iter().all(|member| pins_key(&member.condition)),
                "every group member pins the group's key"
            );
            let mut ran = Vec::with_capacity(members.len());
            for member in &members {
                let Some(then) = run_once(member.then.as_ref(), ctx, scope, walk, base, skipped)?
                else {
                    return Ok(None);
                };
                let Some(otherwise) =
                    run_once(member.otherwise.as_ref(), ctx, scope, walk, base, skipped)?
                else {
                    return Ok(None);
                };
                ran.push((then, otherwise));
            }
            // Members pinning another constant fail without a `not`: the key already holds this one.
            let object: NodeIn<'v, N> = built!({"type": "object"});
            let mut constants: Vec<NodeIn<'v, N>> = Vec::new();
            for constant in members
                .iter()
                .filter_map(|member| required_discriminator::<N>(&member.condition).map(|(_, c)| c))
            {
                if !constants.iter().any(|seen| equal(seen, &constant)) {
                    constants.push(constant);
                }
            }
            for constant in constants {
                let mut passed = case.clone();
                passed.push(object.clone());
                let mut nested = Vec::new();
                for (member, (then, otherwise)) in members.iter().zip(&ran) {
                    let pins = required_discriminator::<N>(&member.condition)
                        .is_some_and(|(_, c)| equal(&c, &constant));
                    let body = if pins {
                        passed.push(member.condition.clone());
                        then
                    } else {
                        otherwise
                    };
                    body.add_to(&mut passed, &mut nested);
                }
                nested.extend(pending.iter().map(Conditional::clone));
                let Some(()) = expand_cases(passed, nested, ctx, scope, walk, base, skipped, out)?
                else {
                    return Ok(None);
                };
            }
            let mut failed = case.clone();
            let mut nested = Vec::new();
            for (member, (_, otherwise)) in members.iter().zip(&ran) {
                failed.push(built!({"not": (&member.condition)}));
                otherwise.add_to(&mut failed, &mut nested);
            }
            nested.extend(pending.iter().map(Conditional::clone));
            let Some(()) = expand_cases(failed, nested, ctx, scope, walk, base, skipped, out)?
            else {
                return Ok(None);
            };
            // A non-object, where `properties` and `required` assert nothing: every member is
            // satisfied.
            let mut other = case;
            other.push(built!({"not": object}));
            let mut nested = Vec::new();
            for (then, _) in &ran {
                then.add_to(&mut other, &mut nested);
            }
            nested.extend(pending);
            expand_cases(other, nested, ctx, scope, walk, base, skipped, out)
        }
        Conditional::Alternatives {
            exclusive,
            branches,
        } => {
            let count = branches.len();
            // Any non-empty set of `anyOf` branches can pass, each one case.
            if !exclusive
                && u32::try_from(count)
                    .ok()
                    .and_then(|bits| 1usize.checked_shl(bits))
                    .is_none_or(|sets| sets - 1 > CONDITIONAL_CASE_BUDGET)
            {
                ctx.note_outgrew_cases();
                return Ok(None);
            }
            let mut ran = Vec::with_capacity(count);
            for branch in &branches {
                let Some(body) = run_once(Some(branch), ctx, scope, walk, base, skipped)? else {
                    return Ok(None);
                };
                ran.push(body);
            }
            // One case per set of branches that pass: those ran, and the rest fail outright. A
            // `oneOf` set is the index of its only branch, an `anyOf` set a bit mask.
            let (sets, passes): (std::ops::Range<usize>, fn(usize, usize) -> bool) = if exclusive {
                (0..count, |set, index| set == index)
            } else {
                (1..1 << count, |set, index| (set >> index) & 1 == 1)
            };
            for set in sets {
                let mut passed = case.clone();
                let mut nested = Vec::new();
                for (index, (branch, body)) in branches.iter().zip(&ran).enumerate() {
                    if passes(set, index) {
                        body.add_to(&mut passed, &mut nested);
                    } else {
                        passed.push(built!({"not": branch}));
                    }
                }
                nested.extend(pending.iter().map(Conditional::clone));
                let Some(()) = expand_cases(passed, nested, ctx, scope, walk, base, skipped, out)?
                else {
                    return Ok(None);
                };
            }
            Ok(Some(()))
        }
    }
}

/// An `unevaluated*` beside a conditional or an alternative whose branches disagree, or above one
/// through `allOf` or `$ref`, splits into one variant per case, each holding the subschemas that
/// ran as `allOf` branches for the covers.
/// ```text
/// e.g.  {"dependentSchemas": {"a": {"properties": {"b": {}}}}, "unevaluatedProperties": false}
///       =>  anyOf: [{"allOf": [{"not": {"type": "object", "required": ["a"]}}],
///                    "unevaluatedProperties": false},
///                   {"allOf": [{"type": "object", "required": ["a"]}, {"properties": {"b": {}}}],
///                    "unevaluatedProperties": false}]
/// ```
fn split_conditionals<'v, 's: 'v, N: Read + 's>(
    map: &ObjectIn<'v, N>,
    ctx: &CanonicalizationContext,
    scope: &Scope<'s, N>,
    walk: &mut ReferenceWalk,
) -> Result<Split<'v, N>, CanonicalizationError> {
    // Read off the node's own keywords and its siblings - never off the `unevaluated*` being split,
    // which reaches everything only once the split has decided what ran. Reading less than the node
    // truly reaches only keeps a case that was not needed.
    let mut base = Covers {
        property: PropertyCover::default(),
        item: ItemCover::default(),
    };
    if let Some(properties) = map.member("properties").and_then(|value| value.as_object()) {
        base.property.keys.extend(
            properties
                .members()
                .map(|(name, _)| name.as_ref().to_owned()),
        );
    }
    if let Some(patterns) = map
        .member("patternProperties")
        .and_then(|value| value.as_object())
    {
        base.property
            .patterns
            .extend(patterns.members().map(|(name, _)| name.as_ref().to_owned()));
    }
    base.property.everything = map.member("additionalProperties").is_some();
    if let Some(items) = map.member("items") {
        if let Some(tuple) = items.as_array() {
            base.item.prefix = tuple.len();
        } else if items.as_object().is_some() || items.as_boolean().is_some() {
            base.item.everything = true;
        }
    }
    if let Some(tuple) = map.member("prefixItems").and_then(|value| value.as_array()) {
        base.item.prefix = base.item.prefix.max(tuple.len());
    }
    {
        let mut reading = ReferenceWalk::hoisted();
        if let Some(cover) = sibling_property_cover(map, ctx, scope, &mut reading)? {
            base.property.everything |= cover.everything;
            base.property.keys.extend(cover.keys);
            base.property.patterns.extend(cover.patterns);
        }
        let mut reading = ReferenceWalk::hoisted();
        if let Some(cover) = sibling_item_cover(map, ctx, scope, &mut reading)? {
            base.item.merge(&cover);
        }
    }
    // Without its `unevaluated*` a side has nothing left over, so no case changes it.
    base.property.everything |= map.member("unevaluatedProperties").is_none();
    base.item.everything |= map.member("unevaluatedItems").is_none();
    base.property.normalize();
    let mut conditionals = Vec::new();
    let mut skipped = Skipped::default();
    let Some(()) = applied_conditionals(
        map,
        ctx,
        scope,
        walk,
        false,
        &base,
        true,
        &mut skipped,
        &mut conditionals,
    )?
    else {
        return Ok(Split::Declined);
    };
    if conditionals.is_empty() {
        return Ok(Split::Untouched {
            neutralized: skipped.any,
        });
    }
    let mut cases = Vec::new();
    let Some(()) = expand_cases(
        Vec::new(),
        conditionals,
        ctx,
        scope,
        walk,
        &base,
        &mut skipped,
        &mut cases,
    )?
    else {
        return Ok(Split::Declined);
    };
    debug_assert!(
        cases.len() <= CONDITIONAL_CASE_BUDGET,
        "the expansion stops at the case budget"
    );
    if !ctx.take_variants(u64::try_from(cases.len()).unwrap_or(u64::MAX)) {
        return Ok(Split::Declined);
    }
    // A copied conditional also stays in its branch or target, where the covers skip it.
    let shared: Vec<NodeIn<'v, N>> = map
        .member("allOf")
        .and_then(|branches| branches.as_array())
        .map(|branches| branches.elements().collect())
        .unwrap_or_default();
    let mut wrapper = WrittenMembers::<N>::default();
    let mut base = WrittenMembers::<N>::default();
    let mut split = 0;
    for (key, value) in map.members() {
        match key.as_ref() {
            "dependentSchemas" | "if" | "then" | "else" | "allOf" => split += 1,
            // Split into cases or copied back; one that is not a list stays for the parse to
            // reject.
            "anyOf" | "oneOf" if value.as_array().is_some() => split += 1,
            "$id" | "id" | "$schema" | "$anchor" | "$dynamicAnchor" | "$recursiveAnchor"
            | "$vocabulary" | "$defs" | "definitions" => {
                wrapper.insert(key.as_ref(), value);
            }
            name => {
                base.insert(name, value);
            }
        }
    }
    debug_assert_eq!(
        wrapper.len() + base.len() + split,
        map.len(),
        "every key lands on the wrapper, on the base, or in the cases"
    );
    let variants = cases
        .into_iter()
        .map(|subschemas| {
            let mut variant = base.clone();
            let mut branches = shared.clone();
            branches.extend(skipped.included.iter().cloned());
            branches.extend(subschemas);
            variant.insert("allOf", BuiltNode::array(branches));
            variant
        })
        .collect();
    Ok(Split::Variants { wrapper, variants })
}

/// The covers read past a conditional only once it was split into cases.
fn has_conditional<N: Read>(map: &ObjectIn<'_, N>) -> bool {
    ["dependentSchemas", "else", "if", "then"]
        .iter()
        .any(|keyword| map.member(keyword).is_some())
}

/// The keys an in-place applicator evaluates beside an `unevaluatedProperties`.
#[derive(Default, PartialEq, Eq)]
struct PropertyCover {
    /// A branch reaches every key, leaving the `unevaluatedProperties` inert.
    everything: bool,
    keys: Vec<String>,
    patterns: Vec<String>,
}

impl PropertyCover {
    /// Write one cover one way, so two of them compare by what they reach.
    fn normalize(&mut self) {
        for names in [&mut self.keys, &mut self.patterns] {
            names.sort();
            names.dedup();
        }
    }

    fn merge(&mut self, other: Self) {
        self.everything |= other.everything;
        self.keys.extend(other.keys);
        self.patterns.extend(other.patterns);
    }
}

/// Name each covered key and pattern here as an always-true entry, so the `additional*` twin skips
/// it.
fn hoist_cover<N: Read>(degraded: &mut WrittenMembers<'_, N>, cover: &PropertyCover) {
    for (keyword, names) in [
        ("properties", &cover.keys),
        ("patternProperties", &cover.patterns),
    ] {
        if names.is_empty() {
            continue;
        }
        let mut entries = match degraded.get(keyword) {
            None => WrittenMembers::<N>::default(),
            Some(entries) => match entries.as_object() {
                Some(entries) => WrittenMembers::<N>::of(&entries),
                None => continue,
            },
        };
        let missing: Vec<&String> = names
            .iter()
            .filter(|name| !entries.contains_key(name))
            .collect();
        if missing.is_empty() {
            continue;
        }
        for name in missing {
            entries.insert(name, built!(true));
        }
        degraded.insert(keyword, entries.into_node());
    }
}

/// An on-path cycle guard (push/pop around a `$ref` read) plus a total read budget - a
/// diamond-shaped `$ref` graph re-walks a shared subtree once per path reaching it, unbounded by
/// the guard alone.
struct ReferenceWalk {
    visited: AHashSet<Arc<str>>,
    budget: u32,
    /// The conditionals were split into cases, so a cover reads past them.
    hoisted: bool,
}

/// Reference reads one `unevaluated*` computation may perform before giving up and leaving the
/// document `Raw`.
const REFERENCE_READ_BUDGET: u32 = 10_000;

impl ReferenceWalk {
    fn new() -> Self {
        Self {
            visited: AHashSet::default(),
            budget: REFERENCE_READ_BUDGET,
            hoisted: false,
        }
    }

    fn hoisted() -> Self {
        Self {
            hoisted: true,
            ..Self::new()
        }
    }
}

/// Run `read` over `reference`'s target: never on a cycle, past the budget, on another draft or
/// on a non-schema.
fn read_reference<'v, 's: 'v, N: Read + 's>(
    reference: &str,
    scope: &Scope<'s, N>,
    walk: &mut ReferenceWalk,
    read: impl FnOnce(
        &ObjectIn<'v, N>,
        &Scope<'s, N>,
        &mut ReferenceWalk,
    ) -> Result<Option<()>, CanonicalizationError>,
) -> Result<Option<()>, CanonicalizationError> {
    let Some(remaining) = walk.budget.checked_sub(1) else {
        return Ok(None);
    };
    walk.budget = remaining;
    let location = scope.resolve_uri(&scope.base_uri().borrow(), reference)?;
    let key: Arc<str> = Arc::from(location.as_str());
    if !walk.visited.insert(Arc::clone(&key)) {
        return Ok(None);
    }
    let result = (|| {
        let (target, target_resolver, target_draft) = scope.lookup(reference)?.into_inner();
        if target_draft != scope.draft() {
            return Ok(None);
        }
        let target: NodeIn<'v, N> = BuiltNode::Input(JsonOf::<N::Document>::reborrow(target));
        if target.as_boolean().is_some() {
            // No keywords, so nothing is annotated.
            return Ok(Some(()));
        }
        match target.as_object() {
            Some(map) => read(&map, &scope.at(target_resolver, target_draft), walk),
            None => Ok(None),
        }
    })();
    walk.visited.remove(&key);
    result
}

/// Accumulate what `branch` evaluates; `None` when the instance decides it.
fn property_cover<N: Read>(
    branch: &NodeIn<'_, N>,
    ctx: &CanonicalizationContext,
    scope: &Scope<'_, N>,
    walk: &mut ReferenceWalk,
    cover: &mut PropertyCover,
) -> Result<Option<()>, CanonicalizationError> {
    // No keywords, so nothing is annotated.
    if branch.as_boolean().is_some() {
        return Ok(Some(()));
    }
    let Some(map) = branch.as_object() else {
        return Ok(None);
    };
    // A branch may have its own `$id`, shifting the base for a `$ref` inside it - same shift
    // the parse performs for every subschema it reads.
    let Some(scope) = scope.in_subresource(branch)? else {
        return Ok(None);
    };
    property_cover_in_scope(&map, ctx, &scope, walk, cover)
}

/// [`property_cover`]'s body, once scope is resolved - also used for a resolved `$ref` target,
/// whose scope `resolver.lookup` already scoped.
fn property_cover_in_scope<N: Read>(
    map: &ObjectIn<'_, N>,
    ctx: &CanonicalizationContext,
    scope: &Scope<'_, N>,
    walk: &mut ReferenceWalk,
    cover: &mut PropertyCover,
) -> Result<Option<()>, CanonicalizationError> {
    if has_unresolved_applicator::<N>(map) || (!walk.hoisted && has_conditional::<N>(map)) {
        return Ok(None);
    }
    // `additionalProperties` is never rewritten, so its presence is a stable "reaches everything".
    if map.member("additionalProperties").is_some() {
        cover.everything = true;
        return Ok(Some(()));
    }
    if map.member("unevaluatedProperties").is_some() {
        // Not yet degraded, so crediting it outright would let a $ref cycle through this node credit
        // itself before `walk` catches the cycle. Recurse instead - a cycle fails via `walk`.
        let Some(_) = sibling_property_cover(map, ctx, scope, walk)? else {
            return Ok(None);
        };
        cover.everything = true;
        return Ok(Some(()));
    }
    if let Some(properties) = map.member("properties").and_then(|value| value.as_object()) {
        cover.keys.extend(
            properties
                .members()
                .map(|(name, _)| name.as_ref().to_owned()),
        );
    }
    if let Some(patterns) = map
        .member("patternProperties")
        .and_then(|value| value.as_object())
    {
        cover
            .patterns
            .extend(patterns.members().map(|(name, _)| name.as_ref().to_owned()));
    }
    if let Some(nested) = map.member("allOf").and_then(|value| value.as_array()) {
        for branch in nested.elements() {
            let Some(()) = property_cover(&branch, ctx, scope, walk, cover)? else {
                return Ok(None);
            };
        }
    }
    if let Some(reference) = map.member("$ref").and_then(|value| value.as_string()) {
        let Some(()) = add_referenced_property_cover(&reference, ctx, scope, walk, cover)? else {
            return Ok(None);
        };
    }
    alternative_property_cover(map, ctx, scope, walk, cover)
}

/// The keys every branch of an alternative reaches, where they agree; otherwise which branch
/// matched decides what is left over. Nothing under a branch was split, so its conditionals decline.
fn agreed_property_cover<N: Read>(
    branches: &ArrayIn<'_, N>,
    ctx: &CanonicalizationContext,
    scope: &Scope<'_, N>,
    walk: &mut ReferenceWalk,
) -> Result<Option<PropertyCover>, CanonicalizationError> {
    let hoisted = walk.hoisted;
    walk.hoisted = false;
    let result = (|| {
        let mut agreed: Option<PropertyCover> = None;
        for branch in branches.elements() {
            let mut reached = PropertyCover::default();
            let Some(()) = property_cover(&branch, ctx, scope, walk, &mut reached)? else {
                return Ok(None);
            };
            reached.normalize();
            match &agreed {
                Some(first) if *first != reached => return Ok(None),
                Some(_) => {}
                None => agreed = Some(reached),
            }
        }
        Ok(Some(agreed.unwrap_or_default()))
    })();
    walk.hoisted = hoisted;
    result
}

/// Add the alternatives on `map` to `cover`. Branches that disagree are read only once the
/// alternative was split into cases, or found to reach no further than the node, so a hoisted walk
/// skips them.
fn alternative_property_cover<N: Read>(
    map: &ObjectIn<'_, N>,
    ctx: &CanonicalizationContext,
    scope: &Scope<'_, N>,
    walk: &mut ReferenceWalk,
    cover: &mut PropertyCover,
) -> Result<Option<()>, CanonicalizationError> {
    for keyword in ["anyOf", "oneOf"] {
        let Some(branches) = map.member(keyword).and_then(|value| value.as_array()) else {
            continue;
        };
        match agreed_property_cover(&branches, ctx, scope, walk)? {
            Some(agreed) => cover.merge(agreed),
            None if walk.hoisted => {}
            None => return Ok(None),
        }
    }
    Ok(Some(()))
}

/// Add `reference`'s raw target cover, unconditionally - a `$ref` behaves as one more `allOf`
/// branch. Dispatches into [`property_cover_in_scope`] directly (not [`property_cover`], which
/// would shift scope a second time onto a base `resolver.lookup` already moved).
fn add_referenced_property_cover<N: Read>(
    reference: &str,
    ctx: &CanonicalizationContext,
    scope: &Scope<'_, N>,
    walk: &mut ReferenceWalk,
    cover: &mut PropertyCover,
) -> Result<Option<()>, CanonicalizationError> {
    read_reference(reference, scope, walk, |map, scope, walk| {
        property_cover_in_scope(map, ctx, scope, walk, cover)
    })
}

/// The indexes an in-place applicator evaluates beside an `unevaluatedItems`.
#[derive(Default, PartialEq, Eq)]
struct ItemCover {
    /// A branch reaches every index, leaving the `unevaluatedItems` inert.
    everything: bool,
    /// The longest tuple prefix any branch evaluates.
    prefix: usize,
}

impl ItemCover {
    fn merge(&mut self, other: &Self) {
        self.everything |= other.everything;
        self.prefix = self.prefix.max(other.prefix);
    }
}

/// Extend the local tuple so the tail keyword starts past every index the branches evaluate; the
/// branch that evaluated an index still holds its constraint.
fn pad_tuple<N: Read>(degraded: &mut WrittenMembers<'_, N>, prefix_items: bool, prefix: usize) {
    if prefix == 0 {
        return;
    }
    let keyword = if prefix_items { "prefixItems" } else { "items" };
    let mut tuple: Vec<_> = match degraded.get(keyword) {
        None => Vec::new(),
        Some(tuple) => match tuple.as_array() {
            Some(tuple) => tuple.elements().collect(),
            None => return,
        },
    };
    if tuple.len() < prefix {
        tuple.resize(prefix, built!(true));
        degraded.insert(keyword, BuiltNode::array(tuple));
    }
}

/// Accumulate the indexes `branch` evaluates; `None` when the instance decides them.
fn item_cover<N: Read>(
    branch: &NodeIn<'_, N>,
    ctx: &CanonicalizationContext,
    scope: &Scope<'_, N>,
    walk: &mut ReferenceWalk,
    cover: &mut ItemCover,
) -> Result<Option<()>, CanonicalizationError> {
    // No keywords, so nothing is annotated.
    if branch.as_boolean().is_some() {
        return Ok(Some(()));
    }
    let Some(map) = branch.as_object() else {
        return Ok(None);
    };
    let Some(scope) = scope.in_subresource(branch)? else {
        return Ok(None);
    };
    item_cover_in_scope(&map, ctx, &scope, walk, cover)
}

/// [`item_cover`]'s body - same split, same reason, as [`property_cover_in_scope`].
fn item_cover_in_scope<N: Read>(
    map: &ObjectIn<'_, N>,
    ctx: &CanonicalizationContext,
    scope: &Scope<'_, N>,
    walk: &mut ReferenceWalk,
    cover: &mut ItemCover,
) -> Result<Option<()>, CanonicalizationError> {
    let draft = scope.draft();
    if has_unresolved_applicator::<N>(map) || (!walk.hoisted && has_conditional::<N>(map)) {
        return Ok(None);
    }
    // `contains` marks the indexes it matches, which no prefix length expresses.
    if contains_evaluates_items(draft) && map.member("contains").is_some() {
        return Ok(None);
    }
    // Same reasoning as the property-cover twin's `unevaluatedProperties` branch.
    if map.member("unevaluatedItems").is_some() {
        let Some(_) = sibling_item_cover(map, ctx, scope, walk)? else {
            return Ok(None);
        };
        cover.everything = true;
        return Ok(Some(()));
    }
    let tuple_is_prefix_items = matches!(draft, Draft::Draft202012 | Draft::Unknown);
    if let Some(items) = map.member("items") {
        // Schema-form `items` reaches every index past the tuple.
        if items.as_object().is_some() || items.as_boolean().is_some() {
            cover.everything = true;
            return Ok(Some(()));
        }
        // An array `items` is not a tuple in 2020-12, where the parse loop keeps it raw.
        if let Some(items) = items.as_array().filter(|_| !tuple_is_prefix_items) {
            cover.prefix = cover.prefix.max(items.len());
            if map.member("additionalItems").is_some() {
                cover.everything = true;
                return Ok(Some(()));
            }
        }
    }
    if tuple_is_prefix_items {
        if let Some(prefix) = map.member("prefixItems").and_then(|value| value.as_array()) {
            cover.prefix = cover.prefix.max(prefix.len());
        }
    }
    if let Some(nested) = map.member("allOf").and_then(|value| value.as_array()) {
        for branch in nested.elements() {
            let Some(()) = item_cover(&branch, ctx, scope, walk, cover)? else {
                return Ok(None);
            };
        }
    }
    if let Some(reference) = map.member("$ref").and_then(|value| value.as_string()) {
        let Some(()) = add_referenced_item_cover(&reference, ctx, scope, walk, cover)? else {
            return Ok(None);
        };
    }
    alternative_item_cover(map, ctx, scope, walk, cover)
}

/// The item-cover twin of [`agreed_property_cover`].
fn agreed_item_cover<N: Read>(
    branches: &ArrayIn<'_, N>,
    ctx: &CanonicalizationContext,
    scope: &Scope<'_, N>,
    walk: &mut ReferenceWalk,
) -> Result<Option<ItemCover>, CanonicalizationError> {
    let hoisted = walk.hoisted;
    walk.hoisted = false;
    let result = (|| {
        let mut agreed: Option<ItemCover> = None;
        for branch in branches.elements() {
            let mut reached = ItemCover::default();
            let Some(()) = item_cover(&branch, ctx, scope, walk, &mut reached)? else {
                return Ok(None);
            };
            match &agreed {
                Some(first) if *first != reached => return Ok(None),
                Some(_) => {}
                None => agreed = Some(reached),
            }
        }
        Ok(Some(agreed.unwrap_or_default()))
    })();
    walk.hoisted = hoisted;
    result
}

/// The item-cover twin of [`alternative_property_cover`].
fn alternative_item_cover<N: Read>(
    map: &ObjectIn<'_, N>,
    ctx: &CanonicalizationContext,
    scope: &Scope<'_, N>,
    walk: &mut ReferenceWalk,
    cover: &mut ItemCover,
) -> Result<Option<()>, CanonicalizationError> {
    for keyword in ["anyOf", "oneOf"] {
        let Some(branches) = map.member(keyword).and_then(|value| value.as_array()) else {
            continue;
        };
        match agreed_item_cover(&branches, ctx, scope, walk)? {
            Some(agreed) => cover.merge(&agreed),
            None if walk.hoisted => {}
            None => return Ok(None),
        }
    }
    Ok(Some(()))
}

/// The item-cover twin of [`add_referenced_property_cover`].
fn add_referenced_item_cover<N: Read>(
    reference: &str,
    ctx: &CanonicalizationContext,
    scope: &Scope<'_, N>,
    walk: &mut ReferenceWalk,
    cover: &mut ItemCover,
) -> Result<Option<()>, CanonicalizationError> {
    read_reference(reference, scope, walk, |map, scope, walk| {
        item_cover_in_scope(map, ctx, scope, walk, cover)
    })
}

/// The keys the in-place applicators beside an `unevaluatedProperties` evaluate. Every `allOf`
/// branch succeeds, so their covers add up; a bare `$ref` sibling composes the same way. Alternatives
/// pin one only when each branch reaches the same keys, since otherwise which branch matched decides
/// what is left over.
fn sibling_property_cover<N: Read>(
    map: &ObjectIn<'_, N>,
    ctx: &CanonicalizationContext,
    scope: &Scope<'_, N>,
    walk: &mut ReferenceWalk,
) -> Result<Option<PropertyCover>, CanonicalizationError> {
    let mut cover = PropertyCover::default();
    if let Some(reference) = map.member("$ref").and_then(|value| value.as_string()) {
        let Some(()) = add_referenced_property_cover(&reference, ctx, scope, walk, &mut cover)?
        else {
            return Ok(None);
        };
    }
    if let Some(branches) = map.member("allOf").and_then(|value| value.as_array()) {
        for branch in branches.elements() {
            let Some(()) = property_cover(&branch, ctx, scope, walk, &mut cover)? else {
                return Ok(None);
            };
        }
    }
    let Some(()) = alternative_property_cover(map, ctx, scope, walk, &mut cover)? else {
        return Ok(None);
    };
    Ok(Some(cover))
}

/// The indexes the in-place applicators beside an `unevaluatedItems` evaluate, on the same terms as
/// the key cover.
fn sibling_item_cover<N: Read>(
    map: &ObjectIn<'_, N>,
    ctx: &CanonicalizationContext,
    scope: &Scope<'_, N>,
    walk: &mut ReferenceWalk,
) -> Result<Option<ItemCover>, CanonicalizationError> {
    let mut cover = ItemCover::default();
    if let Some(reference) = map.member("$ref").and_then(|value| value.as_string()) {
        let Some(()) = add_referenced_item_cover(&reference, ctx, scope, walk, &mut cover)? else {
            return Ok(None);
        };
    }
    if let Some(branches) = map.member("allOf").and_then(|value| value.as_array()) {
        for branch in branches.elements() {
            let Some(()) = item_cover(&branch, ctx, scope, walk, &mut cover)? else {
                return Ok(None);
            };
        }
    }
    let Some(()) = alternative_item_cover(map, ctx, scope, walk, &mut cover)? else {
        return Ok(None);
    };
    Ok(Some(cover))
}

/// Whether `contains` annotates the items it matches, which `unevaluatedItems` then skips. Before
/// 2020-12 it annotates none. A document of an unknown dialect stays raw and is never parsed.
fn contains_evaluates_items(draft: Draft) -> bool {
    draft == Draft::Draft202012
}

/// Whether this object asserts an `unevaluated*` keyword. Both enter the vocabulary in the same
/// draft, so one `is_known_keyword` check covers the pair.
fn has_unevaluated<N: Read>(map: &ObjectIn<'_, N>, draft: Draft) -> bool {
    draft.is_known_keyword("unevaluatedProperties")
        && (map.member("unevaluatedProperties").is_some()
            || map.member("unevaluatedItems").is_some())
}

/// Keywords that evaluate keys or indices in place, which [`degrade_unevaluated`] reads covers off.
const IN_PLACE_APPLICATORS: [&str; 11] = [
    "$ref",
    "$dynamicRef",
    "$recursiveRef",
    "dependencies",
    "dependentSchemas",
    "allOf",
    "anyOf",
    "oneOf",
    "if",
    "then",
    "else",
];

/// Whether [`degrade_unevaluated`] only renames the `unevaluated*` keywords of `map`: no applicator
/// beside them evaluates anything, so each reads as the twin [`unevaluated_twin`] names.
fn unevaluated_reads_in_place<N: Read>(
    map: &ObjectIn<'_, N>,
    draft: Draft,
    beside_reference: bool,
) -> bool {
    let applies_in_place = map.members().any(|(key, _)| {
        let key = key.as_ref();
        IN_PLACE_APPLICATORS.contains(&key)
            && !(beside_reference && CONSUMED_WITH_REFERENCE.contains(&key))
    });
    // An element `contains` matches is evaluated by it, which the rewrite folds into the tail.
    let contains_evaluates = contains_evaluates_items(draft)
        && map.member("contains").is_some()
        && map
            .member("unevaluatedItems")
            .is_some_and(|tail| tail.as_boolean() != Some(true));
    !applies_in_place && !contains_evaluates
}

/// The keyword `unevaluated` (`unevaluatedProperties` or `unevaluatedItems`) reads as where
/// [`unevaluated_reads_in_place`] holds, or `None` where it evaluates nothing left over.
fn unevaluated_twin<N: Read>(
    map: &ObjectIn<'_, N>,
    unevaluated: &str,
    value: &NodeIn<'_, N>,
    draft: Draft,
) -> Option<&'static str> {
    if value.as_boolean() == Some(true) {
        return None;
    }
    let twin = if unevaluated == "unevaluatedProperties" {
        "additionalProperties"
    } else {
        // A tuple's tail is `additionalItems` before 2020-12 and schema-form `items` in it.
        let tuple_is_prefix_items = matches!(draft, Draft::Draft202012 | Draft::Unknown);
        match map.member("items") {
            None => "items",
            Some(items) if items.as_array().is_some() && !tuple_is_prefix_items => {
                "additionalItems"
            }
            Some(_) => return None,
        }
    };
    map.member(twin).is_none().then_some(twin)
}

/// Whether the `allOf` of `map` holds the pinned cases [`split_on_discriminating_key`] needs.
fn has_pinned_cases<N: Read>(map: &ObjectIn<'_, N>) -> bool {
    map.member("allOf")
        .and_then(|branches| branches.as_array())
        .is_some_and(|branches| {
            branches
                .elements()
                .filter(|branch| is_pinned_case::<N>(branch))
                .nth(1)
                .is_some()
        })
}

/// Whether `map` holds an `unevaluated*` accepting everything, which [`degrade_unevaluated`] drops.
fn strips_accepting_unevaluated<N: Read>(map: &ObjectIn<'_, N>) -> bool {
    ["unevaluatedProperties", "unevaluatedItems"]
        .iter()
        .any(|keyword| {
            map.member(keyword)
                .is_some_and(|value| value.as_boolean() == Some(true))
        })
}

/// Rewrite every asserted `unevaluated*` into its `additional*` twin. With no in-place applicator
/// beside it, `unevaluated*` sees exactly the keys or indices its twin sees; a live twin already
/// evaluates all of them, leaving it inert and dropped. `None` keeps the document raw.
fn degrade_unevaluated<'v, 's: 'v, N: Read + 's>(
    map: &ObjectIn<'v, N>,
    ctx: &CanonicalizationContext,
    scope: &Scope<'s, N>,
) -> Result<Option<NodeIn<'v, N>>, CanonicalizationError> {
    let accepts_everything = |keyword: &str| {
        map.member(keyword)
            .is_some_and(|value| value.as_boolean() == Some(true))
    };
    if strips_accepting_unevaluated::<N>(map) {
        let mut no_op_stripped = WrittenMembers::<N>::of(map);
        for keyword in ["unevaluatedProperties", "unevaluatedItems"] {
            if accepts_everything(keyword) {
                no_op_stripped.remove(keyword);
            }
        }
        return Ok(Some(no_op_stripped.into_node()));
    }
    if has_unresolved_applicator::<N>(map) {
        return Ok(None);
    }
    let mut walk = ReferenceWalk::new();
    let split = split_conditionals(map, ctx, scope, &mut walk)?;
    debug_assert!(
        walk.visited.is_empty(),
        "every reference read leaves the walk as it found it"
    );
    match split {
        Split::Untouched { neutralized } => {
            let mut walk = if neutralized {
                ReferenceWalk::hoisted()
            } else {
                ReferenceWalk::new()
            };
            degrade_plain(map, ctx, scope, &mut walk)
        }
        Split::Declined => Ok(None),
        Split::Variants {
            mut wrapper,
            variants,
        } => {
            let mut degraded = Vec::with_capacity(variants.len());
            for variant in variants {
                let mut walk = ReferenceWalk::hoisted();
                let variant = variant.into_node();
                let variant = variant
                    .as_object()
                    .expect("a variant is written as an object");
                let Some(variant) = degrade_plain(&variant, ctx, scope, &mut walk)? else {
                    return Ok(None);
                };
                degraded.push(variant);
            }
            wrapper.insert("anyOf", BuiltNode::array(degraded));
            Ok(Some(wrapper.into_node()))
        }
    }
}

/// [`degrade_unevaluated`] past the split, reading the covers through `walk`.
fn degrade_plain<'v, 's: 'v, N: Read + 's>(
    map: &ObjectIn<'v, N>,
    ctx: &CanonicalizationContext,
    scope: &Scope<'s, N>,
    walk: &mut ReferenceWalk,
) -> Result<Option<NodeIn<'v, N>>, CanonicalizationError> {
    let draft = scope.draft();
    let mut degraded = WrittenMembers::<N>::of(map);
    // A local `additionalProperties` leaves nothing unevaluated, so the sibling is inert - and
    // hoisting would change which keys that `additionalProperties` reaches, so it must not run.
    if let Some(value) = degraded
        .remove("unevaluatedProperties")
        .filter(|_| !degraded.contains_key("additionalProperties"))
    {
        // Naming a covered key here is all `additionalProperties` needs to skip it; the branch
        // that named it still holds the constraint.
        let Some(cover) = sibling_property_cover(map, ctx, scope, walk)? else {
            return Ok(None);
        };
        if !cover.everything {
            hoist_cover::<N>(&mut degraded, &cover);
            degraded.insert("additionalProperties", value);
        }
    }
    if let Some(value) = degraded.remove("unevaluatedItems") {
        // An element `contains` matches is evaluated by it, so the tail takes either.
        // e.g.  {"contains": {"type": "integer"}, "unevaluatedItems": {"type": "string"}}
        //       =>  {"contains": {"type": "integer"},
        //            "items": {"anyOf": [{"type": "integer"}, {"type": "string"}]}}
        let value = match map
            .member("contains")
            .filter(|_| contains_evaluates_items(draft))
        {
            Some(contains) if contains.as_object().is_some() || contains.as_boolean().is_some() => {
                built!({"anyOf": [contains, value]})
            }
            // A `contains` that is not a schema keeps the document raw anyway.
            Some(_) => return Ok(None),
            None => value,
        };
        let Some(cover) = sibling_item_cover(map, ctx, scope, walk)? else {
            return Ok(None);
        };
        if !cover.everything {
            // A tuple's tail is `additionalItems` before 2020-12 and schema-form `items` in it,
            // where the tuple itself is `prefixItems`. A schema-form `items` already reaches every
            // index past the tuple, leaving nothing for the twin.
            let tuple_is_prefix_items = matches!(draft, Draft::Draft202012 | Draft::Unknown);
            let tail = match (map.member("items"), tuple_is_prefix_items) {
                // A branch prefix needs a local tuple to sit behind, named `items` before 2020-12.
                (None, false) if cover.prefix > 0 => Some("additionalItems"),
                (None, _) => Some("items"),
                (Some(items), false) if items.as_array().is_some() => Some("additionalItems"),
                (Some(_), _) => None,
            };
            if let Some(tail) = tail.filter(|tail| !degraded.contains_key(tail)) {
                pad_tuple::<N>(&mut degraded, tuple_is_prefix_items, cover.prefix);
                degraded.insert(tail, value);
            }
        }
    }
    // No asserted `unevaluated*` survives, so re-parsing this map terminates.
    Ok(Some(degraded.into_node()))
}

fn ref_has_assertion_siblings<N: Read>(map: &ObjectIn<'_, N>, draft: Draft) -> bool {
    map.members().any(|(key, _)| {
        let key = key.as_ref();
        !matches!(
            key,
            "$ref"
                // Consumed beside `$ref`, so never left for the sibling parse.
                | "$dynamicRef"
                | "$recursiveRef"
                | "$schema"
                | "$id"
                | "id"
                | "$anchor"
                | "$dynamicAnchor"
                | "$recursiveAnchor"
                | "$defs"
                | "definitions"
                | "title"
                | "description"
                | "default"
                | "examples"
        ) && draft.is_known_keyword(key)
    })
}

/// The reference keywords an object has, required together, if any.
fn combine_references(references: Vec<Schema>, ctx: &CanonicalizationContext) -> Option<Schema> {
    let mut references = references.into_iter();
    let first = references.next()?;
    Some(references.fold(first, |left, right| algebra::intersect(left, right, ctx)))
}

/// A `$recursiveRef`, the 2019-09 keyword.
///
/// [`Resolver::lookup_recursive_ref`] lands on the outermost scope resource with
/// `$recursiveAnchor: true` when the resource holding it has one. Absent or `false` there, it
/// behaves as `$ref: "#"`.
fn resolve_recursive_reference<'a, N: Read + 'a>(
    scope: &Scope<'a, N>,
    state: &mut ParseState<'_>,
) -> Result<ResolvedReference<'a, N>, CanonicalizationError> {
    let base_uri = scope.base_uri();
    let location = scope.resolve_uri(&base_uri.borrow(), "#")?;
    let resolved = scope.lookup_recursive_ref()?;
    reference_to_definition("#", location.as_str(), resolved, scope, state)
}

fn resolve_reference<'a, N: Read + 'a>(
    reference: &str,
    scope: &Scope<'a, N>,
    state: &mut ParseState<'_>,
) -> Result<ResolvedReference<'a, N>, CanonicalizationError> {
    let base_uri = scope.base_uri();
    let location = scope.resolve_uri(&base_uri.borrow(), reference)?;
    let resolved = scope.lookup(reference)?;
    reference_to_definition(reference, location.as_str(), resolved, scope, state)
}

/// A `$dynamicRef`: a fragment naming a `$dynamicAnchor` resolves against the outermost resource
/// in scope declaring it, any other reference as `$ref`.
fn resolve_dynamic_reference<'a, N: Read + 'a>(
    reference: &str,
    scope: &Scope<'a, N>,
    state: &mut ParseState<'_>,
) -> Result<ResolvedReference<'a, N>, CanonicalizationError> {
    let base_uri = scope.base_uri();
    let location = scope.resolve_uri(&base_uri.borrow(), reference)?;
    let resolved = scope.lookup_dynamic_ref(reference)?;
    reference_to_definition(reference, location.as_str(), resolved, scope, state)
}

/// What a reference keyword comes to before the definition it names is parsed.
enum ResolvedReference<'a, N: Read> {
    /// The schema standing for the reference; `None` keeps the document raw.
    Resolved(Option<Schema>),
    /// The target is still to parse, as the body of the definition `key`.
    Unparsed {
        key: Arc<str>,
        target: InputIn<'a, N::Document>,
        scope: Scope<'a, N>,
    },
}

/// Turn a resolved target into a symbolic reference plus the definition it names.
///
/// A dynamic reference's `location` is its lexical bookend, not where the scope walk landed, so
/// `reached_dynamically` is what separates the paths.
fn reference_to_definition<'a, N: Read + 'a>(
    reference: &str,
    location: &str,
    resolved: referencing::Resolved<'a, N::Document>,
    scope: &Scope<'a, N>,
    state: &mut ParseState<'_>,
) -> Result<ResolvedReference<'a, N>, CanonicalizationError> {
    state.facts.has_references = true;
    let (target, target_resolver, target_draft) = resolved.into_inner();
    let target_scope = scope.at(target_resolver, target_draft);
    if scope.reads_another_draft() || target_scope.reads_another_draft() {
        state.facts.reads_another_draft = true;
        state.facts.reads_draft4_under_a_later_draft |=
            target_scope.is_draft4_under_a_later_document();
        if matches!(target_draft, Draft::Unknown) {
            return Ok(ResolvedReference::Resolved(None));
        }
    }
    let target_resolver = &target_scope.resolver;
    let env = if state.dynamic_scope.tracked() {
        dynamic_scope_digest(target_resolver)?
    } else {
        empty_environment()
    };
    // Sites inside the root parse see the root resource as their outermost scope entry, so a
    // back-reference whose digest binds everything to the root resource observes exactly what
    // those sites did; any other binding differs and generates its own definition below.
    let target_node = address(target.identity());
    if target_node == state.root
        && env
            .iter()
            .all(|(_, resource)| *resource == state.root_base_uri)
    {
        // The root is never keyed, so resolving the definitions names it by the key emitted here.
        let schema = if state.assumes_empty(ROOT_DEFINITION_KEY) {
            Schema::falsy()
        } else if state.assumes_accepts_all(ROOT_DEFINITION_KEY) {
            Schema::truthy()
        } else {
            Schema::new(SchemaKind::Reference(Arc::from(ROOT_DEFINITION_KEY)))
        };
        return Ok(ResolvedReference::Resolved(Some(schema)));
    }
    let raw_key = canonical_reference_uri(reference, location, &state.root_base_uri);
    Ok(
        match register_definition(&raw_key, target_node, &env, state) {
            Registered::Taken => ResolvedReference::Resolved(None),
            Registered::Known(key) => {
                ResolvedReference::Resolved(Some(reference_schema(key, state)))
            }
            Registered::Unparsed(key) => ResolvedReference::Unparsed {
                key,
                target,
                scope: target_scope,
            },
        },
    )
}

/// The schema a reference to the registered definition `key` stands for.
fn reference_schema(key: Arc<str>, state: &ParseState<'_>) -> Schema {
    debug_assert!(
        state.definitions.contains_key(&key) || state.in_progress.contains(&key),
        "a resolved reference target is complete or actively being canonicalized"
    );
    // Unlike the replacement below, canonical URIs are not exempt: a cycle closed through an
    // `$id`-bearing subresource is keyed by a generated URI, and exempting it would leave it live
    // once proven empty.
    if state.assumes_empty(&key) {
        return Schema::falsy();
    }
    if state.assumes_accepts_all(&key) {
        return Schema::truthy();
    }
    // Replacing an empty target with `false` lets the surrounding leaf normalization see the
    // contradiction: `required: ["a"]` beside `properties: {"a": false}` collapses, a symbolic
    // `Reference` does not. A canonical URI is exempt because it must keep its local definition to
    // stay idempotent.
    if !key.starts_with(CANONICAL_REFERENCE_PREFIX)
        && state
            .definitions
            .get(&key)
            .is_some_and(|body| matches!(body.kind(), SchemaKind::False))
    {
        return Schema::falsy();
    }
    Schema::new(SchemaKind::Reference(key))
}

fn canonical_reference_uri(reference: &str, location: &str, root_base_uri: &str) -> Arc<str> {
    for prefix in ["#/$defs/", "#/definitions/"] {
        let Some(encoded) = reference.strip_prefix(prefix) else {
            continue;
        };
        if encoded.starts_with(CANONICAL_REFERENCE_PREFIX) {
            if !encoded.contains('%') {
                let uri = referencing::unescape_segment(encoded);
                return Arc::from(uri.as_ref());
            }
        } else {
            match encoded.bytes().find(|byte| matches!(byte, b'%' | b'/')) {
                None if !encoded.is_empty()
                    && resource_uri(location) == resource_uri(root_base_uri) =>
                {
                    return Arc::from(reference);
                }
                Some(b'%') => {}
                None | Some(_) => break,
            }
        }
        if let Ok(decoded) = percent_encoding::percent_decode_str(encoded).decode_utf8() {
            if decoded.starts_with(CANONICAL_REFERENCE_PREFIX) {
                let uri = referencing::unescape_segment(&decoded);
                return Arc::from(uri.as_ref());
            }
            if !decoded.is_empty()
                && !decoded.contains('/')
                && resource_uri(location) == resource_uri(root_base_uri)
            {
                return Arc::from(reference);
            }
        }
        break;
    }
    if location.starts_with(CANONICAL_REFERENCE_PREFIX) {
        return Arc::from(location);
    }
    let location =
        percent_encoding::utf8_percent_encode(location, percent_encoding::NON_ALPHANUMERIC);
    let uri = format!("{CANONICAL_REFERENCE_PREFIX}{location}");
    let uri = referencing::uri::from_str(&uri).expect("a percent-encoded canonical URI is valid");
    Arc::from(uri.as_str())
}

/// The identity of every node of `document`.
pub(crate) fn node_identities<N: DocumentNode>(
    document: &InputIn<'_, N>,
) -> AHashSet<NodeIdentity> {
    let mut held = AHashSet::new();
    let mut stack = vec![document.clone()];
    while let Some(value) = stack.pop() {
        if let Some(identity) = value.identity() {
            held.insert(identity);
        }
        if let Some(map) = value.as_object() {
            stack.extend(map.values());
        } else if let Some(items) = value.as_array() {
            stack.extend(items.elements());
        }
    }
    held
}

/// Where the definition bodies of one parse were written, as far as their keys tell.
pub(crate) struct DefinitionOrigins {
    /// Keys written as a pointer, which name a body in the root resource, inside the document.
    local: BTreeSet<Arc<str>>,
    /// The other keys, with the address of their body. A nested `$id` puts a body under a
    /// generated URI rather than a `#/$defs/` name, so the key alone cannot tell a private body
    /// from a retrieved one.
    undecided: Vec<(Arc<str>, NodeIdentity)>,
}

impl DefinitionOrigins {
    /// The keys whose body was written inside the document, by asking `nodes` for the address of
    /// every node of it where the keys do not tell. A schema selected out of a document reaches
    /// bodies written outside itself, so the document's nodes decide, not the nodes of the root
    /// the parse read.
    pub(crate) fn local<'n>(
        self,
        nodes: impl FnOnce() -> &'n AHashSet<NodeIdentity>,
    ) -> BTreeSet<Arc<str>> {
        let Self {
            mut local,
            undecided,
        } = self;
        if !undecided.is_empty() {
            let held = nodes();
            local.extend(
                undecided
                    .into_iter()
                    .filter(|(_, target)| held.contains(target))
                    .map(|(key, _)| key),
            );
        }
        local
    }
}

fn definition_origins(state: &ParseState<'_>) -> DefinitionOrigins {
    let mut local = BTreeSet::new();
    let mut undecided = Vec::new();
    for key in state.definitions.keys() {
        let Some(target) = state.sources.get(key) else {
            continue;
        };
        if key.starts_with('#') {
            local.insert(Arc::clone(key));
        } else {
            undecided.push((Arc::clone(key), *target));
        }
    }
    DefinitionOrigins { local, undecided }
}

fn resource_uri(uri: &str) -> &str {
    uri.split_once('#').map_or(uri, |(resource, _)| resource)
}

/// How a reference target stands among the definitions, by its specialized key.
enum Registered {
    /// The key names another target.
    Taken,
    /// Parsed, or waiting for a schema its own body reaches.
    Known(Arc<str>),
    /// Registered by this call; its body is still to parse.
    Unparsed(Arc<str>),
}

fn register_definition(
    key: &Arc<str>,
    target: NodeIdentity,
    env: &DynamicEnv,
    state: &mut ParseState<'_>,
) -> Registered {
    debug_assert!(
        state.dynamic_scope.tracked() || env.is_empty(),
        "an untracked parse keeps the digest empty"
    );
    // One target reached along two dynamic paths canonicalizes two ways, so a URI alone cannot key
    // the cache. The digest of the target's own scope is what its parse can observe.
    let key = specialized_key(key, env);
    // A `$defs` name written as a canonical URI keys the same string that a reference to the resource
    // it encodes generates, so without this the early return below would alias the two targets.
    if let Some(existing) = state.sources.get(&key) {
        if *existing != target {
            return Registered::Taken;
        }
    }
    if state.definitions.contains_key(&key) || state.in_progress.contains(&key) {
        return Registered::Known(key);
    }
    state.sources.insert(Arc::clone(&key), target);
    state.in_progress.insert(Arc::clone(&key));
    state.keep_next_parts = state.recording == Recording::Record;
    Registered::Unparsed(key)
}

/// Store the parsed body of the definition `key`; `false` when it declined.
fn finish_definition(
    key: &Arc<str>,
    target: NodeIdentity,
    parsed: Option<Schema>,
    state: &mut ParseState<'_>,
) -> bool {
    let was_in_progress = state.in_progress.remove(key);
    debug_assert!(
        was_in_progress,
        "definition parsing balances its in-progress marker"
    );
    let Some(parsed) = parsed else {
        return false;
    };
    state.note_parsed_node(target, Some(&parsed));
    state.note_parsed_definition(key, &parsed);
    let previous = state.definitions.insert(Arc::clone(key), parsed);
    debug_assert!(
        previous.is_none(),
        "a canonical definition target is inserted once"
    );
    true
}

/// Retain definitions referenced by the final IR. The registry resolves source references before algebra, but cannot know which
/// symbolic references survive canonical rewriting, so this is a linear liveness walk over already-resolved definition keys.
pub(crate) fn prune_unreachable_definitions(root: &Schema, definitions: &mut DefinitionMap) {
    let reachable = emptiness::reachable_definition_keys(root, None, definitions);
    if reachable.len() < definitions.len() / 2 {
        // A read seeded with every body of its document keeps few of them: taking those out
        // visits fewer entries than removing the rest.
        *definitions = reachable
            .iter()
            .filter_map(|uri| definitions.remove_entry(uri))
            .collect();
    } else {
        definitions.retain(|uri, _| reachable.contains(uri));
    }
    #[cfg(debug_assertions)]
    {
        // Emit turns every surviving `Reference` into a `$ref` into the definition map, so a
        // dropped key leaves the emitted document pointing at nothing. The root is never keyed.
        // Walked through `collect_classified_references` rather than the collector the liveness
        // pass uses: a check sharing that collector cannot see it miss a field.
        let mut surviving = Vec::new();
        emptiness::collect_classified_references(
            root,
            emptiness::Position::InPlace,
            &mut surviving,
        );
        for schema in definitions.values() {
            emptiness::collect_classified_references(
                schema,
                emptiness::Position::InPlace,
                &mut surviving,
            );
        }
        for (uri, _) in surviving {
            // The root has no definition entry of its own.
            if uri.as_ref() == ROOT_DEFINITION_KEY {
                continue;
            }
            debug_assert!(
                definitions.contains_key(uri),
                "a reference surviving the prune names a retained definition, got `{uri}`"
            );
        }
    }
}

/// The dependencies in an order that takes each one right after a dependency requiring its key.
///
/// The keywords of a node combine by intersection, and each dependency is a union over holding
/// its key or not. Intersecting two dependencies on unrelated keys multiplies their branches, while
/// one whose key the other requires rules out half of them. Taken in key order, a chain `a -> b`,
/// `b -> c`, ... runs through unrelated pairs and grows exponentially before the links shrink it
/// again; taken along the links, it stays as wide as the chain is long. The value set is the same
/// either way.
fn linked_order<'v, N: Read>(entries: &ObjectIn<'v, N>) -> Vec<(Cow<'v, str>, NodeIn<'v, N>)> {
    let members: Vec<(Cow<'v, str>, NodeIn<'v, N>)> = entries
        .members()
        .map(|(key, entry)| (key.into(), entry))
        .collect();
    let positions: AHashMap<&str, usize> = members
        .iter()
        .enumerate()
        .map(|(position, (key, _))| (&**key, position))
        .collect();
    let mut order = Vec::with_capacity(members.len());
    let mut visited = vec![false; members.len()];
    let mut stack: Vec<usize> = Vec::new();
    for root in 0..members.len() {
        stack.push(root);
        while let Some(position) = stack.pop() {
            if mem::replace(&mut visited[position], true) {
                continue;
            }
            let (key, entry) = &members[position];
            order.push((key.clone(), entry.clone()));
            if let Some(names) = entry.as_array() {
                let names: Vec<_> = names.elements().collect();
                // Reversed, so the first listed name is the next one taken.
                for name in names.iter().rev().filter_map(Node::as_string) {
                    if let Some(&linked) = positions.get(&*name) {
                        if !visited[linked] {
                            stack.push(linked);
                        }
                    }
                }
            }
        }
    }
    order
}

/// The array-form dependency on `key`: holding it requires the listed keys too.
fn required_dependency<N: Read>(
    key: &str,
    names: &ArrayIn<'_, N>,
    ctx: &CanonicalizationContext,
) -> Schema {
    let mut required: Vec<Arc<str>> = names
        .elements()
        .filter_map(|name| name.as_string())
        .map(|name| Arc::from(&*name))
        .collect();
    required.push(Arc::from(key));
    required.sort();
    required.dedup();
    dependency_schema(key, object_with_required(required, ctx), ctx)
}

/// The schema-form dependency on `key`: holding it requires the whole value to satisfy `schema`.
fn schema_dependency(key: &str, schema: Schema, ctx: &CanonicalizationContext) -> Schema {
    dependency_schema(key, schema, ctx)
}

/// A dependency triggers only on objects holding `key`: non-objects and objects without the key
/// always pass, everything else must satisfy `consequent`.
fn dependency_schema(key: &str, consequent: Schema, ctx: &CanonicalizationContext) -> Schema {
    let non_objects = type_set_schema(JsonTypeSet::all().remove(JsonType::Object));
    let absent = algebra::object_leaf(
        ObjectLeaf {
            sizes: LengthBounds::default(),
            required: Arc::default(),
            property_names: None,
            properties: PropertyMap::from_iter([(Arc::from(key), Schema::falsy())]),
            pattern_properties: PropertyMap::default(),
            additional: None,
            violations: Vec::new(),
        },
        ctx,
    );
    algebra::union(vec![non_objects, absent, consequent], ctx)
}

/// An object leaf whose only constraint is the sorted `required` keys.
fn object_with_required(required: Vec<Arc<str>>, ctx: &CanonicalizationContext) -> Schema {
    algebra::object_leaf(
        ObjectLeaf {
            sizes: LengthBounds::default(),
            required: required.into(),
            property_names: None,
            properties: PropertyMap::default(),
            pattern_properties: PropertyMap::default(),
            additional: None,
            violations: Vec::new(),
        },
        ctx,
    )
}

/// The finite value set `const` and `enum` accept together: the values both accept.
fn accepted_values<N: Read>(
    enum_values: Option<&ArrayIn<'_, N>>,
    const_value: Option<&NodeIn<'_, N>>,
) -> Option<Vec<CanonicalJson>> {
    let mut values: Option<Vec<CanonicalJson>> = enum_values.map(|entries| {
        entries
            .elements()
            .map(|entry| CanonicalJson::from_value(&entry.to_value()))
            .collect()
    });
    if let Some(constant) = const_value {
        let constant = CanonicalJson::from_value(&constant.to_value());
        values = Some(match values {
            Some(members) => members
                .into_iter()
                .filter(|value| *value == constant)
                .collect(),
            None => vec![constant],
        });
    }
    values
}

/// The values whose type is in the set.
fn values_of_types(values: Vec<CanonicalJson>, set: JsonTypeSet) -> Vec<CanonicalJson> {
    let cover = SchemaKind::semantic_cover(set);
    values
        .into_iter()
        .filter(|value| cover.contains(value.json_type()))
        .collect()
}

/// Intersect accepted values with a `type` set: drop values outside it, then pack the rest.
pub(crate) fn restrict_values_to_types(
    values: Vec<CanonicalJson>,
    set: JsonTypeSet,
    ctx: &CanonicalizationContext,
) -> Schema {
    let filtered = values_of_types(values, set);
    if !keeps_draft4_integer_guard(set, ctx) {
        return canonicalize_value_set(filtered);
    }
    // Draft 4 cannot tell `1` from `1.0` by value equality, so integer members keep the integer type
    // guard; members of other types (which the set also accepts) do not.
    let (integers, others): (Vec<_>, Vec<_>) = filtered
        .into_iter()
        .partition(|value| value.json_type() == JsonType::Integer);
    let mut branches = Vec::new();
    let integer_set = canonicalize_value_set(integers);
    if !matches!(integer_set.kind(), SchemaKind::False) {
        branches.push(typed_group(JsonType::Integer, integer_set));
    }
    let other_set = canonicalize_value_set(others);
    if !matches!(other_set.kind(), SchemaKind::False) {
        branches.push(other_set);
    }
    algebra::union(branches, ctx)
}

/// Whether every number nested in an instance-data value writes out as a plain decimal, which
/// holds until a magnitude needs more digits to write out than `MAX_EXPANDED_INTEGER_DIGITS`.
#[cfg(feature = "arbitrary-precision")]
fn nested_numbers_are_plain_decimals<N: Read>(value: &NodeIn<'_, N>) -> bool {
    match shape::<N>(value) {
        Shape::Number(number) => {
            let written = number.as_str();
            let canonical = crate::canonical::json::canonical_number(&written);
            let text = canonical.as_deref().unwrap_or(&written);
            !text.bytes().any(|byte| matches!(byte, b'e' | b'E'))
        }
        Shape::Array(items) => items
            .elements()
            .all(|item| nested_numbers_are_plain_decimals::<N>(&item)),
        Shape::Object(map) => map
            .members()
            .all(|(_, member)| nested_numbers_are_plain_decimals::<N>(&member)),
        Shape::Null | Shape::Bool(_) | Shape::String(_) => true,
    }
}

#[cfg(not(feature = "arbitrary-precision"))]
fn nested_numbers_are_plain_decimals<N: Read>(_value: &NodeIn<'_, N>) -> bool {
    // Default-build numbers are `i64`/`u64`/`f64`; their canonical texts never go scientific.
    true
}

/// Read a `type` keyword value - a single name or a list of names - into a [`JsonTypeSet`];
/// `None` when it is not a type declaration this build understands.
fn parse_type_set<N: Read>(value: &NodeIn<'_, N>) -> Option<JsonTypeSet> {
    match shape::<N>(value) {
        Shape::String(name) => Some(JsonTypeSet::from(name.parse::<JsonType>().ok()?)),
        Shape::Array(names) => names
            .elements()
            .try_fold(JsonTypeSet::empty(), |set, name| {
                Some(set.insert(name.as_string()?.parse::<JsonType>().ok()?))
            }),
        Shape::Null | Shape::Bool(_) | Shape::Number(_) | Shape::Object(_) => None,
    }
}

/// Keep whichever end includes fewer values.
fn tighter_real(
    current: Option<BoundNumber>,
    limit: &Number,
    inclusive: bool,
    side: Side,
) -> Option<BoundNumber> {
    let bound = BoundNumber::new(limit, inclusive);
    match current {
        Some(current) if current.is_tighter_than(&bound, side) => Some(current),
        _ => Some(bound),
    }
}

/// A numeric keyword constrains only numbers, so `{"minimum": 3}` becomes
/// `anyOf: [<non-number types>, {"type": "number", "minimum": 3}]`.
fn number_keywords_schema(leaf: NumberLeaf, ctx: &CanonicalizationContext) -> Schema {
    let non_number = Schema::new(SchemaKind::MultiType(
        JsonTypeSet::all()
            .remove(JsonType::Number)
            .remove(JsonType::Integer),
    ));
    algebra::union(vec![non_number, algebra::number_leaf(leaf, ctx)], ctx)
}

/// A string keyword constrains only strings, so `{"minLength": 3}` becomes
/// `anyOf: [<non-string types>, {"type": "string", "minLength": 3}]`.
fn string_keywords_schema(leaf: StringLeaf, ctx: &CanonicalizationContext) -> Schema {
    let non_string = Schema::new(SchemaKind::MultiType(
        JsonTypeSet::all().remove(JsonType::String),
    ));
    algebra::union(vec![non_string, algebra::string_leaf(leaf, ctx)], ctx)
}

/// `anyOf: [<non-array types>, {"type": "array", "minItems": 1}]`.
fn array_keywords_schema(leaf: ArrayLeaf, ctx: &CanonicalizationContext) -> Schema {
    let non_array = Schema::new(SchemaKind::MultiType(
        JsonTypeSet::all().remove(JsonType::Array),
    ));
    algebra::union(vec![non_array, algebra::array_leaf(leaf, ctx)], ctx)
}

/// An object keyword constrains only objects, so `{"minProperties": 1}` becomes
/// `anyOf: [<non-object types>, {"type": "object", "minProperties": 1}]`.
fn object_keywords_schema(leaf: ObjectLeaf, ctx: &CanonicalizationContext) -> Schema {
    let non_object = Schema::new(SchemaKind::MultiType(
        JsonTypeSet::all().remove(JsonType::Object),
    ));
    algebra::union(vec![non_object, algebra::object_leaf(leaf, ctx)], ctx)
}

/// Draft 4 says `1.0` is not an integer, so its `integer` check cannot reduce to value equality.
fn keeps_draft4_integer_guard(set: JsonTypeSet, ctx: &CanonicalizationContext) -> bool {
    !ctx.integer_valued_numbers_are_integers()
        && set.contains(JsonType::Integer)
        && !set.contains(JsonType::Number)
}

#[cfg(test)]
mod tests {
    use super::*;

    // Anchor names from externally registered resources bypass `anchorString` validation, so a
    // name or resource URI may contain the join delimiters themselves.
    #[test]
    fn specialized_key_is_injective_for_components_holding_delimiters() {
        let key: Arc<str> = Arc::from("https://example.com/target");
        let name_with_at: DynamicEnv =
            Arc::from(vec![(Arc::<str>::from("a@r"), Arc::<str>::from("x"))]);
        let resource_with_at: DynamicEnv =
            Arc::from(vec![(Arc::<str>::from("a"), Arc::<str>::from("r@x"))]);
        assert_ne!(
            specialized_key(&key, &name_with_at),
            specialized_key(&key, &resource_with_at)
        );

        let key_with_delimiter: Arc<str> = Arc::from("k|dyn=a@r");
        let one_binding: DynamicEnv =
            Arc::from(vec![(Arc::<str>::from("b"), Arc::<str>::from("s"))]);
        let plain_key: Arc<str> = Arc::from("k");
        let two_bindings: DynamicEnv = Arc::from(vec![
            (Arc::<str>::from("a"), Arc::<str>::from("r")),
            (Arc::<str>::from("b"), Arc::<str>::from("s")),
        ]);
        assert_ne!(
            specialized_key(&key_with_delimiter, &one_binding),
            specialized_key(&plain_key, &two_bindings)
        );
    }
}
