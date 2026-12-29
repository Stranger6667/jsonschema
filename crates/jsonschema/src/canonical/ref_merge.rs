//! Merging `allOf` over `$ref` with the schema the reference names.
//!
//! Parsing cannot do this: it runs before the `$defs` bodies are known. The set operations can, so
//! without this pass `canonicalize(doc)` and `intersect` over the same parts give different forms.
//!
//! Unions keep their references, and so does every reference to a body on a reference cycle.

use std::{collections::BTreeSet, mem, sync::Arc};

use crate::canonical::{
    algebra,
    context::CanonicalizationContext,
    emptiness::{self, DependencyOrder},
    ir::{
        ArrayLeaf, ContainsConstraint, Distinctness, ObjectLeaf, ObjectViolation, PropertyMap,
        Schema, SchemaKind,
    },
    negate,
    parse::{self, ParseOutput},
    DefinitionMap,
};

/// Intersections one pass may spend. Past it the document is left as parsed: still correct, but
/// different from what the set operations produce for the same schema.
const MERGE_BUDGET: u64 = 40_000;

/// Merge rounds one schema may take to stop changing. A round can rebuild a leaf without reading
/// targets, leaving `allOf`s the next round merges; past the cap the last round's form stands.
const MERGE_ROUNDS: usize = 8;

