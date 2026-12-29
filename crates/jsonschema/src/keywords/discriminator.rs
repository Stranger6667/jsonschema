//! `oneOf` / `anyOf` branches that fix one property to their own strings or integers via `const`
//! or `enum`. Against an object holding that property only the branches listing its value, and
//! those that do not fix it, can pass.
use std::sync::Arc;

use crate::hash::{AHashMap, AHashSet};
use referencing::{Draft, Resolver, Uri, Vocabulary};
use serde_json::{Map, Value};

use crate::{compiler, json::JsonNumber, Json, Node, Object};

// Deep enough for real `$ref` chains; a cycle stops here.
const MAX_DEPTH: usize = 16;
const MIN_BRANCHES: usize = 3;

pub(crate) struct Discriminator<F: Json> {
    key: F::PreparedKey,
    strings: AHashMap<String, Box<[usize]>>,
    integers: AHashMap<i64, Box<[usize]>>,
    // Branches accepting objects that do not fix the key.
    open: Box<[usize]>,
    // Branches accepting objects without the key.
    absent: Box<[usize]>,
    // Branches accepting objects.
    objects: Box<[usize]>,
}

/// The values one branch accepts for a property, and whether it requires the property.
struct Pin<'a> {
    values: Vec<&'a Value>,
    /// `values` lists the values the branch rejects rather than the ones it accepts.
    negated: bool,
    required: bool,
}

impl<F: Json> Discriminator<F> {
    pub(crate) fn compile(ctx: &compiler::Context<F>, items: &[Value]) -> Option<Self> {
        // With two branches a dispatch saves at most one branch, about what the analysis costs.
        if items.len() < MIN_BRANCHES
            || !ctx.has_vocabulary(&Vocabulary::Validation)
            || !ctx.has_vocabulary(&Vocabulary::Applicator)
            || [
                "required",
                "properties",
                "const",
                "enum",
                "allOf",
                "$ref",
                "type",
                "not",
            ]
            .iter()
            .any(|keyword| ctx.is_keyword_overridden(keyword))
        {
            return None;
        }
        // `None` for a branch that rejects every object.
        let branches: Vec<Option<Pins>> = items
            .iter()
            .map(|item| {
                let mut pins = Pins::default();
                if let Some(resolver) = enter(ctx.resolver(), ctx.draft(), item) {
                    pins.collect(&resolver, ctx.draft(), item, 0);
                }
                (!pins.rejects_objects).then_some(pins)
            })
            .collect();
        let pins_of = |name: &str| {
            let pins: Vec<Option<Pin>> = branches
                .iter()
                .map(|pins| pins.as_ref().and_then(|pins| pins.pin(name)))
                .collect();
            // Fewer than two leaves nothing to skip.
            (pins.iter().flatten().filter(|pin| !pin.negated).count() >= 2).then_some(pins)
        };
        // Required names first: they also reject objects lacking them, and there are few of them.
        let required = repeated_names(
            branches
                .iter()
                .flatten()
                .flat_map(|pins| pins.required.iter().copied()),
        );
        let (key, pins) = required
            .into_iter()
            .find_map(|name| Some((name, pins_of(name)?)))
            .or_else(|| {
                repeated_names(branches.iter().flatten().flat_map(Pins::names))
                    .into_iter()
                    .find_map(|name| Some((name, pins_of(name)?)))
            })?;
        let mut objects = Vec::new();
        let mut open = Vec::new();
        let mut absent = Vec::new();
        let mut strings: AHashMap<String, Vec<usize>> = AHashMap::default();
        let mut integers: AHashMap<i64, Vec<usize>> = AHashMap::default();
        // Each negated branch with the values it rejects.
        let mut negated = Vec::new();
        for (idx, (branch, pin)) in branches.iter().zip(&pins).enumerate() {
            if branch.is_none() {
                continue;
            }
            objects.push(idx);
            let Some(pin) = pin else {
                open.push(idx);
                absent.push(idx);
                continue;
            };
            if !pin.required {
                absent.push(idx);
            }
            if pin.negated {
                open.push(idx);
                negated.push((idx, &pin.values));
            }
            for value in &pin.values {
                let list = match value {
                    Value::String(string) => strings.entry(string.clone()).or_default(),
                    _ => integers.entry(value.as_i64()?).or_default(),
                };
                if !pin.negated && list.last() != Some(&idx) {
                    list.push(idx);
                }
            }
        }
        // Branches that fix the value, then those open to it: every open one but the negated
        // branches rejecting it.
        let with_open = |value: &Value, mut list: Vec<usize>| {
            list.extend(open.iter().copied().filter(|idx| {
                !negated
                    .iter()
                    .any(|(negated, values)| negated == idx && values.contains(&value))
            }));
            list.sort_unstable();
            list.into_boxed_slice()
        };
        let strings = strings
            .into_iter()
            .map(|(value, list)| {
                let list = with_open(&Value::String(value.clone()), list);
                (value, list)
            })
            .collect();
        let integers = integers
            .into_iter()
            .map(|(value, list)| (value, with_open(&Value::from(value), list)))
            .collect();
        Some(Discriminator {
            key: F::prepare_key(key),
            strings,
            integers,
            open: open.into_boxed_slice(),
            absent: absent.into_boxed_slice(),
            objects: objects.into_boxed_slice(),
        })
    }

