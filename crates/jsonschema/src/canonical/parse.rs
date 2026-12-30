//! Parsing schema documents into structural IR; anything not modeled stays `Raw`.
use std::{borrow::Cow, cell::OnceCell, collections::BTreeSet, ops::Deref, sync::Arc};

use ahash::{AHashMap, AHashSet};

use referencing::{Draft, Resolver, Vocabulary};
use serde_json::{json, Map, Number, Value};

use crate::{
    canonical::{
        algebra,
        context::{CanonicalizationContext, CheckedValues, Dialect},
        draft4, emit,
        emptiness::{self, KnownTargets},
        ir::{
            canonicalize_value_set, type_set_schema, typed_group, ArrayLeaf, AtLeastTwo,
            BoundCardinality, BoundNumber, BoundRational, CanonicalJson, ContainsConstraint,
            Distinctness, Divisors, EncodedContent, ExcludedDivisors, IntegerLeaf, LengthBounds,
            NumberLeaf, ObjectLeaf, PropertyMap, Schema, SchemaKind, Side, StringFormat,
            StringLeaf,
        },
        keywords::{self, AppliedTo, ReferenceKeyword},
        negate,
        parse::schema_objects::{Isolation, Purpose},
        rename, CanonicalizationError, DefinitionMap, CANONICAL_REFERENCE_PREFIX,
        ROOT_DEFINITION_KEY,
    },
    options::PatternSyntax,
    JsonType, JsonTypeSet,
};

pub(crate) mod branches;
pub(crate) mod schema_objects;

/// Root IR plus every symbolic `$ref` target parsed during canonicalization.
pub(crate) struct ParseOutput {
    pub(crate) root: Schema,
    pub(crate) definitions: DefinitionMap,
    /// Every definition body the parse read. A node simplified away, such as one beside a branch
    /// that accepts everything, names bodies `definitions` lacks. Filled only when recording.
    pub(crate) read_definitions: DefinitionMap,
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
    /// What this parse made of each node it read, by address, for the nodes that can be
    /// unsatisfiable.
    pub(crate) parsed_nodes: AHashMap<usize, Vec<InScope<ParsedNode>>>,
    /// The same for each definition body, kept whether or not the final IR still reads it.
    pub(crate) parsed_definitions: AHashMap<Arc<str>, ParsedBody>,
    /// The targets of the bodies pruning walked.
    pub(crate) known_targets: KnownTargets,
    /// The sides of the nodes `drill` may look into, `base` first. Filled only when recording.
    pub(crate) kept_parts: AHashMap<NodeReading, Vec<(PartKind, Schema)>>,
    /// The target each definition key was generated for. Filled only when recording.
    pub(crate) sources: AHashMap<Arc<str>, usize>,
    /// The dynamic scope each definition was read under, where it is not the one of the root.
    pub(crate) definition_scopes: AHashMap<Arc<str>, usize>,
    /// Nodes whose form holds a reference, with that form: once every body is known they may
    /// still reduce to `false`. Filled only when recording.
    pub(crate) with_reference: Vec<(NodeReading, Schema)>,
    /// What each branch of an `anyOf` or `oneOf` accepts. Filled only when recording.
    pub(crate) union_branches: AHashMap<NodeReading, Schema>,
    /// Whether many schemas were parsed, each on its own: `root` is none of them, and `definitions`
    /// may lack a body that another one names.
    pub(crate) is_isolated: bool,
}

impl ParseOutput {
    pub(crate) fn kept(&self) -> Kept<'_> {
        Kept {
            parts: &self.kept_parts,
            sources: &self.sources,
            definition_scopes: &self.definition_scopes,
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
    /// The targets of every body in `definitions`.
    known_targets: KnownTargets,
    /// Addresses, never read through: a source is only ever compared for identity, and keeping
    /// them as references would tie the seed to the borrow that produced it.
    sources: AHashMap<Arc<str>, usize>,
    /// Whether some body was read from a Draft 4 resource under a later document.
    reads_draft4_under_a_later_draft: bool,
}

type Referrers = AHashMap<Arc<str>, Vec<Arc<str>>>;

impl Seed {
    /// What `seed` becomes once a parse of `root` that reached `definitions` is merged in; `None`
    /// when that parse reached no body the seed does not already hold.
    fn grown(
        seed: Option<&Seed>,
        root: &Value,
        parsed_root: &Schema,
        definitions: &DefinitionMap,
        sources: AHashMap<Arc<str>, usize>,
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
        let mut known_targets = KnownTargets::default();
        for (key, body) in &added {
            let reached = emptiness::targets_of(body);
            for (target, _) in reached.iter() {
                referrers
                    .entry(Arc::clone(target))
                    .or_default()
                    .push(Arc::clone(key));
            }
            known_targets.insert(body, reached);
        }
        if root_key.is_none() {
            let tied = with_all_referrers(&referrers, [Arc::from(ROOT_DEFINITION_KEY)].into());
            for key in &tied {
                if let Some(body) = added.remove(key) {
                    known_targets.remove(&body);
                }
            }
            for keys in referrers.values_mut() {
                keys.retain(|key| !tied.contains(key));
            }
        }
        let Some(seed) = seed else {
            return Some(Seed {
                definitions: added,
                referrers,
                known_targets,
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
        let mut merged_known_targets = seed.known_targets.clone();
        merged_known_targets.extend(known_targets);
        Some(Seed {
            definitions: merged,
            referrers: merged_referrers,
            known_targets: merged_known_targets,
            sources,
            reads_draft4_under_a_later_draft: reads_draft4_under_a_later_draft
                || seed.reads_draft4_under_a_later_draft,
        })
    }

    /// The bodies a read starting at `root` can reuse, with what points at `root` pointing at `#`,
    /// as that read writes it.
    fn definitions_for(&self, root: &Value) -> DefinitionMap {
        let address = std::ptr::from_ref(root) as usize;
        let keys: AHashSet<Arc<str>> = self
            .sources
            .iter()
            .filter(|(_, source)| **source == address)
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
        let tied = with_all_referrers(&self.referrers, keys);
        self.definitions
            .iter()
            .filter(|(key, _)| !tied.contains(*key))
            .map(|(key, body)| (Arc::clone(key), body.clone()))
            .collect()
    }
}

/// The key a read rooted at `root` writes as `#`: the only one naming it, unspecialized.
fn sole_key(sources: &AHashMap<Arc<str>, usize>, root: &Value) -> Option<Arc<str>> {
    let address = std::ptr::from_ref(root) as usize;
    let mut keys = sources.iter().filter(|(_, source)| **source == address);
    let (key, _) = keys.next()?;
    (keys.next().is_none() && !key.contains("|dyn=")).then(|| Arc::clone(key))
}

/// `targets` plus every key whose body reaches one of them, directly or through other bodies.
fn with_all_referrers(referrers: &Referrers, targets: AHashSet<Arc<str>>) -> AHashSet<Arc<str>> {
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
/// block modeling - except a `$schema` below the root that names no known draft.
///
/// Reuses the bodies `seed` holds and hands back the seed this parse leaves behind, for the reads
/// of the same document that follow. The bodies come from a read a caller asked for rather than
/// from a pass of their own: a read that finished parsed each body it reached exactly, or it would
/// have declined as a whole. The seed comes back `None` where the parse reached no body it lacks.
pub(crate) fn parse<'a>(
    value: &'a Value,
    ctx: &CanonicalizationContext,
    resolver: &Resolver<'a>,
    seed: Option<&Seed>,
) -> Result<(Option<ParseOutput>, Option<Seed>), CanonicalizationError> {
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
            value,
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
pub(crate) fn parse_tracking_nodes<'a>(
    value: &'a Value,
    ctx: &CanonicalizationContext,
    resolver: &Resolver<'a>,
    assumptions: &Assumptions,
    pruning: Pruning,
) -> Result<Option<ParseOutput>, CanonicalizationError> {
    parse_inner(
        value,
        ctx,
        resolver,
        assumptions,
        pruning,
        Recording::Record,
        None,
    )
}

/// What a parse made of one document node.
pub(crate) enum ParsedNode {
    Unsatisfiable(RecordedReason),
    /// A pointer to another node.
    Reference(Arc<str>),
    /// Anything else. Noted only while the dynamic scope is tracked: a node may accept nothing under
    /// one scope and some values under another.
    Undecided,
}

/// A document node as read under one dynamic scope.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) struct NodeReading {
    /// The address of the node.
    pub(crate) node: usize,
    /// See [`Scope::environment`].
    pub(crate) scope: usize,
}

/// What is known of a node read under one dynamic scope.
pub(crate) struct InScope<T> {
    /// See [`Scope::environment`].
    pub(crate) scope: usize,
    pub(crate) value: T,
}

/// Set the entry of `scope`, the one set last in most cases.
pub(crate) fn set_in_scope<T>(entries: &mut Vec<InScope<T>>, scope: usize, value: T) {
    match entries.iter_mut().rev().find(|entry| entry.scope == scope) {
        Some(entry) => entry.value = value,
        None => entries.push(InScope { scope, value }),
    }
}

/// What a parse made of one definition body.
pub(crate) enum ParsedBody {
    Unsatisfiable,
    Reference(Arc<str>),
}

/// One part of the schema built from a schema object's keywords, by the keyword family that
/// produced it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum PartKind {
    Base,
    String,
    Number,
    Array,
    Object,
    /// The array keywords of a node split over its conditionals: `unevaluatedItems` may rule out
    /// arrays on one side of a conditional and none on the other.
    SplitArray,
    /// The same for the object keywords and `unevaluatedProperties`.
    SplitObject,
    AnyOf,
    OneOf,
    Not,
    Conditional,
    Dependencies,
    DependentRequired,
    DependentSchemas,
    /// Every reference keyword together.
    Reference,
    /// One of several, held beside `Reference`.
    OneReference(ReferenceKeyword),
    /// One `allOf` element; the i-th `Branch` tag of one schema object is `allOf[i]`.
    Branch,
}

impl PartKind {
    fn is_union(self) -> bool {
        matches!(self, PartKind::AnyOf | PartKind::OneOf)
    }

    fn is_reference(self) -> bool {
        matches!(self, PartKind::Reference | PartKind::OneReference(_))
    }

    fn is_split(self) -> bool {
        matches!(self, PartKind::SplitArray | PartKind::SplitObject)
    }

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
            ],
            PartKind::Number => &[
                "minimum",
                "maximum",
                "exclusiveMinimum",
                "exclusiveMaximum",
                "multipleOf",
            ],
            PartKind::Array | PartKind::SplitArray => &[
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
            PartKind::Object | PartKind::SplitObject => &[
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
            PartKind::OneReference(ReferenceKeyword::Ref) => &["$ref"],
            PartKind::OneReference(ReferenceKeyword::DynamicRef) => &["$dynamicRef"],
            PartKind::OneReference(ReferenceKeyword::RecursiveRef) => &["$recursiveRef"],
            PartKind::Branch => &["allOf"],
        }
    }

    /// The keywords of the family that constrain values in `map`, a schema object of `dialect`.
    pub(crate) fn keywords_of(self, map: &Map<String, Value>, dialect: Dialect) -> Vec<String> {
        let constrains = |keyword: &str| {
            keywords::is_read(keyword, dialect.draft)
                && keywords::has_what_it_needs(keyword, map)
                && (keyword != "format" || dialect.asserts_formats)
        };
        self.keywords()
            .iter()
            .filter(|keyword| map.contains_key(**keyword) && constrains(keyword))
            .map(|keyword| (*keyword).to_string())
            .collect()
    }
}

/// A cause as the parse records it, by node address; the document walk turns it into a pointer.
#[derive(Clone)]
pub(crate) struct RecordedCause {
    pub(crate) node: NodeReading,
    /// `None` names the whole subschema at `node`.
    pub(crate) kind: Option<PartKind>,
    /// What this cause was narrowed from, reported instead when `node` has no pointer.
    pub(crate) origin: Option<Box<RecordedCause>>,
    /// What the part it names accepts.
    schema: Schema,
    /// Why the branches of an `anyOf` or `oneOf` fail, by the address of the branch.
    pub(crate) branches: Vec<(usize, RecordedReason)>,
}

impl RecordedCause {
    fn family(node: NodeReading, kind: PartKind, schema: Schema) -> Self {
        Self {
            node,
            kind: Some(kind),
            origin: None,
            schema,
            branches: Vec::new(),
        }
    }

    fn whole(node: NodeReading, schema: Schema) -> Self {
        Self {
            node,
            kind: None,
            origin: None,
            schema,
            branches: Vec::new(),
        }
    }

    /// Whether it names an `anyOf` or `oneOf`.
    fn is_union(&self) -> bool {
        self.kind.is_some_and(PartKind::is_union)
    }

    pub(crate) fn for_each_node(&self, visit: &mut impl FnMut(usize)) {
        visit(self.node.node);
        if let Some(origin) = &self.origin {
            origin.for_each_node(visit);
        }
        for (branch, reason) in &self.branches {
            visit(*branch);
            reason.for_each_node(visit);
        }
    }

    fn relabel(&mut self, from: NodeReading, to: NodeReading) {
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
    pub(crate) fn causes(&self) -> &[RecordedCause] {
        match self {
            RecordedReason::Literal => &[],
            RecordedReason::Empty(cause) => std::slice::from_ref(cause),
            RecordedReason::Conflict(causes) => causes,
        }
    }

    fn causes_mut(&mut self) -> &mut [RecordedCause] {
        match self {
            RecordedReason::Literal => &mut [],
            RecordedReason::Empty(cause) => std::slice::from_mut(cause),
            RecordedReason::Conflict(causes) => causes,
        }
    }

    /// Every address a cause names.
    pub(crate) fn for_each_node(&self, visit: &mut impl FnMut(usize)) {
        for cause in self.causes() {
            cause.for_each_node(visit);
        }
    }

    fn relabel(&mut self, from: NodeReading, to: NodeReading) {
        for cause in self.causes_mut() {
            cause.relabel(from, to);
        }
    }
}

fn address(value: &Value) -> usize {
    std::ptr::from_ref(value) as usize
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
pub(crate) fn parse_with<'a>(
    value: &'a Value,
    ctx: &CanonicalizationContext,
    resolver: &Resolver<'a>,
    assumptions: &Assumptions,
    pruning: Pruning,
) -> Result<Option<ParseOutput>, CanonicalizationError> {
    parse_inner(
        value,
        ctx,
        resolver,
        assumptions,
        pruning,
        Recording::Skip,
        None,
    )
}

/// Whether to keep the parts of a node, to name what inside it conflicts with another part.
#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum KeepParts {
    #[default]
    No,
    /// Leaves out a node split into alternatives, whose parts take a parse of their own.
    UnlessSplit,
    Yes,
}

/// Whether to note what each document node parsed to.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Recording {
    Record,
    Skip,
}

/// Whether to drop the definitions the emitted IR does not reference.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Pruning {
    Prune,
    Keep,
}

fn parse_inner<'a>(
    value: &'a Value,
    ctx: &CanonicalizationContext,
    resolver: &Resolver<'a>,
    assumptions: &Assumptions,
    pruning: Pruning,
    recording: Recording,
    seed: Option<&Seed>,
) -> Result<Option<ParseOutput>, CanonicalizationError> {
    Ok(parse_capturing(value, ctx, resolver, assumptions, pruning, recording, seed)?.0)
}

/// A parse attempt beside the definition sources it generated.
type CapturedParse = (Option<ParseOutput>, AHashMap<Arc<str>, usize>);

/// [`parse_inner`], handing back the definition sources so a document parse can seed later ones.
#[allow(clippy::too_many_arguments)]
fn parse_capturing<'a>(
    value: &'a Value,
    ctx: &CanonicalizationContext,
    resolver: &Resolver<'a>,
    assumptions: &Assumptions,
    pruning: Pruning,
    recording: Recording,
    seed: Option<&Seed>,
) -> Result<CapturedParse, CanonicalizationError> {
    parse_rounds(assumptions, ctx, |assumed, tracks| {
        parse_once(
            value, ctx, resolver, assumed, pruning, tracks, recording, seed,
        )
    })
}

/// Repeat `attempt`, given what it assumes and whether it tracks the dynamic scope, until its result
/// does not depend on the order the definitions were registered in.
fn parse_rounds<E>(
    assumptions: &Assumptions,
    ctx: &CanonicalizationContext,
    mut attempt: impl FnMut(&Assumptions, bool) -> Result<DocumentParse, E>,
) -> Result<CapturedParse, E> {
    // A body that came out `false` accepts nothing, so every reference to it becomes `false` as
    // well - but `resolve_reference` can only replace a target whose body already finished parsing,
    // which makes that dependent on the order definitions were registered in. Re-parsing with the
    // empty keys added, until none are new, removes that: the result does not depend on the order.
    let mut assumed = assumptions.clone();
    let mut tracks = false;
    let mut reparsed_for_bodies = false;
    let mut earlier = EarlierReasons::default();
    loop {
        let attempt = attempt(&assumed, tracks)?;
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
        let Some(mut parsed) = attempt.output else {
            return Ok((None, sources));
        };
        let mut grew = false;
        for (key, body) in &parsed.definitions {
            if matches!(body.kind(), SchemaKind::False) {
                grew |= assumed.empty.insert(Arc::clone(key));
            }
        }
        // The document root is such a body for the definitions that lead back to it.
        if matches!(parsed.root.kind(), SchemaKind::False)
            && emptiness::reads_root(&parsed.definitions)
        {
            grew |= assumed.empty.insert(Arc::from(ROOT_DEFINITION_KEY));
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
            if !reparse_for_choices {
                earlier.restore(&mut parsed.parsed_nodes);
                return Ok((Some(parsed), sources));
            }
            reparsed_for_bodies = true;
            assumed.finished = parsed.definitions.clone();
        }
        earlier.remember(parsed.parsed_nodes, attempt.written);
    }
}

/// Why nodes accept nothing, as the first round that proved it says. A later round reads references
/// to an empty definition as `false`, one inside the definition included, which leaves nothing but
/// that reference to name.
#[derive(Default)]
struct EarlierReasons {
    reasons: AHashMap<NodeReading, RecordedReason>,
    /// The reasons name some of these by address, so no later round may reuse one.
    written: Vec<WrittenSchemas>,
}

impl EarlierReasons {
    fn remember(
        &mut self,
        parsed_nodes: AHashMap<usize, Vec<InScope<ParsedNode>>>,
        written: Vec<WrittenSchemas>,
    ) {
        for (node, readings) in parsed_nodes {
            for InScope { scope, value } in readings {
                if let ParsedNode::Unsatisfiable(reason) = value {
                    self.reasons
                        .entry(NodeReading { node, scope })
                        .or_insert(reason);
                }
            }
        }
        self.written.extend(written);
    }

    /// Put the reasons into the `parsed_nodes` of the last round.
    fn restore(mut self, parsed_nodes: &mut AHashMap<usize, Vec<InScope<ParsedNode>>>) {
        for (node, readings) in parsed_nodes {
            for InScope { scope, value } in readings {
                if let ParsedNode::Unsatisfiable(reason) = value {
                    let reading = NodeReading {
                        node: *node,
                        scope: *scope,
                    };
                    if let Some(earlier) = self.reasons.remove(&reading) {
                        *reason = earlier;
                    }
                }
            }
        }
    }
}

/// One parse attempt plus whether a lazily-resolved target turned out to need the dynamic scope.
struct DocumentParse {
    output: Option<ParseOutput>,
    needs_dynamic_scope: bool,
    sources: AHashMap<Arc<str>, usize>,
    written: Vec<WrittenSchemas>,
}

