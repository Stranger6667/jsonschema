//! Merging `allOf` over `$ref` with the schema the reference names.
//!
//! Parsing cannot do this: it runs before the `$defs` bodies are known. The set operations can, so
//! without this pass `canonicalize(doc)` and `intersect` over the same parts give different forms.
//!
//! Unions keep their references, and so does every reference to a body on a reference cycle.

use std::{
    collections::{BTreeMap, BTreeSet},
    mem,
    sync::Arc,
};

use ahash::{AHashMap, AHashSet};
use referencing::Resolver;
use serde_json::Value;

use crate::canonical::{
    algebra,
    context::CanonicalizationContext,
    emptiness::{self, DependencyOrder, KnownTargets},
    ir::{
        ArrayLeaf, ContainsConstraint, Distinctness, NodeResults, Nodes, ObjectLeaf,
        ObjectViolation, PropertyMap, Schema, SchemaKind,
    },
    negate,
    parse::{self, Assumptions, ParseOutput, Pruning},
    CanonicalizationError, DefinitionMap, ROOT_DEFINITION_KEY,
};

/// Intersections one pass may spend. Past it the document is left as parsed: still correct, but
/// different from what the set operations produce for the same schema.
const MERGE_BUDGET: u64 = 40_000;

/// Merge rounds one schema may take to stop changing. A round can rebuild a leaf without reading
/// targets, leaving `allOf`s the next round merges; past the cap the last round's form stands.
const MERGE_ROUNDS: usize = 8;

/// `value`'s canonical form: every target a proof resolves replaced by `false` or `true`, and every
/// `allOf` merged with the schemas its branches reference.
pub(crate) fn simplified<'a>(
    parsed: ParseOutput,
    value: &'a Value,
    ctx: &CanonicalizationContext,
    resolver: &Resolver<'a>,
) -> Result<ParseOutput, CanonicalizationError> {
    let parse = |assumptions: &Assumptions, pruning| {
        parse::parse_with(value, ctx, resolver, assumptions, pruning)
    };
    let resolved = emptiness::resolve_definitions(&parsed, Assumptions::default(), parse)?;
    let merged = resolve_merged(
        resolved.simplified.unwrap_or(parsed),
        resolved.order,
        resolved.assumptions,
        ctx,
        parse,
    )?;
    Ok(merged.resolved.unwrap_or(merged.merged))
}

/// A document merged, then resolved again over its merged bodies.
pub(crate) struct MergedResolution {
    pub(crate) merged: ParseOutput,
    /// What `parse` makes of the document, merged, once the proofs over the merged bodies resolve
    /// a target the proofs over the parsed ones did not; `None` where they resolve nothing new.
    pub(crate) resolved: Option<ParseOutput>,
}

/// `parsed`, already resolved as far as its parsed bodies prove, merged with what it references
/// and resolved again: a merged body on a cycle can hold what a proof needs, such as a `required`
/// read through a `$ref`. `order` is the order of its bodies, where already known, and
/// `assumptions` are the ones it was parsed under.
pub(crate) fn resolve_merged<E>(
    parsed: ParseOutput,
    order: Option<DependencyOrder>,
    assumptions: Assumptions,
    ctx: &CanonicalizationContext,
    parse: impl Fn(&Assumptions, Pruning) -> Result<Option<ParseOutput>, E>,
) -> Result<MergedResolution, E> {
    let Merged {
        parsed: merged,
        cyclic,
    } = through_targets(parsed, order, Pruning::Prune, ctx);
    if !cyclic.is_some_and(|cyclic| emptiness::may_resolve_a_cycle(&merged, &cyclic)) {
        return Ok(MergedResolution {
            merged,
            resolved: None,
        });
    }
    let resolved = emptiness::resolve_definitions(&merged, assumptions, |assumptions, pruning| {
        Ok(parse(assumptions, pruning)?
            .map(|parsed| through_targets(parsed, None, pruning, ctx).parsed))
    })?
    .simplified;
    Ok(MergedResolution { merged, resolved })
}