    /// Every set of branches that are candidates together for some object.
    pub(crate) fn object_candidates(&self) -> Vec<&[usize]> {
        let mut lists = vec![&*self.absent, &*self.open];
        if !self.integers.is_empty() {
            lists.push(&self.objects);
        }
        lists.extend(self.strings.values().map(|branches| &**branches));
        lists.extend(self.integers.values().map(|branches| &**branches));
        lists
    }

    #[inline]
    pub(crate) fn candidates(&self, instance: &F::Node<'_>) -> Candidates<'_> {
        // `properties` and `type` are what tell the branches apart, and only for objects.
        let Some(object) = instance.as_object() else {
            return Candidates::All;
        };
        let Some(value) = object.get(&self.key) else {
            return Candidates::Only(&self.absent);
        };
        let branches = if let Some(string) = value.as_string() {
            self.strings.get(string.as_ref())
        } else if let Some(number) = value.as_number() {
            // `3.0` equals a pinned `3`; without an `as_i64` for it, every branch accepting
            // objects stays a candidate, unless no branch pins an integer.
            let Some(integer) = number.as_i64() else {
                if self.integers.is_empty() {
                    return Candidates::Only(&self.open);
                }
                return Candidates::Only(&self.objects);
            };
            self.integers.get(&integer)
        } else {
            None
        };
        Candidates::Only(branches.map_or(&self.open, |branches| branches))
    }
}

/// Narrows the branches of `oneOf` / `anyOf` that can accept an instance.
pub(crate) trait Dispatch<F: Json>: Send + Sync {
    fn candidates(&self, instance: &F::Node<'_>) -> Candidates<'_>;

    /// Every set of branches that are candidates together for some object; `None` when every
    /// branch is a candidate for every object.
    fn object_candidates(&self) -> Option<Vec<&[usize]>>;
}

/// Every branch stays a candidate; compiles down to the plain loop.
pub(crate) struct NoDispatch;

impl<F: Json> Dispatch<F> for NoDispatch {
    #[inline]
    fn candidates(&self, _: &F::Node<'_>) -> Candidates<'_> {
        Candidates::All
    }

    fn object_candidates(&self) -> Option<Vec<&[usize]>> {
        None
    }
}

impl<F: Json> Dispatch<F> for Discriminator<F> {
    #[inline]
    fn candidates(&self, instance: &F::Node<'_>) -> Candidates<'_> {
        Discriminator::candidates(self, instance)
    }

    fn object_candidates(&self) -> Option<Vec<&[usize]>> {
        Some(Discriminator::object_candidates(self))
    }
}

/// Which branches can accept an instance.
#[derive(Clone, Copy)]
pub(crate) enum Candidates<'a> {
    All,
    /// Ascending branch indices.
    Only(&'a [usize]),
}

/// What a branch provably requires: only keywords that certainly apply contribute, so anything
/// left unexamined can only constrain the branch further.
#[derive(Default)]
struct Pins<'a> {
    rejects_objects: bool,
    required: AHashSet<&'a str>,
    properties: Vec<(&'a Map<String, Value>, Resolver<'a>, Draft)>,
    // The smallest depth each `$ref` target was read at. Read again at the same depth or a greater
    // one, a target adds nothing.
    depths: AHashMap<Target, usize>,
}

/// A `$ref` target: the address of its schema and the URI its own references resolve against.
#[derive(PartialEq, Eq, Hash)]
struct Target {
    schema: usize,
    base_uri: Arc<Uri<String>>,
}

impl<'a> Pins<'a> {
    fn collect(&mut self, resolver: &Resolver<'a>, draft: Draft, schema: &'a Value, depth: usize) {
        let map = match schema {
            Value::Object(map) => map,
            Value::Bool(false) => {
                self.rejects_objects = true;
                return;
            }
            _ => return,
        };
        if depth > MAX_DEPTH {
            return;
        }
        if let Some(Value::String(reference)) = map.get("$ref") {
            if let Some((contents, resolver)) = resolve(resolver, draft, reference) {
                if self.is_new_at(&resolver, contents, depth + 1) {
                    self.collect(&resolver, draft, contents, depth + 1);
                }
            }
            // Drafts 4 to 7 ignore everything next to `$ref`.
            if matches!(draft, Draft::Draft4 | Draft::Draft6 | Draft::Draft7) {
                return;
            }
        }
        self.rejects_objects |= match map.get("type") {
            Some(Value::String(name)) => name != "object",
            Some(Value::Array(names)) => !names.iter().any(|name| name == "object"),
            _ => false,
        };
        if let Some(Value::Array(required)) = map.get("required") {
            self.required
                .extend(required.iter().filter_map(Value::as_str));
        }
        if let Some(Value::Object(properties)) = map.get("properties") {
            self.properties.push((properties, resolver.clone(), draft));
        }
        if let Some(Value::Array(all_of)) = map.get("allOf") {
            for item in all_of {
                if let Some(resolver) = enter(resolver, draft, item) {
                    self.collect(&resolver, draft, item, depth + 1);
                }
            }
        }
    }