fn parse_once<'a>(
    value: &'a Value,
    ctx: &CanonicalizationContext,
    resolver: &Resolver<'a>,
    assumptions: &Assumptions,
    pruning: Pruning,
    tracks_dynamic_scope: bool,
    recording: Recording,
    seed: Option<&Seed>,
) -> Result<DocumentParse, CanonicalizationError> {
    ctx.forget_decline();
    let mut state = ParseState::new(
        value,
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
    let scope = Scope::of_document(resolver.clone(), ctx);
    state.note_dialect(&scope);
    let parsed = if matches!(scope.draft(), Draft::Unknown) && scope.reads_another_draft() {
        None
    } else {
        parse_to_end(value, ctx, &scope, &mut state)?
    };
    // An intermediate intersection the IR cannot express exactly may have produced nodes, so
    // discard the whole document rather than just that pairing site. An `allOf` outgrowing what the
    // run may write out leaves the same partial nodes behind.
    if ctx.saw_inexact_intersection() || ctx.outgrew_distribution() {
        return Ok(DocumentParse {
            output: None,
            needs_dynamic_scope: state.dynamic_scope.needs_tracking(),
            sources: state.sources,
            written: state.written,
        });
    }
    let Some(root) = parsed else {
        ctx.note_declined(std::ptr::from_ref(value) as usize);
        return Ok(DocumentParse {
            output: None,
            needs_dynamic_scope: state.dynamic_scope.needs_tracking(),
            sources: state.sources,
            written: state.written,
        });
    };
    // What a resource of another draft says may have no keyword in the draft the form is written
    // in.
    if state.facts.reads_another_draft
        && !std::iter::once(&root)
            .chain(state.definitions.values())
            .all(|schema| is_written_in(schema, scope.document))
    {
        ctx.note_declined(std::ptr::from_ref(value) as usize);
        return Ok(DocumentParse {
            output: None,
            needs_dynamic_scope: state.dynamic_scope.needs_tracking(),
            sources: state.sources,
            written: state.written,
        });
    }
    state.note_parsed_node(scope.reading(value), Some(&root));
    if !state.notes.unnoted.is_empty() {
        ctx.speculate(|| state.note_unnoted_subschemas(value, ctx));
    }
    let needs_dynamic_scope = state.dynamic_scope.needs_tracking();
    let read_definitions = if recording == Recording::Record {
        state.definitions.clone()
    } else {
        DefinitionMap::new()
    };
    let known_targets = if pruning == Pruning::Prune {
        let none = KnownTargets::default();
        let known = seed.map_or(&none, |seed| &seed.known_targets);
        prune_reading_known_targets(&root, &mut state.definitions, known)
    } else {
        KnownTargets::default()
    };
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
            read_definitions,
            has_references: state.facts.has_references,
            reads_draft4_under_a_later_draft: state.facts.reads_draft4_under_a_later_draft,
            pending_choices: state.facts.pending_choices,
            parsed_nodes: state.notes.parsed_nodes,
            parsed_definitions: state.parsed_definitions,
            known_targets,
            kept_parts: state.kept_parts,
            sources,
            definition_scopes: state.definition_scopes,
            with_reference: state.notes.with_reference,
            union_branches: state.notes.union_branches,
            is_isolated: false,
        }),
        needs_dynamic_scope,
        sources: state.sources,
        written: state.written,
    })
}

/// Whether `dialect` has a keyword for everything `schema` says.
fn is_written_in(schema: &Schema, dialect: Dialect) -> bool {
    emit::has_keywords_for(schema, dialect.draft)
        && emit::strings_have_an_asserting_draft(schema, dialect.draft, dialect.asserts_formats)
}

/// Canonical reference graph plus facts whose interaction is decided only after parsing the root.
struct ParseState<'a, 'b> {
    root: &'a Value,
    root_base_uri: Arc<str>,
    /// Whole-document facts whose interaction is only decided once the root is complete.
    facts: DocumentFacts,
    definitions: DefinitionMap,
    in_progress: AHashSet<Arc<str>>,
    /// The target each definition key was generated for, so a key cannot be reused for another one.
    sources: AHashMap<Arc<str>, usize>,
    /// Empty on every parse outside the rounds that resolve definitions.
    assumptions: &'b Assumptions,
    dynamic_scope: DynamicScope,
    /// The dynamic scopes definitions were read under, other than the one of the root, numbered
    /// from 1. Filled only when recording.
    environments: AHashMap<Environment, usize>,
    /// Entries for [`ParseOutput::definition_scopes`].
    definition_scopes: AHashMap<Arc<str>, usize>,
    /// The definitions parsed while the dynamic scope is tracked: a node of the document may accept
    /// nothing under one scope and some values under that of a definition outside it.
    definition_targets: Vec<&'a Value>,
    notes: Notes<'a>,
    /// Entries for [`ParseOutput::parsed_definitions`].
    parsed_definitions: AHashMap<Arc<str>, ParsedBody>,
    recording: Recording,
    /// The reason the node being parsed came out empty, taken by `note_parsed_node`.
    pending_reason: Option<RecordedReason>,
    /// Set by a caller about to parse a node `drill` may look into; taken on entry.
    keep_next_parts: KeepParts,
    /// The parts of the nodes `drill` may look into, `base` first.
    kept_parts: AHashMap<NodeReading, Vec<(PartKind, Schema)>>,
    /// The `unevaluated*` nodes whose rewrite is being parsed, outermost first; the outermost is
    /// not kept.
    rewriting: Vec<Option<Map<String, Value>>>,
    /// The alternatives of rewritten nodes whose parts explain the node.
    explaining: AHashSet<usize>,
    /// The schemas a recording parse wrote itself. What is noted about them is keyed by address, so
    /// they stay until the notes are read: a schema written later never has the address of one.
    written: Vec<WrittenSchemas>,
    /// Set when many schemas are parsed one after another, each on its own.
    isolation: Option<Isolation<'a>>,
}

/// What a recording parse notes about the nodes it reads.
#[derive(Default)]
struct Notes<'a> {
    /// Entries for [`ParseOutput::parsed_nodes`].
    parsed_nodes: AHashMap<usize, Vec<InScope<ParsedNode>>>,
    /// Entries for [`ParseOutput::with_reference`].
    with_reference: Vec<(NodeReading, Schema)>,
    /// Entries for [`ParseOutput::union_branches`].
    union_branches: AHashMap<NodeReading, Schema>,
    /// The nodes with subschemas that are still to be noted.
    unnoted: UnnotedNodes<'a>,
}

/// Nodes by address, under every scope each was read in.
type UnnotedNodes<'a> = AHashMap<usize, Vec<InScope<Unnoted<'a>>>>;

/// A node whose subschemas a parse left without a note.
struct Unnoted<'a> {
    scope: Scope<'a>,
    cause: UnnotedCause,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum UnnotedCause {
    /// The node was parsed through a copy, whose subschemas have other addresses.
    Copied,
    /// The node was left before its end.
    Unfinished,
}

impl<'a> Notes<'a> {
    fn note_reading(&mut self, reading: NodeReading, entry: ParsedNode) {
        let NodeReading { node, scope } = reading;
        let readings = self
            .parsed_nodes
            .entry(node)
            .or_insert_with(|| Vec::with_capacity(1));
        // What another read under the same scope proved stands.
        if matches!(entry, ParsedNode::Undecided)
            && readings.iter().rev().any(|known| known.scope == scope)
        {
            return;
        }
        set_in_scope(readings, scope, entry);
    }

    fn note_copied(&mut self, node: usize, scope: &Scope<'a>) {
        self.note_unnoted(node, scope, UnnotedCause::Copied);
    }

    fn note_unnoted(&mut self, node: usize, scope: &Scope<'a>, cause: UnnotedCause) {
        let unnoted = Unnoted {
            scope: scope.clone(),
            cause,
        };
        let scopes = self.unnoted.entry(node).or_default();
        set_in_scope(scopes, scope.environment, unnoted);
    }

    fn note_unfinished(&mut self, node: usize, scope: &Scope<'a>) {
        let reading = NodeReading {
            node,
            scope: scope.environment,
        };
        self.note_reading(reading, ParsedNode::Undecided);
        self.note_unnoted(node, scope, UnnotedCause::Unfinished);
    }

    /// Add what another read noted.
    fn extend(&mut self, other: Notes<'a>) {
        for (node, readings) in other.parsed_nodes {
            for InScope { scope, value } in readings {
                self.note_reading(NodeReading { node, scope }, value);
            }
        }
        self.with_reference.extend(other.with_reference);
        self.union_branches.extend(other.union_branches);
        self.add_unnoted(other.unnoted);
    }

    fn add_unnoted(&mut self, unnoted: UnnotedNodes<'a>) {
        for (node, scopes) in unnoted {
            for InScope { scope, value } in scopes {
                set_in_scope(self.unnoted.entry(node).or_default(), scope, value);
            }
        }
    }

    /// Keep which nodes were read, and nothing of what they accept.
    fn forget_forms(&mut self) {
        for reading in self.parsed_nodes.values_mut().flatten() {
            reading.value = ParsedNode::Undecided;
        }
        self.with_reference.clear();
        self.union_branches.clear();
    }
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
    fn is_tracked(&self) -> bool {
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

impl<'a, 'b> ParseState<'a, 'b> {
    fn new(
        root: &'a Value,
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
            environments: AHashMap::default(),
            definition_scopes: AHashMap::default(),
            definition_targets: Vec::new(),
            notes: Notes::default(),
            parsed_definitions: AHashMap::default(),
            recording,
            pending_reason: None,
            keep_next_parts: KeepParts::No,
            kept_parts: AHashMap::default(),
            rewriting: Vec::new(),
            explaining: AHashSet::default(),
            written: Vec::new(),
            isolation: None,
        }
    }

    /// What the caller of the schema being entered asked for, where the parse records at all.
    fn take_keep_parts(&mut self) -> KeepParts {
        let keep = std::mem::take(&mut self.keep_next_parts);
        match self.recording {
            Recording::Record => keep,
            Recording::Skip => KeepParts::No,
        }
    }

    /// Remember what each branch of the union `kind` of the schema object `map` accepts.
    fn note_union_branches(
        &mut self,
        map: &Map<String, Value>,
        kind: PartKind,
        branches: &[Schema],
        scope: &Scope<'a>,
    ) {
        if self.recording == Recording::Record {
            self.notes.union_branches.extend(
                branches::written(map, kind)
                    .iter()
                    .map(|branch| scope.reading(branch))
                    .zip(branches.iter().cloned()),
            );
        }
    }

    fn note_dialect(&mut self, scope: &Scope<'_>) {
        self.facts.reads_another_draft |= scope.reads_another_draft();
        self.facts.reads_draft4_under_a_later_draft |= scope.is_draft4_under_a_later_document();
    }

    /// Whether `key` is being resolved as `false` for this parse.
    fn assumes_empty(&self, key: &str) -> bool {
        self.assumptions.empty.contains(key)
    }

    /// Whether `key` is being resolved as `true` for this parse.
    fn assumes_accepts_all(&self, key: &str) -> bool {
        self.assumptions.accepts_all.contains(key)
    }

    /// The number of the dynamic scope a definition in the resource of `resolver` is read under.
    fn number_scope(&mut self, bindings: &DynamicEnv, resolver: &Resolver<'_>) -> usize {
        if self.recording == Recording::Skip || !self.dynamic_scope.is_tracked() {
            return ROOT_SCOPE;
        }
        let resource = resolver.base_uri();
        if resource.as_str() == &*self.root_base_uri && self.binds_like_root(bindings) {
            return ROOT_SCOPE;
        }
        let next = self.environments.len() + 1;
        let environment = Environment {
            bindings: Arc::clone(bindings),
            resource: Arc::from(resource.as_str()),
        };
        *self.environments.entry(environment).or_insert(next)
    }

    /// Whether every dynamic anchor leads to the root resource.
    fn binds_like_root(&self, bindings: &DynamicEnv) -> bool {
        bindings
            .iter()
            .all(|(_, resource)| *resource == self.root_base_uri)
    }

    /// Remember what a node parsed to, when that decides whether it is unsatisfiable.
    ///
    /// Keyed by address: a rewritten schema is dropped before anything reads this, and a dead
    /// allocation cannot share an address with a node the document still holds.
    fn note_parsed_node(&mut self, reading: NodeReading, parsed: Option<&Schema>) {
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
            ) => {
                if !self.dynamic_scope.is_tracked() {
                    return;
                }
                ParsedNode::Undecided
            }
        };
        self.notes.note_reading(reading, entry);
    }

    /// Note `value`, a `not` around the parsed `body` that the `not` around it cancels, as if it was
    /// parsed on its own.
    fn note_cancelled_negation(
        &mut self,
        value: &Value,
        body: &Schema,
        scope: &Scope<'_>,
        ctx: &CanonicalizationContext,
    ) {
        if self.recording == Recording::Skip {
            return;
        }
        let node = scope.reading(value);
        let map = value.as_object().expect("a `not` is a schema object");
        let parsed = ctx.speculate(|| {
            let negation = algebra::computed_exactly(ctx, || {
                negate::negate_in_place(body, &self.definitions, ctx)
            })??;
            let parts = vec![(PartKind::Not, negation)];
            Some(combine_recorded(
                node,
                map,
                Schema::truthy(),
                parts,
                None,
                KeepParts::No,
                ctx,
                self,
            ))
        });
        self.note_parsed_node(node, parsed.as_ref());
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
    fn move_recorded(&mut self, from: NodeReading, to: NodeReading) {
        if let Some(reason) = &mut self.pending_reason {
            reason.relabel(from, to);
        }
        if let Some(parts) = self.kept_parts.remove(&from) {
            self.kept_parts.insert(to, parts);
        }
    }

    /// A parse that gave up on `value` may have left subschemas unread, so each is read on its own as
    /// those of a copy are: one accepting nothing under another scope may accept values under this one.
    fn note_unfinished(&mut self, value: &Value, scope: &Scope<'a>) {
        if self.recording == Recording::Record {
            self.notes.note_unfinished(address(value), scope);
        }
    }

    /// Note the subschemas that the parse left without a note, each parsed once more on its own.
    fn note_unnoted_subschemas(&mut self, document: &'a Value, ctx: &CanonicalizationContext) {
        let mut seen: AHashSet<NodeReading> = AHashSet::default();
        let mut seen_left_out: AHashSet<NodeReading> = AHashSet::default();
        // An isolated definition is dropped on its own, so none has to be put back.
        let mut exact_definitions = if self.is_isolated() {
            DefinitionMap::new()
        } else {
            self.definitions.clone()
        };
        // Parsing one may go through a copy of a node below it.
        loop {
            let (unnoted, is_left_out) = self.take_unnoted();
            if unnoted.is_empty() {
                break;
            }
            let mut pending = self.definition_targets.clone();
            pending.push(document);
            let mut walked: AHashSet<usize> = AHashSet::default();
            while let Some(value) = pending.pop() {
                // Definitions may be inside the document or each other.
                if !self.definition_targets.is_empty() && !walked.insert(address(value)) {
                    continue;
                }
                for InScope { value: node, .. } in
                    unnoted.get(&address(value)).into_iter().flatten()
                {
                    let scope = &node.scope;
                    let reading = scope.reading(value);
                    let is_new = if is_left_out {
                        !seen.contains(&reading) && seen_left_out.insert(reading)
                    } else {
                        seen.insert(reading)
                    };
                    if is_new {
                        let union_branches: AHashSet<usize> = value
                            .as_object()
                            .into_iter()
                            .flat_map(|map| {
                                [PartKind::AnyOf, PartKind::OneOf]
                                    .map(|kind| branches::written(map, kind))
                            })
                            .flatten()
                            .map(address)
                            .collect();
                        for subschema in applied_subschemas(value, scope.draft()) {
                            // Read already, and left unfinished: its own subschemas are next.
                            let is_unfinished =
                                unnoted.get(&address(subschema)).into_iter().flatten().any(
                                    |known| {
                                        known.scope == scope.environment
                                            && known.value.cause == UnnotedCause::Unfinished
                                    },
                                );
                            if is_unfinished {
                                continue;
                            }
                            let is_union_branch = union_branches.contains(&address(subschema));
                            if self.is_isolated() {
                                self.note_isolated_subschema(
                                    subschema,
                                    is_union_branch,
                                    is_left_out,
                                    scope,
                                    ctx,
                                );
                                continue;
                            }
                            self.note_subschema(
                                subschema,
                                is_union_branch,
                                scope,
                                &mut exact_definitions,
                                ctx,
                            );
                        }
                    }
                }
                match value {
                    Value::Object(map) => pending.extend(map.values()),
                    Value::Array(items) => pending.extend(items),
                    Value::Null | Value::Bool(_) | Value::Number(_) | Value::String(_) => {}
                }
            }
        }
    }

    /// Parse `value`, a subschema of the node `scope` is at, on its own and note what is inside.
    /// Where its form is not exact, nothing inside is proven unsatisfiable and `definitions`, the
    /// bodies known before, are put back.
    fn note_subschema(
        &mut self,
        value: &Value,
        is_union_branch: bool,
        scope: &Scope<'a>,
        definitions: &mut DefinitionMap,
        ctx: &CanonicalizationContext,
    ) {
        let outer = std::mem::take(&mut self.notes);
        if is_union_branch {
            self.keep_next_parts = KeepParts::UnlessSplit;
        }
        let (parsed, inexact) = ctx.probe(|| self.parse_alone(value, scope, ctx));
        // It fails on a reference that leads nowhere, under a keyword the document form does not need.
        let parsed = parsed.ok().flatten();
        self.note_copied_subschema(scope.reading(value), is_union_branch, parsed.as_ref());
        let mut inside = std::mem::replace(&mut self.notes, outer);
        let has_new_definitions = self.definitions.len() > definitions.len();
        if inexact {
            inside.forget_forms();
            if has_new_definitions {
                self.definitions.clone_from(definitions);
                self.parsed_definitions
                    .retain(|key, _| definitions.contains_key(key));
            }
        } else if has_new_definitions {
            definitions.clone_from(&self.definitions);
        }
        self.notes.extend(inside);
    }

    fn note_copied_subschema(
        &mut self,
        reading: NodeReading,
        is_union_branch: bool,
        parsed: Option<&Schema>,
    ) {
        self.note_parsed_node(reading, parsed);
        if let Some(schema) = parsed.filter(|_| is_union_branch) {
            self.notes.union_branches.insert(reading, schema.clone());
        }
    }

    fn kept(&self) -> Kept<'_> {
        Kept {
            parts: &self.kept_parts,
            sources: &self.sources,
            definition_scopes: &self.definition_scopes,
        }
    }

    /// Keep the sides a caller asked for, and those holding a reference: once every body is
    /// known, the node may still reduce to `false`, and is then resolved and named through them.
    fn record_sides(
        &mut self,
        node: NodeReading,
        sides: Vec<(PartKind, Schema)>,
        result: &Schema,
        keep: KeepParts,
    ) {
        let holds_reference =
            !matches!(result.kind(), SchemaKind::False) && algebra::contains_reference(result);
        if holds_reference {
            self.notes.with_reference.push((node, result.clone()));
        }
        if keep != KeepParts::No || holds_reference {
            self.kept_parts.insert(node, sides);
        }
    }

    /// The sides of references beside assertion siblings: the references, then the parts of the
    /// siblings, which were parsed as an object of their own that the document does not hold.
    fn record_reference_siblings(
        &mut self,
        node: NodeReading,
        map: &Map<String, Value>,
        siblings: &Value,
        mut sides: Vec<(PartKind, Schema)>,
        result: &Schema,
        keep: KeepParts,
        ctx: &CanonicalizationContext,
    ) {
        // Whatever the sibling object recorded under its own address is read through the node.
        self.notes.parsed_nodes.remove(&address(siblings));
        sides.extend(
            self.kept_parts
                .remove(&NodeReading {
                    node: address(siblings),
                    scope: node.scope,
                })
                .expect("the sibling parse kept its parts"),
        );
        self.record_reference_sides(node, map, sides, result, keep, ctx);
    }

    /// Name why a node with references accepts nothing, and keep its sides.
    fn record_reference_sides(
        &mut self,
        node: NodeReading,
        map: &Map<String, Value>,
        sides: Vec<(PartKind, Schema)>,
        result: &Schema,
        keep: KeepParts,
        ctx: &CanonicalizationContext,
    ) {
        if matches!(result.kind(), SchemaKind::False) {
            let reason = attribute(node, map, &sides, ctx, &self.kept());
            self.pending_reason = Some(reason);
        }
        self.record_sides(node, sides, result, keep);
    }

    /// Hand what the copied `allOf` branches recorded to the document's own, which are in the same
    /// order but may be more.
    fn move_branches(
        &mut self,
        copies: Option<&Value>,
        branches: Option<&Value>,
        scope: &Scope<'a>,
    ) {
        let (Some(Value::Array(copies)), Some(Value::Array(branches))) = (copies, branches) else {
            return;
        };
        let mut copies = copies.iter().peekable();
        for branch in branches {
            if let Some(copy) = copies.next_if(|copy| *copy == branch) {
                self.move_recorded(scope.reading(copy), scope.reading(branch));
            }
        }
    }

    /// A node split into alternatives is explained by its own keywords, which each alternative
    /// holds a share of, rather than by the `anyOf` holding the alternatives.
    fn record_split(
        &mut self,
        node: &Value,
        alternatives: &[Value],
        result: &Schema,
        scope: &Scope<'a>,
        ctx: &CanonicalizationContext,
    ) {
        let is_empty = matches!(result.kind(), SchemaKind::False);
        let reading = scope.reading(node);
        let is_kept = self.kept_parts.contains_key(&reading);
        if !is_empty && !is_kept {
            return;
        }
        let map = node.as_object().expect("only a schema object is rewritten");
        self.move_branches(alternatives[0].get("allOf"), map.get("allOf"), scope);
        let recording = std::mem::replace(&mut self.recording, Recording::Skip);
        let pending_choices = self.facts.pending_choices.len();
        let sides = ctx.speculate(|| self.sides_of_split(map, alternatives, scope, ctx));
        self.facts.pending_choices.truncate(pending_choices);
        self.recording = recording;
        if is_empty {
            let reason = attribute(reading, map, &sides, ctx, &self.kept());
            self.pending_reason = Some(reason);
        }
        if is_kept {
            self.kept_parts.insert(reading, sides);
        }
    }

    /// The parts of the node `map` split into `alternatives`: what the split copies is read off the
    /// first of them, and what it takes apart is parsed on its own.
    fn sides_of_split(
        &mut self,
        map: &Map<String, Value>,
        alternatives: &[Value],
        scope: &Scope<'a>,
        ctx: &CanonicalizationContext,
    ) -> Vec<(PartKind, Schema)> {
        let mut sides = self
            .kept_parts
            .remove(&scope.reading(&alternatives[0]))
            .expect("an alternative keeps its parts");
        sides.retain(|(kind, _)| *kind != PartKind::Branch);
        for (varying, split) in varying_parts(map, scope.draft()) {
            let find = |(kind, _): &&(PartKind, Schema)| *kind == varying;
            let mut schemas: Vec<Schema> = sides
                .iter()
                .find(find)
                .into_iter()
                .chain(alternatives[1..].iter().filter_map(|alternative| {
                    self.kept_parts[&scope.reading(alternative)]
                        .iter()
                        .find(find)
                }))
                .map(|(_, schema)| schema.clone())
                .collect();
            if schemas.is_empty() {
                continue;
            }
            // An alternative without the family leaves nothing to rule out.
            if schemas.len() < alternatives.len() {
                schemas.push(Schema::truthy());
            }
            let side = unmerged_union(schemas);
            match sides.iter_mut().find(|(kind, _)| *kind == varying) {
                Some(copied) => *copied = (split, side),
                None => sides.push((split, side)),
            }
        }
        for kind in [
            PartKind::DependentSchemas,
            PartKind::AnyOf,
            PartKind::OneOf,
            PartKind::Conditional,
        ] {
            if sides.iter().any(|(copied, _)| *copied == kind) {
                continue;
            }
            let written: Map<String, Value> = kind
                .keywords()
                .iter()
                .filter_map(|keyword| Some((keyword.to_string(), map.get(*keyword)?.clone())))
                .collect();
            // Together, `n` dependencies accept a union of `2^n` branches.
            let parts = match written.get("dependentSchemas") {
                Some(Value::Object(entries)) => entries
                    .iter()
                    .map(|(key, entry)| json!({"dependentSchemas": {key: entry}}))
                    .collect(),
                _ if written.is_empty() => Vec::new(),
                _ => vec![Value::Object(written)],
            };
            for part in &parts {
                sides.push((kind, self.parse_part(part, scope, ctx)));
            }
        }
        let is_object = map.get("type").and_then(Value::as_str) == Some("object");
        for branch in map
            .get("allOf")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            // Every other type meets a condition that only requires the key, and `type` rejects
            // those already, so the conditional is not blamed for them.
            let requires_key = pinned_case(branch).is_some_and(|(pinned, _)| pinned.requires_key);
            let of_objects = (is_object && requires_key).then(|| {
                let mut branch = branch.clone();
                branch["if"]["type"] = json!("object");
                branch
            });
            let branch = of_objects.as_ref().unwrap_or(branch);
            sides.push((PartKind::Branch, self.parse_part(branch, scope, ctx)));
        }
        sides
    }

    /// Parse a subschema of the node `scope` is at.
    fn parse_alone(
        &mut self,
        value: &Value,
        scope: &Scope<'a>,
        ctx: &CanonicalizationContext,
    ) -> Result<Option<Schema>, CanonicalizationError> {
        self.parse_or_abandon(value, &scope.descend_into(value)?, ctx)
    }

    /// Parse the schema `scope` is at. A failed parse leaves nothing open.
    fn parse_or_abandon(
        &mut self,
        value: &Value,
        scope: &Scope<'a>,
        ctx: &CanonicalizationContext,
    ) -> Result<Option<Schema>, CanonicalizationError> {
        let opened = self.opened_schemas();
        let rewriting = self.rewriting.len();
        let parsed = parse_to_end(value, ctx, scope, self);
        if parsed.is_err() {
            self.rewriting.truncate(rewriting);
            self.abandon_schemas(opened, ctx);
        }
        parsed
    }

    /// What one part of a node accepts.
    fn parse_part(
        &mut self,
        part: &Value,
        scope: &Scope<'a>,
        ctx: &CanonicalizationContext,
    ) -> Schema {
        let declined = ctx.enter_rewritten();
        let (parsed, inexact) = ctx.probe(|| self.parse_alone(part, scope, ctx));
        ctx.leave_rewritten(declined);
        match parsed {
            Ok(Some(schema)) if !inexact => schema,
            // Out of budget. Not `true`, which no reason names.
            _ => unmerged_union(vec![Schema::truthy(), Schema::falsy()]),
        }
    }
}

