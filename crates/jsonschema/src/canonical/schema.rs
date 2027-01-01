use std::{
    cell::Cell,
    cmp::Ordering,
    collections::{BTreeMap, BTreeSet},
    hash::{Hash, Hasher},
    iter,
    ops::ControlFlow,
    sync::Arc,
};

use ahash::AHashMap;
use referencing::Draft;
use serde_json::Value;
use strum::{IntoStaticStr, VariantArray};

use crate::{
    canonical::{
        algebra, candidates, containment,
        context::{CanonicalizationContext, FormatSettings, IntegerRule},
        draft4, emit, emptiness,
        error::OperandMismatch,
        ir::{
            ArrayLeaf, BoundCardinality, Distinctness, ObjectLeaf, PropertyMap, Schema, SchemaKind,
            UncheckableKeyword, Verdict,
        },
        negate, parse,
        refutation::{self, Operands},
        rename, CanonicalizationError, CANONICAL_REFERENCE_PREFIX, ROOT_DEFINITION_KEY,
    },
    options::PatternEngineOptions,
};

pub(crate) type DefinitionMap = BTreeMap<Arc<str>, Schema>;

/// Whether one schema accepts every value another does, as [`CanonicalSchema::covers`] reports it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Containment {
    /// For `a.covers(&b)`: `a` accepts every value `b` accepts.
    Yes,
    /// For `a.covers(&b)`: `a` rejects some value `b` accepts.
    No,
    /// Neither was established, for the reason given.
    Unknown(UnknownContainmentReason),
}

impl Containment {
    /// `snake_case` label of this result (e.g. `"yes"`), fixed per result and suitable for
    /// matching; `"unknown"` whatever the reason.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Yes => "yes",
            Self::No => "no",
            Self::Unknown(_) => "unknown",
        }
    }
}

/// Why [`CanonicalSchema::covers`] left a question undecided.
///
/// Not `#[non_exhaustive]` on purpose: adding a reason must fail to compile in every crate that
/// matches on it, the bindings included, so none of them falls back silently at run time.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, IntoStaticStr, VariantArray)]
#[strum(serialize_all = "snake_case")]
pub enum UnknownContainmentReason {
    /// The schemas refer to themselves in more ways than a comparison follows.
    TooManyRecursiveReferences,
    /// The schemas combine more alternatives than a comparison works through.
    TooManyCombinations,
    /// Two keywords combine into a restriction with no exact form, or a pattern match did not
    /// finish.
    InexactKeywordCombination,
    /// For `a.covers(&b)`: the values `b` accepts and `a` rejects take more work to describe than
    /// a comparison spends.
    DifferenceTooLarge,
    /// For `a.covers(&b)`: the values `b` accepts and `a` rejects cannot be written as a schema.
    DifferenceNotExpressible,
    /// For `a.covers(&b)`: no value that `b` accepts and `a` rejects was found, and none was ruled
    /// out.
    CounterexampleNotFound,
}

impl UnknownContainmentReason {
    /// `snake_case` label of this reason (e.g. `"counterexample_not_found"`), fixed per reason and
    /// suitable for matching.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        self.into()
    }
}

/// Whether any value satisfies a schema, as [`CanonicalSchema::satisfiability`] returns it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Satisfiability {
    /// Some value satisfies the schema.
    Yes,
    /// No value does.
    No,
    /// Neither was established, for the reason given.
    Unknown(UnknownSatisfiabilityReason),
}

impl Satisfiability {
    /// `snake_case` label of this result (e.g. `"yes"`), fixed per result and suitable for
    /// matching; `"unknown"` whatever the reason.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Yes => "yes",
            Self::No => "no",
            Self::Unknown(_) => "unknown",
        }
    }
}

/// Why [`CanonicalSchema::satisfiability`] left a question undecided.
///
/// Not `#[non_exhaustive]` on purpose: adding a reason must fail to compile in every crate that
/// matches on it, the bindings included, so none of them falls back silently at run time.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, IntoStaticStr, VariantArray)]
#[strum(serialize_all = "snake_case")]
pub enum UnknownSatisfiabilityReason {
    /// The schema is kept as written because the canonical form cannot express it.
    UnsupportedSchema,
    /// The search for a value the schema accepts stopped at its size limit.
    ExampleSearchTooLarge,
    /// None of the values tried is one the schema accepts, and nothing proves that no value is.
    ExampleNotFound,
}

impl UnknownSatisfiabilityReason {
    /// `snake_case` label of this reason (e.g. `"example_not_found"`), fixed per reason and
    /// suitable for matching.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        self.into()
    }
}

/// Every pointer `schema` reads, its own and those of the targets it reaches. `#` stands for the
/// document root, which is not a key of the map, so it appears only when a node refers to it.
fn pointers_read(schema: &Schema, definitions: &DefinitionMap) -> BTreeSet<Arc<str>> {
    // The root is not followed: whether `#` is read is the question the callers ask, and a walk
    // reading through it would decide that the same way for every node of a recursive document.
    let reached = emptiness::reachable_definition_keys(schema, None, definitions);
    let mut pointers: BTreeSet<Arc<str>> = reached.iter().map(Arc::clone).collect();
    // `#` is no entry of the map, and neither is a pointer naming no body, so the reachability
    // walk skips both; the nodes it reached are asked which references they contain.
    let bodies = reached
        .iter()
        .filter_map(|uri| definitions.get(uri.as_ref() as &str));
    for node in std::iter::once(schema).chain(bodies) {
        let mut referenced = Vec::new();
        emptiness::collect_classified_references(
            node,
            emptiness::Position::InPlace,
            &mut referenced,
        );
        pointers.extend(referenced.drain(..).map(|(uri, _)| Arc::clone(uri)));
    }
    pointers
}

/// Every pointer `nodes` read, and every pointer `roots` read where a node reads `#`.
fn pointers_read_by(
    nodes: &[&Schema],
    roots: &[&Schema],
    definitions: &DefinitionMap,
) -> BTreeSet<Arc<str>> {
    // Only the reachable targets are walked: a leaf pays for what it names, not for the document
    // it came out of.
    let mut reachable = BTreeSet::new();
    for node in nodes {
        reachable.extend(pointers_read(node, definitions));
    }
    // Through the roots passed in: a handle's own root still names keys a merge renamed, which the
    // merged map does not hold.
    if reachable.contains(ROOT_DEFINITION_KEY) {
        for root in roots {
            reachable.extend(pointers_read(root, definitions));
        }
    }
    reachable
}

/// Intersections `covers` may spend on its difference, the last resort after the containment check
/// and a value scan; a caller comparing two wide documents still gets a result.
const COVERS_DIFFERENCE_BUDGET: u64 = 20_000;
/// Intersections `covers` may spend on the difference with one restriction of the covering schema.
const COVERS_RESTRICTION_BUDGET: u64 = 2_000;
/// Intersections `covers` may spend looking for a value that refutes the coverage: what one
/// restriction may spend, a tenth of the difference it runs ahead of, so a search that finds
/// nothing adds little to a comparison that ends undecided.
const COVERS_REFUTING_VALUE_BUDGET: u64 = 2_000;
/// Intersections `covers` may spend proving the coverage on the parts the two sides hold in the
/// same places: what one restriction may spend, so a proof that fails adds little to a comparison
/// that goes on to look for a refuting value.
const COVERS_PROOF_IN_STEP_BUDGET: u64 = 2_000;
/// How many properties deep `covers` looks for a single restriction to refute with.
const RESTRICTION_DEPTH: usize = 4;
/// How many objects deep `satisfiability` looks for the values required keys need.
const REQUIRED_DEPTH: usize = 64;

/// Object schemas that each keep one restriction of `schema`: its required keys, or one property
/// down to one restriction of that property. Each accepts every object `schema` accepts.
fn single_restrictions(
    schema: &Schema,
    ctx: &CanonicalizationContext,
    depth: usize,
) -> Vec<Schema> {
    let resolved = algebra::follow_references(schema.clone(), ctx);
    let SchemaKind::Object(leaf) = resolved.kind() else {
        return Vec::new();
    };
    let leaf = leaf.get();
    let mut restrictions = Vec::new();
    if !leaf.required.is_empty() {
        restrictions.push(algebra::object_leaf(
            ObjectLeaf {
                required: leaf.required.clone(),
                ..ObjectLeaf::default()
            },
            ctx,
        ));
    }
    let holding = |key: &Arc<str>, child: Schema| {
        algebra::object_leaf(
            ObjectLeaf {
                properties: PropertyMap::from_sorted(vec![(Arc::clone(key), child)]),
                ..ObjectLeaf::default()
            },
            ctx,
        )
    };
    for (key, child) in leaf.properties.as_slice() {
        restrictions.push(holding(key, child.clone()));
    }
    if depth > 0 {
        for (key, child) in leaf.properties.as_slice() {
            for nested in single_restrictions(child, ctx, depth - 1) {
                restrictions.push(holding(key, nested));
            }
        }
    }
    restrictions
}

