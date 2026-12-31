//! Renaming definition keys so each name two operands resolve through one map has one meaning.
//!
//! A `$defs` key is a name private to the document that declares it. Two versions of one schema
//! give a key different bodies whenever a shared component is edited, and one map cannot bind a
//! name twice: renaming the keys of one side apart leaves both meanings intact. Two keys naming
//! equal targets are the opposite case, one meaning under two names, and take one name.

use std::{
    collections::{hash_map::Entry, BTreeSet},
    sync::Arc,
};

use ahash::{AHashMap, AHashSet};

use crate::canonical::{
    emptiness,
    ir::{
        ArrayLeaf, AtLeastTwo, ContainsConstraint, NodeResults, NonEmpty, ObjectLeaf,
        ObjectViolation, PropertyMap, Schema, SchemaKind,
    },
    schema::DefinitionMap,
    ROOT_DEFINITION_KEY,
};

/// `definitions` with the renamed entries under their new keys, and every reference redirected.
pub(crate) fn rename_definitions(
    definitions: &DefinitionMap,
    renames: &AHashMap<Arc<str>, Arc<str>>,
) -> DefinitionMap {
    definitions
        .iter()
        .map(|(uri, body)| {
            let uri = renames.get(uri).map_or_else(|| Arc::clone(uri), Arc::clone);
            (uri, rename_references(body, renames))
        })
        .collect()
}

/// `schema` with every reference the table renames pointing at its new name.
pub(crate) fn rename_references(schema: &Schema, renames: &AHashMap<Arc<str>, Arc<str>>) -> Schema {
    if renames.is_empty() {
        return schema.clone();
    }
    replace_references(schema, &Renamed(renames))
}

/// What takes the place of the references a walk reaches.
pub(crate) trait Replacement {
    /// The schema taking the place of the reference to `uri`, or `None` where it stays.
    fn reference(&self, uri: &Arc<str>) -> Option<Schema>;

    /// The node taking the place of an `integer` type, alone or in a type list, or `None` where it
    /// stays.
    fn integer_type(&self, _schema: &Schema) -> Option<Schema> {
        None
    }

    /// The node for the negation of a body some replacement changed.
    fn not(&self, body: Schema) -> Schema {
        Schema::new(SchemaKind::Not(body))
    }

    /// The node for the branches of an `allOf` some replacement changed.
    fn all_of(&self, branches: Vec<Schema>) -> Schema {
        branches_under(branches, SchemaKind::AllOf)
    }

    /// The node for the branches of an `anyOf` some replacement changed.
    fn any_of(&self, branches: Vec<Schema>) -> Schema {
        branches_under(branches, SchemaKind::AnyOf)
    }

    /// The node for the sorted branches of a `oneOf` some replacement changed.
    fn one_of(&self, branches: Vec<Schema>) -> Schema {
        Schema::new(SchemaKind::OneOf(branches))
    }

    /// The node for an array leaf some replacement changed.
    fn array(&self, leaf: ArrayLeaf) -> Schema {
        array_node(leaf)
    }

    /// The node for an object leaf some replacement changed.
    fn object(&self, leaf: ObjectLeaf) -> Schema {
        object_node(leaf)
    }
}

struct Renamed<'a>(&'a AHashMap<Arc<str>, Arc<str>>);

impl Replacement for Renamed<'_> {
    fn reference(&self, uri: &Arc<str>) -> Option<Schema> {
        self.0
            .get(uri)
            .map(|fresh| Schema::new(SchemaKind::Reference(Arc::clone(fresh))))
    }
}

/// `schema` with each reference replaced by what `replacement` returns for it. A reference it
/// returns `None` for stays as is.
pub(crate) fn replace_references(schema: &Schema, replacement: &dyn Replacement) -> Schema {
    // No path below a node leads back to it, so the first one is not looked up.
    replace_node(
        schema,
        &mut ReplacementWalk {
            replacement,
            replaced: NodeResults::new(),
        },
    )
}

struct ReplacementWalk<'a> {
    replacement: &'a dyn Replacement,
    /// What each node the walk can come to again was replaced by.
    replaced: NodeResults<Schema>,
}

