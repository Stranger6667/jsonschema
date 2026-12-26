//! Merging `allOf` over `$ref` with the schema the reference names.
//!
//! Parsing cannot do this: it runs before the `$defs` bodies are known. The set operations can, so
//! without this pass `canonicalize(doc)` and `intersect` over the same parts give different forms.
//!
//! Unions keep their references; a document holding a reference cycle is left as parsed.

use std::{collections::BTreeSet, sync::Arc};

use crate::canonical::{
    algebra,
    context::CanonicalizationContext,
    emptiness,
    ir::{
        ArrayLeaf, ContainsConstraint, ObjectLeaf, ObjectViolation, PropertyMap, Schema, SchemaKind,
    },
    negate,
    parse::{self, ParseOutput},
    DefinitionMap, ROOT_DEFINITION_KEY,
};

/// Intersections one pass may spend. Past it the document is left as parsed: still correct, but
/// different from what the set operations produce for the same schema.
const MERGE_BUDGET: u64 = 40_000;

/// Merge rounds one schema may take to stop changing. A round can rebuild a leaf without reading
/// targets, leaving `allOf`s the next round merges; past the cap the last round's form stands.
const MERGE_ROUNDS: usize = 8;

/// `parsed` with every `allOf` merged with the schemas its branches reference.
pub(crate) fn through_targets(
    mut parsed: ParseOutput,
    ctx: &CanonicalizationContext,
) -> ParseOutput {
    let Some(merged) = MergedDocument::of(&parsed, ctx) else {
        return parsed;
    };
    let Some(root) = merged.merge(&parsed.root) else {
        return parsed;
    };
    parsed.root = root;
    parsed.definitions = merged.into_definitions();
    // Merging inlines targets, which can leave definitions unreferenced.
    parse::prune_unreachable_definitions(&parsed.root, &mut parsed.definitions);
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
}