/// Schemas that each keep one restriction of `covering`, taken where `covered` differs from it: a
/// property, the array elements, or a subschema of `allOf` or `anyOf` both describe differently,
/// down to the innermost such place. Each accepts every value `covering` accepts. Empty where the
/// two are equal.
// e.g.  covering {"properties": {"a": {"properties": {"b": {"type": "string"}}}, "c": {"type": "null"}}}
//       covered  {"properties": {"a": {"properties": {"b": {}}}, "c": {"type": "null"}}}
//       =>  [{"properties": {"a": {"properties": {"b": {"type": "string"}}}}}]
fn restrictions_where_differing(
    covering: &Schema,
    covered: &Schema,
    ctx: &CanonicalizationContext,
    depth: usize,
) -> Vec<Schema> {
    if covering == covered {
        return Vec::new();
    }
    let this = algebra::follow_references(covering.clone(), ctx);
    let other = algebra::follow_references(covered.clone(), ctx);
    if this == other {
        return Vec::new();
    }
    let mut restrictions = Vec::new();
    // The arms are guarded on the depth, so they cannot be enumerated.
    #[allow(clippy::wildcard_enum_match_arm)]
    match (this.kind(), other.kind()) {
        (SchemaKind::Object(this), SchemaKind::Object(other)) if depth > 0 => {
            for (key, child) in this.get().properties.as_slice() {
                let nested = match other.get().properties.get(key) {
                    Some(counterpart) => {
                        restrictions_where_differing(child, counterpart, ctx, depth - 1)
                    }
                    None => vec![child.clone()],
                };
                restrictions.extend(nested.into_iter().map(|nested| {
                    algebra::object_leaf(
                        ObjectLeaf {
                            properties: PropertyMap::from_sorted(vec![(Arc::clone(key), nested)]),
                            ..ObjectLeaf::default()
                        },
                        ctx,
                    )
                }));
            }
        }
        (SchemaKind::Array(this), SchemaKind::Array(other)) => {
            if let (Some(items), Some(counterpart)) = (&this.get().items, &other.get().items) {
                let nested = restrictions_where_differing(items, counterpart, ctx, depth);
                restrictions.extend(nested.into_iter().map(|nested| {
                    algebra::array_leaf(
                        ArrayLeaf {
                            // `items` describes only the elements past the prefix.
                            prefix: this.get().prefix.clone(),
                            items: Some(nested),
                            ..ArrayLeaf::default()
                        },
                        ctx,
                    )
                }));
            }
        }
        (SchemaKind::AllOf(these), SchemaKind::AllOf(others))
            if these.as_slice().len() == others.as_slice().len() =>
        {
            restrictions.push(covering.clone());
            let pairs = || these.as_slice().iter().zip(others.as_slice());
            // What both sides require alike stays beside each restriction, unless it names a
            // target: negating a whole target costs more than the restriction saves.
            let shared: Vec<&Schema> = pairs()
                .filter(|(branch, counterpart)| {
                    branch == counterpart && !branch.contains_reference()
                })
                .map(|(branch, _)| branch)
                .collect();
            for (branch, counterpart) in pairs() {
                if branch == counterpart {
                    continue;
                }
                for nested in restrictions_where_differing(branch, counterpart, ctx, depth) {
                    if nested == *branch && matches!(branch.kind(), SchemaKind::Reference(_)) {
                        continue;
                    }
                    restrictions.push(shared.iter().fold(nested, |restriction, shared_branch| {
                        algebra::intersect(restriction, (*shared_branch).clone(), ctx)
                    }));
                }
            }
        }
        (SchemaKind::AnyOf(these), SchemaKind::AnyOf(others))
            if these.as_slice().len() == others.as_slice().len() =>
        {
            restrictions.push(covering.clone());
            let mut differing = false;
            let branches: Vec<Schema> = these
                .as_slice()
                .iter()
                .zip(others.as_slice())
                .map(|(branch, counterpart)| {
                    let nested = restrictions_where_differing(branch, counterpart, ctx, depth)
                        .into_iter()
                        .find(|nested| nested != branch);
                    if let Some(nested) = nested {
                        differing = true;
                        return nested;
                    }
                    // A branch the other side shares keeps what it requires without naming a
                    // target.
                    let SchemaKind::AllOf(all_of_branches) = branch.kind() else {
                        return branch.clone();
                    };
                    all_of_branches
                        .as_slice()
                        .iter()
                        .filter(|all_of_branch| !all_of_branch.contains_reference())
                        .cloned()
                        .reduce(|left, right| algebra::intersect(left, right, ctx))
                        .unwrap_or_else(|| branch.clone())
                })
                .collect();
            if differing {
                restrictions.push(algebra::union(branches, ctx));
            }
        }
        _ => {}
    }
    if restrictions.is_empty() {
        // The two differ in something other than a shared property or the elements.
        restrictions.push(covering.clone());
    }
    restrictions
}

/// `Some(true)` when the leaf's own size or value window is enough to pick a value out of, `None`
/// when something else narrows which values are left. `None` is not "no value": such a leaf
/// usually does hold values, but saying so needs a value nothing here found.
fn holds_a_value(window_is_enough: bool) -> Option<bool> {
    window_is_enough.then_some(true)
}

/// Whether `#` is reachable from `schema`, named there or in a target it reads. Such a node reads
/// the document root, so which document it belongs to decides what it accepts.
pub(crate) fn reads_document_root(schema: &Schema, definitions: &DefinitionMap) -> bool {
    pointers_read(schema, definitions).contains(ROOT_DEFINITION_KEY)
}

/// What a node can read of its document: the bodies it reaches, and the root when it names `#`.
/// Two nodes written the same way differ only where these differ; the rest of the document is
/// bookkeeping the node cannot observe.
fn document_slice(schema: &Schema, document: &Document) -> (Option<Schema>, DefinitionMap) {
    let mut pointers = pointers_read(schema, &document.definitions);
    // `#` names the root, and reading the root is reading everything the root reads.
    let root = pointers.contains(ROOT_DEFINITION_KEY).then(|| {
        pointers.extend(pointers_read(&document.root, &document.definitions));
        document.root.clone()
    });
    let targets = pointers
        .into_iter()
        .filter_map(|uri| {
            let body = document.definitions.get(uri.as_ref() as &str)?;
            Some((uri, body.clone()))
        })
        .collect();
    (root, targets)
}

/// How a schema that is its own document root is written once the root moves under a key.
#[derive(Clone, Copy, PartialEq, Eq)]
enum RootWritten {
    /// A pointer to the key, so a proof over the two roots compares them by name.
    AsPointer,
    /// The root's body, so the restrictions it holds are read where it is compared.
    AsBody,
}

/// What a handle's pointers name: `#` its root, every other pointer an entry of its map. The two
/// travel together, or a handle read on its own binds `#` to itself.
#[derive(Clone, Debug, Eq)]
struct Document {
    root: Schema,
    definitions: Arc<DefinitionMap>,
    /// The definition keys naming a body written inside this document. Renaming one apart when two
    /// documents merge keeps both meanings; renaming a retrieved resource's key would instead hide
    /// that the two documents read that resource differently.
    local: Arc<BTreeSet<Arc<str>>>,
}

impl Document {
    /// The schema `uri` names: `#` the root, every other pointer an entry of the map.
    fn target(&self, uri: &str) -> Option<&Schema> {
        if uri == ROOT_DEFINITION_KEY {
            return Some(&self.root);
        }
        self.definitions.get(uri)
    }
}

impl PartialEq for Document {
    fn eq(&self, other: &Self) -> bool {
        self.root == other.root
            && (Arc::ptr_eq(&self.definitions, &other.definitions)
                || self.definitions == other.definitions)
    }
}

/// A canonicalized schema, with the document its references resolve through.
#[derive(Clone, Debug)]
pub struct CanonicalSchema {
    inner: Schema,
    draft: Draft,
    /// Which numbers an `integer` of this schema accepts. A document of a later draft reading a
    /// Draft 4 resource keeps what Draft 4 says.
    integers: IntegerRule,
    pattern_options: PatternEngineOptions,
    validate_formats: bool,
    formats: FormatSettings,
    /// Shared with every child handle.
    document: Document,
}

// Draft, format-assertion policy and pattern engine are part of a schema's identity, not just its
// IR: the operations refuse to combine operands that disagree on any of them.
impl PartialEq for CanonicalSchema {
    fn eq(&self, other: &Self) -> bool {
        self.draft == other.draft
            && self.integers == other.integers
            && self.validate_formats == other.validate_formats
            && self.formats == other.formats
            && self.pattern_options == other.pattern_options
            && self.inner == other.inner
            && self.reads_same_document_as(other)
    }
}

impl Eq for CanonicalSchema {}

impl PartialOrd for CanonicalSchema {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for CanonicalSchema {
    fn cmp(&self, other: &Self) -> Ordering {
        self.inner
            .cmp(&other.inner)
            .then_with(|| self.draft.cmp(&other.draft))
            .then_with(|| self.integers.cmp(&other.integers))
            .then_with(|| self.validate_formats.cmp(&other.validate_formats))
            .then_with(|| self.formats.cmp(&other.formats))
            .then_with(|| self.pattern_options.cmp(&other.pattern_options))
            // A node is told apart by the part of its document it can read, so two written the same
            // way and reading the same bodies are one schema whichever documents they came out of.
            .then_with(|| {
                if self.document == other.document || self.reads_no_document() {
                    return Ordering::Equal;
                }
                document_slice(&self.inner, &self.document)
                    .cmp(&document_slice(&other.inner, &other.document))
            })
    }
}

// The definition map is left out so a handle does not hash its whole document; handles differing
// only in their targets collide.
impl Hash for CanonicalSchema {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.inner.hash(state);
        self.draft.hash(state);
        self.integers.hash(state);
        self.validate_formats.hash(state);
        self.formats.hash(state);
        self.pattern_options.hash(state);
    }
}