/// A document with its `allOf`s merged.
struct Merged {
    parsed: ParseOutput,
    /// The bodies left on a reference cycle, or `None` where neither they nor the root are on one.
    cyclic: Option<BTreeSet<Arc<str>>>,
}

/// `parsed` with every `allOf` merged with the schemas its branches reference. `order` is the
/// order of its bodies, where already known.
fn through_targets(
    mut parsed: ParseOutput,
    order: Option<DependencyOrder>,
    pruning: Pruning,
    ctx: &CanonicalizationContext,
) -> Merged {
    let unmerged = |parsed| Merged {
        parsed,
        cyclic: None,
    };
    let Some(mut merged) = MergedDocument::ordered(&parsed, order, ctx) else {
        return unmerged(parsed);
    };
    let Some(root) = merged.merge(&parsed.root) else {
        return unmerged(parsed);
    };
    // Unchanged, the parse output already is the merged form, its unreachable bodies pruned.
    if !merged.merged_a_body && root == parsed.root {
        return unmerged(parsed);
    }
    let cyclic = merged.has_cycles.then(|| mem::take(&mut merged.cyclic));
    parsed.root = root;
    parsed.definitions = merged.into_definitions();
    // Merging inlines targets, which can leave definitions unreferenced.
    if pruning == Pruning::Prune {
        parse::prune_unreachable_definitions(&parsed.root, &mut parsed.definitions);
    }
    Merged { parsed, cyclic }
}

/// A document's bodies merged with what they reference, for merging the schemas read against
/// them the same way.
pub(crate) struct MergedDocument {
    /// One context for the whole pass, so the intersection cache and the budget are shared. It
    /// owns its copy of the map, so a merged body replaces the original and later bodies read it.
    resolving: CanonicalizationContext,
    /// Normalization must not read targets, or it would produce forms the parse cannot.
    plain: CanonicalizationContext,
    /// Whether bodies may be missing, which stops the merge of every schema naming one.
    is_partial: bool,
    /// Whether some body or the root is on a reference cycle.
    has_cycles: bool,
    /// The bodies on a reference cycle.
    cyclic: BTreeSet<Arc<str>>,
    /// Whether the pass changed some body.
    merged_a_body: bool,
    /// The bodies that accept nothing.
    empty_bodies: BTreeSet<Arc<str>>,
}

impl MergedDocument {
    /// `None` where the document cannot be merged: it holds no reference, a shape `can_merge`
    /// refuses, or a body the pass could only approximate.
    pub(crate) fn of(parsed: &ParseOutput, ctx: &CanonicalizationContext) -> Option<Self> {
        Self::ordered(parsed, None, ctx)
    }