/// The subschemas `value` holds, but for its definitions, which are read where a reference names
/// them.
fn applied_subschemas(value: &Value, draft: Draft) -> impl Iterator<Item = &Value> {
    value
        .as_object()
        .into_iter()
        .flat_map(move |map| keywords::subschemas(map, draft))
        .filter(|(applied_to, _)| *applied_to != AppliedTo::Nothing)
        .map(|(_, subschema)| subschema)
}

/// What `drill` reads: the parts kept for the nodes it may look into, and the target each
/// definition key names with the dynamic scope it was read under.
pub(crate) struct Kept<'k> {
    pub(crate) parts: &'k AHashMap<NodeReading, Vec<(PartKind, Schema)>>,
    pub(crate) sources: &'k AHashMap<Arc<str>, usize>,
    pub(crate) definition_scopes: &'k AHashMap<Arc<str>, usize>,
}

/// The dynamic-scope facts a target's parse can observe, derived from its resolver: for each
/// dynamic-anchor name, the outermost scope resource overriding its lexical resolution, and the
/// outermost scope resource with `$recursiveAnchor: true`. The target may reach resources of any
/// draft, so both kinds count whatever draft refers to it. Equal digests resolve every dynamic
/// reference in the target identically, so the digest disambiguates definition keys.
/// Sorted by name; the value set per name is finite, so recursion revisits a key and
/// [`ParseState::in_progress`] closes the cycle.
type DynamicEnv = Arc<[(Arc<str>, Arc<str>)]>;

/// A dynamic scope as the nodes of a definition observe it. Its bindings leave out the anchors of
/// the resource holding the definition, which the nodes of a resource inside it observe as well.
#[derive(PartialEq, Eq, Hash)]
struct Environment {
    bindings: DynamicEnv,
    resource: Arc<str>,
}

/// The number of the dynamic scope the root is read under.
const ROOT_SCOPE: usize = 0;

/// The 2019-09 keyword binds here. `anchorString` cannot start with `$`, so no collision.
const RECURSIVE_ANCHOR_NAME: &str = "$recursiveAnchor";

fn empty_environment() -> DynamicEnv {
    static EMPTY: std::sync::OnceLock<DynamicEnv> = std::sync::OnceLock::new();
    Arc::clone(EMPTY.get_or_init(|| Arc::from([])))
}