impl CanonicalSchema {
    /// A handle whose node is the document root, so `#` names that node.
    pub(crate) fn new(
        inner: Schema,
        draft: Draft,
        integers: IntegerRule,
        pattern_options: PatternEngineOptions,
        validate_formats: bool,
        formats: FormatSettings,
        definitions: Arc<DefinitionMap>,
        local: Arc<BTreeSet<Arc<str>>>,
    ) -> Self {
        let document = Document {
            root: inner.clone(),
            definitions,
            local,
        };
        Self {
            inner,
            draft,
            integers,
            pattern_options,
            validate_formats,
            formats,
            document,
        }
    }

    /// A handle for a node read against `document`, which keeps naming whatever it named there.
    fn within(
        inner: Schema,
        draft: Draft,
        integers: IntegerRule,
        pattern_options: PatternEngineOptions,
        validate_formats: bool,
        formats: FormatSettings,
        document: Document,
    ) -> Self {
        Self {
            inner,
            draft,
            integers,
            pattern_options,
            validate_formats,
            formats,
            document,
        }
    }

    /// This schema reading its document root under a definition key in place of `#`, a key neither
    /// its own map nor `taken` holds. It accepts the same values.
    fn with_root_under_a_key(&self, taken: &DefinitionMap, written: RootWritten) -> Self {
        let definitions = &self.document.definitions;
        // One more suffix than there are keys in play always leaves one free.
        let key = (0..=taken.len() + definitions.len())
            .map(|suffix| Arc::<str>::from(format!("{CANONICAL_REFERENCE_PREFIX}root-{suffix}")))
            .find(|key| !taken.contains_key(key) && !definitions.contains_key(key))
            .expect("more suffixes than keys to avoid");
        let renames = AHashMap::from_iter([(Arc::from(ROOT_DEFINITION_KEY), Arc::clone(&key))]);
        let root = rename::rename_references(&self.document.root, &renames);
        let inner = if written == RootWritten::AsPointer && self.inner == self.document.root {
            Schema::new(SchemaKind::Reference(Arc::clone(&key)))
        } else {
            rename::rename_references(&self.inner, &renames)
        };
        let mut definitions = rename::rename_definitions(definitions, &renames);
        definitions.insert(Arc::clone(&key), root.clone());
        let mut local = (*self.document.local).clone();
        local.insert(key);
        Self::within(
            inner,
            self.draft,
            self.integers,
            self.pattern_options,
            self.validate_formats,
            self.formats.clone(),
            Document {
                root,
                definitions: Arc::new(definitions),
                local: Arc::new(local),
            },
        )
    }

    /// Emit this canonical schema back to JSON Schema.
    #[must_use]
    pub fn to_json_schema(&self) -> Value {
        let resources = emit::OtherDrafts::new(self.validate_formats, self.integers);
        if self.inner == self.document.root {
            // Parsing already drops what the document never names, so the whole map belongs here.
            return emit::to_json_schema(
                &self.inner,
                self.draft,
                &self.document.definitions,
                &resources,
            );
        }
        let definitions = emit::reachable_definitions(
            &self.inner,
            &self.document.root,
            &self.document.definitions,
        );
        let value = emit::to_json_schema(&self.inner, self.draft, &definitions, &resources);
        emit::rebind_document_root(value, &self.document.root, self.draft, &resources)
    }

    /// Whether any instance satisfies this schema.
    ///
    /// Only `No` proves the schema accepts nothing; `Unknown` means undecided, not empty. Test for
    /// `No`, and treat `Unknown` like `Yes`.
    #[must_use]
    pub fn satisfiability(&self) -> Satisfiability {
        let mut walked = Vec::new();
        let Some(node) = self.follow_references(&self.inner, &mut walked) else {
            return Satisfiability::Unknown(UnknownSatisfiabilityReason::ExampleNotFound);
        };
        match Self::held_outright(node) {
            Some(true) => return Satisfiability::Yes,
            Some(false) => return Satisfiability::No,
            None => {}
        }
        // No value found is not the same as none existing: a required key or a divisor needs one
        // the arms above do not build. Build it and check it, on a walk that stayed exact.
        let context = self.context_reading(
            &[&self.inner],
            &[&self.document.root],
            &self.document.definitions,
        );
        // Each attempt counts the nodes it visits on its own.
        let required = Cell::new(candidates::NODES);
        if let SchemaKind::Object(leaf) = node.kind() {
            if self.holds_required(leaf.get(), &mut walked, REQUIRED_DEPTH, &context, &required) {
                return Satisfiability::Yes;
            }
        }
        if let SchemaKind::Array(leaf) = node.kind() {
            if self.holds_elements(leaf.get(), &mut walked, REQUIRED_DEPTH, &context, &required) {
                return Satisfiability::Yes;
            }
        }
        let required_only = Cell::new(candidates::NODES);
        if self.has_accepted_candidate(node, &context, &required_only) {
            return Satisfiability::Yes;
        }
        // A key a schema declares without requiring it is what tells two objects apart where only
        // one of them allows it. Objects holding one are tried last.
        let optional = Cell::new(candidates::NODES);
        if self.accepts_candidate(node, candidates::Keys::WithOptional, &context, &optional) {
            return Satisfiability::Yes;
        }
        let stopped_early = context.outgrew_distribution()
            || [&required, &required_only, &optional]
                .iter()
                .any(|left| left.get() == 0);
        Satisfiability::Unknown(if matches!(node.kind(), SchemaKind::Raw(_)) {
            UnknownSatisfiabilityReason::UnsupportedSchema
        } else if stopped_early {
            UnknownSatisfiabilityReason::ExampleSearchTooLarge
        } else {
            UnknownSatisfiabilityReason::ExampleNotFound
        })
    }