    /// [`Self::of`], with the order of the bodies where already known.
    fn ordered(
        parsed: &ParseOutput,
        order: Option<DependencyOrder>,
        ctx: &CanonicalizationContext,
    ) -> Option<Self> {
        if !parsed.has_references || !can_merge(parsed) {
            return None;
        }
        // A body on a cycle is never read through, since a partly merged cycle is meaningless, and
        // leaving them out is what lets `algebra::follow_references` walk without a visited set.
        // The order puts each body after the bodies it references, so one pass suffices instead of
        // one round per level of the chain.
        debug_assert!(
            order.as_ref().is_none_or(|order| {
                *order == emptiness::dependency_order(&parsed.root, &parsed.definitions)
            }),
            "a known order is the order of this document's bodies"
        );
        let order =
            order.unwrap_or_else(|| emptiness::dependency_order(&parsed.root, &parsed.definitions));
        let mut cycles: Option<Cycles> = None;
        let mut cyclic = order.cyclic;
        let mut left_a_cycle = false;
        let mut pass = Self::pass(
            parsed.definitions.clone(),
            &order.keys,
            &cyclic,
            empty_bodies(&parsed.definitions),
            ctx,
        )?;
        let mut merged_a_body = pass.merged_a_body;
        let mut readers: Option<Readers> = None;
        // Merging a body on a cycle can drop the reference that closes it. The body then leaves
        // the cycle, and the bodies reading it merge again, now reading through it. Merging closes
        // no new cycle, so the cycles only shrink and the loop ends.
        while !pass.merged_on_cycles.is_empty() {
            let left = cycles.get_or_insert_with(|| Cycles::of(&cyclic)).split(
                &parsed.root,
                &pass.merged_on_cycles,
                pass.resolving.targets(),
            );
            if left.is_empty() {
                break;
            }
            for uri in &left {
                let was_on_a_cycle = cyclic.remove(uri);
                debug_assert!(was_on_a_cycle, "only a body on a cycle leaves one");
            }
            let readers =
                readers.get_or_insert_with(|| Readers::of(&parsed.root, &parsed.definitions));
            let definitions = pass.resolving.into_targets();
            let rereading: DefinitionMap = readers
                .through(&left)
                .into_iter()
                .map(|uri| {
                    let body = definitions[&uri].clone();
                    (uri, body)
                })
                .collect();
            let next = emptiness::dependency_order(&parsed.root, &rereading);
            debug_assert!(
                next.cyclic.is_subset(&cyclic),
                "merging closes no new cycle"
            );
            pass = Self::pass(definitions, &next.keys, &cyclic, pass.empty, ctx)?;
            merged_a_body |= pass.merged_a_body;
            left_a_cycle = true;
        }
        let has_cycles = if left_a_cycle {
            let on_cycles: DefinitionMap = cyclic
                .iter()
                .map(|uri| (Arc::clone(uri), pass.resolving.targets()[uri].clone()))
                .collect();
            emptiness::dependency_order(&parsed.root, &on_cycles).has_cycles
        } else {
            order.has_cycles
        };
        Some(Self {
            resolving: pass.resolving,
            plain: pass.plain,
            is_partial: false,
            has_cycles,
            cyclic,
            merged_a_body,
            empty_bodies: pass.empty,
        })
    }

    /// One merge of the bodies `keys` names, in that order, over `definitions`.
    fn pass(
        definitions: DefinitionMap,
        keys: &[Arc<str>],
        cyclic: &BTreeSet<Arc<str>>,
        mut empty: BTreeSet<Arc<str>>,
        ctx: &CanonicalizationContext,
    ) -> Option<Pass> {
        let plain = ctx.fresh();
        let mut resolving = resolving_context(definitions, cyclic.clone(), ctx);
        let mut merged_a_body = false;
        let mut merged_on_cycles = Vec::new();
        for uri in keys {
            let body = resolving
                .targets()
                .get(uri)
                .cloned()
                .expect("the order names the map's own keys");
            let merged = merge_until_stable(&body, resolving.targets(), &resolving, &plain, &empty);
            // An approximated result is not a canonical form; keep what the parse built. Both
            // contexts are checked, since the union merges run against `plain`.
            if needed_approximation(&resolving) || needed_approximation(&plain) {
                return None;
            }
            let Some(merged) = merged else {
                continue;
            };
            merged_a_body = true;
            if cyclic.contains(uri) {
                merged_on_cycles.push(Arc::clone(uri));
            }
            if matches!(merged.kind(), SchemaKind::False) {
                empty.insert(Arc::clone(uri));
            }
            resolving.targets_mut().insert(Arc::clone(uri), merged);
        }
        Some(Pass {
            resolving,
            plain,
            merged_a_body,
            merged_on_cycles,
            empty,
        })
    }