fn dynamic_scope_digest(resolver: &Resolver<'_>) -> Result<DynamicEnv, CanonicalizationError> {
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
        let (contents, _, draft) = resolver.lookup(uri.as_str())?.into_inner();
        if resolver.has_recursive_anchor(draft, contents) {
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
fn has_dynamic_reference(map: &Map<String, Value>, draft: Draft) -> bool {
    [ReferenceKeyword::DynamicRef, ReferenceKeyword::RecursiveRef]
        .into_iter()
        .any(|keyword| keyword.read(map, draft).is_some())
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
fn parse_to_end<'a>(
    value: &Value,
    ctx: &CanonicalizationContext,
    scope: &Scope<'a>,
    state: &mut ParseState<'a, '_>,
) -> Result<Option<Schema>, CanonicalizationError> {
    let written = WrittenSchemas::default();
    let parsed = parse_writing_to(written.end(), value, ctx, scope, state);
    if state.recording == Recording::Record && written.first.get().is_some() {
        state.written.push(written);
    }
    parsed
}

fn parse_writing_to<'v, 'a: 'v>(
    mut written: WrittenSchemasEnd<'v>,
    value: &'v Value,
    ctx: &CanonicalizationContext,
    scope: &Scope<'a>,
    state: &mut ParseState<'a, '_>,
) -> Result<Option<Schema>, CanonicalizationError> {
    let mut pending = vec![PendingSchema::new(value, scope.clone(), Recorded::ByCaller)];
    let mut parsed = None;
    loop {
        let current = pending
            .last_mut()
            .expect("the root leaves the stack with its result");
        match current.advance(parsed.take(), ctx, state, &mut written, CALL_STACK_LEVELS)? {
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
pub(crate) struct Scope<'a> {
    pub(crate) resolver: Resolver<'a>,
    pub(crate) dialect: Dialect,
    /// The dialect the document itself is read under, which its canonical form is written in.
    document: Dialect,
    /// Whether the caller said to assert `format` or not, which then holds in every resource.
    format_assertion: Option<bool>,
    /// The number of the dynamic scope the definition holding the node was entered with. One node
    /// read twice under one number has its dynamic references lead to the same schemas.
    environment: usize,
}

/// Whether the two drafts read the format `name` as the same check.
fn is_one_format(name: &str, left: Draft, right: Draft) -> bool {
    StringFormat::from_name(left, name) == StringFormat::from_name(right, name)
}

impl<'a> Deref for Scope<'a> {
    type Target = Resolver<'a>;

    fn deref(&self) -> &Self::Target {
        &self.resolver
    }
}

impl<'a> Scope<'a> {
    pub(crate) fn draft(&self) -> Draft {
        self.dialect.draft
    }

    fn reading(&self, value: &Value) -> NodeReading {
        NodeReading {
            node: address(value),
            scope: self.environment,
        }
    }

    /// Whether `contents` is read with the vocabularies the canonical form models for its draft.
    ///
    /// A custom meta-schema can disable a standard vocabulary while keeping the same draft. The
    /// canonical IR does not carry vocabulary sets, so modeling such a resource under the draft's
    /// defaults could turn annotations into assertions (or the reverse).
    pub(crate) fn has_default_vocabularies(&self, contents: &Value) -> bool {
        let actual = self.resolver.find_vocabularies(self.draft(), contents);
        if actual.custom().next().is_some() {
            return false;
        }
        let draft = self.draft();
        [
            (
                Vocabulary::Core,
                matches!(
                    draft,
                    Draft::Draft201909 | Draft::Draft202012 | Draft::Unknown
                ),
            ),
            (
                Vocabulary::Applicator,
                matches!(
                    draft,
                    Draft::Draft201909 | Draft::Draft202012 | Draft::Unknown
                ),
            ),
            (
                Vocabulary::Unevaluated,
                matches!(draft, Draft::Draft202012 | Draft::Unknown),
            ),
            (
                Vocabulary::Validation,
                matches!(
                    draft,
                    Draft::Draft201909 | Draft::Draft202012 | Draft::Unknown
                ),
            ),
            (
                Vocabulary::Metadata,
                matches!(
                    draft,
                    Draft::Draft201909 | Draft::Draft202012 | Draft::Unknown
                ),
            ),
            (Vocabulary::Format, false),
            (
                Vocabulary::FormatAnnotation,
                matches!(draft, Draft::Draft202012 | Draft::Unknown),
            ),
            (Vocabulary::FormatAssertion, false),
            (
                Vocabulary::Content,
                matches!(
                    draft,
                    Draft::Draft201909 | Draft::Draft202012 | Draft::Unknown
                ),
            ),
        ]
        .into_iter()
        .all(|(vocabulary, expected)| actual.contains(&vocabulary) == expected)
    }

    pub(crate) fn of_document(resolver: Resolver<'a>, ctx: &CanonicalizationContext) -> Self {
        let document = ctx.root_dialect();
        let scope = Self {
            resolver,
            dialect: document,
            document,
            format_assertion: ctx.format_assertion(),
            environment: ROOT_SCOPE,
        };
        match ctx.selected_from() {
            Some(draft) => scope.at(scope.resolver.clone(), draft),
            None => scope,
        }
    }

    /// The scope of a schema in a resource written in `draft`, which `resolver` is at.
    fn of_resource(resolver: Resolver<'a>, draft: Draft, ctx: &CanonicalizationContext) -> Self {
        let scope = Self::of_document(resolver, ctx);
        scope.at(scope.resolver.clone(), draft)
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
    /// draft it is read under, a custom meta-schema the draft it builds on.
    pub(crate) fn descend_into(&self, value: &Value) -> Result<Self, CanonicalizationError> {
        let draft = self.resolver.detect_draft(self.draft(), value);
        let resolver = self
            .resolver
            .descend_into(draft.create_resource_ref(value))?;
        Ok(self.at(resolver, draft))
    }

    /// The scope of `siblings`, the keywords written beside a reference at the node this one is at.
    /// The node is read under the draft it was reached with, whatever `$schema` it declares.
    fn beside_reference(&self, siblings: &Value) -> Result<Self, CanonicalizationError> {
        let resolver = self
            .resolver
            .descend_into(self.draft().create_resource_ref(siblings))?;
        Ok(self.at(resolver, self.draft()))
    }

    /// The scope of `value`, a schema applied at the node this one is at, or `None` where it is
    /// written in another draft: what is read off it would be said in this node's terms.
    fn in_subresource(&self, value: &Value) -> Result<Option<Self>, CanonicalizationError> {
        if self.resolver.detect_draft(self.draft(), value) != self.draft() {
            return Ok(None);
        }
        let resolver = self
            .resolver
            .in_subresource(self.draft().create_resource_ref(value))?;
        Ok(Some(self.at(resolver, self.draft())))
    }

    /// The scope a resolver reached from this one is at, in a resource written in `draft`.
    pub(crate) fn at(&self, resolver: Resolver<'a>, draft: Draft) -> Self {
        Self {
            resolver,
            dialect: self.document.of_resource(draft, self.format_assertion),
            document: self.document,
            format_assertion: self.format_assertion,
            environment: self.environment,
        }
    }
}

/// The schemas a parse writes itself, kept at least until it ends: pending schemas read them by
/// reference.
#[derive(Default)]
struct WrittenSchemas {
    first: OnceCell<Box<WrittenSchema>>,
}

struct WrittenSchema {
    value: Value,
    next: OnceCell<Box<WrittenSchema>>,
}

impl WrittenSchemas {
    fn end(&self) -> WrittenSchemasEnd<'_> {
        WrittenSchemasEnd { next: &self.first }
    }
}

impl Drop for WrittenSchemas {
    // One at a time: dropping the first would drop the rest through nested calls.
    fn drop(&mut self) {
        let mut next = self.first.take();
        while let Some(mut schema) = next {
            next = schema.next.take();
        }
    }
}

/// Where the next written schema goes.
struct WrittenSchemasEnd<'v> {
    next: &'v OnceCell<Box<WrittenSchema>>,
}

impl<'v> WrittenSchemasEnd<'v> {
    fn keep(&mut self, value: Value) -> &'v Value {
        let kept = self.next.get_or_init(|| {
            Box::new(WrittenSchema {
                value,
                next: OnceCell::new(),
            })
        });
        self.next = &kept.next;
        &kept.value
    }
}

/// What a schema parsed to; `None` keeps the document raw.
struct Parsed(Option<Schema>);

/// What a pending schema needs next.
enum Step<'v, 'a> {
    /// Another schema parsed first; its result comes with the next [`PendingSchema::advance`].
    Parse(PendingSchema<'v, 'a>),
    /// Subschemas that started on the call stack wait for the last of these schemas, each for
    /// the one after it: all go on the stack.
    ParseBelow(Vec<PendingSchema<'v, 'a>>),
    /// Nothing: this is its result, `None` keeping the document raw.
    Done(Option<Schema>),
}

/// How many levels of subschemas a schema taken off the explicit stack parses on the call stack.
/// Deeper ones, and those with a reference or an `unevaluated*` keyword, go on the explicit
/// stack, so the call stack stays this shallow whatever the document nests or refers to.
const CALL_STACK_LEVELS: u8 = 2;

/// What parsing a subschema came to.
enum Subschema<'v, 'a> {
    Parsed(Option<Schema>),
    /// The parent waits; the step puts the subschema on the stack.
    Waits(Step<'v, 'a>),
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
struct PendingSchema<'v, 'a> {
    value: &'v Value,
    /// The base URI of the resource holding `value`.
    scope: Scope<'a>,
    recorded: Recorded,
    /// Whether the caller asked for the parts of this node.
    keep: KeepParts,
    stage: Stage<'v, 'a>,
}

enum Stage<'v, 'a> {
    Start,
    /// The rewrite of an `unevaluated*` node is parsed in its place.
    Rewrite {
        rewritten: &'v Value,
        /// The `anyOf` branches, where the node was split into them.
        alternatives: &'v [Value],
        declined: Option<usize>,
    },
    References(References<'a>),
    /// The assertion keywords beside a reference are parsed as a schema of their own.
    Siblings {
        combined: Schema,
        /// What each reference accepts, where the parse records.
        sides: Vec<(PartKind, Schema)>,
        siblings: &'v Value,
        declined: Option<usize>,
    },
    Keywords(Box<Keywords<'v>>),
    Finished,
}

/// The reference keywords of a schema object, resolved one after another.
struct References<'a> {
    /// Index into [`ReferenceKeyword::ALL`].
    next: usize,
    /// What the keywords before `next` resolved to.
    resolved: Vec<(ReferenceKeyword, Schema)>,
    /// The definition being parsed for the keyword before `next`.
    awaited: Option<AwaitedDefinition<'a>>,
}

struct AwaitedDefinition<'a> {
    keyword: ReferenceKeyword,
    key: Arc<str>,
    target: &'a Value,
}

/// What the keywords of a schema object have built so far.
struct Keywords<'v> {
    map: &'v Map<String, Value>,
    /// The keywords still to read.
    entries: serde_json::map::Iter<'v>,
    reading: Reading<'v>,
    type_set: Option<JsonTypeSet>,
    enum_values: Option<&'v Vec<Value>>,
    const_value: Option<&'v Value>,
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
    rare: Option<Box<RareKeywords<'v>>>,
}

/// What the rarely used keywords have built so far.
#[derive(Default)]
struct RareKeywords<'v> {
    min_length: Option<BoundCardinality>,
    max_length: Option<BoundCardinality>,
    encoded_content: Option<EncodedContent>,
    distinctness: Distinctness,
    min_items: Option<BoundCardinality>,
    max_items: Option<BoundCardinality>,
    contains_schema: Option<Schema>,
    min_contains: Option<BoundCardinality>,
    max_contains: Option<BoundCardinality>,
    item_prefix: Option<Vec<Schema>>,
    additional_items: Option<&'v Value>,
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
enum Reading<'v> {
    Nothing,
    AllOf(std::slice::Iter<'v, Value>),
    AnyOf {
        rest: std::slice::Iter<'v, Value>,
        branches: Vec<Schema>,
    },
    OneOf {
        rest: std::slice::Iter<'v, Value>,
        branches: Vec<Schema>,
    },
    Items,
    /// A tuple's per-index schemas.
    Prefix {
        rest: std::slice::Iter<'v, Value>,
        prefix: Vec<Schema>,
    },
    Contains,
    Properties {
        rest: serde_json::map::Iter<'v>,
        /// The key whose schema is being parsed.
        key: &'v str,
    },
    PatternProperties {
        rest: serde_json::map::Iter<'v>,
        /// The pattern whose schema is being parsed.
        pattern: Arc<str>,
    },
    PropertyNames,
    AdditionalProperties,
    If,
    Then,
    Else,
    Dependencies {
        rest: std::vec::IntoIter<(&'v String, &'v Value)>,
        /// The key whose schema-form dependency is being parsed.
        key: &'v str,
    },
    DependentSchemas {
        rest: serde_json::map::Iter<'v>,
        /// The key whose dependency is being parsed.
        key: &'v str,
    },
    /// The body of a `not` directly under a `not`.
    DoubleNegation,
    Not,
    /// The tail of a tuple, read once every keyword is.
    AdditionalItems,
}

impl<'v> Keywords<'v> {
    fn new(map: &'v Map<String, Value>) -> Self {
        Self {
            map,
            entries: map.iter(),
            reading: Reading::Nothing,
            type_set: None,
            enum_values: None,
            const_value: None,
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
        let mut encoded_contents = Vec::new();
        if let Some(rare) = &mut self.rare {
            encoded_contents.extend(rare.encoded_content.take());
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
            || !encoded_contents.is_empty()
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
                encoded_contents,
                excluded: Vec::new(),
            };
            self.parts
                .push((PartKind::String, string_keywords_schema(leaf, ctx)));
        }
    }

    /// The `additionalItems` schema, where a tuple makes it live.
    fn tuple_tail(&self, draft: Draft) -> Option<&'v Value> {
        let rare = self.rare.as_deref()?;
        rare.additional_items.filter(|_| {
            keywords::is_read("additionalItems", draft)
                && keywords::has_what_it_needs("additionalItems", self.map)
        })
    }

    /// Read on until a subschema is to parse or a keyword keeps the document raw, both `Some`;
    /// `None` once every keyword is read. `parsed` is the result of the subschema the previous
    /// step asked for.
    fn read<'a: 'v>(
        &mut self,
        parsed: Option<Parsed>,
        scope: &Scope<'a>,
        ctx: &CanonicalizationContext,
        state: &mut ParseState<'a, '_>,
        written: &mut WrittenSchemasEnd<'v>,
        call_stack_levels: u8,
    ) -> Result<Option<Step<'v, 'a>>, CanonicalizationError> {
        let keywords = self;
        let map = keywords.map;
        // Every keyword passes a declined subschema on.
        let mut parsed = match parsed {
            Some(Parsed(None)) => return Ok(Some(Step::Done(None))),
            Some(Parsed(Some(schema))) => Some(schema),
            None => None,
        };
        if matches!(keywords.reading, Reading::AdditionalItems) {
            keywords.rare.get_or_insert_default().tail = Some(take_parsed(&mut parsed));
            return Ok(None);
        }
        // The subschema the keyword being read parses next.
        let mut upcoming: Option<&'v Value> = None;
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
                        state.keep_next_parts = KeepParts::Yes;
                        upcoming = Some(branch);
                        continue 'keywords;
                    }
                }
                Reading::AnyOf { rest, branches } => {
                    branches.extend(parsed.take());
                    if let Some(branch) = rest.next() {
                        let explains = state.explaining.remove(&address(branch));
                        state.keep_next_parts = if explains {
                            KeepParts::Yes
                        } else {
                            KeepParts::UnlessSplit
                        };
                        upcoming = Some(branch);
                        continue 'keywords;
                    }
                    let branches = std::mem::take(branches);
                    state.note_union_branches(map, PartKind::AnyOf, &branches, scope);
                    keywords
                        .parts
                        .push((PartKind::AnyOf, algebra::union(branches, ctx)));
                }
                Reading::OneOf { rest, branches } => {
                    branches.extend(parsed.take());
                    if let Some(branch) = rest.next() {
                        state.keep_next_parts = KeepParts::UnlessSplit;
                        upcoming = Some(branch);
                        continue 'keywords;
                    }
                    let branches = std::mem::take(branches);
                    state.note_union_branches(map, PartKind::OneOf, &branches, scope);
                    match algebra::one_of(
                        branches,
                        &state.definitions,
                        &state.assumptions.finished,
                        &mut state.facts.pending_choices,
                        ctx,
                    ) {
                        Some(schema) => keywords.parts.push((PartKind::OneOf, schema)),
                        None => return Ok(Some(Step::Done(None))),
                    }
                }
                Reading::Items => keywords.items = Some(take_parsed(&mut parsed)),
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
                        Some(take_parsed(&mut parsed));
                }
                Reading::Properties { rest, key } => {
                    if let Some(schema) = parsed.take() {
                        keywords.properties.insert(Arc::from(*key), schema);
                    }
                    if let Some((next, value)) = rest.next() {
                        *key = next;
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
                        *pattern = Arc::from(next.as_str());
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
                        Some(take_parsed(&mut parsed));
                }
                // A schema accepting everything says nothing about a key, so `true`/`{}` leaves no
                // trace; one accepting nothing forbids the unmatched keys, which the key constraint
                // holds; anything in between exempts the named keys and constrains the rest.
                Reading::AdditionalProperties => {
                    let schema = take_parsed(&mut parsed);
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
                    keywords.rare.get_or_insert_default().if_schema =
                        Some(take_parsed(&mut parsed));
                }
                Reading::Then => {
                    keywords.rare.get_or_insert_default().then_schema =
                        Some(take_parsed(&mut parsed));
                }
                Reading::Else => {
                    keywords.rare.get_or_insert_default().else_schema =
                        Some(take_parsed(&mut parsed));
                }
                Reading::Dependencies { rest, key } => {
                    if let Some(schema) = parsed.take() {
                        keywords
                            .parts
                            .push((PartKind::Dependencies, schema_dependency(key, schema, ctx)));
                    }
                    for (next, entry) in rest.by_ref() {
                        match entry {
                            Value::Array(names) if names.iter().all(Value::is_string) => {
                                keywords.parts.push((
                                    PartKind::Dependencies,
                                    required_dependency(next, names, ctx),
                                ));
                            }
                            value @ (Value::Object(_) | Value::Bool(_)) => {
                                *key = next;
                                upcoming = Some(value);
                                continue 'keywords;
                            }
                            Value::Null | Value::Number(_) | Value::String(_) | Value::Array(_) => {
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
                        match entry {
                            value @ (Value::Object(_) | Value::Bool(_)) => {
                                *key = next;
                                upcoming = Some(value);
                                continue 'keywords;
                            }
                            Value::Null | Value::Number(_) | Value::String(_) | Value::Array(_) => {
                                return Ok(Some(Step::Done(None)))
                            }
                        }
                    }
                }
                Reading::DoubleNegation => {
                    let body = take_parsed(&mut parsed);
                    state.note_cancelled_negation(&map["not"], &body, scope, ctx);
                    keywords.parts.push((PartKind::Not, body));
                }
                // The negation of the `not` body, when the IR can express it; an inexpressible
                // negation keeps the whole document raw.
                Reading::Not => {
                    let child = take_parsed(&mut parsed);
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
            match (key.as_str(), entry) {
                ("$schema", Value::String(_)) => {
                    state.facts.reads_another_draft |= scope.reads_another_draft();
                    state.facts.reads_draft4_under_a_later_draft |=
                        scope.is_draft4_under_a_later_document();
                }
                // A dynamic anchor names a resource for a later `$dynamicRef`; it accepts every value.
                // Matched against its declared value shape, so a mistyped one still keeps the doc raw.
                // A string `$recursiveRef` or `$recursiveAnchor` only reaches this loop under a draft whose
                // validator never compiles it (2019-09 consumes the reference above and takes a boolean
                // anchor), so it asserts nothing.
                (
                    "$id" | "id" | "$anchor" | "$dynamicAnchor" | "$recursiveRef"
                    | "$recursiveAnchor",
                    Value::String(_),
                )
                | ("$recursiveAnchor", Value::Bool(_))
                | ("$defs" | "definitions", Value::Object(_)) => {}
                ("allOf", Value::Array(branches)) => {
                    keywords.reading = Reading::AllOf(branches.iter());
                }
                ("anyOf", Value::Array(items)) => {
                    keywords.reading = Reading::AnyOf {
                        rest: items.iter(),
                        branches: Vec::new(),
                    };
                }
                ("oneOf", Value::Array(items)) => {
                    keywords.reading = Reading::OneOf {
                        rest: items.iter(),
                        branches: Vec::new(),
                    };
                }
                ("type", value) => match parse_type_set(value) {
                    Some(set) => keywords.type_set = Some(set),
                    None => return Ok(Some(Step::Done(None))),
                },
                // A `const`/`enum` number too large to expand into a plain decimal has no
                // exact runtime comparison, so such a document stays raw. Only `arbitrary-precision`
                // reaches this: the cap is a million digits, past every other build's numeric range.
                ("enum", Value::Array(values)) if scope.draft().is_known_keyword("enum") => {
                    if !values.iter().all(nested_numbers_are_plain_decimals) {
                        return Ok(Some(Step::Done(None)));
                    }
                    keywords.enum_values = Some(values);
                }
                ("const", value) if scope.draft().is_known_keyword("const") => {
                    if !nested_numbers_are_plain_decimals(value) {
                        return Ok(Some(Step::Done(None)));
                    }
                    keywords.const_value = Some(value);
                }
                // In the default build a length bound past `u64` has no modeled form; keep the document raw.
                ("minLength", Value::Number(number))
                    if scope.draft().is_known_keyword("minLength") =>
                {
                    match BoundCardinality::from_number(number) {
                        Some(bound) => {
                            keywords.rare.get_or_insert_default().min_length = Some(bound);
                        }
                        None => return Ok(Some(Step::Done(None))),
                    }
                }
                ("maxLength", Value::Number(number))
                    if scope.draft().is_known_keyword("maxLength") =>
                {
                    match BoundCardinality::from_number(number) {
                        Some(bound) => {
                            keywords.rare.get_or_insert_default().max_length = Some(bound);
                        }
                        None => return Ok(Some(Step::Done(None))),
                    }
                }
                ("uniqueItems", Value::Bool(flag))
                    if scope.draft().is_known_keyword("uniqueItems") =>
                {
                    keywords.rare.get_or_insert_default().distinctness = if *flag {
                        Distinctness::AllDistinct
                    } else {
                        Distinctness::Unconstrained
                    };
                }
                ("minItems", Value::Number(number))
                    if scope.draft().is_known_keyword("minItems") =>
                {
                    match BoundCardinality::from_number(number) {
                        Some(bound) => {
                            keywords.rare.get_or_insert_default().min_items = Some(bound);
                        }
                        None => return Ok(Some(Step::Done(None))),
                    }
                }
                ("maxItems", Value::Number(number))
                    if scope.draft().is_known_keyword("maxItems") =>
                {
                    match BoundCardinality::from_number(number) {
                        Some(bound) => {
                            keywords.rare.get_or_insert_default().max_items = Some(bound);
                        }
                        None => return Ok(Some(Step::Done(None))),
                    }
                }
                // The uniform schema form constrains every element.
                ("items", value @ (Value::Object(_) | Value::Bool(_)))
                    if scope.draft().is_known_keyword("items") =>
                {
                    keywords.reading = Reading::Items;
                    upcoming = Some(value);
                }
                // The 2020-12 tuple: each element matches the schema at its index.
                ("prefixItems", Value::Array(schemas))
                    if scope.draft().is_known_keyword("prefixItems") =>
                {
                    keywords.reading = Reading::Prefix {
                        rest: schemas.iter(),
                        prefix: Vec::with_capacity(schemas.len()),
                    };
                }
                // Array-form `items` is the tuple in 2019-09 and earlier; 2020-12 names it `prefixItems`.
                ("items", Value::Array(schemas))
                    if !keywords::tuple_is_prefix_items(scope.draft()) =>
                {
                    keywords.reading = Reading::Prefix {
                        rest: schemas.iter(),
                        prefix: Vec::with_capacity(schemas.len()),
                    };
                }
                // `additionalItems` constrains the elements beyond an array-form `items` tuple, and is
                // inert when `items` is a schema or absent. Its value is held raw and parsed only once
                // a tuple makes it live. 2020-12 names the tuple `prefixItems`, which this keyword
                // never tails, and an array-form `items` there keeps the document raw.
                ("additionalItems", value @ (Value::Object(_) | Value::Bool(_))) => {
                    keywords.rare.get_or_insert_default().additional_items = Some(value);
                }
                ("contains", value @ (Value::Object(_) | Value::Bool(_)))
                    if scope.draft().is_known_keyword("contains") =>
                {
                    keywords.reading = Reading::Contains;
                    upcoming = Some(value);
                }
                ("minContains", Value::Number(number))
                    if scope.draft().is_known_keyword("minContains") =>
                {
                    match BoundCardinality::from_number(number) {
                        Some(bound) => {
                            keywords.rare.get_or_insert_default().min_contains = Some(bound);
                        }
                        None => return Ok(Some(Step::Done(None))),
                    }
                }
                ("maxContains", Value::Number(number))
                    if scope.draft().is_known_keyword("maxContains") =>
                {
                    match BoundCardinality::from_number(number) {
                        Some(bound) => {
                            keywords.rare.get_or_insert_default().max_contains = Some(bound);
                        }
                        None => return Ok(Some(Step::Done(None))),
                    }
                }
                ("required", Value::Array(names))
                    if scope.draft().is_known_keyword("required")
                        && names.iter().all(Value::is_string) =>
                {
                    keywords
                        .required
                        .extend(names.iter().filter_map(Value::as_str).map(Arc::from));
                }
                ("properties", Value::Object(entries))
                    if scope.draft().is_known_keyword("properties") =>
                {
                    keywords.reading = Reading::Properties {
                        rest: entries.iter(),
                        key: "",
                    };
                }
                ("patternProperties", Value::Object(entries))
                    if scope.draft().is_known_keyword("patternProperties") =>
                {
                    keywords.reading = Reading::PatternProperties {
                        rest: entries.iter(),
                        pattern: Arc::from(""),
                    };
                }
                ("propertyNames", value) if scope.draft().is_known_keyword("propertyNames") => {
                    keywords.reading = Reading::PropertyNames;
                    upcoming = Some(value);
                }
                ("additionalProperties", value @ (Value::Object(_) | Value::Bool(_)))
                    if scope.draft().is_known_keyword("additionalProperties") =>
                {
                    keywords.reading = Reading::AdditionalProperties;
                    upcoming = Some(value);
                }
                ("minProperties", Value::Number(number))
                    if scope.draft().is_known_keyword("minProperties") =>
                {
                    match BoundCardinality::from_number(number) {
                        Some(bound) => {
                            keywords.rare.get_or_insert_default().min_properties = Some(bound);
                        }
                        None => return Ok(Some(Step::Done(None))),
                    }
                }
                ("maxProperties", Value::Number(number))
                    if scope.draft().is_known_keyword("maxProperties") =>
                {
                    match BoundCardinality::from_number(number) {
                        Some(bound) => {
                            keywords.rare.get_or_insert_default().max_properties = Some(bound);
                        }
                        None => return Ok(Some(Step::Done(None))),
                    }
                }
                ("pattern", Value::String(text)) if scope.draft().is_known_keyword("pattern") => {
                    let pattern: Arc<str> = Arc::from(text.as_str());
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
                ("format", Value::String(name)) if scope.draft().is_known_keyword("format") => {
                    let custom = ctx.custom_format(name);
                    if scope.dialect.asserts_formats && custom == Some(CheckedValues::Numbers) {
                        if may_be_number(map) {
                            return Ok(Some(Step::Done(None)));
                        }
                    } else if scope.dialect.asserts_formats {
                        // Where the document's draft asserts the same check under that name, the
                        // keyword is written as it is. Where it does not, the string is written as
                        // a resource of a draft that asserts formats by itself.
                        let writable =
                            matches!(scope.draft(), Draft::Draft4 | Draft::Draft6 | Draft::Draft7)
                                || (scope.document.asserts_formats
                                    && (custom.is_some()
                                        || is_one_format(
                                            name,
                                            scope.draft(),
                                            scope.document.draft,
                                        )));
                        if scope.reads_another_draft() && !writable {
                            return Ok(Some(Step::Done(None)));
                        }
                        keywords.formats.push(if custom.is_some() {
                            StringFormat::Custom(Arc::from(name.as_str()))
                        } else {
                            StringFormat::from_name(scope.draft(), name)
                        });
                    }
                }
                // `contentEncoding`/`contentMediaType`/`contentSchema` are annotations from 2019-09 on -
                // no draft asserts them there, so they leave no trace in the IR.
                ("contentEncoding" | "contentMediaType" | "contentSchema", _)
                    if matches!(
                        scope.draft(),
                        Draft::Draft201909 | Draft::Draft202012 | Draft::Unknown
                    ) => {}
                ("contentMediaType", Value::String(media_type))
                    if scope.draft() == Draft::Draft7 =>
                {
                    let media_type = Arc::from(media_type.as_str());
                    match map.get("contentEncoding") {
                        None => keywords.content_media_types.push(media_type),
                        // Side by side, the media type is that of the decoded string.
                        Some(Value::String(encoding)) => {
                            keywords.rare.get_or_insert_default().encoded_content =
                                Some(EncodedContent {
                                    encoding: Arc::from(encoding.as_str()),
                                    media_type,
                                });
                        }
                        Some(_) => return Ok(Some(Step::Done(None))),
                    }
                }
                ("contentEncoding", Value::String(encoding)) if scope.draft() == Draft::Draft7 => {
                    // Beside `contentMediaType` the two are read together, there.
                    if !map.contains_key("contentMediaType") {
                        keywords
                            .content_encodings
                            .push(Arc::from(encoding.as_str()));
                    }
                }
                // A divisor with no `f64` form, which the validator drops, keeps the document raw.
                ("multipleOf", Value::Number(number))
                    if scope.draft().is_known_keyword("multipleOf") =>
                {
                    match BoundRational::new(number) {
                        Some(step) => {
                            keywords.rare.get_or_insert_default().multiple_of = Divisors::one(step);
                        }
                        None => return Ok(Some(Step::Done(None))),
                    }
                }
                ("minimum", Value::Number(number)) if scope.draft().is_known_keyword("minimum") => {
                    keywords.real_minimum =
                        tighter_real(keywords.real_minimum.take(), number, true, Side::Lower);
                }
                ("maximum", Value::Number(number)) if scope.draft().is_known_keyword("maximum") => {
                    keywords.real_maximum =
                        tighter_real(keywords.real_maximum.take(), number, true, Side::Upper);
                }
                // Draft 6+ writes an exclusive bound as its own numeric keyword.
                ("exclusiveMinimum", Value::Number(number))
                    if !matches!(scope.draft(), Draft::Draft4)
                        && scope.draft().is_known_keyword("exclusiveMinimum") =>
                {
                    keywords.real_minimum =
                        tighter_real(keywords.real_minimum.take(), number, false, Side::Lower);
                }
                ("exclusiveMaximum", Value::Number(number))
                    if !matches!(scope.draft(), Draft::Draft4)
                        && scope.draft().is_known_keyword("exclusiveMaximum") =>
                {
                    keywords.real_maximum =
                        tighter_real(keywords.real_maximum.take(), number, false, Side::Upper);
                }
                ("exclusiveMinimum", Value::Bool(flag))
                    if matches!(scope.draft(), Draft::Draft4) =>
                {
                    keywords
                        .rare
                        .get_or_insert_default()
                        .draft4_exclusive_minimum = *flag;
                }
                ("exclusiveMaximum", Value::Bool(flag))
                    if matches!(scope.draft(), Draft::Draft4) =>
                {
                    keywords
                        .rare
                        .get_or_insert_default()
                        .draft4_exclusive_maximum = *flag;
                }
                ("if", value) if scope.draft().is_known_keyword("if") => {
                    keywords.reading = Reading::If;
                    upcoming = Some(value);
                }
                ("then", value) if scope.draft().is_known_keyword("then") => {
                    keywords.reading = Reading::Then;
                    upcoming = Some(value);
                }
                ("else", value) if scope.draft().is_known_keyword("else") => {
                    keywords.reading = Reading::Else;
                    upcoming = Some(value);
                }
                // Property dependencies: each key, when held by an object, requires its
                // consequent - more required keys in the array form, a whole-value schema in the
                // schema form. Every draft validates `dependencies`, 2019-09 onward also under its
                // split keywords.
                ("dependencies", Value::Object(entries)) => {
                    keywords.reading = Reading::Dependencies {
                        rest: linked_order(entries).into_iter(),
                        key: "",
                    };
                }
                ("dependentRequired", Value::Object(entries))
                    if scope.draft().is_known_keyword("dependentRequired") =>
                {
                    for (key, entry) in linked_order(entries) {
                        match entry {
                            Value::Array(names) if names.iter().all(Value::is_string) => {
                                keywords.parts.push((
                                    PartKind::DependentRequired,
                                    required_dependency(key, names, ctx),
                                ));
                            }
                            Value::Null
                            | Value::Bool(_)
                            | Value::Number(_)
                            | Value::String(_)
                            | Value::Array(_)
                            | Value::Object(_) => return Ok(Some(Step::Done(None))),
                        }
                    }
                }
                ("dependentSchemas", Value::Object(entries))
                    if scope.draft().is_known_keyword("dependentSchemas") =>
                {
                    keywords.reading = Reading::DependentSchemas {
                        rest: entries.iter(),
                        key: "",
                    };
                }
                // Cancel a syntactic double negation before parsing its body, so the body is never
                // negated twice through the combinators.
                ("not", Value::Object(inner))
                    if scope.draft().is_known_keyword("not")
                        && inner.len() == 1
                        && inner.contains_key("not") =>
                {
                    let body = inner
                        .get("not")
                        .expect("the double-negation guard found its body");
                    keywords.reading = Reading::DoubleNegation;
                    upcoming = Some(body);
                }
                ("not", value) if scope.draft().is_known_keyword("not") => {
                    keywords.reading = Reading::Not;
                    upcoming = Some(value);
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
        value: &Value,
        keep: KeepParts,
        scope: &Scope<'_>,
        ctx: &CanonicalizationContext,
        state: &mut ParseState<'_, '_>,
    ) -> Option<Schema> {
        let recording = state.recording == Recording::Record;
        let Keywords {
            map,
            entries: _,
            reading: _,
            type_set,
            enum_values,
            const_value,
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
            encoded_content: _,
            distinctness,
            mut min_items,
            max_items,
            contains_schema,
            min_contains,
            max_contains,
            item_prefix,
            additional_items: _,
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
            Some(prefix) if !keywords::tuple_is_prefix_items(scope.draft()) => {
                (prefix, additional_items)
            }
            Some(prefix) => {
                debug_assert!(
                !matches!(map.get("items"), Some(Value::Array(_))),
                "a prefix named `prefixItems` leaves no array-form `items` for `additionalItems` to tail"
            );
                (prefix, items)
            }
            None => {
                debug_assert!(
                    !matches!(map.get("items"), Some(Value::Array(_))),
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
                        encoded_contents: Vec::new(),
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
            // A `$ref` target outside the meta-schema's reach can repeat a name.
            required.sort();
            required.dedup();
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
        // What the number keywords beside `type: integer` accept without it.
        let mut number_beside_integer = None;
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
                if recording {
                    number_beside_integer =
                        Some(ctx.speculate(|| number_keywords_schema(leaf.clone(), ctx)));
                }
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

        let base = match (type_set, accepted_values(enum_values, const_value)) {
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
        let node = scope.reading(value);
        Some(combine_recorded(
            node,
            map,
            base,
            parts,
            number_beside_integer,
            keep,
            ctx,
            state,
        ))
    }
}

/// The schema a keyword being read waited for.
fn take_parsed(parsed: &mut Option<Schema>) -> Schema {
    parsed
        .take()
        .expect("a keyword being read has its subschema parsed")
}

fn boolean_schema(accepts: bool, state: &mut ParseState<'_, '_>) -> Schema {
    if accepts {
        return Schema::truthy();
    }
    if state.recording == Recording::Record {
        state.pending_reason = Some(RecordedReason::Literal);
    }
    Schema::falsy()
}

/// Whether reading the schema object `map` starts with its keywords: it has no reference, no
/// `unevaluated*` keyword, no `allOf` of conditionals pinning a key, which is rewritten first, and
/// no custom meta-schema, whose vocabularies are checked first.
fn starts_with_keywords(map: &Map<String, Value>) -> bool {
    map.iter().all(|(key, value)| match key.as_str() {
        "$ref" | "$dynamicRef" | "$recursiveRef" | "unevaluatedProperties" | "unevaluatedItems" => {
            false
        }
        "$schema" => value
            .as_str()
            .is_none_or(|uri| !matches!(Draft::from_schema_uri(uri), Draft::Unknown)),
        "allOf" => !value
            .as_array()
            .is_some_and(|branches| branches.iter().any(|branch| pinned_case(branch).is_some())),
        _ => true,
    })
}

/// Parse a subschema of the schema `scope` is at: on the call stack while
/// `call_stack_levels` are left and its reading starts with its keywords, else as a step for the
/// explicit stack.
fn subschema<'v, 'a: 'v>(
    value: &'v Value,
    scope: &Scope<'a>,
    ctx: &CanonicalizationContext,
    state: &mut ParseState<'a, '_>,
    written: &mut WrittenSchemasEnd<'v>,
    call_stack_levels: u8,
) -> Result<Subschema<'v, 'a>, CanonicalizationError> {
    let scope = scope.descend_into(value)?;
    if scope.reads_another_draft() {
        state.facts.reads_another_draft = true;
        state.facts.reads_draft4_under_a_later_draft |= scope.is_draft4_under_a_later_document();
        if matches!(scope.draft(), Draft::Unknown) {
            ctx.note_declined(address(value));
            state.note_parsed_node(scope.reading(value), None);
            return Ok(Subschema::Parsed(None));
        }
    }
    let parsed = match (call_stack_levels.checked_sub(1), value) {
        (Some(_), Value::Bool(accepts)) => {
            state.keep_next_parts = KeepParts::No;
            Some(boolean_schema(*accepts, state))
        }
        (Some(call_stack_levels), Value::Object(map)) if starts_with_keywords(map) => {
            let keep = state.take_keep_parts();
            let mut keywords = Keywords::new(map);
            match keywords.read(None, &scope, ctx, state, written, call_stack_levels)? {
                None => keywords.combine(value, keep, &scope, ctx, state),
                Some(Step::Done(parsed)) => parsed,
                Some(step @ (Step::Parse(_) | Step::ParseBelow(_))) => {
                    let waiting = PendingSchema {
                        value,
                        scope,
                        recorded: Recorded::AsSubschema,
                        keep,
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
            Value::Null
            | Value::Bool(_)
            | Value::Number(_)
            | Value::String(_)
            | Value::Array(_)
            | Value::Object(_),
        ) => {
            return Ok(Subschema::Waits(Step::Parse(PendingSchema::new(
                value,
                scope,
                Recorded::AsSubschema,
            ))))
        }
    };
    if parsed.is_none() {
        ctx.note_declined(address(value));
        state.note_unfinished(value, &scope);
    }
    state.note_parsed_node(scope.reading(value), parsed.as_ref());
    Ok(Subschema::Parsed(parsed))
}

impl<'v, 'a: 'v> PendingSchema<'v, 'a> {
    fn new(value: &'v Value, scope: Scope<'a>, recorded: Recorded) -> Self {
        Self {
            value,
            scope,
            recorded,
            keep: KeepParts::No,
            stage: Stage::Start,
        }
    }

    fn map(&self) -> &'v Map<String, Value> {
        self.value
            .as_object()
            .expect("only a schema object is read past its start")
    }

    /// Record the finished parse where nobody else does.
    fn record(
        &self,
        parsed: Option<&Schema>,
        ctx: &CanonicalizationContext,
        state: &mut ParseState<'a, '_>,
    ) {
        if parsed.is_none() {
            state.note_unfinished(self.value, &self.scope);
        }
        match self.recorded {
            Recorded::AsSubschema => {
                if parsed.is_none() {
                    ctx.note_declined(address(self.value));
                }
                state.note_parsed_node(self.scope.reading(self.value), parsed);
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
        state: &mut ParseState<'a, '_>,
        written: &mut WrittenSchemasEnd<'v>,
        call_stack_levels: u8,
    ) -> Result<Step<'v, 'a>, CanonicalizationError> {
        match &self.stage {
            Stage::Start => self.start(ctx, state, written, call_stack_levels),
            Stage::Rewrite { .. } => {
                let Parsed(parsed) = parsed.expect("the rewrite is parsed");
                Ok(self.finish_rewrite(parsed, ctx, state))
            }
            Stage::References(_) => self.resolve_references(parsed, ctx, state, written),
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
        state: &mut ParseState<'a, '_>,
        written: &mut WrittenSchemasEnd<'v>,
        call_stack_levels: u8,
    ) -> Result<Step<'v, 'a>, CanonicalizationError> {
        self.keep = state.take_keep_parts();
        // A root or reference target may inherit a custom vocabulary from its resource without
        // carrying `$schema` itself. An ordinary inline subschema can change vocabularies only by
        // declaring its own dialect.
        let may_have_custom_vocabularies =
            matches!(self.recorded, Recorded::ByCaller) || self.value.get("$schema").is_some();
        if may_have_custom_vocabularies && !self.scope.has_default_vocabularies(self.value) {
            return Ok(Step::Done(None));
        }
        let map = match self.value {
            Value::Bool(accepts) => return Ok(Step::Done(Some(boolean_schema(*accepts, state)))),
            Value::Object(map) => map,
            // Not a schema document; the root is rejected earlier, a nested one keeps the document raw.
            Value::Null | Value::Number(_) | Value::String(_) | Value::Array(_) => {
                return Ok(Step::Done(None))
            }
        };

        // Runs before the `$ref` split below, which would hide a `$ref` from the applicator check.
        if has_unevaluated(map, self.scope.draft()) {
            // A rewrite copies referenced bodies in place, so a node reaching itself through a
            // reference is inside its own rewrite and would be rewritten without end.
            if state.rewriting.iter().flatten().any(|outer| outer == map) {
                return Ok(Step::Done(None));
            }
            let Some(degraded) = degrade_unevaluated(map, ctx, &self.scope)? else {
                return Ok(Step::Done(None));
            };
            return Ok(self.parse_rewrite(degraded, ctx, state, written));
        }

        // A node inside its own rewrite is read as written, or it would be rewritten without end.
        if !state.rewriting.iter().flatten().any(|outer| outer == map) {
            if let Some(split) = split_on_discriminating_key(map, &self.scope, ctx) {
                let split = Rewrite {
                    schema: split,
                    is_split: true,
                };
                return Ok(self.parse_rewrite(split, ctx, state, written));
            }
        }

        // An untracked attempt stops before resolving a dynamic reference. Re-running it with the
        // scope tracked gives every reachable target the environment-specialized key it requires.
        let has_dynamic_reference = has_dynamic_reference(map, self.scope.draft());
        if !state.dynamic_scope.is_tracked() && has_dynamic_reference {
            state.dynamic_scope.request_tracking();
            return Ok(Step::Done(None));
        }

        if has_dynamic_reference
            || ReferenceKeyword::Ref
                .read(map, self.scope.draft())
                .is_some()
        {
            self.stage = Stage::References(References {
                next: 0,
                resolved: Vec::new(),
                awaited: None,
            });
            return self.resolve_references(None, ctx, state, written);
        }

        // On the call stack until a subschema makes this schema wait.
        let mut keywords = Keywords::new(map);
        Ok(
            match keywords.read(None, &self.scope, ctx, state, written, call_stack_levels)? {
                Some(step @ (Step::Parse(_) | Step::ParseBelow(_))) => {
                    self.stage = Stage::Keywords(Box::new(keywords));
                    step
                }
                Some(step @ Step::Done(_)) => step,
                None => {
                    Step::Done(keywords.combine(self.value, self.keep, &self.scope, ctx, state))
                }
            },
        )
    }

    fn parse_rewrite(
        &mut self,
        rewrite: Rewrite,
        ctx: &CanonicalizationContext,
        state: &mut ParseState<'a, '_>,
        written: &mut WrittenSchemasEnd<'v>,
    ) -> Step<'v, 'a> {
        state.keep_next_parts = if rewrite.is_split && self.keep == KeepParts::UnlessSplit {
            KeepParts::No
        } else {
            self.keep
        };
        // Only a node inside another rewrite is kept: the outermost one is seen again one level
        // down, and most documents nest no rewrites.
        let nested = !state.rewriting.is_empty();
        state.rewriting.push(nested.then(|| self.map().clone()));
        let rewritten = written.keep(rewrite.schema);
        let alternatives = rewritten["anyOf"]
            .as_array()
            .filter(|_| rewrite.is_split)
            .map_or(&[][..], Vec::as_slice);
        if state.recording == Recording::Record {
            // Only what `unevaluated*` leaves differs between the alternatives.
            let varies = varying_parts(self.map(), self.scope.draft())
                .next()
                .is_some();
            let explaining = if varies { alternatives.len() } else { 1 };
            state
                .explaining
                .extend(alternatives.iter().take(explaining).map(address));
        }
        self.stage = Stage::Rewrite {
            rewritten,
            alternatives,
            declined: ctx.enter_rewritten(),
        };
        Step::Parse(PendingSchema::new(
            rewritten,
            self.scope.clone(),
            Recorded::ByCaller,
        ))
    }

    fn finish_rewrite(
        &mut self,
        parsed: Option<Schema>,
        ctx: &CanonicalizationContext,
        state: &mut ParseState<'a, '_>,
    ) -> Step<'v, 'a> {
        let Stage::Rewrite {
            rewritten,
            alternatives,
            declined,
        } = std::mem::replace(&mut self.stage, Stage::Finished)
        else {
            unreachable!("only a schema waiting for its rewrite finishes one")
        };
        ctx.leave_rewritten(declined);
        if state.recording == Recording::Record {
            state.notes.note_copied(address(self.value), &self.scope);
            let rewritten_reading = self.scope.reading(rewritten);
            let reading = self.scope.reading(self.value);
            state.move_recorded(rewritten_reading, reading);
            // A node is noted after everything inside it, so its entry is the last one.
            if let Some((node, _)) = state.notes.with_reference.last_mut() {
                if *node == rewritten_reading {
                    *node = reading;
                }
            }
            match &parsed {
                Some(result) if !alternatives.is_empty() => {
                    state.record_split(self.value, alternatives, result, &self.scope, ctx);
                }
                _ => state.move_branches(
                    rewritten.get("allOf"),
                    self.map().get("allOf"),
                    &self.scope,
                ),
            }
        }
        state.rewriting.pop();
        Step::Done(parsed)
    }

    fn resolve_references(
        &mut self,
        parsed: Option<Parsed>,
        ctx: &CanonicalizationContext,
        state: &mut ParseState<'a, '_>,
        written: &mut WrittenSchemasEnd<'v>,
    ) -> Result<Step<'v, 'a>, CanonicalizationError> {
        let recording = state.recording == Recording::Record;
        let map = self.map();
        let Stage::References(references) = &mut self.stage else {
            unreachable!("only a schema resolving its references gets here")
        };
        if let Some(definition) = references.awaited.take() {
            let Parsed(parsed) = parsed.expect("the awaited definition is parsed");
            if !finish_definition(&definition.key, definition.target, parsed, ctx, state) {
                return Ok(Step::Done(None));
            }
            references
                .resolved
                .push((definition.keyword, reference_schema(definition.key, state)));
        }
        // The reference keywords are independent and may be written together, so each contributes a
        // part of its own.
        while let Some(&keyword) = ReferenceKeyword::ALL.get(references.next) {
            references.next += 1;
            let Some(reference) = keyword.read(map, self.scope.draft()) else {
                continue;
            };
            debug_assert!(
                keyword == ReferenceKeyword::Ref || state.dynamic_scope.is_tracked(),
                "a dynamic or recursive reference is only resolved with the dynamic scope tracked"
            );
            let resolved = match keyword {
                ReferenceKeyword::Ref => resolve_reference(reference, &self.scope, state)?,
                ReferenceKeyword::DynamicRef => {
                    resolve_dynamic_reference(reference, &self.scope, state)?
                }
                // 2019-09 constrains the value to `#`, and the empty reference resolves to the same
                // schema; anything else is not a recursive reference.
                ReferenceKeyword::RecursiveRef if matches!(reference, "" | "#") => {
                    resolve_recursive_reference(&self.scope, state)?
                }
                ReferenceKeyword::RecursiveRef => return Ok(Step::Done(None)),
            };
            match resolved {
                ResolvedReference::Resolved(Some(schema)) => {
                    references.resolved.push((keyword, schema));
                }
                ResolvedReference::Resolved(None) => return Ok(Step::Done(None)),
                ResolvedReference::Unparsed { key, target, scope } => {
                    state.open_schema(Purpose::Definition(Arc::clone(&key)), target, &scope, ctx);
                    references.awaited = Some(AwaitedDefinition {
                        keyword,
                        key,
                        target,
                    });
                    return Ok(Step::Parse(PendingSchema::new(
                        target,
                        scope,
                        Recorded::ByCaller,
                    )));
                }
            }
        }
        let resolved = std::mem::take(&mut references.resolved);
        let mut sides = Vec::new();
        if recording && resolved.len() > 1 {
            sides.extend(
                resolved
                    .iter()
                    .map(|(keyword, schema)| (PartKind::OneReference(*keyword), schema.clone())),
            );
        }
        let combined = combine_references(resolved.into_iter().map(|(_, schema)| schema), ctx)
            .expect("a schema resolving references has a reference keyword");
        if recording {
            sides.insert(0, (PartKind::Reference, combined.clone()));
        }
        if keywords::ref_replaces_siblings(map, self.scope.draft())
            || !ref_has_assertion_siblings(map, self.scope.draft())
        {
            // A single reference accepts exactly what its target does, so only the others have
            // sides to keep.
            let node = self.scope.reading(self.value);
            if sides.len() > 1 {
                state.record_reference_sides(node, map, sides, &combined, self.keep, ctx);
            } else if recording && matches!(combined.kind(), SchemaKind::False) {
                state.pending_reason = Some(RecordedReason::Empty(RecordedCause::family(
                    node,
                    PartKind::Reference,
                    combined.clone(),
                )));
            }
            self.stage = Stage::Finished;
            return Ok(Step::Done(Some(combined)));
        }
        let mut siblings = map.clone();
        for keyword in ReferenceKeyword::ALL {
            siblings.remove(keyword.name());
        }
        // The scope already entered this resource; a surviving relative identifier would shift
        // the base a second time when the clone re-enters below.
        siblings.remove("$id");
        siblings.remove("id");
        let siblings = written.keep(Value::Object(siblings));
        state.keep_next_parts = KeepParts::Yes;
        let scope = self.scope.beside_reference(siblings)?;
        self.stage = Stage::Siblings {
            combined,
            sides,
            siblings,
            declined: ctx.enter_rewritten(),
        };
        Ok(Step::Parse(PendingSchema::new(
            siblings,
            scope,
            Recorded::AsSubschema,
        )))
    }

    fn finish_siblings(
        &mut self,
        parsed: Option<Schema>,
        ctx: &CanonicalizationContext,
        state: &mut ParseState<'a, '_>,
    ) -> Step<'v, 'a> {
        let Stage::Siblings {
            combined,
            sides,
            siblings,
            declined,
        } = std::mem::replace(&mut self.stage, Stage::Finished)
        else {
            unreachable!("only a schema waiting for its sibling keywords finishes them")
        };
        ctx.leave_rewritten(declined);
        let Some(parsed) = parsed else {
            return Step::Done(None);
        };
        let result = algebra::intersect(combined, parsed, ctx);
        if state.recording == Recording::Record {
            state.notes.note_copied(address(self.value), &self.scope);
            state.record_reference_siblings(
                self.scope.reading(self.value),
                self.map(),
                siblings,
                sides,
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
        state: &mut ParseState<'a, '_>,
        written: &mut WrittenSchemasEnd<'v>,
        call_stack_levels: u8,
    ) -> Result<Step<'v, 'a>, CanonicalizationError> {
        let Stage::Keywords(keywords) = &mut self.stage else {
            unreachable!("only a schema reading its keywords gets here")
        };
        if let Some(step) =
            keywords.read(parsed, &self.scope, ctx, state, written, call_stack_levels)?
        {
            return Ok(step);
        }
        let Stage::Keywords(keywords) = std::mem::replace(&mut self.stage, Stage::Finished) else {
            unreachable!("only a schema reading its keywords combines them")
        };
        Ok(Step::Done(keywords.combine(
            self.value,
            self.keep,
            &self.scope,
            ctx,
            state,
        )))
    }
}

/// `combine` under `Record`: names why the first `False` was reached, and keeps the parts a caller
/// asked for. Takes every intersection the plain combination takes, so both parses spend the same
/// budget. `number_beside_integer` stands for the number part in the reasons, where a part that holds
/// `type: integer` as well would reject strings without naming `type`.
fn combine_recorded(
    node: NodeReading,
    map: &Map<String, Value>,
    base: Schema,
    parts: Vec<(PartKind, Schema)>,
    mut number_beside_integer: Option<Schema>,
    keep: KeepParts,
    ctx: &CanonicalizationContext,
    state: &mut ParseState<'_, '_>,
) -> Schema {
    let mut sides: Vec<(PartKind, Schema)> = Vec::with_capacity(parts.len() + 1);
    sides.push((PartKind::Base, base.clone()));
    let mut result = base;
    let mut attributed = matches!(result.kind(), SchemaKind::False);
    if attributed {
        state.pending_reason = Some(RecordedReason::Empty(RecordedCause::family(
            node,
            PartKind::Base,
            result.clone(),
        )));
    }
    for (kind, part) in parts {
        let side = number_beside_integer
            .take_if(|_| kind == PartKind::Number)
            .unwrap_or_else(|| part.clone());
        result = algebra::intersect(result, part, ctx);
        sides.push((kind, side));
        if !attributed && matches!(result.kind(), SchemaKind::False) {
            attributed = true;
            let reason = attribute(node, map, &sides, ctx, &state.kept());
            state.pending_reason = Some(reason);
        }
    }
    state.record_sides(node, sides, &result, keep);
    result
}

/// Why no value satisfies every one of `sides` together, on the node `map` read as `node`: the first
/// side accepting nothing by itself, else the first pair with nothing in common, else all of them
/// that apply to the types the others leave.
/// Several references are one side, unless they accept nothing together: each is a side then.
pub(crate) fn attribute(
    node: NodeReading,
    map: &Map<String, Value>,
    sides: &[(PartKind, Schema)],
    ctx: &CanonicalizationContext,
    kept: &Kept<'_>,
) -> RecordedReason {
    let branches = map.get("allOf").and_then(Value::as_array);
    let mut branch = 0;
    // The addresses of the branches that are one `if`/`then` pinning a key: an object holding other
    // constants under the keys satisfies them all.
    let mut pinned: AHashSet<usize> = AHashSet::default();
    let mut named: Vec<(&Schema, RecordedCause)> = Vec::with_capacity(sides.len());
    let takes_references_apart = matches!(
        sides,
        [(PartKind::Reference, together), (PartKind::OneReference(_), _), ..]
            if matches!(together.kind(), SchemaKind::False)
    );
    for (kind, schema) in sides {
        if matches!(kind, PartKind::OneReference(_)) != takes_references_apart {
            continue;
        }
        let cause = if *kind == PartKind::Branch {
            let element = &branches.expect("a branch part comes from `allOf`")[branch];
            branch += 1;
            if pinned_case(element).is_some() {
                pinned.insert(address(element));
            }
            let element = NodeReading {
                node: address(element),
                scope: node.scope,
            };
            RecordedCause::whole(element, schema.clone())
        } else {
            RecordedCause::family(node, *kind, schema.clone())
        };
        if matches!(schema.kind(), SchemaKind::False) {
            return RecordedReason::Empty(cause);
        }
        if !matches!(schema.kind(), SchemaKind::True) || kind.is_split() {
            named.push((schema, cause));
        }
    }
    // Pairs ending on the latest side first: at parse time that is the side the combination stopped
    // on.
    for later in (1..named.len()).rev() {
        for earlier in 0..later {
            let (first_schema, first_cause) = &named[earlier];
            let (second_schema, second_cause) = &named[later];
            if (pinned.contains(&first_cause.node.node) && pinned.contains(&second_cause.node.node))
                || !collides(first_schema, second_schema, ctx)
            {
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
    let mut causes: Vec<RecordedCause> = named.into_iter().map(|(_, cause)| cause).collect();
    let mut applies = applying(&causes, ctx).into_iter();
    causes.retain(|_| applies.next().expect("one answer per cause"));
    // A family may hold one side per key, as `dependentSchemas` does.
    causes.dedup_by_key(|cause| (cause.node, cause.kind));
    RecordedReason::Conflict(causes)
}

/// Whether each of `causes` applies to the values the others leave. One accepting every value of the
/// types, or every constant, that another leaves is no reason: `maxItems` beside `type: object`.
fn applying(causes: &[RecordedCause], ctx: &CanonicalizationContext) -> Vec<bool> {
    causes
        .iter()
        .map(|cause| {
            cause.kind.is_some_and(PartKind::is_split)
                || !causes.iter().any(|RecordedCause { schema: left, .. }| {
                    *left != cause.schema
                        && matches!(
                            left.kind(),
                            SchemaKind::MultiType(_) | SchemaKind::Const(_) | SchemaKind::Enum(_)
                        )
                        && ctx.speculate(|| {
                            algebra::intersect(left.clone(), cause.schema.clone(), ctx) == *left
                        })
                })
        })
        .collect()
}

/// A union only compared against other sides, branch by branch, which needs no normal form.
fn unmerged_union(schemas: Vec<Schema>) -> Schema {
    match AtLeastTwo::new(schemas) {
        Ok(branches) => Schema::new(SchemaKind::AnyOf(branches)),
        Err(mut single) => single.pop().expect("a union has a branch"),
    }
}

/// The parts of a schema object of `draft` that hold an `unevaluated*`, each with its kind once the
/// object is split.
fn varying_parts(
    map: &Map<String, Value>,
    draft: Draft,
) -> impl Iterator<Item = (PartKind, PartKind)> + '_ {
    [
        ("unevaluatedItems", PartKind::Array, PartKind::SplitArray),
        (
            "unevaluatedProperties",
            PartKind::Object,
            PartKind::SplitObject,
        ),
    ]
    .into_iter()
    .filter(move |(keyword, ..)| keywords::is_read(keyword, draft) && map.contains_key(*keyword))
    .map(|(_, part, split)| (part, split))
}

/// Whether no value satisfies both, decided as a side question the run never sees. Unions are
/// compared branch by branch, up to the first pair with a value in common.
fn collides(left: &Schema, right: &Schema, ctx: &CanonicalizationContext) -> bool {
    ctx.speculate(|| {
        union_branches(left).iter().all(|left| {
            union_branches(right).iter().all(|right| {
                matches!(
                    algebra::intersect(left.clone(), right.clone(), ctx).kind(),
                    SchemaKind::False
                )
            })
        })
    })
}

fn union_branches(schema: &Schema) -> &[Schema] {
    match schema.kind() {
        SchemaKind::AnyOf(branches) => branches.as_slice(),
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
        | SchemaKind::OneOf(_)
        | SchemaKind::Reference(_)
        | SchemaKind::True
        | SchemaKind::False
        | SchemaKind::Raw(_) => std::slice::from_ref(schema),
    }
}

/// One side of a colliding pair: what it accepts, how it is named, and the parts inside it when
/// `drill` may look.
struct Operand<'p> {
    schema: &'p Schema,
    cause: RecordedCause,
    parts: Option<(NodeReading, &'p [(PartKind, Schema)])>,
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
                        schema: schema.clone(),
                        branches: Vec::new(),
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
) -> Option<(NodeReading, &'k [(PartKind, Schema)])> {
    let own = match cause.kind {
        None => kept.parts.get(&cause.node),
        Some(kind) if kind.is_reference() => None,
        Some(_) => return None,
    };
    let own = own.map(|parts| (cause.node, parts.as_slice()));
    let has_other_keywords =
        own.is_some_and(|(_, parts)| parts.iter().any(|(kind, _)| !kind.is_reference()));
    if has_other_keywords {
        return own;
    }
    kept_parts_for_reference(schema, kept).or(own)
}

/// The number of the dynamic scope the definition `key` was read under.
fn scope_of(key: &str, definition_scopes: &AHashMap<Arc<str>, usize>) -> usize {
    definition_scopes.get(key).copied().unwrap_or(ROOT_SCOPE)
}

/// The kept parts of the target a reference names. A target still being parsed, or one the run
/// never read, has none.
fn kept_parts_for_reference<'k>(
    schema: &Schema,
    kept: &Kept<'k>,
) -> Option<(NodeReading, &'k [(PartKind, Schema)])> {
    let SchemaKind::Reference(key) = schema.kind() else {
        return None;
    };
    let target = NodeReading {
        node: *kept.sources.get(key)?,
        scope: scope_of(key, kept.definition_scopes),
    };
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
fn has_unresolved_applicator(map: &Map<String, Value>, draft: Draft) -> bool {
    map.contains_key("dependencies") || has_dynamic_reference(map, draft)
}

/// Cases one conditional split may spread an `unevaluated*` over before the document stays raw.
/// The Open API 3.2 meta-schema needs 98 for its parameter object, the widest real document known.
const CONDITIONAL_CASE_BUDGET: usize = 128;

/// Subschemas one case may collect before the document stays raw: a body referring back to its
/// own conditional would otherwise nest without end.
const CASE_SUBSCHEMA_BUDGET: usize = 64;

/// What is parsed in place of a node.
struct Rewrite {
    schema: Value,
    /// Whether the `anyOf` of `schema` holds the alternatives the node was split into.
    is_split: bool,
}

enum Split {
    /// Nothing left to split on. `neutralized` where a conditional was left in place for reaching
    /// no further than the node, so the covers still have to read past it.
    Untouched { neutralized: bool },
    /// Past a budget, or a branch or target could not be read.
    Declined,
    /// The document-scoped keywords, and one variant per case.
    Variants {
        wrapper: Map<String, Value>,
        variants: Vec<Map<String, Value>>,
    },
}

#[derive(Clone)]
struct IfThenElse {
    condition: Value,
    then: Option<Value>,
    otherwise: Option<Value>,
}

#[derive(Clone)]
enum Conditional {
    Dependency {
        key: String,
        consequent: Value,
    },
    Condition(IfThenElse),
    /// An `anyOf` or `oneOf` whose branches reach different keys or indices.
    Alternatives {
        exclusive: bool,
        branches: Vec<Value>,
    },
}

/// An `if` pinning one key to a constant. Such conditions on one key exclude each other on the
/// objects holding the key.
#[derive(Clone, Copy, PartialEq, Eq)]
struct Discriminator<'a> {
    key: &'a str,
    constant: &'a Value,
    /// Whether the condition also requires the key; one that does not holds for objects without it.
    requires_key: bool,
}

/// The key and constant an `if` of the shape `{"properties": {K: {"const": c}}}` pins, with or
/// without `"required": [K]`. Numbers alias (`1`, `1.0`).
fn discriminator(condition: &Value) -> Option<Discriminator<'_>> {
    let map = condition.as_object()?;
    let properties = map.get("properties")?.as_object()?;
    if properties.len() != 1 {
        return None;
    }
    let (key, schema) = properties.iter().next()?;
    let requires_key = match (map.len(), map.get("required")) {
        (1, None) => false,
        (2, Some(Value::Array(required))) => {
            if required.len() != 1 || required[0].as_str() != Some(key) {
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
    let constant = schema.get("const")?;
    match constant {
        Value::Null | Value::Bool(_) | Value::String(_) => Some(Discriminator {
            key,
            constant,
            requires_key,
        }),
        Value::Number(_) | Value::Array(_) | Value::Object(_) => None,
    }
}

/// The key and constant of an `if` that pins a key it also requires.
fn required_discriminator(condition: &Value) -> Option<(&str, &Value)> {
    discriminator(condition)
        .filter(|pinned| pinned.requires_key)
        .map(|pinned| (pinned.key, pinned.constant))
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
fn split_on_discriminating_key(
    map: &Map<String, Value>,
    scope: &Scope<'_>,
    ctx: &CanonicalizationContext,
) -> Option<Value> {
    let draft = scope.draft();
    // A `$ref` beside other keywords overrides them before 2019-09.
    if !draft.is_known_keyword("if") || keywords::references(map, draft).next().is_some() {
        return None;
    }
    let mut shared: Option<Discriminator<'_>> = None;
    let mut cases: Vec<(&Value, &Value)> = Vec::new();
    let mut others = Vec::new();
    for branch in map.get("allOf")?.as_array()? {
        match pinned_case(branch) {
            Some((pinned, then))
                if shared.is_none_or(|shared| {
                    shared.key == pinned.key && shared.requires_key == pinned.requires_key
                }) && cases.iter().all(|(seen, _)| *seen != pinned.constant) =>
            {
                shared = Some(pinned);
                cases.push((pinned.constant, then));
            }
            _ => others.push(branch),
        }
    }
    let Discriminator {
        key, requires_key, ..
    } = shared?;
    // A value that is no object satisfies every condition requiring the key, which their
    // alternatives do not model.
    if cases.len() < 2
        || (requires_key && map.get("type").and_then(Value::as_str) != Some("object"))
    {
        return None;
    }
    let mut wrapper = Map::new();
    let mut base = Map::new();
    for (keyword, value) in map {
        match keyword.as_str() {
            "allOf" => {}
            "$id" | "id" | "$schema" | "$anchor" | "$dynamicAnchor" | "$recursiveAnchor"
            | "$vocabulary" | "$defs" | "definitions" => {
                wrapper.insert(keyword.clone(), value.clone());
            }
            _ => {
                base.insert(keyword.clone(), value.clone());
            }
        }
    }
    // Every alternative gets a copy of the node's other keywords and `allOf` branches.
    base.insert(
        "allOf".to_string(),
        Value::Array(others.into_iter().cloned().collect()),
    );
    let base = Value::Object(base);
    if !hoistable(&base, false, draft)
        || !ctx.take_variants(u64::try_from(cases.len() + 2).unwrap_or(u64::MAX))
    {
        return None;
    }
    let pinned_to = |accepted: Value| {
        if requires_key {
            json!({"required": [key], "properties": {key: accepted}})
        } else {
            json!({"type": "object", "required": [key], "properties": {key: accepted}})
        }
    };
    let alternative = |extra: Vec<Value>| {
        let mut alternative = base.clone();
        alternative["allOf"]
            .as_array_mut()
            .expect("the base holds its `allOf`")
            .extend(extra);
        alternative
    };
    let constants: Vec<Value> = cases
        .iter()
        .map(|(constant, _)| (*constant).clone())
        .collect();
    let mut alternatives: Vec<Value> = cases
        .iter()
        .map(|(constant, then)| {
            alternative(vec![pinned_to(json!({"const": constant})), (*then).clone()])
        })
        .collect();
    if requires_key {
        alternatives.push(alternative(vec![
            json!({"not": pinned_to(json!({"enum": constants}))}),
        ]));
    } else {
        alternatives.push(alternative(vec![pinned_to(
            json!({"not": {"enum": constants}}),
        )]));
        let mut every_consequent = vec![json!({"not": {"type": "object", "required": [key]}})];
        every_consequent.extend(cases.iter().map(|(_, then)| (*then).clone()));
        alternatives.push(alternative(every_consequent));
    }
    wrapper.insert("anyOf".to_string(), Value::Array(alternatives));
    Some(Value::Object(wrapper))
}

/// The condition and consequent of an `allOf` branch that is one `if`/`then` pinning a key.
fn pinned_case(branch: &Value) -> Option<(Discriminator<'_>, &Value)> {
    let map = branch.as_object()?;
    if map.len() != 2 {
        return None;
    }
    Some((discriminator(map.get("if")?)?, map.get("then")?))
}

/// Whether a subschema can be copied onto the node being split: an identity keyword would register
/// twice, and a reference under a shifted base would resolve against the wrong document.
fn hoistable(value: &Value, scoped: bool, draft: Draft) -> bool {
    let Value::Object(map) = value else {
        return true;
    };
    let draft = draft.detect(value);
    // Which of these a custom meta-schema reads is not known here.
    let is_read = |key: &str| draft == Draft::Unknown || keywords::is_read(key, draft);
    map.keys().all(|key| match key.as_str() {
        "$id" | "$anchor" | "$dynamicAnchor" | "$recursiveAnchor" => !is_read(key),
        "$ref" | "$dynamicRef" | "$recursiveRef" => !scoped || !is_read(key),
        _ => true,
    }) && draft
        .subresources_of(value)
        .all(|subresource| hoistable(subresource, scoped, draft))
}

/// The conditionals the split left alone: whether there were any, and the node's own, which the
/// variants include because the node's conditional keywords are stripped from them.
#[derive(Default)]
struct Skipped {
    any: bool,
    included: Vec<Value>,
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
fn body_covers(
    body: &Value,
    base: &Covers,
    ctx: &CanonicalizationContext,
    scope: &Scope<'_>,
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
fn reaches_nothing_new(
    body: &Value,
    base: &Covers,
    ctx: &CanonicalizationContext,
    scope: &Scope<'_>,
    walk: &mut ReferenceWalk,
) -> Result<bool, CanonicalizationError> {
    Ok(body_covers(body, base, ctx, scope, walk)?
        .is_some_and(|(property, item)| base.already_reaches(&property, &item)))
}

/// The conditionals on `map`, its `allOf` branches and its `$ref` target, recursively; `scoped`
/// marks a base other than the split node's and `node_level` the split node itself, whose own
/// conditional keywords the variants lose. One reaching no further than `base` is left out and
/// recorded in `skipped` instead. `None` where one cannot be copied or read.
fn applied_conditionals(
    map: &Map<String, Value>,
    ctx: &CanonicalizationContext,
    scope: &Scope<'_>,
    walk: &mut ReferenceWalk,
    scoped: bool,
    base: &Covers,
    node_level: bool,
    skipped: &mut Skipped,
    out: &mut Vec<Conditional>,
) -> Result<Option<()>, CanonicalizationError> {
    if let Some(Value::Object(entries)) = map.get("dependentSchemas") {
        for (key, consequent) in entries {
            if !hoistable(consequent, scoped, scope.draft()) {
                return Ok(None);
            }
            // Whether it ran cannot change the cover, so it needs no case of its own.
            if reaches_nothing_new(consequent, base, ctx, scope, walk)? {
                skipped.any = true;
                // Only the node's own conditionals are stripped from the variants; one inside a
                // branch or a target stays where it is.
                if node_level {
                    skipped
                        .included
                        .push(json!({ "dependentSchemas": { key.clone(): consequent.clone() } }));
                }
                continue;
            }
            out.push(Conditional::Dependency {
                key: key.clone(),
                consequent: consequent.clone(),
            });
        }
    }
    if let Some(condition) = map.get("if") {
        let bodies = [Some(condition), map.get("then"), map.get("else")];
        if !bodies
            .into_iter()
            .flatten()
            .all(|body| hoistable(body, scoped, scope.draft()))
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
                let mut kept = Map::new();
                for keyword in ["if", "then", "else"] {
                    if let Some(value) = map.get(keyword) {
                        kept.insert(keyword.to_string(), value.clone());
                    }
                }
                skipped.included.push(Value::Object(kept));
            }
        } else {
            out.push(Conditional::Condition(IfThenElse {
                condition: condition.clone(),
                then: map.get("then").cloned(),
                otherwise: map.get("else").cloned(),
            }));
        }
    }
    for (keyword, exclusive) in [("anyOf", false), ("oneOf", true)] {
        let Some(Value::Array(branches)) = map.get(keyword) else {
            continue;
        };
        let mut covers = Vec::with_capacity(branches.len());
        for branch in branches {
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
                let mut kept = Map::new();
                kept.insert(keyword.to_string(), Value::Array(branches.clone()));
                skipped.included.push(Value::Object(kept));
            }
            continue;
        }
        if !branches
            .iter()
            .all(|branch| hoistable(branch, scoped, scope.draft()))
        {
            return Ok(None);
        }
        out.push(Conditional::Alternatives {
            exclusive,
            branches: branches.clone(),
        });
    }
    if let Some(Value::Array(branches)) = map.get("allOf") {
        for branch in branches {
            let Some(()) =
                branch_conditionals(branch, ctx, scope, walk, scoped, base, skipped, out)?
            else {
                return Ok(None);
            };
        }
    }
    if let Some(Value::String(reference)) = map.get("$ref") {
        let document_base = scope.base_uri();
        let Some(()) = read_reference(reference, scope, walk, |map, target, walk| {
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
fn branch_conditionals(
    branch: &Value,
    ctx: &CanonicalizationContext,
    scope: &Scope<'_>,
    walk: &mut ReferenceWalk,
    scoped: bool,
    base: &Covers,
    skipped: &mut Skipped,
    out: &mut Vec<Conditional>,
) -> Result<Option<()>, CanonicalizationError> {
    let map = match branch {
        Value::Bool(_) => return Ok(Some(())),
        Value::Object(map) => map,
        Value::Null | Value::Number(_) | Value::String(_) | Value::Array(_) => return Ok(None),
    };
    let Some(scope) = scope.in_subresource(branch)? else {
        return Ok(None);
    };
    let scoped = scoped || map.contains_key("$id");
    applied_conditionals(map, ctx, &scope, walk, scoped, base, false, skipped, out)
}

/// A body that ran: the subschema it contributes and the conditionals inside it.
struct Ran {
    subschema: Option<Value>,
    nested: Vec<Conditional>,
}

impl Ran {
    fn add_to(&self, case: &mut Vec<Value>, pending: &mut Vec<Conditional>) {
        case.extend(self.subschema.iter().cloned());
        pending.extend(self.nested.iter().cloned());
    }
}

/// `None` where a branch or target inside the body cannot be read.
fn run_once(
    body: Option<&Value>,
    ctx: &CanonicalizationContext,
    scope: &Scope<'_>,
    walk: &mut ReferenceWalk,
    base: &Covers,
    skipped: &mut Skipped,
) -> Result<Option<Ran>, CanonicalizationError> {
    let Some(body) = body else {
        return Ok(Some(Ran {
            subschema: None,
            nested: Vec::new(),
        }));
    };
    debug_assert!(
        hoistable(body, false, scope.draft()),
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
fn expand_cases(
    case: Vec<Value>,
    mut pending: Vec<Conditional>,
    ctx: &CanonicalizationContext,
    scope: &Scope<'_>,
    walk: &mut ReferenceWalk,
    base: &Covers,
    skipped: &mut Skipped,
    out: &mut Vec<Vec<Value>>,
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
            let trigger = json!({"type": "object", "required": [key]});
            let mut absent = case.clone();
            absent.push(json!({"not": trigger}));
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
            let Some((key, _)) = required_discriminator(&first.condition) else {
                let Some(condition) =
                    run_once(Some(&first.condition), ctx, scope, walk, base, skipped)?
                else {
                    return Ok(None);
                };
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
                let mut nested = Vec::new();
                condition.add_to(&mut passed, &mut nested);
                then.add_to(&mut passed, &mut nested);
                nested.extend(pending.iter().map(Conditional::clone));
                let Some(()) = expand_cases(passed, nested, ctx, scope, walk, base, skipped, out)?
                else {
                    return Ok(None);
                };
                let mut failed = case;
                failed.push(json!({"not": first.condition}));
                let mut nested = Vec::new();
                otherwise.add_to(&mut failed, &mut nested);
                nested.extend(pending);
                return expand_cases(failed, nested, ctx, scope, walk, base, skipped, out);
            };
            let key = key.to_owned();
            let mut members = vec![first];
            let mut rest = Vec::with_capacity(pending.len());
            for entry in pending {
                match entry {
                    Conditional::Condition(other)
                        if required_discriminator(&other.condition)
                            .is_some_and(|(k, _)| k == key) =>
                    {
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
                members
                    .iter()
                    .all(|member| required_discriminator(&member.condition)
                        .is_some_and(|(k, _)| k == key)),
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
            let object = json!({"type": "object"});
            let mut constants: Vec<&Value> = Vec::new();
            for constant in members
                .iter()
                .filter_map(|member| required_discriminator(&member.condition).map(|(_, c)| c))
            {
                if !constants.contains(&constant) {
                    constants.push(constant);
                }
            }
            for constant in constants {
                let mut passed = case.clone();
                passed.push(object.clone());
                let mut nested = Vec::new();
                for (member, (then, otherwise)) in members.iter().zip(&ran) {
                    let pins = required_discriminator(&member.condition)
                        .is_some_and(|(_, c)| c == constant);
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
                failed.push(json!({"not": member.condition}));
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
            other.push(json!({"not": object}));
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
                        passed.push(json!({"not": branch}));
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
fn split_conditionals(
    map: &Map<String, Value>,
    ctx: &CanonicalizationContext,
    scope: &Scope<'_>,
    walk: &mut ReferenceWalk,
) -> Result<Split, CanonicalizationError> {
    // Read off the node's own keywords and its siblings - never off the `unevaluated*` being split,
    // which reaches everything only once the split has decided what ran. Reading less than the node
    // truly reaches only keeps a case that was not needed.
    let mut base = Covers {
        property: PropertyCover::default(),
        item: ItemCover::default(),
    };
    if let Some(Value::Object(properties)) = map.get("properties") {
        base.property.keys.extend(properties.keys().cloned());
    }
    if let Some(Value::Object(patterns)) = map.get("patternProperties") {
        base.property.patterns.extend(patterns.keys().cloned());
    }
    base.property.everything = map.contains_key("additionalProperties");
    match map.get("items") {
        Some(Value::Array(tuple)) => base.item.prefix = tuple.len(),
        Some(Value::Object(_) | Value::Bool(_)) => base.item.everything = true,
        _ => {}
    }
    if let Some(Value::Array(tuple)) = map.get("prefixItems") {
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
    base.property.everything |= !map.contains_key("unevaluatedProperties");
    base.item.everything |= !map.contains_key("unevaluatedItems");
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
    let shared = map.get("allOf").and_then(Value::as_array);
    let mut wrapper = Map::new();
    let mut base = Map::new();
    let mut split = 0;
    for (key, value) in map {
        match key.as_str() {
            "dependentSchemas" | "if" | "then" | "else" | "allOf" => split += 1,
            // Split into cases or copied back; one that is not a list stays for the parse to
            // reject.
            "anyOf" | "oneOf" if value.is_array() => split += 1,
            "$id" | "id" | "$schema" | "$anchor" | "$dynamicAnchor" | "$recursiveAnchor"
            | "$vocabulary" | "$defs" | "definitions" => {
                wrapper.insert(key.clone(), value.clone());
            }
            _ => {
                base.insert(key.clone(), value.clone());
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
            let mut branches = shared.cloned().unwrap_or_default();
            branches.extend(skipped.included.iter().cloned());
            branches.extend(subschemas);
            variant.insert("allOf".to_string(), Value::Array(branches));
            variant
        })
        .collect();
    Ok(Split::Variants { wrapper, variants })
}

/// The covers read past a conditional only once it was split into cases.
fn has_conditional(map: &Map<String, Value>) -> bool {
    map.keys()
        .any(|key| matches!(key.as_str(), "dependentSchemas" | "else" | "if" | "then"))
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
fn hoist_cover(degraded: &mut Map<String, Value>, cover: &PropertyCover) {
    for (keyword, names) in [
        ("properties", &cover.keys),
        ("patternProperties", &cover.patterns),
    ] {
        if names.is_empty() {
            continue;
        }
        let Value::Object(entries) = degraded
            .entry(keyword)
            .or_insert_with(|| Value::Object(Map::new()))
        else {
            continue;
        };
        for name in names {
            entries.entry(name.as_str()).or_insert(Value::Bool(true));
        }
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
fn read_reference(
    reference: &str,
    scope: &Scope<'_>,
    walk: &mut ReferenceWalk,
    read: impl FnOnce(
        &Map<String, Value>,
        &Scope<'_>,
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
        match target {
            // No keywords, so nothing is annotated.
            Value::Bool(_) => Ok(Some(())),
            Value::Object(map) => read(map, &scope.at(target_resolver, target_draft), walk),
            Value::Null | Value::Number(_) | Value::String(_) | Value::Array(_) => Ok(None),
        }
    })();
    walk.visited.remove(&key);
    result
}

/// Accumulate what `branch` evaluates; `None` when the instance decides it.
fn property_cover(
    branch: &Value,
    ctx: &CanonicalizationContext,
    scope: &Scope<'_>,
    walk: &mut ReferenceWalk,
    cover: &mut PropertyCover,
) -> Result<Option<()>, CanonicalizationError> {
    let map = match branch {
        // No keywords, so nothing is annotated.
        Value::Bool(_) => return Ok(Some(())),
        Value::Object(map) => map,
        Value::Null | Value::Number(_) | Value::String(_) | Value::Array(_) => return Ok(None),
    };
    // A branch may have its own `$id`, shifting the base for a `$ref` inside it - same shift
    // the parse performs for every subschema it reads.
    let Some(scope) = scope.in_subresource(branch)? else {
        return Ok(None);
    };
    property_cover_in_scope(map, ctx, &scope, walk, cover)
}

/// [`property_cover`]'s body, once scope is resolved - also used for a resolved `$ref` target,
/// whose scope `resolver.lookup` already scoped.
fn property_cover_in_scope(
    map: &Map<String, Value>,
    ctx: &CanonicalizationContext,
    scope: &Scope<'_>,
    walk: &mut ReferenceWalk,
    cover: &mut PropertyCover,
) -> Result<Option<()>, CanonicalizationError> {
    if has_unresolved_applicator(map, scope.draft()) || (!walk.hoisted && has_conditional(map)) {
        return Ok(None);
    }
    // `additionalProperties` is never rewritten, so its presence is a stable "reaches everything".
    if map.contains_key("additionalProperties") {
        cover.everything = true;
        return Ok(Some(()));
    }
    if map.contains_key("unevaluatedProperties") {
        // Not yet degraded, so crediting it outright would let a $ref cycle through this node credit
        // itself before `walk` catches the cycle. Recurse instead - a cycle fails via `walk`.
        let Some(_) = sibling_property_cover(map, ctx, scope, walk)? else {
            return Ok(None);
        };
        cover.everything = true;
        return Ok(Some(()));
    }
    if let Some(Value::Object(properties)) = map.get("properties") {
        cover.keys.extend(properties.keys().cloned());
    }
    if let Some(Value::Object(patterns)) = map.get("patternProperties") {
        cover.patterns.extend(patterns.keys().cloned());
    }
    if let Some(Value::Array(nested)) = map.get("allOf") {
        for branch in nested {
            let Some(()) = property_cover(branch, ctx, scope, walk, cover)? else {
                return Ok(None);
            };
        }
    }
    if let Some(Value::String(reference)) = map.get("$ref") {
        let Some(()) = add_referenced_property_cover(reference, ctx, scope, walk, cover)? else {
            return Ok(None);
        };
    }
    alternative_property_cover(map, ctx, scope, walk, cover)
}

/// The keys every branch of an alternative reaches, where they agree; otherwise which branch
/// matched decides what is left over. Nothing under a branch was split, so its conditionals decline.
fn agreed_property_cover(
    branches: &[Value],
    ctx: &CanonicalizationContext,
    scope: &Scope<'_>,
    walk: &mut ReferenceWalk,
) -> Result<Option<PropertyCover>, CanonicalizationError> {
    let hoisted = walk.hoisted;
    walk.hoisted = false;
    let result = (|| {
        let mut agreed: Option<PropertyCover> = None;
        for branch in branches {
            let mut reached = PropertyCover::default();
            let Some(()) = property_cover(branch, ctx, scope, walk, &mut reached)? else {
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
fn alternative_property_cover(
    map: &Map<String, Value>,
    ctx: &CanonicalizationContext,
    scope: &Scope<'_>,
    walk: &mut ReferenceWalk,
    cover: &mut PropertyCover,
) -> Result<Option<()>, CanonicalizationError> {
    for keyword in ["anyOf", "oneOf"] {
        let Some(Value::Array(branches)) = map.get(keyword) else {
            continue;
        };
        match agreed_property_cover(branches, ctx, scope, walk)? {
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
fn add_referenced_property_cover(
    reference: &str,
    ctx: &CanonicalizationContext,
    scope: &Scope<'_>,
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
fn pad_tuple(degraded: &mut Map<String, Value>, prefix_items: bool, prefix: usize) {
    if prefix == 0 {
        return;
    }
    let keyword = if prefix_items { "prefixItems" } else { "items" };
    let Value::Array(tuple) = degraded
        .entry(keyword)
        .or_insert_with(|| Value::Array(Vec::new()))
    else {
        return;
    };
    tuple.resize(tuple.len().max(prefix), Value::Bool(true));
}

/// Accumulate the indexes `branch` evaluates; `None` when the instance decides them.
fn item_cover(
    branch: &Value,
    ctx: &CanonicalizationContext,
    scope: &Scope<'_>,
    walk: &mut ReferenceWalk,
    cover: &mut ItemCover,
) -> Result<Option<()>, CanonicalizationError> {
    let map = match branch {
        // No keywords, so nothing is annotated.
        Value::Bool(_) => return Ok(Some(())),
        Value::Object(map) => map,
        Value::Null | Value::Number(_) | Value::String(_) | Value::Array(_) => return Ok(None),
    };
    let Some(scope) = scope.in_subresource(branch)? else {
        return Ok(None);
    };
    item_cover_in_scope(map, ctx, &scope, walk, cover)
}

/// [`item_cover`]'s body - same split, same reason, as [`property_cover_in_scope`].
fn item_cover_in_scope(
    map: &Map<String, Value>,
    ctx: &CanonicalizationContext,
    scope: &Scope<'_>,
    walk: &mut ReferenceWalk,
    cover: &mut ItemCover,
) -> Result<Option<()>, CanonicalizationError> {
    let draft = scope.draft();
    if has_unresolved_applicator(map, scope.draft()) || (!walk.hoisted && has_conditional(map)) {
        return Ok(None);
    }
    // `contains` marks the indexes it matches, which no prefix length expresses.
    if keywords::contains_evaluates_items(draft) && map.contains_key("contains") {
        return Ok(None);
    }
    // Same reasoning as the property-cover twin's `unevaluatedProperties` branch.
    if map.contains_key("unevaluatedItems") {
        let Some(_) = sibling_item_cover(map, ctx, scope, walk)? else {
            return Ok(None);
        };
        cover.everything = true;
        return Ok(Some(()));
    }
    let tuple_is_prefix_items = keywords::tuple_is_prefix_items(draft);
    match map.get("items") {
        // Schema-form `items` reaches every index past the tuple.
        Some(Value::Object(_) | Value::Bool(_)) => {
            cover.everything = true;
            return Ok(Some(()));
        }
        Some(Value::Array(items)) if !tuple_is_prefix_items => {
            cover.prefix = cover.prefix.max(items.len());
            if map.contains_key("additionalItems") {
                cover.everything = true;
                return Ok(Some(()));
            }
        }
        // An array `items` is not a tuple in 2020-12, where the parse loop keeps it raw.
        Some(Value::Array(_) | Value::Null | Value::Number(_) | Value::String(_)) | None => {}
    }
    if tuple_is_prefix_items {
        if let Some(Value::Array(prefix)) = map.get("prefixItems") {
            cover.prefix = cover.prefix.max(prefix.len());
        }
    }
    if let Some(Value::Array(nested)) = map.get("allOf") {
        for branch in nested {
            let Some(()) = item_cover(branch, ctx, scope, walk, cover)? else {
                return Ok(None);
            };
        }
    }
    if let Some(Value::String(reference)) = map.get("$ref") {
        let Some(()) = add_referenced_item_cover(reference, ctx, scope, walk, cover)? else {
            return Ok(None);
        };
    }
    alternative_item_cover(map, ctx, scope, walk, cover)
}

/// The item-cover twin of [`agreed_property_cover`].
fn agreed_item_cover(
    branches: &[Value],
    ctx: &CanonicalizationContext,
    scope: &Scope<'_>,
    walk: &mut ReferenceWalk,
) -> Result<Option<ItemCover>, CanonicalizationError> {
    let hoisted = walk.hoisted;
    walk.hoisted = false;
    let result = (|| {
        let mut agreed: Option<ItemCover> = None;
        for branch in branches {
            let mut reached = ItemCover::default();
            let Some(()) = item_cover(branch, ctx, scope, walk, &mut reached)? else {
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
fn alternative_item_cover(
    map: &Map<String, Value>,
    ctx: &CanonicalizationContext,
    scope: &Scope<'_>,
    walk: &mut ReferenceWalk,
    cover: &mut ItemCover,
) -> Result<Option<()>, CanonicalizationError> {
    for keyword in ["anyOf", "oneOf"] {
        let Some(Value::Array(branches)) = map.get(keyword) else {
            continue;
        };
        match agreed_item_cover(branches, ctx, scope, walk)? {
            Some(agreed) => cover.merge(&agreed),
            None if walk.hoisted => {}
            None => return Ok(None),
        }
    }
    Ok(Some(()))
}

/// The item-cover twin of [`add_referenced_property_cover`].
fn add_referenced_item_cover(
    reference: &str,
    ctx: &CanonicalizationContext,
    scope: &Scope<'_>,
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
fn sibling_property_cover(
    map: &Map<String, Value>,
    ctx: &CanonicalizationContext,
    scope: &Scope<'_>,
    walk: &mut ReferenceWalk,
) -> Result<Option<PropertyCover>, CanonicalizationError> {
    let mut cover = PropertyCover::default();
    if let Some(Value::String(reference)) = map.get("$ref") {
        let Some(()) = add_referenced_property_cover(reference, ctx, scope, walk, &mut cover)?
        else {
            return Ok(None);
        };
    }
    if let Some(Value::Array(branches)) = map.get("allOf") {
        for branch in branches {
            let Some(()) = property_cover(branch, ctx, scope, walk, &mut cover)? else {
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
fn sibling_item_cover(
    map: &Map<String, Value>,
    ctx: &CanonicalizationContext,
    scope: &Scope<'_>,
    walk: &mut ReferenceWalk,
) -> Result<Option<ItemCover>, CanonicalizationError> {
    let mut cover = ItemCover::default();
    if let Some(Value::String(reference)) = map.get("$ref") {
        let Some(()) = add_referenced_item_cover(reference, ctx, scope, walk, &mut cover)? else {
            return Ok(None);
        };
    }
    if let Some(Value::Array(branches)) = map.get("allOf") {
        for branch in branches {
            let Some(()) = item_cover(branch, ctx, scope, walk, &mut cover)? else {
                return Ok(None);
            };
        }
    }
    let Some(()) = alternative_item_cover(map, ctx, scope, walk, &mut cover)? else {
        return Ok(None);
    };
    Ok(Some(cover))
}

/// Whether this object asserts an `unevaluated*` keyword. Both enter the vocabulary in the same
/// draft, so one `is_known_keyword` check covers the pair.
fn has_unevaluated(map: &Map<String, Value>, draft: Draft) -> bool {
    draft.is_known_keyword("unevaluatedProperties")
        && (map.contains_key("unevaluatedProperties") || map.contains_key("unevaluatedItems"))
}

/// Rewrite every asserted `unevaluated*` into its `additional*` twin. With no in-place applicator
/// beside it, `unevaluated*` sees exactly the keys or indices its twin sees; a live twin already
/// evaluates all of them, leaving it inert and dropped. `None` keeps the document raw.
fn degrade_unevaluated(
    map: &Map<String, Value>,
    ctx: &CanonicalizationContext,
    scope: &Scope<'_>,
) -> Result<Option<Rewrite>, CanonicalizationError> {
    let in_place = |schema| Rewrite {
        schema,
        is_split: false,
    };
    let draft = scope.draft();
    let has_no_keywords = |schema: &Value| match schema {
        Value::Bool(accepts) => *accepts,
        Value::Object(entries) => !entries.keys().any(|key| keywords::is_read(key, draft)),
        Value::Null | Value::Number(_) | Value::String(_) | Value::Array(_) => false,
    };
    let mut no_op_stripped = map.clone();
    for key in ["unevaluatedProperties", "unevaluatedItems"] {
        if map.get(key).is_some_and(has_no_keywords) {
            no_op_stripped.remove(key);
        }
    }
    if !has_unevaluated(&no_op_stripped, draft) {
        return Ok(Some(in_place(Value::Object(no_op_stripped))));
    }
    // One rewrite for both, as a node that reaches itself is rewritten only once inside its own.
    let map = &no_op_stripped;
    if has_unresolved_applicator(map, draft) {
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
            Ok(degrade_plain(map, ctx, scope, &mut walk)?.map(in_place))
        }
        Split::Declined => Ok(None),
        Split::Variants {
            mut wrapper,
            variants,
        } => {
            let mut degraded = Vec::with_capacity(variants.len());
            for variant in &variants {
                let mut walk = ReferenceWalk::hoisted();
                let Some(variant) = degrade_plain(variant, ctx, scope, &mut walk)? else {
                    return Ok(None);
                };
                degraded.push(variant);
            }
            wrapper.insert("anyOf".to_string(), Value::Array(degraded));
            Ok(Some(Rewrite {
                schema: Value::Object(wrapper),
                is_split: true,
            }))
        }
    }
}

/// [`degrade_unevaluated`] past the split, reading the covers through `walk`.
fn degrade_plain(
    map: &Map<String, Value>,
    ctx: &CanonicalizationContext,
    scope: &Scope<'_>,
    walk: &mut ReferenceWalk,
) -> Result<Option<Value>, CanonicalizationError> {
    let draft = scope.draft();
    let mut degraded = map.clone();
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
            hoist_cover(&mut degraded, &cover);
            degraded.insert("additionalProperties".to_string(), value);
        }
    }
    if let Some(value) = degraded.remove("unevaluatedItems") {
        // An element `contains` matches is evaluated by it, so the tail takes either.
        // e.g.  {"contains": {"type": "integer"}, "unevaluatedItems": {"type": "string"}}
        //       =>  {"contains": {"type": "integer"},
        //            "items": {"anyOf": [{"type": "integer"}, {"type": "string"}]}}
        let value = match map
            .get("contains")
            .filter(|_| keywords::contains_evaluates_items(draft))
        {
            Some(contains @ (Value::Object(_) | Value::Bool(_))) => {
                let mut tail = Map::new();
                tail.insert(
                    "anyOf".to_string(),
                    Value::Array(vec![contains.clone(), value]),
                );
                Value::Object(tail)
            }
            // A `contains` that is not a schema keeps the document raw anyway.
            Some(Value::Array(_) | Value::Null | Value::Number(_) | Value::String(_)) => {
                return Ok(None)
            }
            None => value,
        };
        let Some(cover) = sibling_item_cover(map, ctx, scope, walk)? else {
            return Ok(None);
        };
        if !cover.everything {
            // A tuple's tail is `additionalItems` before 2020-12 and schema-form `items` in it,
            // where the tuple itself is `prefixItems`. A schema-form `items` already reaches every
            // index past the tuple, leaving nothing for the twin.
            let tuple_is_prefix_items = keywords::tuple_is_prefix_items(draft);
            let tail = match (map.get("items"), tuple_is_prefix_items) {
                // A branch prefix needs a local tuple to sit behind, named `items` before 2020-12.
                (None, false) if cover.prefix > 0 => Some("additionalItems"),
                (None, _) => Some("items"),
                (Some(Value::Array(_)), false) => Some("additionalItems"),
                (
                    Some(
                        Value::Object(_)
                        | Value::Bool(_)
                        | Value::Array(_)
                        | Value::Null
                        | Value::Number(_)
                        | Value::String(_),
                    ),
                    _,
                ) => None,
            };
            if let Some(tail) = tail.filter(|tail| !degraded.contains_key(*tail)) {
                pad_tuple(&mut degraded, tuple_is_prefix_items, cover.prefix);
                degraded.insert(tail.to_string(), value);
            }
        }
    }
    // No asserted `unevaluated*` survives, so re-parsing this map terminates.
    Ok(Some(Value::Object(degraded)))
}

fn ref_has_assertion_siblings(map: &Map<String, Value>, draft: Draft) -> bool {
    map.keys().any(|key| {
        !matches!(
            key.as_str(),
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
fn combine_references(
    mut references: impl Iterator<Item = Schema>,
    ctx: &CanonicalizationContext,
) -> Option<Schema> {
    let first = references.next()?;
    Some(references.fold(first, |left, right| algebra::intersect(left, right, ctx)))
}

/// A `$recursiveRef`, the 2019-09 keyword.
///
/// [`Resolver::lookup_recursive_ref`] lands on the outermost scope resource with
/// `$recursiveAnchor: true` when the resource holding it has one. Absent or `false` there, it
/// behaves as `$ref: "#"`.
fn resolve_recursive_reference<'a>(
    scope: &Scope<'a>,
    state: &mut ParseState<'a, '_>,
) -> Result<ResolvedReference<'a>, CanonicalizationError> {
    let resolved = scope.lookup_recursive_ref()?;
    let location = resolved.resolver().base_uri();
    reference_to_definition("#", location.as_str(), resolved, scope, state)
}

fn resolve_reference<'a>(
    reference: &str,
    scope: &Scope<'a>,
    state: &mut ParseState<'a, '_>,
) -> Result<ResolvedReference<'a>, CanonicalizationError> {
    let base_uri = scope.base_uri();
    let location = scope.resolve_uri(&base_uri.borrow(), reference)?;
    let resolved = scope.lookup(reference)?;
    reference_to_definition(reference, location.as_str(), resolved, scope, state)
}

/// A `$dynamicRef`: a fragment naming a `$dynamicAnchor` resolves against the outermost resource
/// in scope declaring it, any other reference as `$ref`.
fn resolve_dynamic_reference<'a>(
    reference: &str,
    scope: &Scope<'a>,
    state: &mut ParseState<'a, '_>,
) -> Result<ResolvedReference<'a>, CanonicalizationError> {
    let base_uri = scope.base_uri();
    let location = scope.resolve_uri(&base_uri.borrow(), reference)?;
    let resolved = scope.lookup_dynamic_ref(reference)?;
    reference_to_definition(reference, location.as_str(), resolved, scope, state)
}

/// What a reference keyword comes to before the definition it names is parsed.
enum ResolvedReference<'a> {
    /// The schema standing for the reference; `None` keeps the document raw.
    Resolved(Option<Schema>),
    /// The target is still to parse, as the body of the definition `key`.
    Unparsed {
        key: Arc<str>,
        target: &'a Value,
        scope: Scope<'a>,
    },
}

/// Turn a resolved target into a symbolic reference plus the definition it names.
///
/// A dynamic reference's `location` is its lexical bookend, not where the scope walk landed, so
/// `reached_dynamically` is what separates the paths.
fn reference_to_definition<'a>(
    reference: &str,
    location: &str,
    resolved: referencing::Resolved<'a>,
    scope: &Scope<'a>,
    state: &mut ParseState<'a, '_>,
) -> Result<ResolvedReference<'a>, CanonicalizationError> {
    state.facts.has_references = true;
    let (target, target_resolver, target_draft) = resolved.into_inner();
    let mut target_scope = scope.at(target_resolver, target_draft);
    if scope.reads_another_draft() || target_scope.reads_another_draft() {
        state.facts.reads_another_draft = true;
        state.facts.reads_draft4_under_a_later_draft |=
            target_scope.is_draft4_under_a_later_document();
        if matches!(target_draft, Draft::Unknown) {
            return Ok(ResolvedReference::Resolved(None));
        }
    }
    let target_resolver = &target_scope.resolver;
    let env = if state.dynamic_scope.is_tracked() {
        dynamic_scope_digest(target_resolver)?
    } else {
        empty_environment()
    };
    // Sites inside the root parse see the root resource as their outermost scope entry, so a
    // back-reference whose digest binds everything to the root resource observes exactly what
    // those sites did; any other binding differs and generates its own definition below.
    if std::ptr::eq(target, state.root) && state.binds_like_root(&env) {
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
    target_scope.environment = state.number_scope(&env, &target_scope.resolver);
    let raw_key = canonical_reference_uri(reference, location, &state.root_base_uri);
    Ok(match register_definition(&raw_key, target, &env, state) {
        Registered::Taken => ResolvedReference::Resolved(None),
        Registered::Known(key) => ResolvedReference::Resolved(Some(reference_schema(key, state))),
        Registered::Unparsed(key) => {
            if state.recording == Recording::Record && state.dynamic_scope.is_tracked() {
                state.definition_targets.push(target);
            }
            if target_scope.environment != ROOT_SCOPE {
                state
                    .definition_scopes
                    .insert(Arc::clone(&key), target_scope.environment);
            }
            ResolvedReference::Unparsed {
                key,
                target,
                scope: target_scope,
            }
        }
    })
}

/// The schema a reference to the registered definition `key` stands for.
fn reference_schema(key: Arc<str>, state: &ParseState<'_, '_>) -> Schema {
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
    // An empty fragment names the resource itself.
    let location = location.strip_suffix('#').unwrap_or(location);
    if location.starts_with(CANONICAL_REFERENCE_PREFIX) {
        return Arc::from(location);
    }
    let location =
        percent_encoding::utf8_percent_encode(location, percent_encoding::NON_ALPHANUMERIC);
    let uri = format!("{CANONICAL_REFERENCE_PREFIX}{location}");
    let uri = referencing::uri::from_str(&uri).expect("a percent-encoded canonical URI is valid");
    Arc::from(uri.as_str())
}

/// The address of every node of `document`.
pub(crate) fn node_addresses(document: &Value) -> AHashSet<usize> {
    let mut held = AHashSet::new();
    let mut stack = vec![document];
    while let Some(value) = stack.pop() {
        held.insert(std::ptr::from_ref(value) as usize);
        match value {
            Value::Object(map) => stack.extend(map.values()),
            Value::Array(items) => stack.extend(items),
            Value::Null | Value::Bool(_) | Value::Number(_) | Value::String(_) => {}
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
    undecided: Vec<(Arc<str>, usize)>,
}

impl DefinitionOrigins {
    /// The keys whose body was written inside the document, by asking `nodes` for the address of
    /// every node of it where the keys do not tell. A schema selected out of a document reaches
    /// bodies written outside itself, so the document's nodes decide, not the nodes of the root
    /// the parse read.
    pub(crate) fn local<'n>(
        self,
        nodes: impl FnOnce() -> &'n AHashSet<usize>,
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

fn definition_origins(state: &ParseState<'_, '_>) -> DefinitionOrigins {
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

pub(crate) fn resource_uri(uri: &str) -> &str {
    uri.split_once('#').map_or(uri, |(resource, _)| resource)
}

/// How a reference target stands among the definitions, by its specialized key.
enum Registered {
    /// The key names another target, or a body without a form.
    Taken,
    /// Parsed, or waiting for a schema its own body reaches.
    Known(Arc<str>),
    /// Registered by this call; its body is still to parse.
    Unparsed(Arc<str>),
}

fn register_definition(
    key: &Arc<str>,
    target: &Value,
    env: &DynamicEnv,
    state: &mut ParseState<'_, '_>,
) -> Registered {
    debug_assert!(
        state.dynamic_scope.is_tracked() || env.is_empty(),
        "an untracked parse keeps the digest empty"
    );
    // One target reached along two dynamic paths canonicalizes two ways, so a URI alone cannot key
    // the cache. The digest of the target's own scope is what its parse can observe.
    let key = specialized_key(key, env);
    // A `$defs` name written as a canonical URI keys the same string that a reference to the resource
    // it encodes generates, so without this the early return below would alias the two targets.
    if let Some(existing) = state.sources.get(&key) {
        if *existing != std::ptr::from_ref(target) as usize {
            return Registered::Taken;
        }
    }
    if state.is_declined(&key) {
        return Registered::Taken;
    }
    if state.definitions.contains_key(&key) || state.in_progress.contains(&key) {
        return Registered::Known(key);
    }
    state
        .sources
        .insert(Arc::clone(&key), std::ptr::from_ref(target) as usize);
    state.in_progress.insert(Arc::clone(&key));
    state.keep_next_parts = KeepParts::Yes;
    Registered::Unparsed(key)
}

/// Store the parsed body of the definition `key`; `false` when it declined.
fn finish_definition(
    key: &Arc<str>,
    target: &Value,
    parsed: Option<Schema>,
    ctx: &CanonicalizationContext,
    state: &mut ParseState<'_, '_>,
) -> bool {
    let was_in_progress = state.in_progress.remove(key);
    debug_assert!(
        was_in_progress,
        "definition parsing balances its in-progress marker"
    );
    let reading = NodeReading {
        node: address(target),
        scope: scope_of(key, &state.definition_scopes),
    };
    state.note_parsed_node(reading, parsed.as_ref());
    let Some(parsed) = state.close_schema(parsed, ctx) else {
        return false;
    };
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
    retain_reachable(definitions, reachable.len(), reachable.iter(), |uri| {
        reachable.contains(uri)
    });
    debug_assert_references_kept(root, definitions);
}

/// [`prune_unreachable_definitions`] taking the targets of a body `known` holds instead of walking
/// it, and returning the targets of the root and of every body kept.
fn prune_reading_known_targets(
    root: &Schema,
    definitions: &mut DefinitionMap,
    known: &KnownTargets,
) -> KnownTargets {
    let edges = emptiness::reachable_reference_edges(root, definitions, known);
    // The graph holds the root besides the definitions it reaches.
    retain_reachable(definitions, edges.len() - 1, edges.keys(), |uri| {
        edges.contains_key(uri)
    });
    debug_assert_references_kept(root, definitions);
    let mut kept = KnownTargets::default();
    for (uri, targets) in edges {
        let body = if uri.as_ref() == ROOT_DEFINITION_KEY {
            root
        } else {
            &definitions[&uri]
        };
        kept.insert(body, targets);
    }
    kept
}

/// Keep the definitions `is_reachable` accepts, which are the ones `reachable` lists; `count` is
/// how many those are.
fn retain_reachable<'k>(
    definitions: &mut DefinitionMap,
    count: usize,
    reachable: impl Iterator<Item = &'k Arc<str>>,
    is_reachable: impl Fn(&Arc<str>) -> bool,
) {
    if count < definitions.len() / 2 {
        // A read seeded with every body of its document keeps few of them: taking those out
        // visits fewer entries than removing the rest.
        *definitions = reachable
            .filter_map(|uri| definitions.remove_entry(uri))
            .collect();
    } else {
        definitions.retain(|uri, _| is_reachable(uri));
    }
}

/// Emit turns every surviving `Reference` into a `$ref` into the definition map, so a dropped key
/// leaves the emitted document pointing at nothing. The root is never keyed.
fn debug_assert_references_kept(root: &Schema, definitions: &DefinitionMap) {
    if !cfg!(debug_assertions) {
        return;
    }
    // Walked through `collect_classified_references` rather than the collector the liveness
    // pass uses: a check sharing that collector cannot see it miss a field.
    let mut surviving = Vec::new();
    emptiness::collect_classified_references(root, emptiness::Position::InPlace, &mut surviving);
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

/// The dependencies in an order that takes each one right after a dependency requiring its key.
///
/// The keywords of a node combine by intersection, and each dependency is a union over holding
/// its key or not. Intersecting two dependencies on unrelated keys multiplies their branches, while
/// one whose key the other requires rules out half of them. Taken in key order, a chain `a -> b`,
/// `b -> c`, ... runs through unrelated pairs and grows exponentially before the links shrink it
/// again; taken along the links, it stays as wide as the chain is long. The value set is the same
/// either way.
fn linked_order(entries: &Map<String, Value>) -> Vec<(&String, &Value)> {
    let mut order = Vec::with_capacity(entries.len());
    let mut visited: AHashSet<&str> = AHashSet::with_capacity(entries.len());
    let mut stack: Vec<(&String, &Value)> = Vec::new();
    for root in entries {
        stack.push(root);
        while let Some((key, entry)) = stack.pop() {
            if !visited.insert(key.as_str()) {
                continue;
            }
            order.push((key, entry));
            if let Value::Array(names) = entry {
                // Reversed, so the first listed name is the next one taken.
                for name in names.iter().rev().filter_map(Value::as_str) {
                    if let Some(linked) = entries.get_key_value(name) {
                        if !visited.contains(name) {
                            stack.push(linked);
                        }
                    }
                }
            }
        }
    }
    debug_assert_eq!(order.len(), entries.len(), "every dependency is taken once");
    order
}

/// The array-form dependency on `key`: holding it requires the listed keys too.
fn required_dependency(key: &str, names: &[Value], ctx: &CanonicalizationContext) -> Schema {
    let mut required: Vec<Arc<str>> = names
        .iter()
        .filter_map(Value::as_str)
        .map(Arc::from)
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
fn accepted_values(
    enum_values: Option<&Vec<Value>>,
    const_value: Option<&Value>,
) -> Option<Vec<CanonicalJson>> {
    let mut values: Option<Vec<CanonicalJson>> =
        enum_values.map(|entries| entries.iter().map(CanonicalJson::from_value).collect());
    if let Some(constant) = const_value {
        let constant = CanonicalJson::from_value(constant);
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
fn nested_numbers_are_plain_decimals(value: &Value) -> bool {
    match value {
        Value::Number(number) => {
            let canonical = crate::canonical::json::canonical_number(number.as_str());
            let text = canonical.as_deref().unwrap_or(number.as_str());
            !text.bytes().any(|byte| matches!(byte, b'e' | b'E'))
        }
        Value::Array(items) => items.iter().all(nested_numbers_are_plain_decimals),
        Value::Object(map) => map.values().all(nested_numbers_are_plain_decimals),
        Value::Null | Value::Bool(_) | Value::String(_) => true,
    }
}

#[cfg(not(feature = "arbitrary-precision"))]
fn nested_numbers_are_plain_decimals(_value: &Value) -> bool {
    // Default-build numbers are `i64`/`u64`/`f64`; their canonical texts never go scientific.
    true
}

/// Read a `type` keyword value - a single name or a list of names - into a [`JsonTypeSet`];
/// `None` when it is not a type declaration this build understands.
pub(crate) fn parse_type_set(value: &Value) -> Option<JsonTypeSet> {
    match value {
        Value::String(name) => Some(JsonTypeSet::from(name.parse::<JsonType>().ok()?)),
        Value::Array(names) => names.iter().try_fold(JsonTypeSet::empty(), |set, name| {
            Some(set.insert(name.as_str()?.parse::<JsonType>().ok()?))
        }),
        Value::Null | Value::Bool(_) | Value::Number(_) | Value::Object(_) => None,
    }
}

/// Whether the `type` beside the other keywords of `map` leaves numbers.
fn may_be_number(map: &Map<String, Value>) -> bool {
    map.get("type")
        .and_then(parse_type_set)
        .is_none_or(|types| types.contains(JsonType::Number) || types.contains(JsonType::Integer))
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