    /// The schema `node` stands for once every pointer is followed, with the pointers followed
    /// added to `walked`. `None` where a pointer names nothing or the chain returns to a pointer
    /// in `walked`, which would not terminate.
    fn follow_references<'a>(
        &'a self,
        mut node: &'a Schema,
        walked: &mut Vec<&'a Arc<str>>,
    ) -> Option<&'a Schema> {
        // A pointer and the schema it names accept the same values, so the result is the target's.
        while let SchemaKind::Reference(uri) = node.kind() {
            if walked.contains(&uri) {
                return None;
            }
            node = self.document.target(uri)?;
            walked.push(uri);
        }
        Some(node)
    }

    /// What the form of `node` says on its own, without building a value.
    fn held_outright(node: &Schema) -> Option<bool> {
        // Canonicalization reduces what it proves empty to `False`. Every other result here names a
        // value the schema takes: a member it lists, or the shortest value of its type.
        match node.kind() {
            SchemaKind::False => Some(false),
            // `Enum` has at least two members by construction, so it names one outright, and a
            // type set constrains nothing beyond the type, which has values of its own.
            SchemaKind::True
            | SchemaKind::Const(_)
            | SchemaKind::Enum(_)
            | SchemaKind::MultiType(_) => Some(true),
            // A group holds the value set its constructor packed, whose members are all of the
            // group's type; one that kept none of them simplified to `false` instead.
            SchemaKind::TypedGroup { ty, body } => {
                debug_assert!(
                    body.kind()
                        .finite_values()
                        .is_some_and(|values| values.iter().any(|value| value.json_type() == *ty)),
                    "a typed group holds a value of its own type"
                );
                Some(true)
            }
            // A leaf whose window is non-empty by construction holds a value of its own type, as
            // long as nothing beyond that window narrows which values those are.
            SchemaKind::String(leaf) => {
                let leaf = leaf.get();
                holds_a_value(
                    leaf.patterns.is_empty()
                        && leaf.excluded_patterns.is_empty()
                        && leaf.formats.is_empty()
                        && leaf.excluded_formats.is_empty()
                        && leaf.content_media_types.is_empty()
                        && leaf.content_encodings.is_empty()
                        && leaf.encoded_contents.is_empty()
                        && leaf.excluded.is_empty(),
                )
            }

            // The empty array and the empty object are the instances to reach for, where the leaf
            // accepts a value that short and requires nothing of what it would have to hold.
            SchemaKind::Array(leaf) => {
                let leaf = leaf.get();
                holds_a_value(
                    leaf.lengths.contains(&BoundCardinality::from(0))
                        && leaf.contains.is_empty()
                        && leaf.distinctness != Distinctness::SomeRepeated,
                )
            }
            // An object nothing but its size constrains takes as many keys as the size asks for.
            SchemaKind::Object(leaf) => {
                let leaf = leaf.get();
                let any_key = leaf.property_names.is_none()
                    && leaf.additional.is_none()
                    && leaf.pattern_properties.is_empty();
                holds_a_value(
                    (any_key || leaf.sizes.contains(&BoundCardinality::from(0)))
                        && leaf.required.is_empty()
                        && leaf.violations.is_empty(),
                )
            }
            // A numeric window is over the reals, where non-empty does not mean a value can be
            // written down: nothing lies between `1` and its `f64` successor. These and the
            // composite forms are decided by the candidate walk below, which exhibits one.
            SchemaKind::Integer(_)
            | SchemaKind::Number(_)
            | SchemaKind::Not(_)
            | SchemaKind::AllOf(_)
            | SchemaKind::AnyOf(_)
            | SchemaKind::OneOf(_)
            | SchemaKind::Reference(_)
            | SchemaKind::Raw(_) => None,
        }
    }

    /// Whether the object holding exactly the required keys of `leaf` is accepted: each key needs
    /// a value of its own schema, and nothing else may constrain which keys an object has.
    fn holds_required<'a>(
        &'a self,
        leaf: &'a ObjectLeaf,
        walked: &mut Vec<&'a Arc<str>>,
        depth: usize,
        context: &CanonicalizationContext,
        budget: &Cell<u32>,
    ) -> bool {
        if depth == 0
            || !leaf.violations.is_empty()
            || leaf.property_names.is_some()
            || !leaf.pattern_properties.is_empty()
            || !leaf
                .sizes
                .contains(&BoundCardinality::from(leaf.required.len() as u64))
        {
            return false;
        }
        let properties = leaf.properties.as_slice();
        leaf.required.iter().all(|key| {
            let named = properties
                .binary_search_by(|(name, _)| name.cmp(key))
                .ok()
                .map(|index| &properties[index].1);
            // A key no keyword describes takes any value.
            named
                .or(leaf.additional.as_ref())
                .is_none_or(|child| self.holds_value(child, walked, depth - 1, context, budget))
        })
    }

    /// Whether an array of any length in the window of `leaf` is accepted: each index needs a
    /// value of its own schema, repeated past the prefix, and nothing else may constrain which
    /// elements an array has.
    fn holds_elements<'a>(
        &'a self,
        leaf: &'a ArrayLeaf,
        walked: &mut Vec<&'a Arc<str>>,
        depth: usize,
        context: &CanonicalizationContext,
        budget: &Cell<u32>,
    ) -> bool {
        if depth == 0
            || !leaf.contains.is_empty()
            || leaf.distinctness != Distinctness::Unconstrained
        {
            return false;
        }
        leaf.prefix
            .iter()
            .chain(&leaf.items)
            .all(|child| self.holds_value(child, walked, depth - 1, context, budget))
    }

    /// Whether `node` accepts some value, decided one object level at a time.
    fn holds_value<'a>(
        &'a self,
        node: &'a Schema,
        walked: &mut Vec<&'a Arc<str>>,
        depth: usize,
        context: &CanonicalizationContext,
        budget: &Cell<u32>,
    ) -> bool {
        // A schema read through several keys is decided once per key, so the count bounds the walk.
        let Some(left) = budget.get().checked_sub(1) else {
            return false;
        };
        budget.set(left);
        let followed = walked.len();
        let held = self.follow_references(node, walked).is_some_and(|node| {
            match (Self::held_outright(node), node.kind()) {
                (Some(held), _) => held,
                (None, SchemaKind::Object(leaf)) => {
                    self.holds_required(leaf.get(), walked, depth, context, budget)
                        || self.has_accepted_candidate(node, context, budget)
                }
                (None, SchemaKind::Array(leaf)) => {
                    self.holds_elements(leaf.get(), walked, depth, context, budget)
                        || self.has_accepted_candidate(node, context, budget)
                }
                (None, _) => self.has_accepted_candidate(node, context, budget),
            }
        });
        // Only the pointers on the way down to this key can lead back to it.
        walked.truncate(followed);
        held
    }

    /// Whether a value built for `node` is one it accepts.
    fn has_accepted_candidate(
        &self,
        node: &Schema,
        context: &CanonicalizationContext,
        budget: &Cell<u32>,
    ) -> bool {
        if self.accepts_candidate(node, candidates::Keys::Required, context, budget) {
            return true;
        }
        // A key checked against a name schema holding a pointer decides nothing. The node with each
        // target in place of its pointer accepts the same values.
        if node.contains_reference() {
            let read = algebra::computed_exactly(context, || {
                containment::read_through_pointers(node, context)
            });
            return read.is_some_and(|read| {
                read != *node
                    && self.accepts_candidate(&read, candidates::Keys::Required, context, budget)
            });
        }
        false
    }

    /// Whether some value built for `node` is one it accepts.
    fn accepts_candidate(
        &self,
        node: &Schema,
        keys: candidates::Keys,
        context: &CanonicalizationContext,
        budget: &Cell<u32>,
    ) -> bool {
        // Each candidate is checked as it is built, so the walk stops at the first one accepted.
        let mut accepted = false;
        let _ = candidates::search(
            node,
            &|uri| self.document.target(uri),
            candidates::DEPTH,
            keys,
            budget,
            context,
            &mut |candidate| {
                let (verdict, inexact) = context.probe(|| {
                    algebra::accepts_written_value(
                        node,
                        &candidate,
                        UncheckableKeyword::Undecided,
                        context,
                    )
                });
                if verdict == Verdict::Accepts && !inexact && !context.outgrew_distribution() {
                    accepted = true;
                    return ControlFlow::Break(());
                }
                ControlFlow::Continue(())
            },
        );
        accepted
    }

    /// Whether this node contains no `$ref` at all, so nothing of its document can be seen through
    /// it.
    /// The common case, and decided by a scan of the node rather than a walk of the map.
    fn reads_no_document(&self) -> bool {
        !self.inner.contains_reference()
    }

    /// Whether two equal nodes read the same part of their documents, which is all either can
    /// observe of the document it came out of.
    fn reads_same_document_as(&self, other: &Self) -> bool {
        if self.document == other.document {
            return true;
        }
        // The two nodes are equal, so they contain the same references - none, in this case.
        if self.reads_no_document() {
            return true;
        }
        // The two nodes are equal, so they contain the same references and one walk covers both.
        let mut pointers = pointers_read(&self.inner, &self.document.definitions);
        if pointers.contains(ROOT_DEFINITION_KEY) {
            if self.document.root != other.document.root {
                return false;
            }
            pointers.extend(pointers_read(
                &self.document.root,
                &self.document.definitions,
            ));
        }
        pointers.iter().all(|uri| {
            self.document.definitions.get(uri.as_ref() as &str)
                == other.document.definitions.get(uri.as_ref() as &str)
        })
    }

    /// Borrow the internal canonical IR kind.
    #[must_use]
    pub(crate) fn schema_kind(&self) -> &SchemaKind {
        self.inner.kind()
    }

    #[must_use]
    pub fn draft(&self) -> Draft {
        self.draft
    }

    /// Whether an `integer` of this schema rejects a whole number written with a fraction, like
    /// `1.0`. Draft 4 says so, and a schema of a later draft that reads a Draft 4 resource keeps
    /// it.
    #[must_use]
    pub fn excludes_integer_valued_floats(&self) -> bool {
        self.integers == IntegerRule::WrittenWithoutFraction
    }

    /// Wrap a child IR node in a handle sharing this schema's draft, options, and document.
    pub(crate) fn wrap_child(&self, child: &Schema) -> Self {
        Self::within(
            child.clone(),
            self.draft,
            self.integers,
            self.pattern_options,
            self.validate_formats,
            self.formats.clone(),
            self.document.clone(),
        )
    }

    /// The reference target registered under `uri`, or the document itself under `#`.
    ///
    /// A `#` inside the target refers to the document the target was written in, not to the
    /// target itself.
    #[must_use]
    pub fn definition(&self, uri: &str) -> Option<CanonicalSchema> {
        if uri == ROOT_DEFINITION_KEY {
            return Some(self.wrap_child(&self.document.root));
        }
        self.document
            .definitions
            .get(uri)
            .map(|body| self.wrap_child(body))
    }

    /// Every reference target of this handle's document, keyed by its URI, including ones this
    /// node does not reach.
    pub fn definitions(&self) -> impl ExactSizeIterator<Item = (String, CanonicalSchema)> + '_ {
        self.document
            .definitions
            .iter()
            .map(|(uri, body)| (uri.to_string(), self.wrap_child(body)))
    }

    /// Every value both schemas accept.
    ///
    /// # Errors
    ///
    /// [`CanonicalizationError::IncompatibleOperands`] when the operands cannot be combined,
    /// [`CanonicalizationError::UnsupportedOperand`] when either side is unsupported, and
    /// [`CanonicalizationError::UnsupportedResult`] when the canonical form cannot express their
    /// intersection exactly.
    pub fn intersect(&self, other: &Self) -> Result<Self, CanonicalizationError> {
        self.combine(other, |left, right, ctx, _| {
            // The identities, checked on the operands as handed in: both are canonical already, so
            // reading their pointers through would simplify them more and `a & a == a` would fail.
            match (left.kind(), right.kind()) {
                _ if left == right => return Some(left.clone()),
                (SchemaKind::True, _) | (_, SchemaKind::False) => return Some(right.clone()),
                (SchemaKind::False, _) | (_, SchemaKind::True) => return Some(left.clone()),
                _ => {}
            }
            Some(algebra::intersect(left.clone(), right.clone(), ctx))
        })
    }

    /// Every value either schema accepts.
    ///
    /// # Errors
    ///
    /// [`CanonicalizationError::IncompatibleOperands`] when the operands cannot be combined,
    /// [`CanonicalizationError::UnsupportedOperand`] when either side is unsupported, and
    /// [`CanonicalizationError::UnsupportedResult`] when the canonical form cannot express their
    /// union exactly.
    pub fn union(&self, other: &Self) -> Result<Self, CanonicalizationError> {
        self.combine(other, |left, right, ctx, _| {
            // The identities, kept in the form handed in for the same reason.
            match (left.kind(), right.kind()) {
                _ if left == right => return Some(left.clone()),
                (SchemaKind::False, _) | (_, SchemaKind::True) => return Some(right.clone()),
                (SchemaKind::True, _) | (_, SchemaKind::False) => return Some(left.clone()),
                _ => {}
            }
            Some(algebra::union(vec![left.clone(), right.clone()], ctx))
        })
    }

    /// Every value this schema accepts and `other` rejects (`self \ other`).
    ///
    /// `old.subtract(&new)` accepts the values `old` accepts and `new` rejects, so it accepts
    /// nothing exactly when `new` accepts everything `old` does.
    ///
    /// Schemas of different drafts are each read under their own draft, and the result is written
    /// under the earlier of the two drafts.
    ///
    /// # Errors
    ///
    /// [`CanonicalizationError::IncompatibleOperands`] when two schemas of one draft disagree on
    /// asserting `format`, or any two on the pattern engine,
    /// [`CanonicalizationError::UnsupportedOperand`] when either side is unsupported, and
    /// [`CanonicalizationError::UnsupportedResult`] when the canonical form cannot express `other`'s
    /// negation, or the intersection with it, exactly, or the earlier draft has no keyword for it.
    pub fn subtract(&self, other: &Self) -> Result<Self, CanonicalizationError> {
        if let Some((this, other)) = self.under_shared_draft(other) {
            let difference = this.subtract(&other)?;
            // The earlier draft may lack a keyword for what the later operand holds.
            return if difference.has_keywords_for_its_draft() {
                Ok(difference)
            } else {
                Err(CanonicalizationError::UnsupportedResult)
            };
        }
        self.check_operands(other)?;
        let merged = self.merged_definitions(other)?;
        let reachable = merged.reachable();
        let cyclic = emptiness::cyclic_definition_keys(&merged.definitions, &reachable);
        let difference =
            self.combine_merged(&merged, cyclic.clone(), |left, right, ctx, definitions| {
                let same_document = self.document.definitions.as_ref() == definitions;
                Self::difference(left, right, ctx, definitions, same_document)
            });
        match &difference {
            Ok(found) if !matches!(found.schema_kind(), SchemaKind::False) => {}
            Err(CanonicalizationError::UnsupportedResult) => {}
            _ => return difference,
        }
        // Operands that read no pointer compare the same way however their pointers are read, and
        // taking nothing away leaves this schema as it stands.
        if reachable.is_empty() || matches!(merged.right.kind(), SchemaKind::False) {
            return difference;
        }
        // Told apart by name, two names for one target read as two schemas, and a pointer reads
        // as another schema than a copy of its target, which leaves a difference where `other`
        // holds this schema. Asked again with every group of equal targets under one name, then
        // with every pointer read as its target - on a copy, so a difference that stays keeps the
        // names its operands hold.
        let shared = merged.sharing_names(&reachable, &cyclic);
        let renamed = shared.is_some();
        let (operands, cyclic_under_names) = match &shared {
            Some((shared, cyclic)) => (shared, cyclic.clone()),
            None => (&merged, cyclic.clone()),
        };
        let context = self.context_over(&operands.definitions, cyclic_under_names);
        let (removed, taken) = (&operands.right, &operands.left);
        let covered = ((renamed
            && containment::covers(removed, taken, &context) == Verdict::Accepts)
            || containment::covers_through_pointers(removed, taken, &context) == Verdict::Accepts)
            && !context.saw_inexact_intersection()
            && !context.outgrew_distribution();
        if covered {
            return self.combine_merged(&merged, cyclic, |_, _, _, _| Some(Schema::falsy()));
        }
        difference
    }

    /// `self \ other` against a context and map the caller already built, or `None` where the
    /// canonical form cannot express it. The body of [`Self::subtract`], reached directly by the
    /// operations that have the frame in hand and would otherwise build a second one.
    pub(crate) fn difference(
        taken: &Schema,
        removed: &Schema,
        ctx: &CanonicalizationContext,
        definitions: &DefinitionMap,
        same_document: bool,
    ) -> Option<Schema> {
        // A difference that is one of the operands, or empty, needs no negation -
        // and asking for one would decline over a schema whose negation is inexpressible even
        // where the difference itself is free.
        match (taken.kind(), removed.kind()) {
            _ if taken == removed => return Some(Schema::falsy()),
            (SchemaKind::False, _) | (_, SchemaKind::True) => return Some(Schema::falsy()),
            (_, SchemaKind::False) => return Some(taken.clone()),
            _ => {}
        }
        // Operands that share no value, and one that contains the other, have a difference the form
        // gives directly.
        // Under a probe, so an approximated intersection falls through to the negation below, and so
        // does one that rejects a value over a keyword no checker covers.
        let ((intersection, inexact), unchecked) = ctx.probe_unchecked(|| {
            ctx.probe(|| algebra::intersect(taken.clone(), removed.clone(), ctx))
        });
        if !inexact && !unchecked && matches!(intersection.kind(), SchemaKind::False) {
            return Some(taken.clone());
        }
        // `removed` accepts everything `taken` accepts, so the difference is empty. The containment
        // check refuses an equality resting on a keyword no checker covers, and reads through the
        // targets the pointers name.
        if containment::covers(removed, taken, ctx) == Verdict::Accepts {
            return Some(Schema::falsy());
        }
        // Negating a keyword no checker covers rejects, for the algebra, only the values it reads
        // as satisfying the keyword, while the validator rejects every value; the two agree only
        // where `taken` requires the same keywords.
        if !algebra::uncheckable_string_keywords(removed, ctx)
            .is_subset(&algebra::uncheckable_string_keywords(taken, ctx))
        {
            return None;
        }
        // On the operation's own context, so the negation reads the same targets; the probe keeps
        // what it approximated deciding only itself. Sharing a document keeps `#` naming the root
        // both operands were read against.
        let ((negation, inexact), unchecked) = ctx.probe_unchecked(|| {
            ctx.probe(|| negate::negate_if_expressible(removed, definitions, ctx))
        });
        let negation = negation?;
        // Across documents, a negation naming `#` would name the wrong root on the side that did
        // not provide it.
        if !same_document && reads_document_root(&negation, definitions) {
            return None;
        }
        // A negation built around an intersection the form could only approximate, around a string
        // only a checker decides, or around whatever a walk that ran out of intersections had
        // reached, is no negation to subtract with.
        if inexact || unchecked || ctx.outgrew_distribution() {
            return None;
        }
        // `taken` may list a value that only a checker tells apart from what is removed.
        // e.g.  anyOf [{"format": "x-custom"}, {"const": "a"}] \ {"format": "x-custom"}
        let (difference, unchecked) =
            ctx.probe_unchecked(|| algebra::intersect(taken.clone(), negation, ctx));
        (!unchecked).then_some(difference)
    }

    /// The frame every set operation shares: combinable operands, one context, and the document the
    /// result belongs to. `op` declines what the canonical form cannot express exactly.
    fn combine(
        &self,
        other: &Self,
        op: impl FnOnce(&Schema, &Schema, &CanonicalizationContext, &DefinitionMap) -> Option<Schema>,
    ) -> Result<Self, CanonicalizationError> {
        // One draft, two integer rules: the rule that tells `1` from `1.0` says what both accept.
        if self.draft == other.draft && self.integers != other.integers {
            let integers = self.integers.max(other.integers);
            return self
                .read_under(self.draft, integers, self.validate_formats)
                .combine(
                    &other.read_under(other.draft, integers, other.validate_formats),
                    op,
                );
        }
        self.check_operands(other)?;
        let merged = self.merged_definitions(other)?;
        let cyclic = emptiness::cyclic_definition_keys(&merged.definitions, &merged.reachable());
        self.combine_merged(&merged, cyclic, op)
    }

    /// [`Self::combine`] over operands already merged, `cyclic` being the keys on a cycle among
    /// those they reach.
    fn combine_merged(
        &self,
        merged: &Combined,
        cyclic: BTreeSet<Arc<str>>,
        op: impl FnOnce(&Schema, &Schema, &CanonicalizationContext, &DefinitionMap) -> Option<Schema>,
    ) -> Result<Self, CanonicalizationError> {
        let definitions = &merged.definitions;
        Self::check_document_roots(merged, definitions)?;
        let context = self.context_over(definitions, cyclic);
        let inner = op(&merged.left, &merged.right, &context, definitions)
            .ok_or(CanonicalizationError::UnsupportedResult)?;
        // Running out of intersections leaves whatever the walk had reached, and an approximated
        // one the result was built around is no result at all.
        if context.outgrew_distribution() || context.saw_inexact_intersection() {
            return Err(CanonicalizationError::UnsupportedResult);
        }
        let document = Self::combined_document(merged, &inner, definitions);
        // Formats and content keywords two resources read under different drafts may have met on one
        // string, which no single draft asserting them reads as the string holds them.
        if !self.can_write_strings_of(&inner, &document.definitions) {
            return Err(CanonicalizationError::UnsupportedResult);
        }
        let inner = if merged.root_as_pointer && is_root_pointer(&inner) {
            // A root read as `#` that comes back alone is that root again.
            document.root.clone()
        } else if inner == document.root
            && emptiness::root_inverts_on_an_in_place_cycle(&inner, &document.definitions)
        {
            // Written as the root's own body, the result reads `#` as a copy of that body does,
            // which accepts other values than the root. A handle holding the root's node is the
            // root.
            return Err(CanonicalizationError::UnsupportedResult);
        } else {
            inner
        };
        Ok(Self::within(
            inner,
            self.draft,
            self.integers,
            self.pattern_options,
            self.validate_formats,
            self.formats.clone(),
            document,
        ))
    }

    /// Whether this schema accepts every value `other` accepts.
    ///
    /// Only `Yes` proves containment; `Unknown` means undecided, not disproved, and holds the
    /// reason. Test for `Yes`, and treat `Unknown` like `No`.
    ///
    /// Schemas of different drafts are compared by the values each accepts under its own draft, so
    /// a Draft 4 `integer`, which rejects `1.0`, does not cover a later draft's.
    ///
    /// # Errors
    ///
    /// [`CanonicalizationError::IncompatibleOperands`] when two schemas of one draft disagree on
    /// asserting `format`, or any two on the pattern engine, and
    /// [`CanonicalizationError::UnsupportedOperand`] when either side is unsupported.
    pub fn covers(&self, other: &Self) -> Result<Containment, CanonicalizationError> {
        if let Some((this, other)) = self.under_shared_draft(other) {
            return this.covers(&other);
        }
        self.check_operands(other)?;
        // The result names no target, so where a side reads a root of its own, it reads its root
        // under a key instead: a containment proof assumes keys, and a value is read through a key
        // only, `#` being none.
        if self.document != other.document {
            match (
                reads_document_root(&self.inner, &self.document.definitions),
                reads_document_root(&other.inner, &other.document.definitions),
            ) {
                (true, true) => {
                    let receiver = self
                        .with_root_under_a_key(&other.document.definitions, RootWritten::AsPointer);
                    let argument = other.with_root_under_a_key(
                        &receiver.document.definitions,
                        RootWritten::AsPointer,
                    );
                    return receiver.covers(&argument);
                }
                (true, false) => {
                    return self
                        .with_root_under_a_key(&other.document.definitions, RootWritten::AsBody)
                        .covers(other);
                }
                (false, true) => {
                    return self.covers(
                        &other
                            .with_root_under_a_key(&self.document.definitions, RootWritten::AsBody),
                    );
                }
                (false, false) => {}
            }
        }
        // References resolve through one map, so distinct maps make the two sides incomparable for
        // the same reason they cannot be intersected.
        let merged = self.merged_definitions(other)?;
        let same_document = self.document.definitions.as_ref() == merged.definitions.as_ref();
        let reachable = merged.reachable();
        let mut cyclic = emptiness::cyclic_definition_keys(&merged.definitions, &reachable);
        Self::check_document_roots(&merged, &merged.definitions)?;
        let mut context = self.context_over(&merged.definitions, cyclic.clone());
        let mut contained = containment::covers(&merged.left, &merged.right, &context);
        let proven = contained == Verdict::Accepts
            && !context.saw_inexact_intersection()
            && !context.outgrew_distribution();
        // Told apart by name, two names for one target read as two schemas. The result names no
        // target, so where the names as written prove nothing, both sides are read again with
        // every group of equal targets under one name.
        let shared = if proven {
            None
        } else {
            merged.sharing_names(&reachable, &cyclic)
        };
        let merged = match shared {
            Some((shared, shared_cyclic)) => {
                cyclic = shared_cyclic;
                context = self.context_over(&shared.definitions, cyclic.clone());
                contained = containment::covers(&shared.left, &shared.right, &context);
                shared
            }
            None => merged,
        };
        // Two versions of one document differ in a few parts, each proven where it is. On a
        // context of its own, so what the proof spends or remembers decides nothing after it.
        if contained != Verdict::Accepts {
            let proving = self.context_over(&merged.definitions, cyclic.clone());
            let (proven, outgrew) = proving.capped(COVERS_PROOF_IN_STEP_BUDGET, || {
                containment::covers_in_step(
                    &merged.left,
                    &merged.right,
                    &merged.definitions,
                    &proving,
                )
            });
            if proven && !outgrew && !proving.saw_inexact_intersection() {
                contained = Verdict::Accepts;
            }
        }
        if contained != Verdict::Accepts {
            contained = containment::covers_through_pointers(&merged.left, &merged.right, &context);
        }
        let definitions = &merged.definitions;
        // A walk that approximated, or that ran out of intersections and left whatever it had
        // reached, gives no verdict - each result below is read only where its own walk finished.
        let decided = |verdict: Verdict, decided: Containment| {
            if context.outgrew_distribution() {
                return Some(Containment::Unknown(
                    UnknownContainmentReason::TooManyCombinations,
                ));
            }
            if context.saw_inexact_intersection() {
                return Some(Containment::Unknown(
                    UnknownContainmentReason::InexactKeywordCombination,
                ));
            }
            (verdict == Verdict::Accepts).then_some(decided)
        };
        if let Some(result) = decided(contained, Containment::Yes) {
            return Ok(result);
        }
        // Only a value `other` accepts and this schema rejects refutes the coverage, so the
        // refutation rests on such a value rather than on the proof above having failed. A form
        // listing its members hands them over, and accepting every one of them proves the coverage;
        // every other form leaves the difference to say whether any value is left over at all.
        if let Some(values) = merged.right.kind().finite_values() {
            // Probed, so what the scan approximated does not decide the results after it.
            let (accepted, inexact) = context.probe(|| {
                Verdict::all(values.iter().map(|value| {
                    algebra::accepts_value(
                        &merged.left,
                        value.as_value(),
                        UncheckableKeyword::Undecided,
                        &context,
                    )
                }))
            });
            let accepted = if inexact { Verdict::Unknown } else { accepted };
            let result = match accepted {
                Verdict::Accepts => decided(Verdict::Accepts, Containment::Yes),
                Verdict::Rejects => decided(Verdict::Accepts, Containment::No),
                Verdict::Unknown => decided(Verdict::Unknown, Containment::No),
            };
            if let Some(result) = result {
                return Ok(result);
            }
        }
        // A value built where the two sides differ refutes the coverage before any difference is
        // taken. On a context of its own, so what the search approximates or spends is not
        // remembered for the walks after it.
        let searching = self.context_over(definitions, cyclic.clone());
        let (refuting, _) = searching.capped(COVERS_REFUTING_VALUE_BUDGET, || {
            refutation::refuting_value(
                &Operands {
                    covering: &merged.left,
                    covered: &merged.right,
                    definitions,
                    same_document,
                },
                &searching,
            )
        });
        if refuting.is_some() {
            return Ok(Containment::No);
        }
        // `other \ self` on the frame already built here: `subtract` would merge the maps and
        // re-walk the graph.
        let flipped = Combined {
            definitions: Arc::clone(definitions),
            left: merged.right.clone(),
            right: merged.left.clone(),
            left_root: merged.right_root.clone(),
            right_root: merged.left_root.clone(),
            local: Arc::clone(&merged.local),
            root_as_pointer: merged.root_as_pointer,
        };
        // Bounded: the difference is a side question, and one over two wide schemas costs more than
        // the result is worth. Out of allowance it says `Unknown`, where the long walk almost
        // always lands anyway.
        // Why the whole difference said `Unknown`: the walks over single restrictions that follow
        // it are a second attempt, and what ends them says nothing about the first.
        let reason = Cell::new(UnknownContainmentReason::CounterexampleNotFound);
        // Whether a value is left over once `removed` is taken away; `None` where undecided.
        let left_over = |context: &CanonicalizationContext, removed: &Schema, budget: u64| {
            let ((difference, inexact), outgrew) = context.capped(budget, || {
                context.probe(|| {
                    Self::difference(&merged.right, removed, context, definitions, same_document)
                })
            });
            if outgrew || context.outgrew_distribution() {
                reason.set(UnknownContainmentReason::DifferenceTooLarge);
                return None;
            }
            if inexact {
                reason.set(UnknownContainmentReason::InexactKeywordCombination);
                return None;
            }
            let Some(difference) = difference else {
                reason.set(UnknownContainmentReason::DifferenceNotExpressible);
                return None;
            };
            reason.set(UnknownContainmentReason::CounterexampleNotFound);
            let document = Self::combined_document(&flipped, &difference, definitions);
            let left_over = Self::within(
                difference,
                self.draft,
                self.integers,
                self.pattern_options,
                self.validate_formats,
                self.formats.clone(),
                document,
            );
            match left_over.satisfiability() {
                Satisfiability::Yes => Some(true),
                Satisfiability::No => Some(false),
                Satisfiability::Unknown(_) => None,
            }
        };
        // The restrictions `other` does not share are tried before the whole difference: in two
        // versions of one document they are few, and each costs far less to take away. They run on
        // a context of their own, so what they approximate within their allowance is not
        // remembered for the walks after them.
        let early = self.context_over(definitions, cyclic);
        let (refuted, _) = early.capped(COVERS_DIFFERENCE_BUDGET, || {
            restrictions_where_differing(&merged.left, &merged.right, &early, RESTRICTION_DEPTH)
                .iter()
                .filter(|restriction| **restriction != merged.left)
                .any(|restriction| {
                    left_over(&early, restriction, COVERS_RESTRICTION_BUDGET) == Some(true)
                })
        });
        if refuted {
            return Ok(Containment::No);
        }
        Ok(
            match left_over(&context, &merged.left, COVERS_DIFFERENCE_BUDGET) {
                Some(true) => Containment::No,
                // Nothing left over is the coverage itself, proven the other way round.
                Some(false) => Containment::Yes,
                // A value that breaks one restriction of this schema is a value it rejects, whatever
                // the restrictions that stayed undecided say.
                None => {
                    // A proof that ran out may still hold, which no failed refutation tells.
                    let reason = if context.proof_outgrew() {
                        UnknownContainmentReason::TooManyRecursiveReferences
                    } else {
                        reason.get()
                    };
                    let (refuted, _) = context.capped(COVERS_DIFFERENCE_BUDGET, || {
                        // The restrictions `other` does not share come first: in two versions of one
                        // document they are few, and the rest cannot tell the versions apart.
                        restrictions_where_differing(
                            &merged.left,
                            &merged.right,
                            &context,
                            RESTRICTION_DEPTH,
                        )
                        .iter()
                        .filter(|restriction| **restriction != merged.left)
                        .chain(&single_restrictions(
                            &merged.left,
                            &context,
                            RESTRICTION_DEPTH,
                        ))
                        .any(|restriction| {
                            left_over(&context, restriction, COVERS_RESTRICTION_BUDGET)
                                == Some(true)
                        })
                    });
                    if refuted {
                        Containment::No
                    } else {
                        Containment::Unknown(reason)
                    }
                }
            },
        )
    }

    /// Every value this schema rejects. Negating a schema that accepts nothing returns `true`.
    ///
    /// # Errors
    ///
    /// [`CanonicalizationError::UnsupportedOperand`] when this schema is unsupported, and
    /// [`CanonicalizationError::UnsupportedResult`] where the canonical form cannot express the
    /// negation exactly.
    pub fn negate(&self) -> Result<Self, CanonicalizationError> {
        // A `Raw` operand is unsupported whichever operation reaches it, so a unary one reports it the
        // same way the binary ones do rather than as a negation it could not express.
        if matches!(self.schema_kind(), SchemaKind::Raw(_)) {
            return Err(CanonicalizationError::UnsupportedOperand);
        }
        let context = self.context_reading(
            &[&self.inner],
            &[&self.document.root],
            &self.document.definitions,
        );
        let inner =
            negate::negate_with_definitions(&self.inner, &self.document.definitions, &context)
                .ok_or(CanonicalizationError::UnsupportedResult)?;
        // A negation built around an intersection the form could only approximate, or around
        // whatever a walk that ran out of intersections had reached, is a decline and not a
        // result.
        if context.outgrew_distribution() || context.saw_inexact_intersection() {
            return Err(CanonicalizationError::UnsupportedResult);
        }
        // `negate_with_definitions` declines a negation naming the root, so this one is a root of
        // its own.
        // A resolved negation may name fewer targets than the source; keeping the dead ones
        // would emit unreferenced definitions and block combination with other documents.
        let mut definitions = (*self.document.definitions).clone();
        parse::prune_unreachable_definitions(&inner, &mut definitions);
        // The formats of two branches read under different drafts meet on one string here.
        if !self.can_write_strings_of(&inner, &definitions) {
            return Err(CanonicalizationError::UnsupportedResult);
        }
        let local = retained_private_names(&self.document.local, &definitions);
        Ok(Self::new(
            inner,
            self.draft,
            self.integers,
            self.pattern_options,
            self.validate_formats,
            self.formats.clone(),
            Arc::new(definitions),
            local,
        ))
    }

    /// The document the result of combining these two belongs to. Two nodes of one document combine
    /// inside it. Where the documents differ, `#` on one side keeps naming what it named there, so
    /// the result stays in that document; a result naming no root at all becomes a root of its own.
    fn combined_document(
        other: &Combined,
        inner: &Schema,
        definitions: &Arc<DefinitionMap>,
    ) -> Document {
        // Both maps, pruned to what the result still names; otherwise `definitions()` would list
        // targets nothing emits. The root is read off the *result*: one that simplified its pointer
        // away names none, and keeping one would keep definitions the result cannot reach.
        let root = if !reads_document_root(inner, definitions) {
            inner.clone()
        } else if reads_document_root(&other.left, definitions) {
            other.left_root.clone()
        } else {
            other.right_root.clone()
        };
        // A kept root is reachable in its own right - `definition("#")` returns it - so what it
        // names is kept too.
        let mut retained = emit::reachable_definitions(inner, &root, definitions).into_owned();
        if root != *inner {
            retained.extend(
                emit::reachable_definitions(&root, &root, definitions)
                    .iter()
                    .map(|(uri, body)| (Arc::clone(uri), body.clone())),
            );
        }
        Document {
            local: retained_private_names(&other.local, &retained),
            definitions: Arc::new(retained),
            root,
        }
    }

    /// `#` names the document a node was read against, so two nodes of different documents are
    /// comparable only when at most one of them reads it.
    fn check_document_roots(
        other: &Combined,
        definitions: &Arc<DefinitionMap>,
    ) -> Result<(), CanonicalizationError> {
        // The maps are merged; only the root cannot be. Two roots bind `#` to the same thing when
        // they are written the same way *and* read the same bodies.
        if other.left_root != other.right_root
            && reads_document_root(&other.left, definitions)
            && reads_document_root(&other.right, definitions)
        {
            return Err(CanonicalizationError::IncompatibleOperands(
                OperandMismatch::DocumentRoots,
            ));
        }
        Ok(())
    }

    /// A context for one operation, reading through every target of `definitions` a walk can
    /// finish. A document being canonicalized cannot do this: its bodies are still arriving.
    fn context_reading(
        &self,
        nodes: &[&Schema],
        roots: &[&Schema],
        definitions: &Arc<DefinitionMap>,
    ) -> CanonicalizationContext {
        let reachable = pointers_read_by(nodes, roots, definitions);
        self.context_over(
            definitions,
            emptiness::cyclic_definition_keys(definitions, &reachable),
        )
    }

    fn context_over(
        &self,
        definitions: &Arc<DefinitionMap>,
        cyclic: BTreeSet<Arc<str>>,
    ) -> CanonicalizationContext {
        CanonicalizationContext::new(self.draft, self.pattern_options, self.validate_formats)
            .reading_integers(self.integers)
            .reading_formats(self.formats.clone())
            .resolving(Arc::clone(definitions), cyclic)
    }

    /// Whether a form of this schema's draft can write each string of `inner` and `definitions`.
    fn can_write_strings_of(&self, inner: &Schema, definitions: &DefinitionMap) -> bool {
        iter::once(inner).chain(definitions.values()).all(|schema| {
            emit::strings_have_an_asserting_draft(schema, self.draft, self.validate_formats)
        })
    }

    /// Whether this schema's draft has a keyword for everything the schema and the definitions it
    /// reaches hold.
    fn has_keywords_for_its_draft(&self) -> bool {
        let definitions = emit::reachable_definitions(
            &self.inner,
            &self.document.root,
            &self.document.definitions,
        );
        iter::once(&self.inner)
            .chain(definitions.values())
            .all(|schema| emit::has_keywords_for(schema, self.draft))
    }

    /// Two modeled schemas of different drafts or integer rules, each accepting the same values
    /// under the earlier draft of the two. Where either tells `1` from `1.0`, both do: no other
    /// rule says what both accept.
    fn under_shared_draft(&self, other: &Self) -> Option<(Self, Self)> {
        let modeled = |schema: &Self| !matches!(schema.schema_kind(), SchemaKind::Raw(_));
        if (self.draft == other.draft && self.integers == other.integers)
            || !modeled(self)
            || !modeled(other)
        {
            return None;
        }
        let shared = self.draft.min(other.draft);
        let integers = self.integers.max(other.integers);
        // A draft that leaves `format` unasserted wrote no format into its schema, so asserting
        // them reads both sides as written.
        let validate_formats = self.validate_formats || other.validate_formats;
        Some((
            self.read_under(shared, integers, validate_formats),
            other.read_under(shared, integers, validate_formats),
        ))
    }

    /// This schema accepting the same values under `draft`, which is its own or an earlier one,
    /// with `integers` saying which numbers are integers.
    fn read_under(&self, draft: Draft, integers: IntegerRule, validate_formats: bool) -> Self {
        if self.integers == integers {
            return Self {
                draft,
                validate_formats,
                ..self.clone()
            };
        }
        let context = CanonicalizationContext::new(draft, self.pattern_options, validate_formats)
            .reading_integers(integers)
            .reading_formats(self.formats.clone());
        let read = |schema: &Schema| draft4::under_draft4(schema, &context);
        Self {
            inner: read(&self.inner),
            draft,
            integers,
            pattern_options: self.pattern_options,
            validate_formats,
            formats: self.formats.clone(),
            document: Document {
                root: read(&self.document.root),
                definitions: Arc::new(
                    self.document
                        .definitions
                        .iter()
                        .map(|(key, body)| (Arc::clone(key), read(body)))
                        .collect(),
                ),
                local: Arc::clone(&self.document.local),
            },
        }
    }

    fn check_operands(&self, other: &Self) -> Result<(), CanonicalizationError> {
        // An unknown `$schema` canonicalizes to `Raw` under `Draft::Unknown`, so the modeling check
        // comes first or that document reports a draft mismatch instead.
        if matches!(self.schema_kind(), SchemaKind::Raw(_))
            || matches!(other.schema_kind(), SchemaKind::Raw(_))
        {
            return Err(CanonicalizationError::UnsupportedOperand);
        }
        let mismatch = if self.draft != other.draft {
            OperandMismatch::Drafts {
                left: self.draft,
                right: other.draft,
            }
        } else if self.validate_formats != other.validate_formats {
            OperandMismatch::FormatAssertions
        } else if self.formats.ignores_unknown != other.formats.ignores_unknown {
            OperandMismatch::UnknownFormats
        } else if self.formats != other.formats {
            OperandMismatch::CustomFormats
        } else if self.pattern_options != other.pattern_options {
            OperandMismatch::PatternEngine
        } else {
            return Ok(());
        };
        Err(CanonicalizationError::IncompatibleOperands(mismatch))
    }

    /// Whether an operation reads this schema as `#` rather than as its node.
    ///
    /// The document root is the target of its own `#`. Where it reads itself back on the same value
    /// through `not` or `oneOf`, a copy of its body accepts other values than it does, so the root
    /// takes part as `#` itself.
    fn takes_part_as_root_pointer(&self) -> bool {
        self.inner == self.document.root
            && emptiness::root_inverts_on_an_in_place_cycle(&self.inner, &self.document.definitions)
    }

    /// The map the result resolves references through.
    fn merged_definitions(&self, other: &Self) -> Result<Combined, CanonicalizationError> {
        let ours = &self.document.definitions;
        let theirs = &other.document.definitions;
        let left_as_root_pointer = self.takes_part_as_root_pointer();
        let right_as_root_pointer = other.takes_part_as_root_pointer();
        let mut combined = Combined {
            definitions: Arc::clone(ours),
            left: if left_as_root_pointer {
                root_pointer()
            } else {
                self.inner.clone()
            },
            right: if right_as_root_pointer {
                root_pointer()
            } else {
                other.inner.clone()
            },
            left_root: self.document.root.clone(),
            right_root: other.document.root.clone(),
            local: Arc::clone(&self.document.local),
            root_as_pointer: left_as_root_pointer || right_as_root_pointer,
        };
        // Both sides' private names travel with the result whichever map it keeps, or the operand
        // order would decide which of them a later operation may rename apart.
        if Arc::ptr_eq(ours, theirs) || theirs.is_empty() {
            combined.local = merged_private_names(&self.document.local, &other.document.local);
            return Ok(combined);
        }
        if ours.is_empty() {
            combined.definitions = Arc::clone(theirs);
            combined.local = merged_private_names(&self.document.local, &other.document.local);
            return Ok(combined);
        }
        // A key both maps hold under a different body cannot resolve two ways, so one side takes a
        // fresh name for it and its references follow. Every shared key counts, not just those an
        // operand names: a body is reached through targets too.
        let Some(renames) =
            rename::reconcile(ours, theirs, &self.document.local, &other.document.local)
        else {
            return Err(CanonicalizationError::IncompatibleOperands(
                OperandMismatch::Definitions,
            ));
        };
        let (ours, theirs) = if renames.is_empty() {
            (Arc::clone(ours), Arc::clone(theirs))
        } else {
            combined.left = rename::rename_references(&combined.left, &renames.left);
            combined.right = rename::rename_references(&combined.right, &renames.right);
            combined.left_root = rename::rename_references(&self.document.root, &renames.left);
            combined.right_root = rename::rename_references(&other.document.root, &renames.right);
            combined.local = Arc::new(rename::rename_keys(
                &self.document.local,
                &renames.left,
                &other.document.local,
                &renames.right,
            ));
            (
                Arc::new(rename::rename_definitions(ours, &renames.left)),
                Arc::new(rename::rename_definitions(theirs, &renames.right)),
            )
        };
        if renames.is_empty() {
            combined.local = merged_private_names(&self.document.local, &other.document.local);
        }
        combined.definitions = if theirs.keys().all(|uri| ours.contains_key(uri)) {
            ours
        } else {
            let mut merged = (*ours).clone();
            merged.extend(
                theirs
                    .iter()
                    .map(|(uri, body)| (Arc::clone(uri), body.clone())),
            );
            Arc::new(merged)
        };
        Ok(combined)
    }
}