    /// Whether the `$ref` target `schema` was not read at `depth` or a smaller one yet.
    fn is_new_at(&mut self, resolver: &Resolver<'a>, schema: &'a Value, depth: usize) -> bool {
        let target = Target {
            schema: std::ptr::from_ref(schema) as usize,
            base_uri: resolver.base_uri(),
        };
        let smallest = self.depths.entry(target).or_insert(usize::MAX);
        if depth >= *smallest {
            return false;
        }
        *smallest = depth;
        true
    }

    fn names(&self) -> AHashSet<&'a str> {
        self.properties
            .iter()
            .flat_map(|(properties, _, _)| properties.keys().map(String::as_str))
            .collect()
    }

    /// The strings or integers `name` is fixed to, if any.
    fn pin(&self, name: &str) -> Option<Pin<'a>> {
        self.properties
            .iter()
            .find_map(|(properties, resolver, draft)| {
                let schema = Map::get(properties, name)?;
                let resolver = &enter(resolver, *draft, schema)?;
                let (values, negated) = match pinned_values(resolver, *draft, schema, 0) {
                    Some(values) => (values, false),
                    None => (negated_values(resolver, *draft, schema, 0)?, true),
                };
                Some(Pin {
                    values,
                    negated,
                    required: self.required.contains(name),
                })
            })
    }
}

/// Names seen in two or more branches, most frequent first.
fn repeated_names<'a>(names: impl Iterator<Item = &'a str>) -> Vec<&'a str> {
    let mut counts: AHashMap<&str, usize> = AHashMap::default();
    for name in names {
        *counts.entry(name).or_default() += 1;
    }
    let mut names: Vec<(&str, usize)> = counts
        .into_iter()
        .filter(|(_, count)| *count >= 2)
        .collect();
    names.sort_unstable_by(|(left, left_count), (right, right_count)| {
        right_count.cmp(left_count).then_with(|| left.cmp(right))
    });
    names.into_iter().map(|(name, _)| name).collect()
}