    /// The bodies `parsed` read that merge on their own, whatever the rest of the document holds. A
    /// body on a reference cycle, of a shape `mergeable` refuses, or that the pass could only
    /// approximate is left out, and so is every body reading one left out.
    ///
    /// `roots` is how many schemas of the document are read, each with a pass worth of
    /// intersections.
    pub(crate) fn of_mergeable(
        parsed: &ParseOutput,
        ctx: &CanonicalizationContext,
        roots: usize,
    ) -> Self {
        let mut definitions = DefinitionMap::new();
        let mut order = Vec::new();
        for uri in emptiness::targets_first(&parsed.read_definitions) {
            let body = &parsed.read_definitions[&uri];
            if reads_only(body, &definitions) {
                definitions.insert(Arc::clone(&uri), body.clone());
                order.push(uri);
            }
        }
        let empty = empty_bodies(&definitions);
        let mut document = Self {
            resolving: resolving_context(definitions, BTreeSet::new(), ctx)
                .within(MERGE_BUDGET.saturating_mul(u64::try_from(roots).unwrap_or(u64::MAX))),
            plain: ctx.fresh(),
            is_partial: true,
            has_cycles: false,
            cyclic: BTreeSet::new(),
            merged_a_body: false,
            empty_bodies: empty,
        };
        for uri in order {
            let body = &document.definitions()[&uri];
            match document.merge(body) {
                Some(merged) if merged == *body => {}
                Some(merged) => {
                    if matches!(merged.kind(), SchemaKind::False) {
                        document.empty_bodies.insert(Arc::clone(&uri));
                    }
                    document.resolving.targets_mut().insert(uri, merged);
                }
                None => {
                    document.resolving.targets_mut().remove(&uri);
                }
            }
        }
        document
    }

    /// `schema` merged with the document's merged bodies, or `None` where the pass could only
    /// approximate it, or it names a body that `of_mergeable` left out.
    pub(crate) fn merge(&self, schema: &Schema) -> Option<Schema> {
        if self.is_partial && !reads_only(schema, self.definitions()) {
            return None;
        }
        // Each schema is decided on its own: an approximation says nothing about the next one.
        algebra::computed_exactly(&self.plain, || {
            algebra::computed_exactly(&self.resolving, || {
                merge_until_stable(
                    schema,
                    self.definitions(),
                    &self.resolving,
                    &self.plain,
                    &self.empty_bodies,
                )
                .unwrap_or_else(|| schema.clone())
            })
        })
        .flatten()
    }

    pub(crate) fn definitions(&self) -> &DefinitionMap {
        self.resolving.targets()
    }

    /// The context that reads the merged bodies.
    pub(crate) fn context(&self) -> &CanonicalizationContext {
        &self.resolving
    }

    fn into_definitions(self) -> DefinitionMap {
        self.resolving.into_targets()
    }
}

/// The state one merge of a document's bodies leaves.
struct Pass {
    resolving: CanonicalizationContext,
    plain: CanonicalizationContext,
    merged_a_body: bool,
    /// The bodies on a reference cycle the pass merged.
    merged_on_cycles: Vec<Arc<str>>,
    empty: BTreeSet<Arc<str>>,
}

/// The bodies on reference cycles, in groups that no cycle crosses.
struct Cycles {
    members: Vec<Vec<Arc<str>>>,
    cycle_of: AHashMap<Arc<str>, usize>,
}

impl Cycles {
    /// The bodies of `cyclic` as one group, which the first split breaks into its cycles.
    fn of(cyclic: &BTreeSet<Arc<str>>) -> Self {
        Self {
            members: vec![cyclic.iter().cloned().collect()],
            cycle_of: cyclic.iter().map(|uri| (Arc::clone(uri), 0)).collect(),
        }
    }

    /// The keys no longer on a cycle once `merged` hold the bodies in `definitions`. Only the
    /// cycles through a merged body are walked again, since the rest keep their references.
    fn split(
        &mut self,
        root: &Schema,
        merged: &[Arc<str>],
        definitions: &DefinitionMap,
    ) -> Vec<Arc<str>> {
        let walked: BTreeSet<usize> = merged
            .iter()
            .filter_map(|uri| self.cycle_of.get(uri).copied())
            .collect();
        let mut left = Vec::new();
        for index in walked {
            let members = mem::take(&mut self.members[index]);
            let bodies: DefinitionMap = members
                .iter()
                .map(|uri| (Arc::clone(uri), definitions[uri].clone()))
                .collect();
            let cycles = emptiness::cycles(root, &bodies);
            let still: AHashSet<&Arc<str>> = cycles.iter().flatten().collect();
            for uri in &members {
                if !still.contains(uri) {
                    self.cycle_of.remove(uri);
                    left.push(Arc::clone(uri));
                }
            }
            for cycle in cycles {
                let index = self.members.len();
                for uri in &cycle {
                    self.cycle_of.insert(Arc::clone(uri), index);
                }
                self.members.push(cycle);
            }
        }
        left
    }
}