impl ReplacementWalk<'_> {
    fn replace(&mut self, schema: &Schema) -> Schema {
        if !schema.recurs() {
            return replace_node(schema, self);
        }
        if let Some(known) = self.replaced.get(schema) {
            return known.clone();
        }
        let replaced = replace_node(schema, self);
        self.replaced.remember(schema, replaced.clone());
        replaced
    }
}

fn replace_node(schema: &Schema, walk: &mut ReplacementWalk<'_>) -> Schema {
    let replacement = walk.replacement;
    match schema.kind() {
        SchemaKind::Reference(uri) => replacement.reference(uri).unwrap_or_else(|| schema.clone()),
        SchemaKind::Not(inner) => rebuilt(schema, inner, walk, |body| replacement.not(body)),
        SchemaKind::AllOf(branches) => {
            rebuilt_branches(schema, branches.as_slice(), walk, |branches| {
                replacement.all_of(branches)
            })
        }
        SchemaKind::AnyOf(branches) => {
            rebuilt_branches(schema, branches.as_slice(), walk, |branches| {
                replacement.any_of(branches)
            })
        }
        SchemaKind::OneOf(branches) => {
            let mut replaced: Vec<Schema> =
                branches.iter().map(|branch| walk.replace(branch)).collect();
            if replaced == *branches {
                return schema.clone();
            }
            // Branches are held sorted, and a replacement orders differently from the name it
            // replaces. Duplicates stay: multiplicity is semantic.
            replaced.sort();
            replacement.one_of(replaced)
        }
        SchemaKind::Array(leaf) => replace_in_array(schema, leaf.get(), walk),
        SchemaKind::Object(leaf) => replace_in_object(schema, leaf.get(), walk),
        // A typed group's body is the value set its constructor packed, which names nothing.
        SchemaKind::TypedGroup { body, .. } => {
            debug_assert!(
                !body.contains_reference(),
                "a typed group's body names a target"
            );
            schema.clone()
        }
        SchemaKind::MultiType(_) | SchemaKind::Integer(_) => replacement
            .integer_type(schema)
            .unwrap_or_else(|| schema.clone()),
        SchemaKind::String(_)
        | SchemaKind::Number(_)
        | SchemaKind::Const(_)
        | SchemaKind::Enum(_)
        | SchemaKind::True
        | SchemaKind::False
        | SchemaKind::Raw(_) => schema.clone(),
    }
}

/// Rebuild a node around one replaced child, or hand the node back where nothing changed.
fn rebuilt(
    schema: &Schema,
    child: &Schema,
    walk: &mut ReplacementWalk<'_>,
    wrap: impl FnOnce(Schema) -> Schema,
) -> Schema {
    let replaced = walk.replace(child);
    if replaced == *child {
        return schema.clone();
    }
    wrap(replaced)
}

/// Rebuild an `allOf` or an `anyOf`: replacing reorders the branches, which are held sorted.
/// Branches the replacements make equal are one branch.
fn rebuilt_branches(
    schema: &Schema,
    branches: &[Schema],
    walk: &mut ReplacementWalk<'_>,
    combine: impl FnOnce(Vec<Schema>) -> Schema,
) -> Schema {
    let replaced: Vec<Schema> = branches.iter().map(|branch| walk.replace(branch)).collect();
    if replaced == branches {
        return schema.clone();
    }
    combine(replaced)
}

/// The branches under `wrap`, or the one branch they amount to.
pub(crate) fn branches_under(
    branches: Vec<Schema>,
    wrap: impl FnOnce(AtLeastTwo<Schema>) -> SchemaKind,
) -> Schema {
    match AtLeastTwo::new(branches) {
        Ok(branches) => Schema::new(wrap(branches)),
        Err(mut single) => single.pop().expect("replacing keeps a branch"),
    }
}