// Strings and integers that fit `i64`; other values have no exact dispatch key.
fn is_pinnable(value: &Value) -> bool {
    match value {
        Value::String(_) => true,
        Value::Number(number) => number.as_i64().is_some(),
        _ => false,
    }
}

/// The values a subschema accepts, from `const` or `enum`.
fn pinned_values<'a>(
    resolver: &Resolver<'a>,
    draft: Draft,
    schema: &'a Value,
    depth: usize,
) -> Option<Vec<&'a Value>> {
    let Value::Object(map) = schema else {
        return None;
    };
    if depth > MAX_DEPTH {
        return None;
    }
    if let Some(Value::String(reference)) = map.get("$ref") {
        if let Some((contents, resolver)) = resolve(resolver, draft, reference) {
            if let Some(values) = pinned_values(&resolver, draft, contents, depth + 1) {
                return Some(values);
            }
        }
        if matches!(draft, Draft::Draft4 | Draft::Draft6 | Draft::Draft7) {
            return None;
        }
    }
    // Draft 4 has no `const`.
    let constant = map.get("const").filter(|_| draft != Draft::Draft4);
    match (constant, map.get("enum")) {
        (Some(value), _) if is_pinnable(value) => Some(vec![value]),
        (_, Some(Value::Array(values))) if !values.is_empty() && values.iter().all(is_pinnable) => {
            Some(values.iter().collect())
        }
        _ => None,
    }
}

/// The values a subschema rejects through `not` over exactly an `enum` or `const`.
fn negated_values<'a>(
    resolver: &Resolver<'a>,
    draft: Draft,
    schema: &'a Value,
    depth: usize,
) -> Option<Vec<&'a Value>> {
    let Value::Object(map) = schema else {
        return None;
    };
    if depth > MAX_DEPTH {
        return None;
    }
    if let Some(Value::String(reference)) = map.get("$ref") {
        if let Some((contents, resolver)) = resolve(resolver, draft, reference) {
            if let Some(values) = negated_values(&resolver, draft, contents, depth + 1) {
                return Some(values);
            }
        }
        if matches!(draft, Draft::Draft4 | Draft::Draft6 | Draft::Draft7) {
            return None;
        }
    }
    let negated = map.get("not")?;
    exact_values(&enter(resolver, draft, negated)?, draft, negated, depth + 1)
}

/// The values a subschema accepts when `const` or `enum` is all it checks.
fn exact_values<'a>(
    resolver: &Resolver<'a>,
    draft: Draft,
    schema: &'a Value,
    depth: usize,
) -> Option<Vec<&'a Value>> {
    let Value::Object(map) = schema else {
        return None;
    };
    if depth > MAX_DEPTH {
        return None;
    }
    let mut checks = map.keys().filter(|keyword| {
        !matches!(
            keyword.as_str(),
            "title" | "description" | "$comment" | "examples" | "default"
        )
    });
    match (checks.next().map(String::as_str), checks.next()) {
        (Some("$ref"), None) => {
            let Value::String(reference) = &map["$ref"] else {
                return None;
            };
            let (contents, resolver) = resolve(resolver, draft, reference)?;
            exact_values(&resolver, draft, contents, depth + 1)
        }
        (Some("enum" | "const"), None) => pinned_values(resolver, draft, schema, depth),
        _ => None,
    }
}

/// The resolver inside `schema`, whose own id, if any, rebases the references it holds. Targets
/// `resolve` returns are already entered.
fn enter<'a>(resolver: &Resolver<'a>, draft: Draft, schema: &'a Value) -> Option<Resolver<'a>> {
    if schema.get("$schema").is_some()
        && !is_read_alike(
            resolver,
            draft,
            resolver.detect_draft(draft, schema),
            schema,
        )
    {
        return None;
    }
    resolver
        .in_subresource(draft.create_resource_ref(schema))
        .ok()
}