impl MergedDocument {
    /// `None` where the document cannot be merged: it holds no reference, a shape `can_merge`
    /// refuses, a reference cycle, or a body the pass could only approximate.
    pub(crate) fn of(parsed: &ParseOutput, ctx: &CanonicalizationContext) -> Option<Self> {
        if !parsed.has_references || !can_merge(parsed) {
            return None;
        }
        // Bails on a cycle: a partly merged cycle is meaningless, and an acyclic map is what lets
        // `algebra::follow_references` walk without a visited set. The order puts each body after
        // the bodies it references, so one pass suffices instead of one round per level of the
        // chain.
        let order = emptiness::dependency_order(&parsed.definitions)?;
        let plain = ctx.fresh();
        let mut resolving = resolving_context(&parsed.definitions, ctx);
        for uri in order {
            let body = resolving
                .targets()
                .get(&uri)
                .cloned()
                .expect("the order names the map's own keys");
            let merged = merge_until_stable(&body, resolving.targets(), &resolving, &plain);
            // An approximated result is not a canonical form; keep what the parse built. Both
            // contexts are checked, since the union merges run against `plain`.
            if needed_approximation(&resolving) || needed_approximation(&plain) {
                return None;
            }
            if merged == body {
                continue;
            }
            resolving.targets_mut().insert(uri, merged);
        }
        Some(Self {
            resolving,
            plain,
            is_partial: false,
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
            resolving: resolving_context(&definitions, ctx)
                .within(MERGE_BUDGET.saturating_mul(u64::try_from(roots).unwrap_or(u64::MAX))),
            plain: ctx.fresh(),
            is_partial: true,
        };
        for uri in order {
            let body = &document.definitions()[&uri];
            match document.merge(body) {
                Some(merged) if merged == *body => {}
                Some(merged) => {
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
                merge_until_stable(schema, self.definitions(), &self.resolving, &self.plain)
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
/// `allOf`s the next round merges.
fn merge_until_stable(
    schema: &Schema,
    definitions: &DefinitionMap,
    ctx: &CanonicalizationContext,
    plain: &CanonicalizationContext,
) -> Schema {
    let mut current = schema.clone();
    for _ in 0..MERGE_ROUNDS {
        let next = merge_nested_all_of(&current, definitions, ctx, plain);
        if needed_approximation(ctx) || needed_approximation(plain) || next == current {
            return next;
        }
        current = next;
    }
    current
}

/// Whether this run had to approximate anything.
fn needed_approximation(ctx: &CanonicalizationContext) -> bool {
    ctx.saw_inexact_intersection() || ctx.outgrew_distribution()
}

/// A context that resolves references through `definitions`, which hold no cycle.
fn resolving_context(
    definitions: &DefinitionMap,
    ctx: &CanonicalizationContext,
) -> CanonicalizationContext {
    ctx.fresh()
        .within(MERGE_BUDGET)
        .resolving(Arc::new(definitions.clone()), BTreeSet::new())
}

/// Whether this document can be merged at all.
///
/// Two shapes are refused: a `propertyNames` or violation schema holding a `$ref`, since
/// resolving it can yield something an object leaf cannot hold, and a reference to the document
/// root, which the definition map does not contain.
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
        SchemaKind::Reference(uri) => uri.as_ref() != ROOT_DEFINITION_KEY,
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
        SchemaKind::MultiType(_)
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

/// `schema` with every `allOf` below it merged.
///
/// `ctx` resolves references, which lets an `allOf` merge. `plain` does not; the union
/// and negation steps run against it, since a resolving union would replace a branch with the
/// schema it references, which the parse never does.
fn merge_nested_all_of(
    schema: &Schema,
    definitions: &DefinitionMap,
    ctx: &CanonicalizationContext,
    plain: &CanonicalizationContext,
) -> Schema {
    match schema.kind() {
        SchemaKind::AllOf(branches) => {
            let merged_branches = merge_each(branches.as_slice(), definitions, ctx, plain);
            // Nothing changed below and no branch resolves: leave it alone.
            if merged_branches == branches.as_slice()
                && !merged_branches
                    .iter()
                    .any(|branch| names_a_body(branch, ctx))
            {
                return schema.clone();
            }
            merged_branches
                .into_iter()
                .reduce(|left, right| algebra::intersect(left, right, ctx))
                .unwrap_or_else(|| schema.clone())
        }
        SchemaKind::AnyOf(branches) => {
            let union = merge_each(branches.as_slice(), definitions, ctx, plain);
            if union == branches.as_slice() {
                return schema.clone();
            }
            algebra::union(union, plain)
        }
        SchemaKind::OneOf(branches) => {
            let choice = merge_each(branches, definitions, ctx, plain);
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
            .unwrap_or_else(|| schema.clone())
        }
        SchemaKind::Not(inner) => {
            let body = merge_nested_all_of(inner, definitions, ctx, plain);
            if body == *inner {
                return schema.clone();
            }
            // The merged body may have a direct negation, or accept nothing: wrapping it as is
            // would leave a `not` the parse never builds, such as `not: false`. Where negation
            // still declines, the node stays as it is.
            negate::negate_in_place(&body, definitions, plain).unwrap_or_else(|| schema.clone())
        }
        SchemaKind::Array(leaf) => {
            let leaf = leaf.get();
            let items = ArrayLeaf {
                lengths: leaf.lengths.clone(),
                distinctness: leaf.distinctness,
                prefix: merge_each(&leaf.prefix, definitions, ctx, plain),
                items: leaf
                    .items
                    .as_ref()
                    .map(|schema| merge_nested_all_of(schema, definitions, ctx, plain)),
                contains: leaf
                    .contains
                    .iter()
                    .map(|contains| ContainsConstraint {
                        schema: merge_nested_all_of(&contains.schema, definitions, ctx, plain),
                        minimum: contains.minimum.clone(),
                        maximum: contains.maximum.clone(),
                    })
                    .collect(),
            };
            // A pointer in the tail or in a `contains` entry bounds the length through its target,
            // which only the resolving run can read.
            let reads_a_body = leaf
                .items
                .as_ref()
                .is_some_and(|tail| names_a_body(tail, ctx))
                || leaf
                    .contains
                    .iter()
                    .any(|contains| names_a_body(&contains.schema, ctx));
            if items == *leaf && !reads_a_body {
                return schema.clone();
            }
            algebra::array_leaf(items, ctx)
        }
        SchemaKind::Object(leaf) => {
            let leaf = leaf.get();
            let entries = |map: &PropertyMap| -> PropertyMap {
                PropertyMap::from_sorted(
                    map.iter()
                        .map(|(key, schema)| {
                            (
                                Arc::clone(key),
                                merge_nested_all_of(schema, definitions, ctx, plain),
                            )
                        })
                        .collect(),
                )
            };
            let keys = ObjectLeaf {
                sizes: leaf.sizes.clone(),
                required: leaf.required.clone(),
                property_names: leaf.property_names.clone(),
                properties: entries(&leaf.properties),
                pattern_properties: entries(&leaf.pattern_properties),
                additional: leaf
                    .additional
                    .as_ref()
                    .map(|schema| merge_nested_all_of(schema, definitions, ctx, plain)),
                violations: leaf.violations.clone(),
            };
            if keys == *leaf {
                return schema.clone();
            }
            algebra::object_leaf(keys, ctx)
        }
        // A reference to `false` matches nothing; anything else keeps the reference.
        SchemaKind::Reference(uri) => match ctx.definition(uri) {
            Some(target) if matches!(target.kind(), SchemaKind::False) => Schema::falsy(),
            Some(_) | None => schema.clone(),
        },
        // A typed group's body is a value set; the rest hold no subschemas.
        SchemaKind::TypedGroup { .. }
        | SchemaKind::MultiType(_)
        | SchemaKind::String(_)
        | SchemaKind::Integer(_)
        | SchemaKind::Number(_)
        | SchemaKind::Const(_)
        | SchemaKind::Enum(_)
        | SchemaKind::True
        | SchemaKind::False
        | SchemaKind::Raw(_) => schema.clone(),
    }
}

fn merge_each(
    branches: &[Schema],
    definitions: &DefinitionMap,
    ctx: &CanonicalizationContext,
    plain: &CanonicalizationContext,
) -> Vec<Schema> {
    branches
        .iter()
        .map(|branch| merge_nested_all_of(branch, definitions, ctx, plain))
        .collect()
}

/// Whether this branch is a reference the run can resolve, or a `oneOf` over one.
fn names_a_body(schema: &Schema, ctx: &CanonicalizationContext) -> bool {
    if let SchemaKind::OneOf(branches) = schema.kind() {
        return branches.iter().any(|branch| names_a_body(branch, ctx));
    }
    matches!(schema.kind(), SchemaKind::Reference(uri) if ctx.definition(uri).is_some())
}
