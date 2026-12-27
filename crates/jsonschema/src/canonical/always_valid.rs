//! Subschemas and keywords of a document that accept every value.
//!
//! The document is walked once into a graph of schemas: a schema leads to the schemas its keywords
//! apply and to the targets of its references. Each schema is then read after the ones it leads
//! to, so each is read once unless it lies on a reference cycle.

use std::{collections::BTreeSet, iter, ops::Range, slice, sync::Arc};

use ahash::AHashMap;
use jsonschema_regex::StringSearch;
use referencing::{Draft, Resolver, Uri};
use serde_json::{json, map, Map, Value};

use crate::{
    canonical::{
        context::{CanonicalizationContext, CheckedValues},
        emptiness,
        ir::{BoundCardinality, SchemaKind, StringFormat},
        parse::{self, Scope},
        ref_merge, CanonicalizationError,
    },
    JsonType, JsonTypeSet,
};

/// JSON values, over all the schemas it reaches, that a keyword combining schemas may hold to have
/// its negation canonicalized. Larger ones stay undecided unless one branch decides them.
///
/// Such a keyword may hold others down to its last branch, and each has its own negation taken, so
/// this keeps the pass linear in the size of the document.
const NEGATED_SIZE: usize = 256;

/// Intersections the negation of one keyword may take. Each branch of an `anyOf` over unions
/// multiplies them.
const NEGATION_INTERSECTIONS: u64 = 500;

/// The subschemas and keywords of a document that accept every value, by JSON Pointer.
///
/// The two are apart because the pointer of a keyword holding one subschema names both: in
/// `{"not": false}` the keyword `/not` accepts every value and the subschema `/not` none.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AlwaysValid {
    /// Subschemas, each read with all its keywords.
    pub subschemas: BTreeSet<String>,
    /// Keywords, each read without the ones beside it except those it depends on, as
    /// `additionalProperties` depends on `properties`.
    ///
    /// Only keywords that can reject a value count: `title`, `$defs` and `if` do not. A `format`
    /// that nothing checks does, and so does a keyword without the one it depends on, such as
    /// `then` without `if`.
    pub keywords: BTreeSet<String>,
}

/// A schema of the document to start from.
pub(super) struct Root<'a> {
    pub(super) pointer: String,
    pub(super) value: &'a Value,
    pub(super) resolver: Resolver<'a>,
    pub(super) draft: Draft,
}

/// The subschemas and keywords under `roots` that accept every value. `context` gives the settings
/// to read a schema of the given draft with.
pub(super) fn find(
    roots: Vec<Root<'_>>,
    context: &dyn Fn(Draft) -> CanonicalizationContext,
) -> AlwaysValid {
    let mut graph = Graph::new(context);
    let mut starts = Vec::with_capacity(roots.len());
    for root in roots {
        let scope = Scope::of_document(root.resolver, &context(root.draft));
        graph.add_resource(root.value, scope);
        starts.push((root.pointer, root.value));
    }
    graph.expand();
    graph.read_all();
    let mut found = AlwaysValid::default();
    for (pointer, value) in starts {
        graph.report(pointer, value, &mut found);
    }
    found
}

/// Kinds of JSON values. Numbers fall into three, as Draft 4 and later drafts disagree on whether
/// `1.0` is an integer. Arrays and objects fall into two, as an empty one has no unevaluated items
/// or properties whatever the schema.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Kinds(u16);

impl Kinds {
    const NONE: Self = Self(0);
    const NULL: Self = Self(1);
    const BOOLEAN: Self = Self(1 << 1);
    /// Numbers every draft calls integers.
    const INTEGER: Self = Self(1 << 2);
    /// Numbers such as `1.0`.
    const WHOLE_WITH_FRACTION: Self = Self(1 << 3);
    const FRACTIONAL: Self = Self(1 << 4);
    const STRING: Self = Self(1 << 5);
    const EMPTY_ARRAY: Self = Self(1 << 6);
    const NON_EMPTY_ARRAY: Self = Self(1 << 7);
    const EMPTY_OBJECT: Self = Self(1 << 8);
    const NON_EMPTY_OBJECT: Self = Self(1 << 9);
    const ARRAY: Self = Self::EMPTY_ARRAY.or(Self::NON_EMPTY_ARRAY);
    const OBJECT: Self = Self::EMPTY_OBJECT.or(Self::NON_EMPTY_OBJECT);
    const NUMBER: Self = Self::INTEGER
        .or(Self::WHOLE_WITH_FRACTION)
        .or(Self::FRACTIONAL);
    const ALL: Self = Self((1 << 10) - 1);

    const fn or(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }

    const fn and(self, other: Self) -> Self {
        Self(self.0 & other.0)
    }

    const fn others(self) -> Self {
        Self(Self::ALL.0 & !self.0)
    }

    const fn holds(self, other: Self) -> bool {
        self.0 & other.0 == other.0
    }

    fn of_types(types: JsonTypeSet, draft: Draft) -> Self {
        [
            (JsonType::Null, Self::NULL),
            (JsonType::Boolean, Self::BOOLEAN),
            (
                JsonType::Integer,
                if matches!(draft, Draft::Draft4) {
                    Self::INTEGER
                } else {
                    Self::INTEGER.or(Self::WHOLE_WITH_FRACTION)
                },
            ),
            (JsonType::Number, Self::NUMBER),
            (JsonType::String, Self::STRING),
            (JsonType::Array, Self::ARRAY),
            (JsonType::Object, Self::OBJECT),
        ]
        .into_iter()
        .filter(|(ty, _)| types.contains(*ty))
        .fold(Self::NONE, |kinds, (_, kind)| kinds.or(kind))
    }