/// `#`, standing for the document root.
fn root_pointer() -> Schema {
    Schema::new(SchemaKind::Reference(Arc::from(ROOT_DEFINITION_KEY)))
}

/// Whether `schema` is `#` and nothing else.
fn is_root_pointer(schema: &Schema) -> bool {
    matches!(schema.kind(), SchemaKind::Reference(uri) if uri.as_ref() == ROOT_DEFINITION_KEY)
}

/// The private names a pruned map still holds. A marker outliving its body would let a later
/// operation adopt a retrieved resource under that name and rename it apart, where the two
/// documents reading that resource differently must refuse instead.
fn retained_private_names(
    local: &Arc<BTreeSet<Arc<str>>>,
    definitions: &DefinitionMap,
) -> Arc<BTreeSet<Arc<str>>> {
    if local.iter().all(|uri| definitions.contains_key(uri)) {
        return Arc::clone(local);
    }
    Arc::new(
        local
            .iter()
            .filter(|uri| definitions.contains_key(&***uri))
            .map(Arc::clone)
            .collect(),
    )
}

/// Both sets of private names.
fn merged_private_names(
    ours: &Arc<BTreeSet<Arc<str>>>,
    theirs: &Arc<BTreeSet<Arc<str>>>,
) -> Arc<BTreeSet<Arc<str>>> {
    if Arc::ptr_eq(ours, theirs) {
        return Arc::clone(ours);
    }
    Arc::new(ours.union(theirs).map(Arc::clone).collect())
}