fn resolve<'a>(
    resolver: &Resolver<'a>,
    draft: Draft,
    reference: &str,
) -> Option<(&'a Value, Resolver<'a>)> {
    let (contents, resolver, target_draft) = resolver.lookup(reference).ok()?.into_inner();
    is_read_alike(&resolver, draft, target_draft, contents).then_some((contents, resolver))
}

/// Whether the keywords of `schema`, written in `own_draft`, mean what they do beside the union.
/// A schema in another dialect contributes nothing.
fn is_read_alike(resolver: &Resolver, draft: Draft, own_draft: Draft, schema: &Value) -> bool {
    if own_draft != draft || draft < Draft::Draft201909 {
        return own_draft == draft;
    }
    let vocabularies = resolver.find_vocabularies(draft, schema);
    vocabularies.contains(&Vocabulary::Validation) && vocabularies.contains(&Vocabulary::Applicator)
}

#[cfg(test)]
mod tests {
    use std::sync::{
        atomic::{AtomicUsize, Ordering},
        Arc,
    };

    use serde_json::{json, Map, Value};
    use test_case::test_case;

    use crate::{Draft, Keyword, ValidationError, Validator};

    const DRAFT4: &str = "http://json-schema.org/draft-04/schema#";

    // Counts the branches evaluated: members are visited in key order, so `aaa`, and the probe under
    // it, comes before the `kind` that rejects a branch.
    struct Probe(Arc<AtomicUsize>);

    impl<'i> Keyword<'i> for Probe {
        fn validate(&self, _: &'i Value) -> Result<(), ValidationError<'i>> {
            self.0.fetch_add(1, Ordering::Relaxed);
            Ok(())
        }

        fn is_valid(&self, _: &'i Value) -> bool {
            self.0.fetch_add(1, Ordering::Relaxed);
            true
        }
    }

    fn build(schema: &Value, draft: Draft) -> (Validator, Arc<AtomicUsize>) {
        let calls = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&calls);
        let validator = crate::options()
            .with_draft(draft)
            .with_keyword("a-probe", move |_: &Map<String, Value>, _, _| {
                Ok(Box::new(Probe(Arc::clone(&counter))) as Box<dyn for<'i> Keyword<'i>>)
            })
            .build(schema)
            .expect("schema builds");
        (validator, calls)
    }

    // A custom `not` decides what its branch accepts, so dispatch cannot exclude the branch by
    // the values the built-in one rejects.
    #[test]
    fn custom_not_keyword() {
        let schema = json!({"anyOf": [
            {"required": ["kind"], "properties": {"kind": {"const": "b"}}},
            {"required": ["kind"], "properties": {"kind": {"const": "c"}}},
            {"required": ["kind"], "properties": {"kind": {"not": {"const": "a"}}}}
        ]});
        let calls = Arc::new(AtomicUsize::new(0));
        let validator = crate::options()
            .with_keyword("not", move |_: &Map<String, Value>, _, _| {
                Ok(Box::new(Probe(Arc::clone(&calls))) as Box<dyn for<'i> Keyword<'i>>)
            })
            .build(&schema)
            .expect("schema builds");
        assert!(validator.is_valid(&json!({"kind": "a"})));
    }

    fn branch(value: &str) -> Value {
        json!({
            "required": ["kind"],
            "properties": {
                "aaa": {"a-probe": true},
                "kind": {"const": value},
                "size": {"type": "integer"}
            }
        })
    }

    fn union(keyword: &str) -> Value {
        let branches: Vec<Value> = ["a", "b", "c", "d", "e"]
            .iter()
            .map(|v| branch(v))
            .collect();
        json!({ keyword: branches })
    }