    /// The kinds a value equal to `value` may be of.
    fn of_value(value: &Value) -> Self {
        match value {
            Value::Null => Self::NULL,
            Value::Bool(_) => Self::BOOLEAN,
            Value::Number(_) => Self::NUMBER,
            Value::String(_) => Self::STRING,
            Value::Array(_) => Self::ARRAY,
            Value::Object(_) => Self::OBJECT,
        }
    }
}

/// What is proven about a schema or a keyword. A kind in neither set is undecided or has values of
/// both sorts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Proven {
    /// Kinds with every value accepted.
    accepted: Kinds,
    /// Kinds with every value rejected.
    rejected: Kinds,
}

impl Proven {
    const NOTHING: Self = Self {
        accepted: Kinds::NONE,
        rejected: Kinds::NONE,
    };
    const ACCEPTS_ALL: Self = Self {
        accepted: Kinds::ALL,
        rejected: Kinds::NONE,
    };
    const REJECTS_ALL: Self = Self {
        accepted: Kinds::NONE,
        rejected: Kinds::ALL,
    };
    /// What a schema starts from before it is read; reading only takes away.
    const EVERYTHING: Self = Self {
        accepted: Kinds::ALL,
        rejected: Kinds::ALL,
    };

    /// A keyword that looks at values of `kinds` alone and always accepts them if `holds`.
    fn about(kinds: Kinds, holds: bool) -> Self {
        if holds {
            Self::ACCEPTS_ALL
        } else {
            Self {
                accepted: kinds.others(),
                rejected: Kinds::NONE,
            }
        }
    }

    fn accepts_all(self) -> bool {
        self.accepted == Kinds::ALL
    }

    fn rejects_all(self) -> bool {
        self.rejected == Kinds::ALL
    }

    /// Values both accept.
    fn and(self, other: Self) -> Self {
        Self {
            accepted: self.accepted.and(other.accepted),
            rejected: self.rejected.or(other.rejected),
        }
    }

    /// Values either accepts.
    fn or(self, other: Self) -> Self {
        Self {
            accepted: self.accepted.or(other.accepted),
            rejected: self.rejected.and(other.rejected),
        }
    }

    fn negated(self) -> Self {
        Self {
            accepted: self.rejected,
            rejected: self.accepted,
        }
    }
}

/// How a keyword holds subschemas.
#[derive(Clone, Copy)]
enum Holds {
    One,
    Each,
    Named,
}

/// What a keyword applies the subschemas it holds to.
#[derive(Clone, Copy, PartialEq, Eq)]
enum AppliedTo {
    /// The value the keyword itself reads.
    SameValue,
    /// A part of that value: an item, a property or a property name.
    PartOfValue,
    /// Nothing: only references lead to these subschemas.
    Nothing,
}

/// How `key` holds subschemas in a schema object of `draft`, if it does.
fn subschemas_of(key: &str, entry: &Value, draft: Draft) -> Option<(Holds, AppliedTo)> {
    if !draft.is_known_keyword(key) {
        return None;
    }
    Some(match key {
        "not" | "if" | "then" | "else" => (Holds::One, AppliedTo::SameValue),
        "allOf" | "anyOf" | "oneOf" => (Holds::Each, AppliedTo::SameValue),
        "dependencies" | "dependentSchemas" => (Holds::Named, AppliedTo::SameValue),
        "items" if entry.is_array() => (Holds::Each, AppliedTo::PartOfValue),
        "prefixItems" => (Holds::Each, AppliedTo::PartOfValue),
        "items"
        | "additionalItems"
        | "contains"
        | "unevaluatedItems"
        | "additionalProperties"
        | "propertyNames"
        | "unevaluatedProperties" => (Holds::One, AppliedTo::PartOfValue),
        "properties" | "patternProperties" => (Holds::Named, AppliedTo::PartOfValue),
        "$defs" | "definitions" => (Holds::Named, AppliedTo::Nothing),
        _ => return None,
    })
}

/// Whether `draft` ignores the keywords beside a `$ref`.
fn hides_siblings_of_ref(map: &Map<String, Value>, draft: Draft) -> bool {
    matches!(draft, Draft::Draft4 | Draft::Draft6 | Draft::Draft7)
        && map.get("$ref").is_some_and(Value::is_string)
}

/// Another schema a schema leads to, or that leads to it.
#[derive(Clone, Copy)]
struct Link {
    schema: usize,
    /// Whether both read the same value.
    same_value: bool,
}

struct SchemaNode<'a> {
    value: &'a Value,
    scope: Scope<'a>,
    /// Whether the keywords mean what the draft says. A schema under a custom meta-schema that
    /// changes that proves nothing.
    is_readable: bool,
    /// Its part of [`Graph::leads_to`].
    leads_to: Range<usize>,
    /// Its part of [`Graph::led_from`].
    led_from: Range<usize>,
    /// Its part of [`Graph::references`].
    references: Range<usize>,
    /// Whether some reference leads nowhere, or where it leads depends on how the schema was
    /// reached.
    has_open_reference: bool,
}