/// What both operands resolve through, and the two nodes as the merge left them: a `$defs` key the
/// two documents bound differently is renamed apart on one side, and that side's node follows.
struct Combined {
    definitions: Arc<DefinitionMap>,
    left: Schema,
    right: Schema,
    left_root: Schema,
    right_root: Schema,
    local: Arc<BTreeSet<Arc<str>>>,
    /// Whether an operand is a document root read as `#`.
    root_as_pointer: bool,
}

impl Combined {
    /// Every pointer the two nodes read.
    fn reachable(&self) -> BTreeSet<Arc<str>> {
        pointers_read_by(
            &[&self.left, &self.right],
            &[&self.left_root, &self.right_root],
            &self.definitions,
        )
    }

    /// These operands with every group of equal targets they reach under one name, beside the
    /// keys on a cycle under those names. `None` where every target already has one name.
    fn sharing_names(
        &self,
        reachable: &BTreeSet<Arc<str>>,
        cyclic: &BTreeSet<Arc<str>>,
    ) -> Option<(Self, BTreeSet<Arc<str>>)> {
        // One target has one name already.
        if reachable.len() < 2 {
            return None;
        }
        let shared = rename::shared_names(&self.definitions, reachable, cyclic);
        if shared.is_empty() {
            return None;
        }
        let renamed = Self {
            definitions: Arc::new(
                self.definitions
                    .iter()
                    .map(|(uri, body)| (Arc::clone(uri), rename::rename_references(body, &shared)))
                    .collect(),
            ),
            left: rename::rename_references(&self.left, &shared),
            right: rename::rename_references(&self.right, &shared),
            left_root: rename::rename_references(&self.left_root, &shared),
            right_root: rename::rename_references(&self.right_root, &shared),
            local: Arc::clone(&self.local),
            root_as_pointer: self.root_as_pointer,
        };
        // A key on a cycle shares its name only with keys on cycles that expand alike, so the
        // names of the keys on cycles are the keys on cycles under the shared names.
        let cyclic = cyclic
            .iter()
            .map(|uri| shared.get(uri).map_or_else(|| Arc::clone(uri), Arc::clone))
            .collect();
        Some((renamed, cyclic))
    }
}