    #[test_case("oneOf", &json!(5), false; "oneOf non-object matches every branch")]
    #[test_case("anyOf", &json!(5), true; "anyOf non-object matches every branch")]
    fn verdicts(keyword: &str, instance: &Value, expected: bool) {
        let (validator, _) = build(&union(keyword), Draft::Draft202012);
        assert_eq!(validator.is_valid(instance), expected);
        assert_eq!(validator.validate(instance).is_ok(), expected);
    }

    // Draft 7 ignores keywords next to `$ref`, so this branch does not pin `kind` and accepts any value.
    #[test]
    fn draft7_ignores_pins_beside_a_reference() {
        let schema = json!({
            "definitions": {"open": {}},
            "oneOf": [
                {"$ref": "#/definitions/open", "required": ["kind"], "properties": {"kind": {"const": "a"}}},
                branch("b"),
                branch("c"),
            ]
        });
        let (validator, _) = build(&schema, Draft::Draft7);
        assert!(validator.is_valid(&json!({"kind": "z"})));
    }

    fn pinned_by(kind: &Value) -> Value {
        json!({"required": ["kind"], "properties": {"aaa": {"a-probe": true}, "kind": kind}})
    }

    // Pins behind a `$ref`, or next to one where the draft applies both.
    #[test_case(json!({"$ref": "#/$defs/open", "const": "a"}); "beside an open reference")]
    #[allow(clippy::needless_pass_by_value)]
    fn value_behind_a_reference_pins(kind: Value) {
        let schema = json!({
            "$defs": {"a": {"const": "a"}, "open": {}},
            "oneOf": [pinned_by(&kind), branch("b"), branch("c")]
        });
        let (validator, calls) = build(&schema, Draft::Draft202012);
        assert!(validator.is_valid(&json!({"aaa": 0, "kind": "a"})));
        assert_eq!(calls.load(Ordering::Relaxed), 1);
    }

    // None of these branches pins `kind`, so each accepts `z`.
    #[test_case(json!({"$ref": "#/definitions/open", "const": "a"}), Draft::Draft7; "const beside a reference in draft 7")]
    #[test_case(json!({"$ref": "#/definitions/cycle"}), Draft::Draft202012; "reference cycle")]
    #[allow(clippy::needless_pass_by_value)]
    fn unpinned_value_is_not_dispatched(kind: Value, draft: Draft) {
        let schema = json!({
            "definitions": {"open": {}, "cycle": {"$ref": "#/definitions/cycle"}},
            "oneOf": [pinned_by(&kind), branch("b"), branch("c")]
        });
        let (validator, _) = build(&schema, draft);
        assert!(validator.is_valid(&json!({"kind": "z"})));
    }

    // A branch that is a reference cycle pins nothing and accepts everything.
    #[test]
    fn reference_cycle_branch_is_not_dispatched() {
        let schema = json!({
            "definitions": {"cycle": {"$ref": "#/definitions/cycle"}},
            "oneOf": [{"$ref": "#/definitions/cycle"}, branch("b"), branch("c")]
        });
        let (validator, _) = build(&schema, Draft::Draft202012);
        assert!(!validator.is_valid(&json!({"kind": "b"})));
        assert!(validator.is_valid(&json!({"kind": "z"})));
    }

    // Every definition refers to all the others, so the paths through them multiply at each step.
    #[test_case(&json!({}), true; "object")]
    #[test_case(&json!(1), false; "number")]
    fn branches_referring_to_each_other(instance: &Value, expected: bool) {
        let reference = |idx: usize| json!({"$ref": format!("#/$defs/{idx}")});
        let definitions: Map<String, Value> = (0..12)
            .map(|idx| {
                let others: Vec<Value> = (0..12)
                    .filter(|other| *other != idx)
                    .map(reference)
                    .collect();
                (idx.to_string(), json!({"type": "object", "allOf": others}))
            })
            .collect();
        let schema = json!({
            "$defs": definitions,
            "anyOf": [reference(0), reference(1), reference(2)]
        });
        let (validator, _) = build(&schema, Draft::Draft202012);
        assert_eq!(validator.is_valid(instance), expected);
    }