fn replace_in_array(schema: &Schema, leaf: &ArrayLeaf, walk: &mut ReplacementWalk<'_>) -> Schema {
    let replaced = ArrayLeaf {
        lengths: leaf.lengths.clone(),
        distinctness: leaf.distinctness,
        prefix: leaf
            .prefix
            .iter()
            .map(|schema| walk.replace(schema))
            .collect(),
        items: leaf.items.as_ref().map(|schema| walk.replace(schema)),
        // `contains` entries are kept sorted by their schema, and a replacement orders differently
        // from the name it replaces. Two entries the replacements make equal stay two: the leaf
        // accepts the same arrays, and merging them is left to the algebra.
        contains: {
            let mut entries: Vec<ContainsConstraint> = leaf
                .contains
                .iter()
                .map(|contains| ContainsConstraint {
                    schema: walk.replace(&contains.schema),
                    minimum: contains.minimum.clone(),
                    maximum: contains.maximum.clone(),
                })
                .collect();
            entries.sort_by(|left, right| left.schema.cmp(&right.schema));
            entries
        },
    };
    if replaced == *leaf {
        return schema.clone();
    }
    walk.replacement.array(replaced)
}

/// The node holding `leaf` as it stands.
pub(crate) fn array_node(leaf: ArrayLeaf) -> Schema {
    Schema::new(SchemaKind::Array(
        NonEmpty::new(leaf).expect("replacing keeps the leaf's window"),
    ))
}

fn replace_in_object(schema: &Schema, leaf: &ObjectLeaf, walk: &mut ReplacementWalk<'_>) -> Schema {
    let entries = |map: &PropertyMap, walk: &mut ReplacementWalk<'_>| -> PropertyMap {
        map.iter()
            .map(|(key, schema)| (Arc::clone(key), walk.replace(schema)))
            .collect()
    };
    let replaced = ObjectLeaf {
        sizes: leaf.sizes.clone(),
        required: leaf.required.clone(),
        property_names: leaf
            .property_names
            .as_ref()
            .map(|schema| walk.replace(schema)),
        properties: entries(&leaf.properties, walk),
        pattern_properties: entries(&leaf.pattern_properties, walk),
        additional: leaf.additional.as_ref().map(|schema| walk.replace(schema)),
        violations: sorted_distinct(
            leaf.violations
                .iter()
                .map(|violation| match violation {
                    ObjectViolation::NameFails(schema) => {
                        ObjectViolation::NameFails(walk.replace(schema))
                    }
                    ObjectViolation::UndeclaredValueFails {
                        names,
                        patterns,
                        additional,
                    } => ObjectViolation::UndeclaredValueFails {
                        names: names.clone(),
                        patterns: patterns.clone(),
                        additional: walk.replace(additional),
                    },
                    ObjectViolation::PatternValueFails { pattern, schema } => {
                        ObjectViolation::PatternValueFails {
                            pattern: pattern.clone(),
                            schema: walk.replace(schema),
                        }
                    }
                })
                .collect(),
        ),
    };
    if replaced == *leaf {
        return schema.clone();
    }
    walk.replacement.object(replaced)
}

/// The node for an object leaf whose keywords were replaced: a replaced `propertyNames` may accept
/// fewer keys than the leaf needs, which no object has.
pub(crate) fn object_node(leaf: ObjectLeaf) -> Schema {
    NonEmpty::new(leaf).map_or_else(Schema::falsy, |leaf| Schema::new(SchemaKind::Object(leaf)))
}

/// The renames each side takes so one map can bind every key.
///
/// Which side gives way is decided by the two bodies, never by which operand came first: `a op b`
/// and `b op a` must rename the same body or they would return different names.
pub(crate) struct Renames {
    pub(crate) left: AHashMap<Arc<str>, Arc<str>>,
    pub(crate) right: AHashMap<Arc<str>, Arc<str>>,
}

impl Renames {
    pub(crate) fn is_empty(&self) -> bool {
        self.left.is_empty() && self.right.is_empty()
    }
}