struct Graph<'a, 'c> {
    context: &'c dyn Fn(Draft) -> CanonicalizationContext,
    /// Reads patterns and formats, whose settings are the same in every draft.
    strings: CanonicalizationContext,
    schemas: Vec<SchemaNode<'a>>,
    /// The links of all schemas, those of one schema side by side. Most schemas have few, too few
    /// to be worth a list of their own.
    leads_to: Vec<Link>,
    led_from: Vec<Link>,
    /// The target of each reference keyword that has one.
    references: Vec<(&'static str, usize)>,
    /// Schemas by the address of their value, which is only compared.
    by_address: AHashMap<*const Value, usize>,
    proven: Vec<Proven>,
    /// Of arrays and objects, the kinds each schema evaluates every item or property of.
    evaluated: Vec<Kinds>,
    /// Patterns asked about so far, and whether each matches every string.
    matches_every_string: AHashMap<&'a str, bool>,
    /// Keywords whose negation was taken, and whether that proved them to accept every value.
    negations: AHashMap<(usize, &'static str), bool>,
    /// Schemas on a cycle of references that never reaches a part of the value. What such a schema
    /// accepts rests on itself.
    is_circular: Vec<bool>,
    /// The schema each `$ref` leads to, by the base URI and text of the reference. `None` for one
    /// that leads nowhere.
    ref_targets: AHashMap<(Arc<Uri<String>>, &'a str), Option<usize>>,
}

impl<'a, 'c> Graph<'a, 'c> {
    fn new(context: &'c dyn Fn(Draft) -> CanonicalizationContext) -> Self {
        Self {
            context,
            strings: context(Draft::default()),
            schemas: Vec::new(),
            leads_to: Vec::new(),
            led_from: Vec::new(),
            references: Vec::new(),
            by_address: AHashMap::new(),
            proven: Vec::new(),
            evaluated: Vec::new(),
            matches_every_string: AHashMap::new(),
            negations: AHashMap::new(),
            is_circular: Vec::new(),
            ref_targets: AHashMap::new(),
        }
    }

    /// Add the root of a document or the target of a reference, which may take a custom
    /// meta-schema from the resource around it.
    fn add_resource(&mut self, value: &'a Value, scope: Scope<'a>) -> usize {
        let is_readable = scope.has_default_vocabularies(value);
        self.add(value, scope, is_readable)
    }

    fn add(&mut self, value: &'a Value, scope: Scope<'a>, is_readable: bool) -> usize {
        let is_readable = is_readable && !matches!(scope.draft(), Draft::Unknown);
        let address = std::ptr::from_ref(value);
        if let Some(&known) = self.by_address.get(&address) {
            let schema = &mut self.schemas[known];
            schema.is_readable &= is_readable && schema.scope.draft() == scope.draft();
            return known;
        }
        let added = self.schemas.len();
        self.by_address.insert(address, added);
        self.schemas.push(SchemaNode {
            value,
            scope,
            is_readable,
            leads_to: 0..0,
            led_from: 0..0,
            references: 0..0,
            has_open_reference: false,
        });
        added
    }

    fn leads_to(&self, schema: usize) -> &[Link] {
        &self.leads_to[self.schemas[schema].leads_to.clone()]
    }

    fn led_from(&self, schema: usize) -> &[Link] {
        &self.led_from[self.schemas[schema].led_from.clone()]
    }

    fn references(&self, schema: usize) -> &[(&'static str, usize)] {
        &self.references[self.schemas[schema].references.clone()]
    }

    /// Fill `led_from` with the links of `leads_to` the other way round.
    fn link_back(&mut self) {
        let mut back: Vec<(usize, Link)> = Vec::with_capacity(self.leads_to.len());
        for from in 0..self.schemas.len() {
            back.extend(self.leads_to(from).iter().map(|link| {
                let Link { schema, same_value } = *link;
                let link = Link {
                    schema: from,
                    same_value,
                };
                (schema, link)
            }));
        }
        back.sort_by_key(|(schema, _)| *schema);
        let mut start = 0;
        for links in back.chunk_by(|(left, _), (right, _)| left == right) {
            let end = start + links.len();
            self.schemas[links[0].0].led_from = start..end;
            start = end;
        }
        self.led_from = back.into_iter().map(|(_, link)| link).collect();
    }

    /// Add everything the schemas added so far lead to.
    fn expand(&mut self) {
        let mut next = 0;
        while next < self.schemas.len() {
            let SchemaNode {
                value,
                scope,
                is_readable,
                ..
            } = &self.schemas[next];
            let (links, references) = (self.leads_to.len(), self.references.len());
            if let (Value::Object(map), true) = (*value, *is_readable) {
                let scope = scope.clone();
                self.add_references(next, map, &scope);
                self.add_subschemas(map, &scope);
            }
            self.schemas[next].leads_to = links..self.leads_to.len();
            self.schemas[next].references = references..self.references.len();
            next += 1;
        }
        self.link_back();
    }

    fn add_references(&mut self, from: usize, map: &'a Map<String, Value>, scope: &Scope<'a>) {
        for keyword in ["$ref", "$dynamicRef", "$recursiveRef"] {
            if !is_reference_keyword(keyword, scope.draft()) {
                continue;
            }
            let Some(reference) = map.get(keyword).and_then(Value::as_str) else {
                continue;
            };
            let target = if keyword == "$ref" {
                let written = (scope.base_uri(), reference);
                if let Some(target) = self.ref_targets.get(&written) {
                    *target
                } else {
                    let target = self.add_target(keyword, reference, scope);
                    self.ref_targets.insert(written, target);
                    target
                }
            } else {
                self.add_target(keyword, reference, scope)
            };
            let Some(target) = target else {
                self.schemas[from].has_open_reference = true;
                continue;
            };
            self.references.push((keyword, target));
            self.leads_to.push(Link {
                schema: target,
                same_value: true,
            });
        }
    }

    /// Add the schema a reference leads to. `None` if it leads nowhere, or where it leads depends on
    /// how the schema holding it was reached.
    fn add_target(&mut self, keyword: &str, reference: &str, scope: &Scope<'a>) -> Option<usize> {
        let (target, resolver, draft) = scope.lookup(reference).ok()?.into_inner();
        let is_dynamic = match keyword {
            "$dynamicRef" => target.get("$dynamicAnchor").is_some(),
            "$recursiveRef" => {
                !matches!(reference, "" | "#") || scope.has_recursive_anchor(draft, target)
            }
            _ => false,
        };
        (!is_dynamic).then(|| self.add_resource(target, scope.at(resolver, draft)))
    }

    fn add_subschemas(&mut self, map: &'a Map<String, Value>, scope: &Scope<'a>) {
        let hides_siblings = hides_siblings_of_ref(map, scope.draft());
        for (key, entry) in map {
            if hides_siblings && key != "definitions" {
                continue;
            }
            let Some((holds, applied_to)) = subschemas_of(key, entry, scope.draft()) else {
                continue;
            };
            let subschemas: Box<dyn Iterator<Item = &'a Value>> = match (holds, entry) {
                (Holds::One, value) => Box::new(iter::once(value)),
                (Holds::Each, Value::Array(items)) => Box::new(items.iter()),
                (Holds::Named, Value::Object(entries)) => Box::new(entries.values()),
                (Holds::Each | Holds::Named, _) => continue,
            };
            for subschema in subschemas {
                if !(subschema.is_object() || subschema.is_boolean()) {
                    continue;
                }
                let added = match scope.descend_into(subschema) {
                    Ok(inner) if subschema.get("$schema").is_some() => {
                        self.add_resource(subschema, inner)
                    }
                    Ok(inner) => self.add(subschema, inner, true),
                    // Its identifier is not a URI.
                    Err(_) => self.add(subschema, scope.clone(), false),
                };
                if applied_to != AppliedTo::Nothing {
                    self.leads_to.push(Link {
                        schema: added,
                        same_value: applied_to == AppliedTo::SameValue,
                    });
                }
            }
        }
    }

    /// Read every schema until nothing changes.
    ///
    /// A schema starts as if everything were proven about it, and each reading takes away what its
    /// keywords do not prove given the schemas they lead to. What is left over a cycle holds by
    /// induction on the value: each round of the cycle reads a proper part of it. Cycles that stay
    /// on the same value have no such ground, so their schemas prove nothing.
    fn read_all(&mut self) {
        self.is_circular = self.find_circular();
        self.proven = self
            .is_circular
            .iter()
            .map(|is_circular| {
                if *is_circular {
                    Proven::NOTHING
                } else {
                    Proven::EVERYTHING
                }
            })
            .collect();
        self.evaluated = vec![Kinds::ALL; self.schemas.len()];
        let order = self.targets_first();
        let mut position = vec![0; order.len()];
        for (index, schema) in order.iter().enumerate() {
            position[*schema] = index;
        }
        let mut unread = 0..order.len();
        // Schemas read before one they lead to changed, all of them earlier than the unread ones.
        let mut outdated = BTreeSet::new();
        while let Some(index) = outdated.pop_first().or_else(|| unread.next()) {
            let schema = order[index];
            if self.is_circular[schema] {
                continue;
            }
            let proven = self.read(schema, &mut |_, _| {});
            let evaluated = self.evaluated_by(schema, None);
            if proven != self.proven[schema] || evaluated != self.evaluated[schema] {
                self.proven[schema] = proven;
                self.evaluated[schema] = evaluated;
                outdated.extend(
                    self.led_from(schema)
                        .iter()
                        .map(|link| position[link.schema])
                        .filter(|position| *position < unread.start),
                );
            }
        }
    }

    /// Which schemas lie on a cycle that stays on the same value, or on a way between two.
    fn find_circular(&self) -> Vec<bool> {
        type Side<'g, 'a, 'c> = fn(&'g Graph<'a, 'c>, usize) -> &'g [Link];
        let leads_to: Side<'_, 'a, 'c> = Self::leads_to;
        let led_from: Side<'_, 'a, 'c> = Self::led_from;
        let mut is_circular = vec![true; self.schemas.len()];
        // Schemas with no way on are on no cycle, and without them others have none; then the same
        // for schemas with no way in.
        for (onward, back) in [(leads_to, led_from), (led_from, leads_to)] {
            let mut ways: Vec<usize> = (0..self.schemas.len())
                .map(|schema| {
                    onward(self, schema)
                        .iter()
                        .filter(|link| link.same_value && is_circular[link.schema])
                        .count()
                })
                .collect();
            let mut ends: Vec<usize> = (0..ways.len())
                .filter(|schema| is_circular[*schema] && ways[*schema] == 0)
                .collect();
            while let Some(end) = ends.pop() {
                is_circular[end] = false;
                for link in back(self, end) {
                    if link.same_value && is_circular[link.schema] {
                        ways[link.schema] -= 1;
                        if ways[link.schema] == 0 {
                            ends.push(link.schema);
                        }
                    }
                }
            }
        }
        is_circular
    }

    /// The schemas, each after the ones it leads to except where a cycle prevents it.
    fn targets_first(&self) -> Vec<usize> {
        let mut order = Vec::with_capacity(self.schemas.len());
        let mut is_seen = vec![false; self.schemas.len()];
        let mut path: Vec<(usize, slice::Iter<'_, Link>)> = Vec::new();
        for start in 0..self.schemas.len() {
            if std::mem::replace(&mut is_seen[start], true) {
                continue;
            }
            path.push((start, self.leads_to(start).iter()));
            while let Some((schema, links)) = path.last_mut() {
                let Some(link) = links.next() else {
                    order.push(*schema);
                    path.pop();
                    continue;
                };
                if !std::mem::replace(&mut is_seen[link.schema], true) {
                    path.push((link.schema, self.leads_to(link.schema).iter()));
                }
            }
        }
        order
    }

    /// What the schema proves given what is proven about the schemas it leads to, with each of its
    /// keywords that can reject a value handed to `on_keyword`.
    fn read(&mut self, schema: usize, on_keyword: &mut dyn FnMut(&'a str, Proven)) -> Proven {
        let SchemaNode {
            value, is_readable, ..
        } = self.schemas[schema];
        match value {
            Value::Bool(true) => Proven::ACCEPTS_ALL,
            Value::Bool(false) => Proven::REJECTS_ALL,
            Value::Object(map) if is_readable => {
                let mut proven = Proven::ACCEPTS_ALL;
                for (key, entry) in map {
                    if let Some(keyword) = self.read_keyword(schema, map, key, entry) {
                        on_keyword(key, keyword);
                        proven = proven.and(keyword);
                    }
                }
                proven
            }
            Value::Object(_)
            | Value::Null
            | Value::Number(_)
            | Value::String(_)
            | Value::Array(_) => Proven::NOTHING,
        }
    }

    /// What the keyword `key` proves by itself, or `None` for one that never rejects a value.
    /// A malformed one proves nothing.
    fn read_keyword(
        &mut self,
        schema: usize,
        map: &'a Map<String, Value>,
        key: &'a str,
        entry: &'a Value,
    ) -> Option<Proven> {
        let dialect = self.schemas[schema].scope.dialect;
        let draft = dialect.draft;
        if is_reference_keyword(key, draft) {
            let target = self
                .references(schema)
                .iter()
                .find(|(keyword, _)| *keyword == key);
            return Some(target.map_or(Proven::NOTHING, |(_, target)| self.proven[*target]));
        }
        if hides_siblings_of_ref(map, draft) || !draft.is_known_keyword(key) {
            return None;
        }
        Some(match (key, entry) {
            // `if` rejects only through `then` and `else`. Draft 2020-12 has the tuple under
            // `prefixItems`, which `additionalItems` does not follow.
            (
                "$schema" | "$id" | "id" | "$anchor" | "$dynamicAnchor" | "$recursiveAnchor"
                | "$recursiveRef" | "$defs" | "definitions" | "if" | "contentSchema",
                _,
            ) => return None,
            ("additionalItems", _) if draft == Draft::Draft202012 => return None,
            ("contentEncoding" | "contentMediaType", _) if draft != Draft::Draft7 => return None,

            ("type", value) => match parse::parse_type_set(value) {
                Some(types) => {
                    let kinds = Kinds::of_types(types, draft);
                    Proven {
                        accepted: kinds,
                        rejected: kinds.others(),
                    }
                }
                None => Proven::NOTHING,
            },
            ("const", value) => proven_by_values(slice::from_ref(value)),
            ("enum", Value::Array(values)) => proven_by_values(values),

            ("minLength", Value::Number(_)) => Proven::about(Kinds::STRING, is_zero(entry)),
            ("maxLength" | "contentEncoding" | "contentMediaType", _) => {
                Proven::about(Kinds::STRING, false)
            }
            ("pattern", Value::String(pattern)) => {
                let holds = self.matches_every_string(pattern);
                // Beside `"type": "string"` a pattern that some string fails proves as much as an
                // invalid one, which is slow to tell apart.
                let needs_no_check =
                    !holds && map.get("type").and_then(Value::as_str) == Some("string");
                if needs_no_check || !self.is_valid_pattern(pattern) {
                    Proven::NOTHING
                } else {
                    Proven::about(Kinds::STRING, holds)
                }
            }
            ("format", Value::String(name)) => {
                let custom = self.strings.custom_format(name);
                let is_unchecked = !dialect.asserts_formats
                    || (custom.is_none()
                        && self
                            .strings
                            .ignores_format(&StringFormat::from_name(draft, name)));
                let checked = match custom {
                    Some(CheckedValues::Numbers) => Kinds::NUMBER,
                    Some(CheckedValues::Strings) | None => Kinds::STRING,
                };
                Proven::about(checked, is_unchecked)
            }

            ("exclusiveMinimum" | "exclusiveMaximum", Value::Bool(is_exclusive))
                if draft == Draft::Draft4 =>
            {
                Proven::about(Kinds::NUMBER, !is_exclusive)
            }
            (
                "minimum" | "maximum" | "exclusiveMinimum" | "exclusiveMaximum" | "multipleOf",
                Value::Number(_),
            ) => Proven::about(Kinds::NUMBER, false),

            ("minItems", Value::Number(_)) => {
                let checked = if is_one(entry) {
                    Kinds::EMPTY_ARRAY
                } else {
                    Kinds::ARRAY
                };
                Proven::about(checked, is_zero(entry))
            }
            ("maxItems", Value::Number(_)) => Proven::about(Kinds::ARRAY, false),
            ("uniqueItems", Value::Bool(is_unique)) => Proven::about(Kinds::ARRAY, !is_unique),
            ("additionalItems", _) if !map.get("items").is_some_and(Value::is_array) => {
                Proven::ACCEPTS_ALL
            }
            ("items" | "prefixItems", Value::Array(items)) => {
                Proven::about(Kinds::ARRAY, self.all_accept(items, Kinds::ALL))
            }
            ("items" | "additionalItems", Value::Object(_) | Value::Bool(_)) => {
                Proven::about(Kinds::ARRAY, self.subschema(entry).accepts_all())
            }
            ("unevaluatedItems", Value::Object(_) | Value::Bool(_)) => {
                let holds = self.subschema(entry).accepts_all()
                    || self.evaluated_by(schema, Some(key)).holds(Kinds::ARRAY);
                Proven::about(Kinds::ARRAY, holds)
            }
            ("contains", Value::Object(_) | Value::Bool(_)) => {
                if draft.is_known_keyword("minContains")
                    && map.get("minContains").is_some_and(is_zero)
                {
                    Proven::ACCEPTS_ALL
                } else {
                    let item = self.subschema(entry);
                    let checked = if item.accepts_all() {
                        Kinds::EMPTY_ARRAY
                    } else {
                        Kinds::ARRAY
                    };
                    Proven {
                        accepted: checked.others(),
                        rejected: if item.rejects_all() {
                            Kinds::ARRAY
                        } else {
                            Kinds::NONE
                        },
                    }
                }
            }
            ("minContains", Value::Number(_)) => Proven::about(
                Kinds::ARRAY,
                is_zero(entry) || !map.contains_key("contains"),
            ),
            ("maxContains", Value::Number(_)) => Proven::about(
                Kinds::ARRAY,
                map.get("contains")
                    .is_none_or(|contains| self.subschema(contains).rejects_all()),
            ),

            ("minProperties", Value::Number(_)) => {
                let checked = if is_one(entry) {
                    Kinds::EMPTY_OBJECT
                } else {
                    Kinds::OBJECT
                };
                Proven::about(checked, is_zero(entry))
            }
            ("maxProperties", Value::Number(_)) => Proven::about(Kinds::OBJECT, false),
            ("required", Value::Array(names)) => Proven::about(Kinds::OBJECT, names.is_empty()),
            ("patternProperties", Value::Object(entries))
                if !entries.keys().all(|pattern| self.is_valid_pattern(pattern)) =>
            {
                Proven::NOTHING
            }
            ("properties" | "patternProperties", Value::Object(entries)) => {
                Proven::about(Kinds::OBJECT, self.all_accept(entries.values(), Kinds::ALL))
            }
            ("additionalProperties", Value::Object(_) | Value::Bool(_)) => {
                let holds = self.subschema(entry).accepts_all() || self.patterns_cover_names(map);
                Proven::about(Kinds::OBJECT, holds)
            }
            ("unevaluatedProperties", Value::Object(_) | Value::Bool(_)) => {
                let holds = self.subschema(entry).accepts_all()
                    || self.evaluated_by(schema, Some(key)).holds(Kinds::OBJECT);
                Proven::about(Kinds::OBJECT, holds)
            }
            ("propertyNames", Value::Object(_) | Value::Bool(_)) => Proven::about(
                Kinds::OBJECT,
                self.subschema(entry).accepted.holds(Kinds::STRING),
            ),
            ("dependencies" | "dependentRequired" | "dependentSchemas", Value::Object(entries)) => {
                let holds = entries.iter().all(|(name, dependency)| {
                    if let Value::Array(names) = dependency {
                        names.iter().all(|required| required == name)
                    } else {
                        // Applied to an object alone.
                        self.subschema(dependency).accepted.holds(Kinds::OBJECT)
                    }
                });
                let proven = Proven::about(Kinds::OBJECT, holds);
                // The property a schema depends on is there, which the kinds do not tell.
                let key = match key {
                    "dependencies" => "dependencies",
                    "dependentSchemas" => "dependentSchemas",
                    _ => return Some(proven),
                };
                self.or_by_negation(schema, key, proven, &[(key, entry)])
            }

            ("allOf", Value::Array(branches)) => branches
                .iter()
                .map(|branch| self.subschema(branch))
                .fold(Proven::ACCEPTS_ALL, Proven::and),
            ("anyOf", Value::Array(branches)) => {
                let proven = branches
                    .iter()
                    .map(|branch| self.subschema(branch))
                    .fold(Proven::REJECTS_ALL, Proven::or);
                self.or_by_negation(schema, "anyOf", proven, &[("anyOf", entry)])
            }
            ("oneOf", Value::Array(branches)) => {
                let proven = exactly_one(branches.iter().map(|branch| self.subschema(branch)));
                self.or_by_negation(schema, "oneOf", proven, &[("oneOf", entry)])
            }
            ("not", Value::Object(_) | Value::Bool(_)) => {
                let proven = self.subschema(entry).negated();
                self.or_by_negation(schema, "not", proven, &[("not", entry)])
            }
            ("then" | "else", Value::Object(_) | Value::Bool(_)) => {
                let Some(condition) = map.get("if") else {
                    return Some(Proven::ACCEPTS_ALL);
                };
                let accepts_condition = self.subschema(condition);
                let branch = self.subschema(entry);
                if key == "then" {
                    let proven = accepts_condition.negated().or(branch);
                    self.or_by_negation(
                        schema,
                        "then",
                        proven,
                        &[("if", condition), ("then", entry)],
                    )
                } else {
                    let proven = accepts_condition.or(branch);
                    self.or_by_negation(
                        schema,
                        "else",
                        proven,
                        &[("if", condition), ("else", entry)],
                    )
                }
            }
            _ => Proven::NOTHING,
        })
    }

    /// Of arrays and objects, the kinds that the keywords of the schema, without `except`, evaluate
    /// every item or property of. Whether the schema accepts the value makes no difference.
    fn evaluated_by(&mut self, schema: usize, except: Option<&str>) -> Kinds {
        let SchemaNode {
            value, is_readable, ..
        } = self.schemas[schema];
        let draft = self.schemas[schema].scope.draft();
        let (Value::Object(map), true) = (value, is_readable) else {
            return Kinds::NONE;
        };
        if !draft.is_known_keyword("unevaluatedItems") {
            return Kinds::NONE;
        }
        let mut evaluated = Kinds::EMPTY_ARRAY.or(Kinds::EMPTY_OBJECT);
        for (key, entry) in map {
            if except != Some(key) {
                evaluated = evaluated.or(self.evaluated_by_keyword(schema, map, key, entry));
            }
        }
        evaluated
    }

    fn evaluated_by_keyword(
        &mut self,
        schema: usize,
        map: &'a Map<String, Value>,
        key: &'a str,
        entry: &'a Value,
    ) -> Kinds {
        let draft = self.schemas[schema].scope.draft();
        match (key, entry) {
            (
                "additionalProperties" | "unevaluatedProperties",
                Value::Object(_) | Value::Bool(_),
            ) => Kinds::OBJECT,
            ("patternProperties", _) if self.patterns_cover_names(map) => Kinds::OBJECT,
            ("items" | "unevaluatedItems", Value::Object(_) | Value::Bool(_)) => Kinds::ARRAY,
            ("additionalItems", Value::Object(_) | Value::Bool(_))
                if draft == Draft::Draft201909 && map.get("items").is_some_and(Value::is_array) =>
            {
                Kinds::ARRAY
            }
            // Only Draft 2020-12 counts the items that match as evaluated.
            ("contains", _)
                if draft == Draft::Draft202012 && self.subschema(entry).accepts_all() =>
            {
                Kinds::ARRAY
            }
            ("$ref" | "$dynamicRef" | "$recursiveRef", _) => self
                .references(schema)
                .iter()
                .find(|(keyword, _)| *keyword == key)
                .map_or(Kinds::NONE, |(_, target)| {
                    self.proven[*target].accepted.and(self.evaluated[*target])
                }),
            ("allOf", Value::Array(branches)) => branches
                .iter()
                .map(|branch| self.always_evaluated(branch))
                .fold(Kinds::NONE, Kinds::or),
            ("anyOf" | "oneOf", Value::Array(branches)) => {
                // A branch that passes evaluates, and the keyword proves that one does.
                let by_any = branches
                    .iter()
                    .map(|branch| self.evaluated(branch).or(self.subschema(branch).rejected))
                    .fold(Kinds::ALL, Kinds::and);
                let by_one = branches
                    .iter()
                    .map(|branch| self.always_evaluated(branch))
                    .fold(Kinds::NONE, Kinds::or);
                let accepted = self
                    .read_keyword(schema, map, key, entry)
                    .map_or(Kinds::NONE, |proven| proven.accepted);
                accepted.and(by_any.or(by_one))
            }
            ("if", Value::Object(_) | Value::Bool(_)) => {
                let condition = self.subschema(entry);
                let selected = |keyword| {
                    map.get(keyword)
                        .map_or(Kinds::NONE, |branch| self.always_evaluated(branch))
                };
                let (then, otherwise) = (selected("then"), selected("else"));
                let when_passed = condition.rejected.or(self.evaluated(entry)).or(then);
                when_passed.and(condition.accepted.or(otherwise))
            }
            _ => Kinds::NONE,
        }
    }

    /// The kinds a subschema evaluates every item or property of when it accepts the value.
    fn evaluated(&self, value: &Value) -> Kinds {
        self.by_address
            .get(&std::ptr::from_ref(value))
            .map_or(Kinds::NONE, |schema| self.evaluated[*schema])
    }

    /// The kinds a subschema accepts every value of and evaluates every item or property of.
    fn always_evaluated(&self, value: &Value) -> Kinds {
        self.subschema(value).accepted.and(self.evaluated(value))
    }

    /// What is proven about a subschema.
    fn subschema(&self, value: &Value) -> Proven {
        self.by_address
            .get(&std::ptr::from_ref(value))
            .map_or(Proven::NOTHING, |schema| self.proven[*schema])
    }

    fn all_accept<'v>(&self, values: impl IntoIterator<Item = &'v Value>, kinds: Kinds) -> bool {
        values
            .into_iter()
            .all(|value| self.subschema(value).accepted.holds(kinds))
    }

    /// Whether `patternProperties` names every property, which leaves none to
    /// `additionalProperties`.
    fn patterns_cover_names(&mut self, map: &'a Map<String, Value>) -> bool {
        map.get("patternProperties")
            .and_then(Value::as_object)
            .is_some_and(|patterns| {
                patterns.keys().any(|pattern| {
                    self.matches_every_string(pattern) && self.is_valid_pattern(pattern)
                })
            })
    }

    /// Whether every string has a match of `pattern`, which may hold for an invalid one too.
    fn matches_every_string(&mut self, pattern: &'a str) -> bool {
        let context = &self.strings;
        *self.matches_every_string.entry(pattern).or_insert_with(|| {
            context.pattern_matches_every_string(pattern)
                || context.pattern_string(&[], &[&Arc::from(pattern)]) == StringSearch::NoString
        })
    }

    fn is_valid_pattern(&self, pattern: &str) -> bool {
        self.strings.compile_regex(&Arc::from(pattern)).is_some()
    }

    /// `proven` about the keyword `key`, or that it accepts every value where the kinds alone leave
    /// that open and its negation accepts none. `keywords` is what the negation is taken of.
    fn or_by_negation(
        &mut self,
        schema: usize,
        key: &'static str,
        proven: Proven,
        keywords: &[(&str, &'a Value)],
    ) -> Proven {
        // Asked first, so that a keyword once proven stays so while the schemas around it are read
        // again, and the reading ends.
        let accepts_all = if let Some(known) = self.negations.get(&(schema, key)) {
            *known
        } else if proven.accepts_all() || proven.rejected != Kinds::NONE {
            false
        } else {
            // An error leaves the keyword undecided.
            let accepts_all = self
                .negation_accepts_nothing(schema, keywords)
                .unwrap_or(false);
            self.negations.insert((schema, key), accepts_all);
            accepts_all
        };
        if accepts_all {
            Proven::ACCEPTS_ALL
        } else {
            proven
        }
    }

    fn negation_accepts_nothing(
        &self,
        schema: usize,
        keywords: &[(&str, &'a Value)],
    ) -> Result<bool, CanonicalizationError> {
        if !self.may_negate(keywords.iter().map(|(_, value)| *value)) {
            return Ok(false);
        }
        let written: Map<String, Value> = keywords
            .iter()
            .map(|(key, value)| ((*key).to_string(), (*value).clone()))
            .collect();
        let negation = json!({"not": written});
        let scope = &self.schemas[schema].scope;
        let context = (self.context)(scope.draft()).within(NEGATION_INTERSECTIONS);
        let (Some(parsed), _) = parse::parse(&negation, &context, &scope.resolver, None)? else {
            return Ok(false);
        };
        // Its integers are read by the rule of another draft.
        if parsed.reads_draft4_under_a_later_draft {
            return Ok(false);
        }
        let parsed = emptiness::simplify_definitions(parsed, &negation, &context, &scope.resolver)?;
        let parsed = ref_merge::through_targets(parsed, &context);
        Ok(matches!(parsed.root.kind(), SchemaKind::False))
    }

    /// Whether the schemas in `values` and all they refer to are small, and mean the same wherever
    /// they are read from.
    fn may_negate(&self, values: impl Iterator<Item = &'a Value>) -> bool {
        let mut pending: Vec<&Value> = values.collect();
        let mut size = 0;
        let mut entered = BTreeSet::new();
        while let Some(value) = pending.pop() {
            size += 1;
            if size > NEGATED_SIZE {
                return false;
            }
            if let Some(&schema) = self.by_address.get(&std::ptr::from_ref(value)) {
                if !entered.insert(schema) {
                    continue;
                }
                let node = &self.schemas[schema];
                if self.is_circular[schema] || !node.is_readable || node.has_open_reference {
                    return false;
                }
                pending.extend(
                    self.references(schema)
                        .iter()
                        .map(|(_, target)| self.schemas[*target].value),
                );
            }
            match value {
                Value::Object(map) => pending.extend(map.values()),
                Value::Array(items) => pending.extend(items),
                Value::Null | Value::Bool(_) | Value::Number(_) | Value::String(_) => {}
            }
        }
        true
    }

    /// Add what accepts every value in `value`, which is at `pointer`, to `found`.
    fn report(&mut self, mut pointer: String, value: &'a Value, found: &mut AlwaysValid) {
        self.report_schema(&pointer, value, found);
        let mut path = vec![(pointer.len(), Children::of(value))];
        while let Some((length, children)) = path.last_mut() {
            pointer.truncate(*length);
            let Some(child) = children.step_into(&mut pointer) else {
                path.pop();
                continue;
            };
            self.report_schema(&pointer, child, found);
            path.push((pointer.len(), Children::of(child)));
        }
    }

    fn report_schema(&mut self, pointer: &str, value: &'a Value, found: &mut AlwaysValid) {
        let Some(&schema) = self.by_address.get(&std::ptr::from_ref(value)) else {
            return;
        };
        let proven = self.read(schema, &mut |keyword, proven| {
            if proven.accepts_all() {
                found.keywords.insert(format!("{pointer}/{keyword}"));
            }
        });
        if proven.accepts_all() {
            found.subschemas.insert(pointer.to_string());
        }
    }
}

/// The values held by a value that are still to visit.
enum Children<'a> {
    None,
    Members(map::Iter<'a>),
    Items(iter::Enumerate<slice::Iter<'a, Value>>),
}

impl<'a> Children<'a> {
    fn of(value: &'a Value) -> Self {
        match value {
            Value::Object(map) => Self::Members(map.iter()),
            Value::Array(items) => Self::Items(items.iter().enumerate()),
            Value::Null | Value::Bool(_) | Value::Number(_) | Value::String(_) => Self::None,
        }
    }

    /// The next value that is a schema or may hold one, with its segment added to `pointer`.
    fn step_into(&mut self, pointer: &mut String) -> Option<&'a Value> {
        let may_hold_schemas =
            |value: &Value| matches!(value, Value::Bool(_) | Value::Array(_) | Value::Object(_));
        match self {
            Self::None => None,
            Self::Members(members) => {
                let (key, value) = members.find(|(_, value)| may_hold_schemas(value))?;
                pointer.push('/');
                referencing::write_escaped_str(pointer, key);
                Some(value)
            }
            Self::Items(items) => {
                let (index, value) = items.find(|(_, value)| may_hold_schemas(value))?;
                pointer.push('/');
                pointer.push_str(itoa::Buffer::new().format(index));
                Some(value)
            }
        }
    }
}

fn is_reference_keyword(key: &str, draft: Draft) -> bool {
    match key {
        "$ref" => true,
        "$dynamicRef" => draft == Draft::Draft202012,
        "$recursiveRef" => draft == Draft::Draft201909,
        _ => false,
    }
}

/// Whether a count keyword is written as zero.
fn is_zero(count: &Value) -> bool {
    let Value::Number(number) = count else {
        return false;
    };
    BoundCardinality::from_number(number).is_some_and(|count| count.is_zero())
}

/// Whether a count keyword is written as one.
fn is_one(count: &Value) -> bool {
    let Value::Number(number) = count else {
        return false;
    };
    BoundCardinality::from_number(number).is_some_and(|count| count == BoundCardinality::from(1))
}

/// A keyword accepting `values` alone. Only `null` and the booleans are kinds such a list can hold
/// in full.
fn proven_by_values(values: &[Value]) -> Proven {
    let kinds = values
        .iter()
        .fold(Kinds::NONE, |kinds, value| kinds.or(Kinds::of_value(value)));
    let mut accepted = kinds.and(Kinds::NULL);
    if [true, false]
        .iter()
        .all(|boolean| values.iter().any(|value| value == boolean))
    {
        accepted = accepted.or(Kinds::BOOLEAN);
    }
    Proven {
        accepted,
        rejected: kinds.others(),
    }
}

/// What `oneOf` over `branches` proves.
fn exactly_one(branches: impl Iterator<Item = Proven>) -> Proven {
    let mut by_none = Kinds::ALL;
    let mut by_one = Kinds::NONE;
    let mut by_some = Kinds::NONE;
    let mut by_several = Kinds::NONE;
    for branch in branches {
        by_several = by_several.or(by_some.and(branch.accepted));
        by_some = by_some.or(branch.accepted);
        by_one = by_one.and(branch.rejected).or(by_none.and(branch.accepted));
        by_none = by_none.and(branch.rejected);
    }
    Proven {
        accepted: by_one,
        rejected: by_none.or(by_several),
    }
}