    // Branches that pin `kind` without requiring it.
    fn optional_union(keyword: &str, pins: &[Value]) -> Value {
        let branches: Vec<Value> = pins
            .iter()
            .map(|kind| {
                json!({
                    "properties": {"aaa": {"a-probe": true}, "kind": kind, "size": {"type": "integer"}}
                })
            })
            .collect();
        json!({ keyword: branches })
    }

    fn string_pins() -> Vec<Value> {
        ["a", "b", "c", "d", "e"]
            .iter()
            .map(|value| json!({"const": value}))
            .collect()
    }

    fn integer_pins() -> Vec<Value> {
        (1..=5).map(|value| json!({"const": value})).collect()
    }

    // Without `required`, every branch accepts an object lacking `kind`.
    #[test_case("oneOf", string_pins(), &json!({"size": 1}), false; "oneOf string missing key")]
    #[test_case("anyOf", integer_pins(), &json!({"kind": 3.0}), true; "anyOf integer written as a float")]
    #[test_case("oneOf", vec![json!({"enum": [true]}), json!({"const": "b"}), json!({"const": "c"})], &json!({"kind": true}), true; "oneOf boolean pin")]
    #[test_case("oneOf", vec![json!({"const": 1.5}), json!({"const": 2}), json!({"const": 3})], &json!({"kind": 1.5}), true; "oneOf fractional pin")]
    #[allow(clippy::needless_pass_by_value)]
    fn optional_key_verdicts(keyword: &str, pins: Vec<Value>, instance: &Value, expected: bool) {
        let (validator, _) = build(&optional_union(keyword, &pins), Draft::Draft202012);
        assert_eq!(validator.is_valid(instance), expected);
        assert_eq!(validator.validate(instance).is_ok(), expected);
    }

    fn optional_branch(kind: &Value) -> Value {
        json!({"properties": {"aaa": {"a-probe": true}, "kind": kind}})
    }

    // A branch without a pin is tried next to the matching one; one that rejects objects is not.
    #[test_case(json!({"properties": {"aaa": {"a-probe": true}, "kind": {"not": {"enum": ["a"]}, "type": "integer"}}}), 2; "branch bounding the key with negation")]
    #[test_case(json!(false), 1; "false branch")]
    #[allow(clippy::needless_pass_by_value)]
    fn open_branches_stay_candidates(extra: Value, expected_calls: usize) {
        let schema = json!({
            "$defs": {"number": {"type": ["number", "string"]}},
            "oneOf": [
                optional_branch(&json!({"const": "a"})),
                optional_branch(&json!({"const": "b"})),
                optional_branch(&json!({"const": "c"})),
                extra
            ]
        });
        let (validator, calls) = build(&schema, Draft::Draft202012);
        assert!(validator.is_valid(&json!({"aaa": 0, "kind": "b"})));
        assert_eq!(calls.load(Ordering::Relaxed), expected_calls);
    }

    // A branch excluding values with `not` is skipped for them, and tried for any other value.
    #[test_case(&json!({"aaa": 0, "kind": "b"}), true, 1; "excluded value")]
    #[test_case(&json!({"aaa": 0, "kind": "x"}), false, 0; "excluded value no branch fixes")]
    #[test_case(&json!({"aaa": 0}), false, 2; "missing key")]
    fn negated_values_exclude_a_branch(instance: &Value, expected: bool, expected_calls: usize) {
        for negated in [
            json!({"type": "string", "not": {"$ref": "#/$defs/known"}}),
            json!({"$ref": "#/$defs/unknown"}),
        ] {
            let schema = json!({
                "$defs": {
                    "known": {"enum": ["a", "b", "c", "x"]},
                    "unknown": {"type": "string", "not": {"$ref": "#/$defs/known"}}
                },
                "oneOf": [
                    optional_branch(&json!({"const": "a"})),
                    optional_branch(&json!({"const": "b"})),
                    optional_branch(&json!({"const": "c"})),
                    optional_branch(&negated)
                ]
            });
            let (validator, calls) = build(&schema, Draft::Draft202012);
            assert_eq!(validator.is_valid(instance), expected, "{negated}");
            assert_eq!(calls.load(Ordering::Relaxed), expected_calls, "{negated}");
            assert_eq!(validator.validate(instance).is_ok(), expected, "{negated}");
        }
    }