/// The bodies and the root reading each body, as parsed. Merging only inlines what a body
/// already reads, so a body reads nothing these edges miss.
struct Readers(AHashMap<Arc<str>, Vec<Arc<str>>>);

impl Readers {
    fn of(root: &Schema, definitions: &DefinitionMap) -> Self {
        let mut readers: AHashMap<Arc<str>, Vec<Arc<str>>> = AHashMap::new();
        let graph = emptiness::ReferenceGraph::over(root, definitions, &KnownTargets::default());
        for (reader, target) in graph.references() {
            readers.entry(target).or_default().push(reader);
        }
        Self(readers)
    }

    /// The bodies whose merge can change once `left` are read through: their readers, and the
    /// readers of every reader. A reader on a cycle counts: an intersection reads the types it
    /// accepts.
    fn through(&self, left: &[Arc<str>]) -> AHashSet<Arc<str>> {
        let mut found = AHashSet::new();
        let mut pending: Vec<&Arc<str>> = left.iter().collect();
        while let Some(uri) = pending.pop() {
            for reader in self.0.get(uri).into_iter().flatten() {
                if found.insert(Arc::clone(reader)) {
                    pending.push(reader);
                }
            }
        }
        found.remove(ROOT_DEFINITION_KEY);
        found
    }
}

/// What merging one body reads, and what it has merged so far.
struct MergeWalk<'a> {
    definitions: &'a DefinitionMap,
    /// Resolves references, which lets an `allOf` merge.
    ctx: &'a CanonicalizationContext,
    /// Resolves none. The union and negation steps run against it, since a resolving union would
    /// replace a branch with the schema it references, which the parse never does.
    plain: &'a CanonicalizationContext,
    /// The keys whose body in `definitions` is `false`.
    empty_bodies: &'a BTreeSet<Arc<str>>,
    /// The result for each node the walk can come to again.
    merged: NodeResults<Option<Schema>>,
}

/// `merge_nested_all_of` until it stops changing, since one round's rebuilt leaves can hold
/// `allOf`s the next round merges. `None` where the first round changes nothing.
fn merge_until_stable(
    schema: &Schema,
    definitions: &DefinitionMap,
    ctx: &CanonicalizationContext,
    plain: &CanonicalizationContext,
    empty_bodies: &BTreeSet<Arc<str>>,
) -> Option<Schema> {
    let mut walk = MergeWalk {
        definitions,
        ctx,
        plain,
        empty_bodies,
        merged: NodeResults::new(),
    };
    let mut merged: Option<Schema> = None;
    for _ in 0..MERGE_ROUNDS {
        let current = merged.as_ref().unwrap_or(schema);
        let Some(next) = merge_nested_all_of(current, &mut walk) else {
            break;
        };
        merged = Some(next);
        if needed_approximation(ctx) || needed_approximation(plain) {
            break;
        }
    }
    merged
}

/// The keys of the bodies that accept nothing.
fn empty_bodies(definitions: &DefinitionMap) -> BTreeSet<Arc<str>> {
    definitions
        .iter()
        .filter(|(_, body)| matches!(body.kind(), SchemaKind::False))
        .map(|(uri, _)| Arc::clone(uri))
        .collect()
}

/// Whether this run had to approximate anything.
fn needed_approximation(ctx: &CanonicalizationContext) -> bool {
    ctx.saw_inexact_intersection() || ctx.outgrew_distribution()
}

/// A context that resolves references through `definitions`, except to the `cyclic` keys.
fn resolving_context(
    definitions: DefinitionMap,
    cyclic: BTreeSet<Arc<str>>,
    ctx: &CanonicalizationContext,
) -> CanonicalizationContext {
    ctx.fresh()
        .within(MERGE_BUDGET)
        .resolving(Arc::new(definitions), cyclic)
}

/// Whether this document can be merged at all.
///
/// A `propertyNames` or violation schema holding a `$ref` is refused, since resolving it can
/// yield something an object leaf cannot hold.
fn can_merge(parsed: &ParseOutput) -> bool {
    parsed
        .definitions
        .values()
        .chain(std::iter::once(&parsed.root))
        .all(mergeable)
}