/// How to bind every key of both maps at once, or `None` where a key naming a resource rather than
/// a private entry disagrees - two documents differing there differ about the resource itself.
pub(crate) fn reconcile(
    left: &DefinitionMap,
    right: &DefinitionMap,
    left_local: &BTreeSet<Arc<str>>,
    right_local: &BTreeSet<Arc<str>>,
) -> Option<Renames> {
    let mut renames = Renames {
        left: AHashMap::new(),
        right: AHashMap::new(),
    };
    let mut used: BTreeSet<Arc<str>> = left.keys().chain(right.keys()).map(Arc::clone).collect();
    let mut pending: Vec<(Arc<str>, bool)> = Vec::new();
    for (uri, ours) in left {
        let Some(theirs) = right.get(uri) else {
            continue;
        };
        if ours == theirs {
            continue;
        }
        if !left_local.contains(uri) || !right_local.contains(uri) {
            return None;
        }
        // The greater body gives way, so the choice is the pair's and not the caller's.
        pending.push((Arc::clone(uri), ours > theirs));
    }
    // Renaming one key changes every body that refers to it, so those keys now differ between the
    // sides too and take fresh names of their own. Following the references back decides which.
    while let Some((uri, on_left)) = pending.pop() {
        // A name the document does not declare privately names a resource, which no side may
        // rename - the same reason a disagreement over one is refused above.
        if !(if on_left { left_local } else { right_local }).contains(&uri) {
            return None;
        }
        let side = if on_left {
            &mut renames.left
        } else {
            &mut renames.right
        };
        if side.contains_key(&uri) {
            continue;
        }
        // One more suffix than there are names in play always leaves one free.
        let fresh = (2..=used.len() + 2)
            .map(|suffix| Arc::<str>::from(format!("{uri}-{suffix}")))
            .find(|candidate| !used.contains(candidate))
            .expect("more suffixes than names to avoid");
        used.insert(Arc::clone(&fresh));
        side.insert(Arc::clone(&uri), fresh);
        let map = if on_left { left } else { right };
        for (holder, body) in map {
            if refers_to(body, &uri) {
                pending.push((Arc::clone(holder), on_left));
            }
        }
    }
    Some(renames)
}

/// The renames giving every group of `within` keys whose targets are equal one name, the smallest
/// of the group.
///
/// Two targets are equal when their bodies are, each pointer read as the name of its group. A body
/// that is one pointer is equal to that pointer's target. Keys on a cycle start as one group, split
/// until its members agree under that reading, so two cycles share names only where they expand
/// alike. A body reading `#` keeps its name: what it accepts depends on the document it is read in.
pub(crate) fn shared_names(
    definitions: &DefinitionMap,
    within: &BTreeSet<Arc<str>>,
    cyclic: &BTreeSet<Arc<str>>,
) -> AHashMap<Arc<str>, Arc<str>> {
    let on_cycles: Vec<(&Arc<str>, &Schema)> = cyclic
        .iter()
        .filter_map(|uri| definitions.get_key_value(uri))
        .filter(|(_, body)| !refers_to(body, ROOT_DEFINITION_KEY))
        .collect();
    let mut cycle_names: AHashMap<Arc<str>, Arc<str>> = AHashMap::new();
    if let Some(((smallest, _), rest)) = on_cycles.split_first() {
        for (uri, _) in rest {
            cycle_names.insert(Arc::clone(uri), Arc::clone(smallest));
        }
    }
    let mut cycle_groups = usize::from(!on_cycles.is_empty());
    loop {
        let mut names = SharedNames {
            definitions,
            cyclic,
            renames: cycle_names,
            first: AHashMap::new(),
            named_keys: AHashSet::new(),
            pointers: AHashSet::new(),
        };
        for uri in within {
            names.name_key(uri);
        }
        // Keys are visited in order, so the first of a group is its smallest.
        let mut groups: AHashMap<Schema, &Arc<str>> = AHashMap::new();
        let mut regrouped = AHashMap::new();
        for (uri, body) in &on_cycles {
            match groups.entry(rename_references(body, &names.renames)) {
                Entry::Occupied(entry) => {
                    regrouped.insert(Arc::clone(uri), Arc::clone(entry.get()));
                }
                Entry::Vacant(entry) => {
                    entry.insert(uri);
                }
            }
        }
        // Groups only ever split, so an unchanged count is an unchanged grouping.
        if groups.len() == cycle_groups {
            return names.under_smallest();
        }
        cycle_groups = groups.len();
        cycle_names = regrouped;
    }
}