    // `not` over a reference cycle stops at the depth limit and excludes nothing.
    #[test_case(&json!({"aaa": 0, "kind": "b"}), true, 2; "fixed value")]
    #[test_case(&json!({"aaa": 0, "kind": "z"}), false, 1; "other value")]
    fn negated_reference_cycle_is_not_dispatched(
        instance: &Value,
        expected: bool,
        expected_calls: usize,
    ) {
        let schema = json!({
            "$defs": {"cycle": {"$ref": "#/$defs/cycle"}},
            "oneOf": [
                optional_branch(&json!({"const": "a"})),
                optional_branch(&json!({"const": "b"})),
                optional_branch(&json!({"const": "c"})),
                optional_branch(&json!({"not": {"$ref": "#/$defs/cycle"}}))
            ]
        });
        let (validator, calls) = build(&schema, Draft::Draft202012);
        assert_eq!(validator.is_valid(instance), expected);
        assert_eq!(calls.load(Ordering::Relaxed), expected_calls);
        assert_eq!(validator.validate(instance).is_ok(), expected);
    }

    // `not` over more than the values: `a` fails `minLength`, so the negation accepts it.
    #[test_case(json!({"not": false}); "boolean")]
    #[test_case(json!({"not": {"enum": ["a"], "minLength": 5}}); "extra keyword")]
    #[allow(clippy::needless_pass_by_value)]
    fn partial_negation_does_not_exclude(kind: Value) {
        let schema = json!({
            "oneOf": [
                optional_branch(&json!({"const": "b"})),
                optional_branch(&json!({"const": "c"})),
                optional_branch(&json!({"const": "d"})),
                optional_branch(&kind)
            ]
        });
        let (validator, _) = build(&schema, Draft::Draft202012);
        assert!(validator.is_valid(&json!({"kind": "a"})));
        assert!(validator.validate(&json!({"kind": "a"})).is_ok());
    }

    // The key is required next to the union, not inside its branches.
    #[test]
    fn key_required_beside_the_union() {
        let mut schema = optional_union("oneOf", &integer_pins());
        schema["required"] = json!(["kind"]);
        let (validator, calls) = build(&schema, Draft::Draft202012);
        assert!(validator.is_valid(&json!({"aaa": 0, "kind": 2})));
        assert_eq!(calls.load(Ordering::Relaxed), 1);
        assert!(!validator.is_valid(&json!({"aaa": 0})));
    }

    // Draft 4 has no `const`, so these branches pin nothing and each accepts any `kind`.
    #[test_case("oneOf", false; "oneOf")]
    #[test_case("anyOf", true; "anyOf")]
    fn draft4_const_does_not_pin(keyword: &str, expected: bool) {
        let (validator, _) = build(&union(keyword), Draft::Draft4);
        assert_eq!(validator.is_valid(&json!({"kind": "z"})), expected);
    }

    // The first branch accepts any `kind`: its dialect has no `const`.
    #[test_case(
        &json!({"allOf": [{"$schema": DRAFT4, "required": ["kind"], "properties": {"kind": {"const": "a"}}}]});
        "draft 4 in allOf"
    )]
    #[test_case(
        &json!({"required": ["kind"], "properties": {"kind": {"$schema": DRAFT4, "const": "a"}}});
        "draft 4 property"
    )]
    fn branch_in_another_dialect_does_not_pin(first: &Value) {
        let schema = json!({
            "anyOf": [first, pinned_by(&json!({"const": "b"})), pinned_by(&json!({"const": "c"}))]
        });
        let validator = crate::validator_for(&schema).expect("schema builds");
        assert!(validator.is_valid(&json!({"kind": "z"})));
    }
}