/// Whether `schema` can be merged and every body it names is in `definitions`.
fn reads_only(schema: &Schema, definitions: &DefinitionMap) -> bool {
    let mut references = Vec::new();
    emptiness::collect_classified_references(schema, emptiness::Position::InPlace, &mut references);
    references
        .iter()
        .all(|(uri, _)| definitions.contains_key(*uri))
        && mergeable(schema)
}

/// A reference is read through everywhere but in the names and the violations of an object.
fn mergeable(schema: &Schema) -> bool {
    Nodes::of(schema).all(|node| {
        let SchemaKind::Object(leaf) = node.kind() else {
            return true;
        };
        let leaf = leaf.get();
        leaf.property_names
            .iter()
            .chain(leaf.violations.iter().map(|violation| match violation {
                ObjectViolation::NameFails(schema)
                | ObjectViolation::PatternValueFails { schema, .. } => schema,
                ObjectViolation::UndeclaredValueFails { additional, .. } => additional,
            }))
            .all(|schema| !schema.contains_reference())
    })
}

/// `schema` with every `allOf` below it merged, or `None` where that leaves it as it is.
fn merge_nested_all_of(schema: &Schema, walk: &mut MergeWalk<'_>) -> Option<Schema> {
    if !schema.recurs() {
        return merge_node(schema, walk);
    }
    if let Some(known) = walk.merged.get(schema) {
        return known.clone();
    }
    let merged = merge_node(schema, walk);
    walk.merged.remember(schema, merged.clone());
    merged
}