/// One pass naming the targets off every cycle, under the names the keys on cycles hold so far.
struct SharedNames<'a> {
    definitions: &'a DefinitionMap,
    cyclic: &'a BTreeSet<Arc<str>>,
    /// Every key that is not the first of its group, with that first key.
    renames: AHashMap<Arc<str>, Arc<str>>,
    /// Each body off the cycles, under the names found so far, with the first key holding it.
    first: AHashMap<Schema, Arc<str>>,
    named_keys: AHashSet<Arc<str>>,
    /// Every key whose body is one pointer under the names found so far.
    pointers: AHashSet<Arc<str>>,
}

impl SharedNames<'_> {
    /// Name `uri` after the targets its body reads are named, so two bodies differing only in such
    /// names agree. A key on a cycle is left to the caller, which ends the walk.
    fn name_key(&mut self, uri: &Arc<str>) {
        if self.cyclic.contains(uri) || !self.named_keys.insert(Arc::clone(uri)) {
            return;
        }
        let Some(body) = self.definitions.get(uri) else {
            return;
        };
        let mut read = Vec::new();
        emptiness::collect_classified_references(body, emptiness::Position::InPlace, &mut read);
        let mut reads_root = false;
        for (named, _) in read {
            if named.as_ref() == ROOT_DEFINITION_KEY {
                reads_root = true;
            } else {
                self.name_key(named);
            }
        }
        if reads_root {
            return;
        }
        let body = rename_references(body, &self.renames);
        // The key joins the group of the target it points at.
        if let SchemaKind::Reference(target) = body.kind() {
            self.renames.insert(Arc::clone(uri), Arc::clone(target));
            self.pointers.insert(Arc::clone(uri));
            return;
        }
        match self.first.entry(body) {
            Entry::Occupied(entry) => {
                self.renames
                    .insert(Arc::clone(uri), Arc::clone(entry.get()));
            }
            Entry::Vacant(entry) => {
                entry.insert(Arc::clone(uri));
            }
        }
    }

    /// The renames with every group under its smallest key rather than the first one visited. A
    /// key whose body is one pointer never names its group: the group's name would point at itself.
    fn under_smallest(self) -> AHashMap<Arc<str>, Arc<str>> {
        let mut smallest: AHashMap<&Arc<str>, &Arc<str>> = AHashMap::new();
        for (uri, first) in &self.renames {
            let known = smallest.entry(first).or_insert(first);
            if uri < *known && !self.pointers.contains(uri) {
                *known = uri;
            }
        }
        let mut renames = AHashMap::new();
        for (uri, first) in &self.renames {
            let name = smallest[first];
            if uri != name {
                renames.insert(Arc::clone(uri), Arc::clone(name));
            }
            if first != name {
                renames.insert(Arc::clone(first), Arc::clone(name));
            }
        }
        renames
    }
}

/// Both sides' local keys under the names the renames give them.
pub(crate) fn rename_keys(
    left: &BTreeSet<Arc<str>>,
    left_renames: &AHashMap<Arc<str>, Arc<str>>,
    right: &BTreeSet<Arc<str>>,
    right_renames: &AHashMap<Arc<str>, Arc<str>>,
) -> BTreeSet<Arc<str>> {
    let renamed = |keys: &BTreeSet<Arc<str>>, renames: &AHashMap<Arc<str>, Arc<str>>| {
        keys.iter()
            .map(|uri| renames.get(uri).map_or_else(|| Arc::clone(uri), Arc::clone))
            .collect::<Vec<_>>()
    };
    renamed(left, left_renames)
        .into_iter()
        .chain(renamed(right, right_renames))
        .collect()
}

/// Whether `schema` names `uri` anywhere inside it.
fn refers_to(schema: &Schema, uri: &str) -> bool {
    let mut found = Vec::new();
    emptiness::collect_classified_references(schema, emptiness::Position::InPlace, &mut found);
    found.iter().any(|(named, _)| named.as_ref() == uri)
}

/// Violations are held sorted and distinct: a fresh name orders differently from the one it
/// replaces, and two names for one target make two violations equal.
fn sorted_distinct(mut violations: Vec<ObjectViolation>) -> Vec<ObjectViolation> {
    violations.sort();
    violations.dedup();
    violations
}