/// `parsed` with every `allOf` merged with the schemas its branches reference. `order` is the
/// order of its bodies, where already known.
pub(crate) fn through_targets(
    mut parsed: ParseOutput,
    order: Option<DependencyOrder>,
    ctx: &CanonicalizationContext,
) -> ParseOutput {
    let Some(mut merged) = MergedDocument::ordered(&parsed, order, ctx) else {
        return parsed;
    };
    let Some(root) = merged.merge(&parsed.root) else {
        return parsed;
    };
    // Unchanged, the parse output already is the merged form, its unreachable bodies pruned.
    if !merged.merged_a_body && root == parsed.root {
        return parsed;
    }
    let has_cycles = merged.has_cycles;
    let cyclic = mem::take(&mut merged.cyclic);
    let unmerged_root = mem::replace(&mut parsed.root, root);
    let unmerged_definitions = mem::replace(&mut parsed.definitions, merged.into_definitions());
    // Merging inlines targets, which can leave definitions unreferenced.
    parse::prune_unreachable_definitions(&parsed.root, &mut parsed.definitions);
    // The parse resolved every cycle it could prove to accept all or no values. A merged body on a
    // cycle can hold what such a proof needs, such as a `required` read through a `$ref`, and the
    // merged form read again would then simplify further.
    if has_cycles && emptiness::may_resolve_a_cycle(&parsed, &cyclic) {
        parsed.root = unmerged_root;
        parsed.definitions = unmerged_definitions;
    }
    parsed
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
        let plain = ctx.fresh();
        let mut resolving = resolving_context(&parsed.definitions, order.cyclic.clone(), ctx);
        let mut merged_a_body = false;
        let mut merged_on_a_cycle = false;
        let mut empty = empty_bodies(&parsed.definitions);
        for uri in order.keys {
            let body = resolving
                .targets()
                .get(&uri)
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
            merged_on_a_cycle |= order.cyclic.contains(&uri);
            if matches!(merged.kind(), SchemaKind::False) {
                empty.insert(Arc::clone(&uri));
            }
            resolving.targets_mut().insert(uri, merged);
        }
        // Merging a body on a cycle can drop the reference that closes it. The body then leaves
        // the cycle and merges further on the next read, so this form would not reproduce itself.
        if merged_on_a_cycle {
            // Merging closes no new cycle, so only the bodies on one can still be on one.
            let on_cycles: DefinitionMap = order
                .cyclic
                .iter()
                .map(|uri| (Arc::clone(uri), resolving.targets()[uri].clone()))
                .collect();
            if emptiness::dependency_order(&parsed.root, &on_cycles).cyclic != order.cyclic {
                return None;
            }
        }
        Some(Self {
            resolving,
            plain,
            is_partial: false,
            has_cycles: order.has_cycles,
            cyclic: order.cyclic,
            merged_a_body,
            empty_bodies: empty,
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
        let mut document = Self {
            resolving: resolving_context(&definitions, BTreeSet::new(), ctx)
                .within(MERGE_BUDGET.saturating_mul(u64::try_from(roots).unwrap_or(u64::MAX))),
            plain: ctx.fresh(),
            is_partial: true,
            has_cycles: false,
            cyclic: BTreeSet::new(),
            merged_a_body: false,
            empty_bodies: empty_bodies(&definitions),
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

/// `merge_nested_all_of` until it stops changing, since one round's rebuilt leaves can hold
/// `allOf`s the next round merges. `None` where the first round changes nothing.
///
/// `empty_bodies` holds the keys whose body in `definitions` is `false`.
fn merge_until_stable(
    schema: &Schema,
    definitions: &DefinitionMap,
    ctx: &CanonicalizationContext,
    plain: &CanonicalizationContext,
    empty_bodies: &BTreeSet<Arc<str>>,
) -> Option<Schema> {
    let mut merged: Option<Schema> = None;
    for _ in 0..MERGE_ROUNDS {
        let current = merged.as_ref().unwrap_or(schema);
        let Some(next) = merge_nested_all_of(current, definitions, ctx, plain, empty_bodies) else {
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
    definitions: &DefinitionMap,
    cyclic: BTreeSet<Arc<str>>,
    ctx: &CanonicalizationContext,
) -> CanonicalizationContext {
    ctx.fresh()
        .within(MERGE_BUDGET)
        .resolving(Arc::new(definitions.clone()), cyclic)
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

fn mergeable(schema: &Schema) -> bool {
    match schema.kind() {
        SchemaKind::Not(inner) | SchemaKind::TypedGroup { body: inner, .. } => mergeable(inner),
        SchemaKind::AllOf(branches) | SchemaKind::AnyOf(branches) => {
            branches.as_slice().iter().all(mergeable)
        }
        SchemaKind::OneOf(branches) => branches.iter().all(mergeable),
        SchemaKind::Array(leaf) => {
            let leaf = leaf.get();
            leaf.prefix
                .iter()
                .chain(leaf.items.iter())
                .chain(leaf.contains.iter().map(|contains| &contains.schema))
                .all(mergeable)
        }
        SchemaKind::Object(leaf) => {
            let leaf = leaf.get();
            leaf.property_names
                .as_ref()
                .is_none_or(|names| !algebra::contains_reference(names))
                && leaf.violations.iter().all(|violation| match violation {
                    ObjectViolation::NameFails(names) => !algebra::contains_reference(names),
                    ObjectViolation::UndeclaredValueFails { additional, .. } => {
                        !algebra::contains_reference(additional)
                    }
                    ObjectViolation::PatternValueFails { schema, .. } => {
                        !algebra::contains_reference(schema)
                    }
                })
                && leaf
                    .properties
                    .values()
                    .chain(leaf.pattern_properties.values())
                    .chain(leaf.additional.iter())
                    .all(mergeable)
        }
        SchemaKind::Reference(_)
        | SchemaKind::MultiType(_)
        | SchemaKind::String(_)
        | SchemaKind::Integer(_)
        | SchemaKind::Number(_)
        | SchemaKind::Const(_)
        | SchemaKind::Enum(_)
        | SchemaKind::True
        | SchemaKind::False
        | SchemaKind::Raw(_) => true,
    }
}

/// `schema` with every `allOf` below it merged, or `None` where that leaves it as it is.
///
/// `ctx` resolves references, which lets an `allOf` merge. `plain` does not; the union
/// and negation steps run against it, since a resolving union would replace a branch with the
/// schema it references, which the parse never does.
fn merge_nested_all_of(
    schema: &Schema,
    definitions: &DefinitionMap,
    ctx: &CanonicalizationContext,
    plain: &CanonicalizationContext,
    empty_bodies: &BTreeSet<Arc<str>>,
) -> Option<Schema> {
    let merged = match schema.kind() {
        SchemaKind::AllOf(branches) => {
            let merged_branches =
                match merge_each(branches.as_slice(), definitions, ctx, plain, empty_bodies) {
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
            let union = merge_each(branches.as_slice(), definitions, ctx, plain, empty_bodies)?;
            algebra::union(union, plain)
        }
        SchemaKind::OneOf(branches) => {
            let choice = match merge_each(branches, definitions, ctx, plain, empty_bodies) {
                Some(choice) => choice,
                // The parse built this `oneOf` from these same branches, and with no reference
                // among them nothing the merge knows can decide it differently.
                None if !branches.iter().any(algebra::contains_reference) => return None,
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
            )?
        }
        SchemaKind::Not(inner) => {
            let body = merge_nested_all_of(inner, definitions, ctx, plain, empty_bodies)?;
            // The merged body may have a direct negation, or accept nothing: wrapping it as is
            // would leave a `not` the parse never builds, such as `not: false`. Where negation
            // still declines, the node stays as it is.
            negate::negate_in_place(&body, definitions, plain)?
        }
        SchemaKind::Array(leaf) => {
            let leaf = leaf.get();
            let prefix = merge_each(&leaf.prefix, definitions, ctx, plain, empty_bodies);
            let items = leaf
                .items
                .as_ref()
                .map(|schema| merge_nested_all_of(schema, definitions, ctx, plain, empty_bodies));
            let contains: Vec<Option<Schema>> = leaf
                .contains
                .iter()
                .map(|contains| {
                    merge_nested_all_of(&contains.schema, definitions, ctx, plain, empty_bodies)
                })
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
            let properties = merge_entries(&leaf.properties, definitions, ctx, plain, empty_bodies);
            let pattern_properties = merge_entries(
                &leaf.pattern_properties,
                definitions,
                ctx,
                plain,
                empty_bodies,
            );
            let additional = leaf.additional.as_ref().and_then(|schema| {
                merge_nested_all_of(schema, definitions, ctx, plain, empty_bodies)
            });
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

/// `branches` each merged, or `None` where none of them changes.
fn merge_each(
    branches: &[Schema],
    definitions: &DefinitionMap,
    ctx: &CanonicalizationContext,
    plain: &CanonicalizationContext,
    empty_bodies: &BTreeSet<Arc<str>>,
) -> Option<Vec<Schema>> {
    let mut merged: Option<Vec<Schema>> = None;
    for (index, branch) in branches.iter().enumerate() {
        match (
            merge_nested_all_of(branch, definitions, ctx, plain, empty_bodies),
            &mut merged,
        ) {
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
fn merge_entries(
    map: &PropertyMap,
    definitions: &DefinitionMap,
    ctx: &CanonicalizationContext,
    plain: &CanonicalizationContext,
    empty_bodies: &BTreeSet<Arc<str>>,
) -> Option<PropertyMap> {
    let mut merged: Option<Vec<(Arc<str>, Schema)>> = None;
    for (index, (key, schema)) in map.iter().enumerate() {
        match (
            merge_nested_all_of(schema, definitions, ctx, plain, empty_bodies),
            &mut merged,
        ) {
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

/// Whether this branch is a reference the run can resolve, or a `oneOf` over one.
fn names_a_body(schema: &Schema, ctx: &CanonicalizationContext) -> bool {
    if let SchemaKind::OneOf(branches) = schema.kind() {
        return branches.iter().any(|branch| names_a_body(branch, ctx));
    }
    matches!(schema.kind(), SchemaKind::Reference(uri) if ctx.definition(uri).is_some())
}