fn merge_node(schema: &Schema, walk: &mut MergeWalk<'_>) -> Option<Schema> {
    let MergeWalk {
        definitions,
        ctx,
        plain,
        empty_bodies,
        ..
    } = *walk;
    let merged = match schema.kind() {
        SchemaKind::AllOf(branches) => {
            let merged_branches = match merge_each(branches.as_slice(), walk) {
                Some(merged_branches) => merged_branches,
                // Nothing changed below and no branch resolves: leave it alone.
                None if !branches
                    .as_slice()
                    .iter()
                    .any(|branch| names_a_body(branch, ctx)) =>
                {
                    return None;
                }
                None => branches.as_slice().to_vec(),
            };
            merged_branches
                .into_iter()
                .reduce(|left, right| algebra::intersect(left, right, ctx))?
        }
        SchemaKind::AnyOf(branches) => {
            let merged = merge_each(branches.as_slice(), walk)?;
            union_of_merged(branches.as_slice(), merged, walk)
        }
        SchemaKind::OneOf(branches) => {
            let choice = match merge_each(branches, walk) {
                Some(choice) => choice,
                // The parse built this `oneOf` from these same branches, and with no reference
                // among them nothing the merge knows can decide it differently.
                None if !branches.iter().any(Schema::contains_reference) => return None,
                None => branches.clone(),
            };
            // Built the way the parse builds a `oneOf`: merging can leave branches repeated or
            // disjoint where the parse saw neither, and the output must reduce as its re-parse
            // would.
            algebra::one_of(
                choice,
                definitions,
                &DefinitionMap::new(),
                &mut Vec::new(),
                ctx,
            )
        }
        SchemaKind::Not(inner) => {
            let body = match merge_nested_all_of(inner, walk) {
                Some(body) => body,
                // A body the parse could not read through, being on a cycle, may have left it.
                None if !inner.contains_reference() => return None,
                None => inner.clone(),
            };
            // The merged body may have a direct negation, or accept nothing: wrapping it as is
            // would leave a `not` the parse never builds, such as `not: false`.
            negate::negate_in_place(&body, definitions, plain)
        }
        SchemaKind::Array(leaf) => {
            let leaf = leaf.get();
            let prefix = merge_each(&leaf.prefix, walk);
            let items = leaf
                .items
                .as_ref()
                .map(|schema| merge_nested_all_of(schema, walk));
            let contains: Vec<Option<Schema>> = leaf
                .contains
                .iter()
                .map(|contains| merge_nested_all_of(&contains.schema, walk))
                .collect();
            // Beside `contains` or `uniqueItems`, a pointer in the tail or in a `contains` entry
            // bounds the length through its target, which only the resolving run can read.
            let reads_a_body = (!leaf.contains.is_empty()
                || matches!(leaf.distinctness, Distinctness::AllDistinct))
                && (leaf
                    .items
                    .as_ref()
                    .is_some_and(|tail| names_a_body(tail, ctx))
                    || leaf
                        .contains
                        .iter()
                        .any(|contains| names_a_body(&contains.schema, ctx)));
            if prefix.is_none()
                && items.as_ref().is_none_or(Option::is_none)
                && contains.iter().all(Option::is_none)
                && !reads_a_body
            {
                return None;
            }
            let items = ArrayLeaf {
                lengths: leaf.lengths.clone(),
                distinctness: leaf.distinctness,
                prefix: prefix.unwrap_or_else(|| leaf.prefix.clone()),
                items: leaf
                    .items
                    .as_ref()
                    .zip(items)
                    .map(|(schema, merged)| merged.unwrap_or_else(|| schema.clone())),
                contains: leaf
                    .contains
                    .iter()
                    .zip(contains)
                    .map(|(contains, merged)| ContainsConstraint {
                        schema: merged.unwrap_or_else(|| contains.schema.clone()),
                        minimum: contains.minimum.clone(),
                        maximum: contains.maximum.clone(),
                    })
                    .collect(),
            };
            algebra::array_leaf(items, ctx)
        }
        SchemaKind::Object(leaf) => {
            let leaf = leaf.get();
            let properties = merge_entries(&leaf.properties, walk);
            let pattern_properties = merge_entries(&leaf.pattern_properties, walk);
            let additional = leaf
                .additional
                .as_ref()
                .and_then(|schema| merge_nested_all_of(schema, walk));
            if properties.is_none() && pattern_properties.is_none() && additional.is_none() {
                return None;
            }
            let keys = ObjectLeaf {
                sizes: leaf.sizes.clone(),
                required: leaf.required.clone(),
                property_names: leaf.property_names.clone(),
                properties: properties.unwrap_or_else(|| leaf.properties.clone()),
                pattern_properties: pattern_properties
                    .unwrap_or_else(|| leaf.pattern_properties.clone()),
                additional: additional.or_else(|| leaf.additional.clone()),
                violations: leaf.violations.clone(),
            };
            algebra::object_leaf(keys, ctx)
        }
        // A reference to `false` matches nothing; anything else keeps the reference.
        SchemaKind::Reference(uri)
            if empty_bodies.contains(uri.as_ref()) && ctx.definition(uri).is_some() =>
        {
            Schema::falsy()
        }
        // A typed group's body is a value set; the rest hold no subschemas.
        SchemaKind::Reference(_)
        | SchemaKind::TypedGroup { .. }
        | SchemaKind::MultiType(_)
        | SchemaKind::String(_)
        | SchemaKind::Integer(_)
        | SchemaKind::Number(_)
        | SchemaKind::Const(_)
        | SchemaKind::Enum(_)
        | SchemaKind::True
        | SchemaKind::False
        | SchemaKind::Raw(_) => return None,
    };
    (merged != *schema).then_some(merged)
}

/// The union of the `merged` branches, with a reference, or a choice of them, in place of the
/// branches `written` beside it where these together accept all it does. Parsing splits an `allOf`
/// over a union into a branch per alternative, each of which can be narrower than the reference.
/// ```text
/// e.g.  allOf [{"$ref": "#/$defs/cat"}, {"not": {"$ref": "#/$defs/dog"}}], whose `kind` constants
///       differ  =>  {"$ref": "#/$defs/cat"}
/// ```
fn union_of_merged(written: &[Schema], merged: Vec<Schema>, walk: &mut MergeWalk<'_>) -> Schema {
    debug_assert_eq!(
        written.len(),
        merged.len(),
        "every branch merges into one branch"
    );
    let mut beside: BTreeMap<&Schema, Vec<usize>> = BTreeMap::new();
    for (index, branch) in written.iter().enumerate() {
        if let SchemaKind::AllOf(parts) = branch.kind() {
            for part in parts.as_slice() {
                if matches!(part.kind(), SchemaKind::Reference(_) | SchemaKind::OneOf(_)) {
                    beside.entry(part).or_default().push(index);
                }
            }
        }
    }
    let mut rejoined = merged.clone();
    let mut rest: BTreeSet<usize> = (0..merged.len()).collect();
    for (part, indexes) in beside {
        if indexes.len() < 2 {
            continue;
        }
        let whole = merge_nested_all_of(part, walk).unwrap_or_else(|| part.clone());
        let is_left = |schema: &Schema| {
            indexes
                .iter()
                .any(|index| parse::union_branches(&merged[*index]).contains(schema))
        };
        // Merging leaves a reference in place, or an alternative of its target as it is, only where
        // nothing beside the reference narrows it.
        if parse::union_branches(&whole).iter().all(|alternative| {
            is_left(alternative)
                || matches!(alternative.kind(), SchemaKind::Reference(uri) if walk
                    .ctx
                    .definition(uri)
                    .is_some_and(|target| parse::union_branches(target).iter().all(is_left)))
        }) {
            for index in indexes {
                rejoined[index] = whole.clone();
                rest.remove(&index);
            }
        }
    }
    if rest.len() == merged.len() {
        return algebra::union(merged, walk.plain);
    }
    let rejoined = algebra::union(rejoined, walk.plain);
    if rest.is_empty() {
        return rejoined;
    }
    // A reference hides its target from the other branches, which may have merged with it.
    let union = algebra::union(merged, walk.plain);
    if negate::union_width(&rejoined) <= negate::union_width(&union) {
        rejoined
    } else {
        union
    }
}

/// `branches` each merged, or `None` where none of them changes.
fn merge_each(branches: &[Schema], walk: &mut MergeWalk<'_>) -> Option<Vec<Schema>> {
    let mut merged: Option<Vec<Schema>> = None;
    for (index, branch) in branches.iter().enumerate() {
        match (merge_nested_all_of(branch, walk), &mut merged) {
            (Some(branch), Some(merged)) => merged.push(branch),
            (Some(branch), None) => {
                let mut changed = Vec::with_capacity(branches.len());
                changed.extend_from_slice(&branches[..index]);
                changed.push(branch);
                merged = Some(changed);
            }
            (None, Some(merged)) => merged.push(branch.clone()),
            (None, None) => {}
        }
    }
    merged
}

/// `map` with each entry merged, or `None` where none of them changes.
fn merge_entries(map: &PropertyMap, walk: &mut MergeWalk<'_>) -> Option<PropertyMap> {
    let mut merged: Option<Vec<(Arc<str>, Schema)>> = None;
    for (index, (key, schema)) in map.iter().enumerate() {
        match (merge_nested_all_of(schema, walk), &mut merged) {
            (Some(schema), Some(merged)) => merged.push((Arc::clone(key), schema)),
            (Some(schema), None) => {
                let mut changed = Vec::with_capacity(map.len());
                changed.extend(
                    map.iter()
                        .take(index)
                        .map(|(key, schema)| (Arc::clone(key), schema.clone())),
                );
                changed.push((Arc::clone(key), schema));
                merged = Some(changed);
            }
            (None, Some(merged)) => merged.push((Arc::clone(key), schema.clone())),
            (None, None) => {}
        }
    }
    merged.map(PropertyMap::from_sorted)
}

/// Whether this branch is a reference to a body of the document, or a `oneOf` over one. A body on
/// a reference cycle counts: the intersection reads the types it accepts.
fn names_a_body(schema: &Schema, ctx: &CanonicalizationContext) -> bool {
    if let SchemaKind::OneOf(branches) = schema.kind() {
        return branches.iter().any(|branch| names_a_body(branch, ctx));
    }
    matches!(schema.kind(), SchemaKind::Reference(uri) if ctx.targets().contains_key(uri))
}
