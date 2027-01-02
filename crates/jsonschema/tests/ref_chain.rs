// Spawning a thread with a set stack size is unsupported on wasm targets.
#![cfg(not(target_arch = "wasm32"))]
use std::sync::{
    atomic::{AtomicUsize, Ordering},
    Arc,
};

use jsonschema::{Keyword, ValidationError, ValidationOptions, Validator};
use serde_json::{json, Map, Value};
use test_case::test_case;

/// Definitions in each generated `$ref` chain.
const CHAIN_LENGTH: usize = 1000;
/// Stack of the thread that builds or drops the validator: far below what one frame per hop would need.
const SMALL_STACK_SIZE: usize = 256 * 1024;
/// The same for chains under `unevaluatedProperties` and `unevaluatedItems`, which compile through
/// larger frames.
const SMALL_UNEVALUATED_STACK_SIZE: usize = 1024 * 1024;
/// Enough to validate such a chain in a debug build, which takes stack for each definition.
const VALIDATION_STACK_SIZE: usize = 16 * 1024 * 1024;
/// Definitions in a `$ref` cycle that deferred targets enter again.
const CYCLE_LENGTH: usize = 64;
/// Levels of the nested objects a `$ref` cycle walks.
const TREE_DEPTH: usize = 64;
/// Walks of the root schema allowed per call: a few per instance level.
const WALK_BUDGET: usize = 16 * TREE_DEPTH;

/// How each definition in the chain reaches the next one.
#[derive(Clone, Copy)]
enum Hop {
    Property,
    AllOf,
    Bare,
    /// `allOf` beside `unevaluatedProperties` and `unevaluatedItems`.
    Unevaluated,
    /// The same one level below the definition.
    NestedUnevaluated,
}

/// A schema whose definitions `C0` to `C{CHAIN_LENGTH - 1}` each refer to the next; the last is a string.
fn chain(hop: Hop) -> Value {
    chain_named(hop, |idx| format!("C{idx}"))
}

/// How the names of the definitions in a chain sort.
#[derive(Clone, Copy)]
enum Sorted {
    FirstToLast,
    LastToFirst,
}

impl Sorted {
    fn name(self, idx: usize) -> String {
        match self {
            Sorted::FirstToLast => format!("C{idx:04}"),
            Sorted::LastToFirst => format!("C{:04}", CHAIN_LENGTH - 1 - idx),
        }
    }
}

fn unevaluated(next: &Value) -> Value {
    json!({"allOf": [next], "unevaluatedProperties": false, "unevaluatedItems": false})
}

/// A chain like `chain`, with the definition at each position named by `name`.
fn chain_named(hop: Hop, name: impl Fn(usize) -> String) -> Value {
    let mut definitions = Map::new();
    for idx in 0..CHAIN_LENGTH {
        let next = if idx + 1 < CHAIN_LENGTH {
            json!({"$ref": format!("#/$defs/{}", name(idx + 1))})
        } else {
            json!({"type": "string"})
        };
        let definition = match hop {
            Hop::Property => json!({"type": "object", "properties": {"next": next}}),
            Hop::AllOf => json!({"allOf": [next]}),
            Hop::Bare => next,
            Hop::Unevaluated => unevaluated(&next),
            Hop::NestedUnevaluated => json!({"allOf": [unevaluated(&next)]}),
        };
        definitions.insert(name(idx), definition);
    }
    json!({"$defs": definitions, "$ref": format!("#/$defs/{}", name(0))})
}

#[test_case(Hop::Property, Sorted::FirstToLast; "property, first to last")]
#[test_case(Hop::Property, Sorted::LastToFirst; "property, last to first")]
#[test_case(Hop::AllOf, Sorted::FirstToLast; "all of, first to last")]
#[test_case(Hop::AllOf, Sorted::LastToFirst; "all of, last to first")]
#[test_case(Hop::Bare, Sorted::FirstToLast; "bare, first to last")]
#[test_case(Hop::Bare, Sorted::LastToFirst; "bare, last to first")]
fn long_ref_chain_map_builds_and_drops_on_small_stack(hop: Hop, sorted: Sorted) {
    let schema = chain_named(hop, |idx| sorted.name(idx));
    let map =
        on_small_stack(move || jsonschema::validator_map_for(&schema).expect("the chain compiles"));
    let first = map[format!("#/$defs/{}", sorted.name(0)).as_str()].clone();
    on_small_stack(move || drop(map));
    on_small_stack(move || drop(first));
}

/// Definitions `C0` to `C{CYCLE_LENGTH - 1}` each refer to the next and to `Back`, which refers to `C1`.
fn cycle_entered_from_every_definition() -> Value {
    let back = json!({"$ref": "#/$defs/Back"});
    let mut definitions = Map::new();
    for idx in 0..CYCLE_LENGTH {
        let next = if idx + 1 < CYCLE_LENGTH {
            json!({"$ref": format!("#/$defs/C{}", idx + 1)})
        } else {
            back.clone()
        };
        definitions.insert(format!("C{idx}"), json!({"allOf": [next, back]}));
    }
    definitions.insert(
        "Back".to_string(),
        json!({"type": "integer", "allOf": [{"$ref": "#/$defs/C1"}]}),
    );
    json!({"$defs": definitions, "allOf": [back, {"$ref": "#/$defs/C0"}]})
}

fn on_small_stack<T: Send + 'static>(task: impl FnOnce() -> T + Send + 'static) -> T {
    on_stack(SMALL_STACK_SIZE, task)
}

fn on_stack<T: Send + 'static>(size: usize, task: impl FnOnce() -> T + Send + 'static) -> T {
    std::thread::Builder::new()
        .stack_size(size)
        .spawn(task)
        .expect("the thread starts")
        .join()
        .expect("the thread finishes")
}

fn describe(error: &ValidationError<'_>) -> String {
    format!(
        "{} at {} ({})",
        error,
        error.instance_path().as_str(),
        error.schema_path().as_str()
    )
}

fn errors(validator: &Validator, instance: &Value) -> Vec<String> {
    validator
        .iter_errors(instance)
        .map(|error| describe(&error))
        .collect()
}

fn first_error(validator: &Validator, instance: &Value) -> Result<(), String> {
    validator
        .validate(instance)
        .map_err(|error| describe(&error))
}

#[test_case(Hop::Property, &json!({"next": {"next": {}}}), &json!({"next": {"next": 1}}), &["1 is not of type \"object\" at /next/next (/$defs/C2/type)"]; "property")]
#[test_case(Hop::AllOf, &json!("chain"), &json!(1), &[&format!("1 is not of type \"string\" at  (/$defs/C{}/allOf/0/type)", CHAIN_LENGTH - 1)]; "all of")]
#[test_case(Hop::Bare, &json!("chain"), &json!(1), &[&format!("1 is not of type \"string\" at  (/$defs/C{}/type)", CHAIN_LENGTH - 1)]; "bare")]
fn long_ref_chain_compiles_on_small_stack(
    hop: Hop,
    valid: &Value,
    invalid: &Value,
    expected: &[&str],
) {
    let schema = chain(hop);
    let validator =
        on_small_stack(move || jsonschema::validator_for(&schema).expect("the chain compiles"));
    assert_eq!(errors(&validator, valid), Vec::<String>::new());
    assert_eq!(errors(&validator, invalid), expected);
    assert_eq!(first_error(&validator, valid), Ok(()));
    assert_eq!(
        first_error(&validator, invalid),
        Err(expected[0].to_string())
    );
}

#[test_case(Hop::Property; "property")]
#[test_case(Hop::AllOf; "all of")]
#[test_case(Hop::Bare; "bare")]
fn long_ref_chain_drops_on_small_stack(hop: Hop) {
    let validator = jsonschema::validator_for(&chain(hop)).expect("the chain compiles");
    on_small_stack(move || drop(validator));
}

#[test_case(Hop::AllOf; "in the root only")]
#[test_case(Hop::Unevaluated; "in every definition")]
#[test_case(Hop::NestedUnevaluated; "below every definition")]
fn long_unevaluated_chain_builds_and_drops_on_small_stack(hop: Hop) {
    let mut schema = chain(hop);
    schema["unevaluatedProperties"] = json!(false);
    schema["unevaluatedItems"] = json!(false);
    let validator = on_stack(SMALL_UNEVALUATED_STACK_SIZE, move || {
        jsonschema::validator_for(&schema).expect("the chain compiles")
    });
    let validator = on_stack(VALIDATION_STACK_SIZE, move || {
        assert!(validator.is_valid(&json!("chain")));
        assert!(!validator.is_valid(&json!(1)));
        validator
    });
    on_stack(SMALL_UNEVALUATED_STACK_SIZE, move || drop(validator));
}

#[test]
fn ref_cycle_entered_from_deferred_targets_validates() {
    let validator = jsonschema::validator_for(&cycle_entered_from_every_definition())
        .expect("the cycle compiles");
    let instance = json!(1);
    assert!(validator.is_valid(&instance));
    assert_eq!(errors(&validator, &instance), Vec::<String>::new());
    assert!(validator.evaluate(&instance).flag().valid);
}

// Every level validates its child twice, so without memoization the work doubles per level.
#[test_case(&json!([]), true; "valid")]
#[test_case(&json!(1), false; "invalid")]
fn repeated_ref_to_the_same_target_stays_linear(innermost: &Value, expected: bool) {
    let validator = jsonschema::validator_for(&json!({
        "$defs": {"t": {"type": "array", "items": {"allOf": [{"$ref": "#/$defs/t"}, {"$ref": "#/$defs/t"}]}}},
        "$ref": "#/$defs/t"
    }))
    .expect("Invalid schema");
    let mut instance = innermost.clone();
    for _ in 0..64 {
        instance = json!([instance]);
    }
    assert_eq!(validator.is_valid(&instance), expected);
}

// Counts walks of the schema it sits in and panics past `budget`, so a walk that doubles per
// instance level fails fast.
struct CountedWalks {
    walks: Arc<AtomicUsize>,
    budget: usize,
}

impl CountedWalks {
    fn walk(&self) {
        let walks = self.walks.fetch_add(1, Ordering::Relaxed) + 1;
        assert!(walks <= self.budget, "more than {} walks", self.budget);
    }
}

impl<'i> Keyword<'i> for CountedWalks {
    fn validate(&self, _instance: &'i Value) -> Result<(), ValidationError<'i>> {
        self.walk();
        Ok(())
    }

    fn is_valid(&self, _instance: &'i Value) -> bool {
        self.walk();
        true
    }
}

#[derive(Clone, Copy)]
enum Reach {
    // `properties` and `patternProperties` both refer to the root.
    Keywords,
    // The same, beside an `allOf` that refers to the root.
    KeywordsAndAllOf,
    // `properties` and `patternProperties` reach the root through separate definitions.
    Definitions,
}

// An object whose `c...` members are objects of the same schema, each reached by two keywords.
fn tree(reach: Reach) -> Value {
    let (property, pattern) = match reach {
        Reach::Definitions => ("#/$defs/A", "#/$defs/B"),
        Reach::Keywords | Reach::KeywordsAndAllOf => ("#", "#"),
    };
    let mut schema = json!({
        "$id": "https://example.com/tree",
        "type": "object",
        "counted": true,
        "properties": {"c": {"$ref": property}},
        "patternProperties": {"^c": {"$ref": pattern}}
    });
    match reach {
        Reach::Keywords => {}
        Reach::KeywordsAndAllOf => schema["allOf"] = json!([{"$ref": "#"}]),
        Reach::Definitions => {
            schema["$defs"] = json!({
                "A": {"allOf": [{"$ref": "#"}]},
                "B": {"allOf": [{"$ref": "#"}]}
            });
        }
    }
    schema
}

fn nested(depth: usize, innermost: Value) -> Value {
    let mut instance = innermost;
    for _ in 0..depth {
        instance = json!({"c": instance});
    }
    instance
}

fn counted_options(budget: usize) -> ValidationOptions<'static> {
    let walks = Arc::new(AtomicUsize::new(0));
    jsonschema::options().with_keyword("counted", move |_, _, _| {
        Ok(Box::new(CountedWalks {
            walks: Arc::clone(&walks),
            budget,
        }))
    })
}

fn counted_validator(schema: &Value, budget: usize) -> Validator {
    counted_options(budget)
        .build(schema)
        .expect("the tree compiles")
}

fn describe_with_locations(error: &ValidationError<'_>) -> String {
    format!(
        "{} at {} ({} | {} | {})",
        error,
        error.instance_path().as_str(),
        error.schema_path().as_str(),
        error.evaluation_path().as_str(),
        error
            .absolute_keyword_location()
            .map_or("-", |location| location.as_str())
    )
}

#[derive(Clone, Copy)]
enum Mode {
    IsValid,
    Validate,
    IterErrors,
}

// Every level reaches its child once per keyword, so without memoization the work doubles per level.
#[test_case(Reach::Keywords, Mode::IsValid; "two keywords is_valid")]
#[test_case(Reach::Keywords, Mode::Validate; "two keywords validate")]
#[test_case(Reach::Keywords, Mode::IterErrors; "two keywords iter_errors")]
#[test_case(Reach::KeywordsAndAllOf, Mode::IsValid; "two keywords and allOf is_valid")]
#[test_case(Reach::KeywordsAndAllOf, Mode::Validate; "two keywords and allOf validate")]
#[test_case(Reach::KeywordsAndAllOf, Mode::IterErrors; "two keywords and allOf iter_errors")]
#[test_case(Reach::Definitions, Mode::IsValid; "two definitions is_valid")]
#[test_case(Reach::Definitions, Mode::Validate; "two definitions validate")]
#[test_case(Reach::Definitions, Mode::IterErrors; "two definitions iter_errors")]
fn valid_tree_reached_by_two_keywords_stays_linear(reach: Reach, mode: Mode) {
    let validator = counted_validator(&tree(reach), WALK_BUDGET);
    let instance = nested(TREE_DEPTH, json!({}));
    match mode {
        Mode::IsValid => assert!(validator.is_valid(&instance)),
        Mode::Validate => assert_eq!(first_error(&validator, &instance), Ok(())),
        Mode::IterErrors => assert_eq!(errors(&validator, &instance), Vec::<String>::new()),
    }
}

#[test_case(
    Reach::Keywords,
    &nested(2, json!(1)),
    "/c/c",
    &[
        "/properties/c/$ref/properties/c/$ref/type",
        "/properties/c/$ref/patternProperties/^c/$ref/type",
        "/patternProperties/^c/$ref/properties/c/$ref/type",
        "/patternProperties/^c/$ref/patternProperties/^c/$ref/type",
    ];
    "two keywords at the innermost level"
)]
#[test_case(
    Reach::KeywordsAndAllOf,
    &nested(2, json!(1)),
    "/c/c",
    &[
        "/properties/c/$ref/properties/c/$ref/type",
        "/properties/c/$ref/patternProperties/^c/$ref/type",
        "/patternProperties/^c/$ref/properties/c/$ref/type",
        "/patternProperties/^c/$ref/patternProperties/^c/$ref/type",
        "/allOf/0/$ref/properties/c/$ref/properties/c/$ref/type",
        "/allOf/0/$ref/properties/c/$ref/patternProperties/^c/$ref/type",
        "/allOf/0/$ref/patternProperties/^c/$ref/properties/c/$ref/type",
        "/allOf/0/$ref/patternProperties/^c/$ref/patternProperties/^c/$ref/type",
    ];
    "two keywords and allOf at the innermost level"
)]
#[test_case(
    Reach::Definitions,
    &nested(2, json!(1)),
    "/c/c",
    &[
        "/properties/c/$ref/allOf/0/$ref/properties/c/$ref/allOf/0/$ref/type",
        "/properties/c/$ref/allOf/0/$ref/patternProperties/^c/$ref/allOf/0/$ref/type",
        "/patternProperties/^c/$ref/allOf/0/$ref/properties/c/$ref/allOf/0/$ref/type",
        "/patternProperties/^c/$ref/allOf/0/$ref/patternProperties/^c/$ref/allOf/0/$ref/type",
    ];
    "two definitions at the innermost level"
)]
#[test_case(
    Reach::Keywords,
    &mixed_tree(),
    "/cx/cy/cz",
    &["/patternProperties/^c/$ref/patternProperties/^c/$ref/patternProperties/^c/$ref/type"];
    "two keywords beside valid subtrees"
)]
#[test_case(
    Reach::KeywordsAndAllOf,
    &mixed_tree(),
    "/cx/cy/cz",
    &[
        "/patternProperties/^c/$ref/patternProperties/^c/$ref/patternProperties/^c/$ref/type",
        "/allOf/0/$ref/patternProperties/^c/$ref/patternProperties/^c/$ref/patternProperties/^c/$ref/type",
    ];
    "two keywords and allOf beside valid subtrees"
)]
#[test_case(
    Reach::Definitions,
    &mixed_tree(),
    "/cx/cy/cz",
    &["/patternProperties/^c/$ref/allOf/0/$ref/patternProperties/^c/$ref/allOf/0/$ref/patternProperties/^c/$ref/allOf/0/$ref/type"];
    "two definitions beside valid subtrees"
)]
fn invalid_tree_reached_by_two_keywords_keeps_every_error(
    reach: Reach,
    instance: &Value,
    instance_path: &str,
    evaluation_paths: &[&str],
) {
    let validator = counted_validator(&tree(reach), usize::MAX);
    let expected: Vec<String> = evaluation_paths
        .iter()
        .map(|path| {
            format!(
                "1 is not of type \"object\" at {instance_path} (/type | {path} | https://example.com/tree#/type)"
            )
        })
        .collect();
    let errors: Vec<String> = validator
        .iter_errors(instance)
        .map(|error| describe_with_locations(&error))
        .collect();
    assert_eq!(errors, expected);
    assert_eq!(
        validator
            .validate(instance)
            .map_err(|error| describe_with_locations(&error)),
        Err(expected[0].clone())
    );
}

// Definitions `D0` to `D{TREE_DEPTH - 1}` each count a walk, then apply the next one twice under
// `keyword`; the last requires `p`. Every level reaches the next definition twice at the same
// instance.
fn shared_definition_chain(keyword: &str) -> Value {
    let mut schema = shared_definitions(keyword, json!({"required": ["p"]}));
    schema["$ref"] = json!("#/$defs/D0");
    schema
}

// `shared_definition_chain` ending at `last`, with no root `$ref`.
fn shared_definitions(keyword: &str, last: Value) -> Value {
    let mut definitions = Map::new();
    for idx in 0..TREE_DEPTH {
        let next = json!({"$ref": format!("#/$defs/D{}", idx + 1)});
        definitions.insert(
            format!("D{idx}"),
            json!({"allOf": [{"counted": true}, {keyword: [next, next]}]}),
        );
    }
    definitions.insert(format!("D{TREE_DEPTH}"), last);
    json!({"$defs": definitions})
}

#[test_case("allOf", &json!({"p": 1}), Mode::IsValid, true; "allOf is_valid")]
#[test_case("allOf", &json!({"p": 1}), Mode::Validate, true; "allOf validate")]
#[test_case("allOf", &json!({"p": 1}), Mode::IterErrors, true; "allOf iter_errors")]
#[test_case("anyOf", &json!({}), Mode::IsValid, false; "anyOf is_valid")]
#[test_case("oneOf", &json!({}), Mode::IsValid, false; "oneOf is_valid")]
#[test_case("allOf", &json!(1), Mode::IsValid, true; "allOf is_valid on a number")]
#[test_case("allOf", &json!("x"), Mode::Validate, true; "allOf validate on a string")]
#[test_case("allOf", &json!(null), Mode::IterErrors, true; "allOf iter_errors on null")]
fn shared_definition_reached_twice_per_level_stays_linear(
    keyword: &str,
    instance: &Value,
    mode: Mode,
    expected: bool,
) {
    let validator = counted_validator(&shared_definition_chain(keyword), WALK_BUDGET);
    let valid = match mode {
        Mode::IsValid => validator.is_valid(instance),
        Mode::Validate => validator.validate(instance).is_ok(),
        Mode::IterErrors => validator.iter_errors(instance).next().is_none(),
    };
    assert_eq!(valid, expected);
}

// The `$ref`s of this chain go through the cycle guard, though it has no cycle.
#[test_case("allOf", &json!(1), Mode::IsValid, true; "allOf is_valid on a number")]
#[test_case("allOf", &json!("x"), Mode::Validate, true; "allOf validate on a string")]
#[test_case("allOf", &json!(null), Mode::IterErrors, true; "allOf iter_errors on null")]
#[test_case("anyOf", &json!(1), Mode::IsValid, false; "anyOf is_valid on a number")]
#[test_case("oneOf", &json!("x"), Mode::IsValid, false; "oneOf is_valid on a string")]
fn shared_definition_reached_under_the_cycle_guard_stays_linear(
    keyword: &str,
    instance: &Value,
    mode: Mode,
    expected: bool,
) {
    let mut definitions = Map::new();
    for idx in 0..TREE_DEPTH {
        let next = json!({"$ref": format!("#/$defs/D{}", idx + 1)});
        let level = if idx % 2 == 0 {
            json!({keyword: [next, next], "unevaluatedProperties": false})
        } else {
            json!({"if": true, "then": next})
        };
        definitions.insert(format!("D{idx}"), level);
    }
    let last = if expected {
        json!({"required": ["p"]})
    } else {
        json!({"type": "array"})
    };
    definitions.insert(
        format!("D{TREE_DEPTH}"),
        json!({"allOf": [{"counted": true}, last]}),
    );
    let schema = json!({"$defs": definitions, "$ref": "#/$defs/D0"});
    let validator = counted_validator(&schema, WALK_BUDGET);
    let valid = match mode {
        Mode::IsValid => validator.is_valid(instance),
        Mode::Validate => validator.validate(instance).is_ok(),
        Mode::IterErrors => validator.iter_errors(instance).next().is_none(),
    };
    assert_eq!(valid, expected);
}

// Every level applies the next one to the value itself and twice to its member.
fn definitions_for_a_value_and_its_member() -> Value {
    let mut definitions = Map::new();
    for idx in 0..TREE_DEPTH {
        let next = json!({"$ref": format!("#/$defs/D{}", idx + 1)});
        definitions.insert(
            format!("D{idx}"),
            json!({
                "$ref": format!("#/$defs/D{}", idx + 1),
                "properties": {"c": {"allOf": [next, next]}}
            }),
        );
    }
    definitions.insert(
        format!("D{TREE_DEPTH}"),
        json!({"properties": {"c": {"counted": true}}}),
    );
    json!({"$defs": definitions, "$ref": "#/$defs/D0"})
}

// Every level is a loop of two definitions, one of which also applies a definition that refers to
// itself.
fn loops_beside_a_self_reference() -> Value {
    let mut definitions = Map::new();
    for idx in 0..TREE_DEPTH {
        let level = json!({"$ref": format!("#/$defs/D{idx}")});
        let next = json!({"$ref": format!("#/$defs/D{}", idx + 1)});
        let back = json!({"$ref": format!("#/$defs/Back{idx}")});
        definitions.insert(format!("D{idx}"), json!({"allOf": [next, back]}));
        definitions.insert(
            format!("Back{idx}"),
            json!({"allOf": [{"$ref": "#/$defs/Itself"}], "oneOf": [level]}),
        );
    }
    definitions.insert(
        "Itself".to_string(),
        json!({"allOf": [{"$ref": "#/$defs/Itself"}]}),
    );
    definitions.insert(format!("D{TREE_DEPTH}"), json!({"counted": true}));
    json!({"$defs": definitions, "$ref": "#/$defs/D0"})
}

// Every level is a loop of two definitions that applies the next loop to the value and its members.
fn loops_leading_to_loops() -> Value {
    let mut definitions = Map::new();
    for idx in 0..TREE_DEPTH {
        let level = json!({"$ref": format!("#/$defs/D{idx}")});
        let next = json!({"$ref": format!("#/$defs/D{}", idx + 1)});
        let back = json!({"$ref": format!("#/$defs/Back{idx}")});
        definitions.insert(format!("Back{idx}"), json!({"allOf": [level]}));
        definitions.insert(
            format!("D{idx}"),
            json!({
                "allOf": [back],
                "anyOf": [next],
                "if": {"additionalProperties": next},
                "then": true
            }),
        );
    }
    definitions.insert(format!("D{TREE_DEPTH}"), json!({"counted": true}));
    json!({"$defs": definitions, "$ref": "#/$defs/D0"})
}

// Every definition applies the next one to the value and its members. With `loops`, it is also on
// a loop with a definition of its own.
fn definitions_for_a_value_and_its_members(loops: bool) -> Value {
    let mut definitions = Map::new();
    for idx in 0..TREE_DEPTH {
        let level = json!({"$ref": format!("#/$defs/D{idx}")});
        let next = json!({"$ref": format!("#/$defs/D{}", idx + 1)});
        let back = json!({"$ref": format!("#/$defs/Back{idx}")});
        let applied = if loops {
            json!([{"counted": true}, back, next])
        } else {
            json!([{"counted": true}, next])
        };
        definitions.insert(
            format!("D{idx}"),
            json!({"allOf": applied, "additionalProperties": next}),
        );
        definitions.insert(format!("Back{idx}"), json!({"allOf": [level]}));
    }
    definitions.insert(
        format!("D{TREE_DEPTH}"),
        json!({"not": {"const": "rejected"}}),
    );
    json!({"$defs": definitions, "$ref": "#/$defs/D0"})
}

#[test_case(&definitions_for_a_value_and_its_member(), &json!({}), WALK_BUDGET; "value and member")]
#[test_case(&loops_beside_a_self_reference(), &json!({}), WALK_BUDGET; "self reference")]
#[test_case(&loops_leading_to_loops(), &json!({}), WALK_BUDGET; "loops")]
#[test_case(&definitions_for_a_value_and_its_members(false), &json!("value"), WALK_BUDGET; "members down to a string")]
#[test_case(&definitions_for_a_value_and_its_members(true), &json!("value"), 6 * WALK_BUDGET; "loops down to a string")]
#[test_case(&definitions_for_a_value_and_its_members(true), &json!(1), 6 * WALK_BUDGET; "loops down to a number")]
fn definitions_reached_again_on_an_instance_take_few_walks(
    schema: &Value,
    innermost: &Value,
    budget: usize,
) {
    let instance = nested(8, innermost.clone());
    let validator = || counted_validator(schema, budget);
    assert!(validator().is_valid(&instance));
    assert_eq!(first_error(&validator(), &instance), Ok(()));
    assert_eq!(errors(&validator(), &instance), Vec::<String>::new());
}

// Every name is checked at one address, and the first two leave it with kept results.
#[test]
fn a_property_name_does_not_take_the_result_of_another() {
    let mut schema = definitions_for_a_value_and_its_members(true);
    schema["propertyNames"] = json!({"$ref": "#/$defs/D0"});
    let validator = counted_validator(&schema, usize::MAX);
    let instance = json!({"a": 1, "b": 1, "c": 1, "d": 1, "rejected": 1});
    assert!(!validator.is_valid(&instance));
    assert!(validator.validate(&instance).is_err());
}

// Three walks on every item: the results of the second one are kept, and there are more of them, and
// more text, than a run holds on to.
#[test]
fn answers_hold_once_kept_results_are_dropped() {
    let mut schema = definitions_for_a_value_and_its_members(true);
    let walk = |idx: usize| json!({"$ref": format!("#/$defs/D{idx}")});
    schema["items"] = json!({"allOf": [walk(0), walk(1), walk(2)]});
    let schema = json!({"$defs": schema["$defs"], "items": schema["items"]});
    let validator = counted_validator(&schema, usize::MAX);
    let mut items: Vec<Value> = (0..1_000).map(Value::from).collect();
    items.extend(["a", "b"].map(|text| json!(text.repeat(1 << 22))));
    items.push(json!("last"));
    assert!(validator.is_valid(&json!(items)));
    assert!(validator.validate(&json!(items)).is_ok());
    items.push(json!("rejected"));
    assert!(!validator.is_valid(&json!(items)));
    let error = validator
        .validate(&json!(items))
        .expect_err("the last item is rejected")
        .to_owned();
    assert_eq!(error.instance_path().as_str(), "/1003");
}

// Each level reaches the next two `$ref`s through `not`, which takes a single subschema.
#[test]
fn shared_definition_reached_through_negation_stays_linear() {
    let mut schema = shared_definition_chain("allOf");
    for idx in 0..TREE_DEPTH {
        let level = &mut schema["$defs"][format!("D{idx}")]["allOf"][1];
        *level = json!({"not": {"not": level.take()}});
    }
    let validator = counted_validator(&schema, WALK_BUDGET);
    assert!(validator.is_valid(&json!({"p": 1})));
}

/// Definitions that all refer to each other.
const MUTUAL_DEFINITIONS: usize = 16;

// The root applies `D0` to `D{MUTUAL_DEFINITIONS - 1}`. Each counts a walk, then applies all the
// others and the root, through `root`.
fn mutual_definitions(root: &Value) -> Value {
    let references: Vec<Value> = (0..MUTUAL_DEFINITIONS)
        .map(|idx| json!({"$ref": format!("#/$defs/D{idx}")}))
        .collect();
    let definitions: Map<String, Value> = (0..MUTUAL_DEFINITIONS)
        .map(|idx| {
            let mut others = references.clone();
            others[idx] = root.clone();
            (
                format!("D{idx}"),
                json!({"counted": true, "allOf": others, "properties": {"c": root}}),
            )
        })
        .collect();
    let mut schema = json!({
        "$dynamicAnchor": "root",
        "$defs": definitions,
        "allOf": references
    });
    if root.get("$recursiveRef").is_some() {
        schema["$schema"] = json!("https://json-schema.org/draft/2019-09/schema");
        schema["$recursiveAnchor"] = json!(true);
    }
    schema
}

// A walk through mutual references takes every order of the definitions unless it keeps results.
#[test_case(&json!({"$ref": "#"}), Mode::IsValid; "$ref is_valid")]
#[test_case(&json!({"$ref": "#"}), Mode::Validate; "$ref validate")]
#[test_case(&json!({"$ref": "#"}), Mode::IterErrors; "$ref iter_errors")]
#[test_case(&json!({"$recursiveRef": "#"}), Mode::IsValid; "$recursiveRef is_valid")]
#[test_case(&json!({"$recursiveRef": "#"}), Mode::Validate; "$recursiveRef validate")]
#[test_case(&json!({"$recursiveRef": "#"}), Mode::IterErrors; "$recursiveRef iter_errors")]
#[test_case(&json!({"$dynamicRef": "#root"}), Mode::IsValid; "$dynamicRef is_valid")]
#[test_case(&json!({"$dynamicRef": "#root"}), Mode::Validate; "$dynamicRef validate")]
#[test_case(&json!({"$dynamicRef": "#root"}), Mode::IterErrors; "$dynamicRef iter_errors")]
fn mutual_definitions_on_one_instance_stay_polynomial(root: &Value, mode: Mode) {
    let validator = counted_validator(&mutual_definitions(root), MUTUAL_DEFINITIONS.pow(4));
    let instance = nested(4, json!({}));
    let valid = match mode {
        Mode::IsValid => validator.is_valid(&instance),
        Mode::Validate => validator.validate(&instance).is_ok(),
        Mode::IterErrors => validator.iter_errors(&instance).next().is_none(),
    };
    assert!(valid);
}

/// How definitions in a loop beside `unevaluatedProperties` or `unevaluatedItems` refer to others.
#[derive(Clone, Copy)]
enum LoopReferences {
    /// Each to the next one, twice.
    NextTwice,
    /// Each to all the others.
    Others,
}

const CLOSED_PROPERTIES: (&str, &str) = ("unevaluatedProperties", "properties");
const CLOSED_ITEMS: (&str, &str) = ("unevaluatedItems", "prefixItems");

// The root applies `D0`. Each definition counts a walk and evaluates the only member.
fn closed_definitions(
    (unevaluated, evaluating): (&str, &str),
    evaluated: &Value,
    references: LoopReferences,
    count: usize,
) -> Value {
    let reference = |idx: usize| json!({"$ref": format!("#/$defs/D{idx}")});
    let definitions: Map<String, Value> = (0..count)
        .map(|idx| {
            let applied: Vec<Value> = match references {
                LoopReferences::NextTwice => vec![reference((idx + 1) % count); 2],
                LoopReferences::Others => (0..count)
                    .filter(|other| *other != idx)
                    .map(reference)
                    .collect(),
            };
            (
                format!("D{idx}"),
                json!({"counted": true, "allOf": applied, evaluating: evaluated, unevaluated: false}),
            )
        })
        .collect();
    json!({"$defs": definitions, "$ref": "#/$defs/D0"})
}

#[test_case(CLOSED_PROPERTIES, &json!({"a": true}), &json!({"a": 1}), LoopReferences::NextTwice, 16, Mode::IsValid; "properties next is_valid")]
#[test_case(CLOSED_PROPERTIES, &json!({"a": true}), &json!({"a": 1}), LoopReferences::NextTwice, 16, Mode::Validate; "properties next validate")]
#[test_case(CLOSED_PROPERTIES, &json!({"a": true}), &json!({"a": 1}), LoopReferences::NextTwice, 16, Mode::IterErrors; "properties next iter_errors")]
#[test_case(CLOSED_ITEMS, &json!([true]), &json!([1]), LoopReferences::NextTwice, 16, Mode::IsValid; "items next is_valid")]
#[test_case(CLOSED_ITEMS, &json!([true]), &json!([1]), LoopReferences::NextTwice, 16, Mode::Validate; "items next validate")]
#[test_case(CLOSED_ITEMS, &json!([true]), &json!([1]), LoopReferences::NextTwice, 16, Mode::IterErrors; "items next iter_errors")]
#[test_case(CLOSED_PROPERTIES, &json!({"a": true}), &json!({"a": 1}), LoopReferences::Others, 8, Mode::IsValid; "properties others is_valid")]
#[test_case(CLOSED_PROPERTIES, &json!({"a": true}), &json!({"a": 1}), LoopReferences::Others, 8, Mode::Validate; "properties others validate")]
#[test_case(CLOSED_PROPERTIES, &json!({"a": true}), &json!({"a": 1}), LoopReferences::Others, 8, Mode::IterErrors; "properties others iter_errors")]
#[test_case(CLOSED_ITEMS, &json!([true]), &json!([1]), LoopReferences::Others, 8, Mode::IsValid; "items others is_valid")]
#[test_case(CLOSED_ITEMS, &json!([true]), &json!([1]), LoopReferences::Others, 8, Mode::Validate; "items others validate")]
#[test_case(CLOSED_ITEMS, &json!([true]), &json!([1]), LoopReferences::Others, 8, Mode::IterErrors; "items others iter_errors")]
fn closed_definitions_on_one_instance_stay_polynomial(
    keywords: (&str, &str),
    evaluated: &Value,
    instance: &Value,
    references: LoopReferences,
    count: usize,
    mode: Mode,
) {
    let schema = closed_definitions(keywords, evaluated, references, count);
    let validator = counted_validator(&schema, 4 * count.pow(3));
    let valid = match mode {
        Mode::IsValid => validator.is_valid(instance),
        Mode::Validate => validator.validate(instance).is_ok(),
        Mode::IterErrors => validator.iter_errors(instance).next().is_none(),
    };
    assert!(valid);
}

#[test_case(Mode::IsValid; "is_valid")]
#[test_case(Mode::Validate; "validate")]
#[test_case(Mode::IterErrors; "iter_errors")]
fn closed_member_inside_a_loop_of_closed_definitions_takes_few_walks(mode: Mode) {
    let schema = json!({
        "$defs": {
            "D0": {"counted": true, "dependentSchemas": {"a": {"$ref": "#/$defs/D2"}}},
            "D1": {
                "allOf": [{
                    "allOf": [{"$ref": "#"}, {"$ref": "#"}],
                    "anyOf": [{"$ref": "#/$defs/D2"}],
                    "unevaluatedProperties": false
                }],
                "properties": {"b": {"if": {"$ref": "#"}, "unevaluatedProperties": false}},
                "unevaluatedProperties": false
            },
            "D2": {"counted": true, "if": {"$ref": "#/$defs/D1"}, "then": {}, "allOf": [{"$ref": "#/$defs/D0"}]}
        },
        "$ref": "#/$defs/D0"
    });
    let instance = json!({"a": {}, "b": {"a": {}, "b": {}}});
    let validator = counted_validator(&schema, 2_000);
    let valid = match mode {
        Mode::IsValid => validator.is_valid(&instance),
        Mode::Validate => validator.validate(&instance).is_ok(),
        Mode::IterErrors => validator.iter_errors(&instance).next().is_none(),
    };
    assert!(valid);
}

// `oneOf` walks its branch once to validate it.
#[test_case(&json!({"anyOf": [{"prefixItems": [true]}, {"counted": true}], "unevaluatedItems": false}), 0; "any_of")]
#[test_case(&json!({"allOf": [{"prefixItems": [true]}], "oneOf": [{"counted": true}], "unevaluatedItems": false}), 1; "one_of")]
fn branch_after_every_item_is_evaluated_is_not_walked(schema: &Value, walks: usize) {
    assert!(counted_validator(schema, walks).is_valid(&json!([1])));
}

// Every definition applies all the others, and the first `members` of them evaluate one member each.
#[test_case(3, 2; "2 of 3 definitions")]
#[test_case(4, 1; "1 of 4 definitions")]
#[test_case(4, 3; "3 of 4 definitions")]
#[test_case(6, 2; "2 of 6 definitions")]
fn members_evaluated_by_different_definitions_of_a_loop_are_accepted(count: usize, members: usize) {
    let definitions: Map<String, Value> = (0..count)
        .map(|idx| {
            let others: Vec<Value> = (0..count)
                .filter(|other| *other != idx)
                .map(|other| json!({"$ref": format!("#/$defs/D{other}")}))
                .collect();
            let evaluated = if idx < members {
                json!({format!("m{idx}"): true})
            } else {
                json!({})
            };
            (
                format!("D{idx}"),
                json!({"allOf": others, "properties": evaluated, "unevaluatedProperties": false}),
            )
        })
        .collect();
    let schema = json!({"$defs": definitions, "$ref": "#/$defs/D0"});
    let instance: Map<String, Value> = (0..members)
        .map(|idx| (format!("m{idx}"), json!(1)))
        .collect();
    let instance = Value::Object(instance);
    let validator = jsonschema::validator_for(&schema).expect("the loop compiles");
    assert!(validator.is_valid(&instance));
    assert!(validator.validate(&instance).is_ok());
    assert_eq!(validator.iter_errors(&instance).count(), 0);
}

#[test]
fn shared_definition_chain_from_a_map_entry_stays_linear() {
    let map = counted_options(WALK_BUDGET)
        .build_map(&shared_definition_chain("allOf"))
        .expect("the chain compiles");
    let entry = map.get("#/$defs/D0").expect("every definition is an entry");
    assert!(entry.is_valid(&json!({"p": 1})));
}

// Every property name runs through the chain; names are checked one after another, and each gets
// its own answer.
#[test_case(&json!({"a": 1}), Mode::IsValid, true; "accepted is_valid")]
#[test_case(&json!({"a": 1, "b": 2}), Mode::IsValid, false; "rejected is_valid")]
#[test_case(&json!({"a": 1, "b": 2}), Mode::Validate, false; "rejected validate")]
fn shared_definition_chain_under_property_names(instance: &Value, mode: Mode, expected: bool) {
    let mut schema = shared_definitions("allOf", json!({"const": "a"}));
    schema["propertyNames"] = json!({"$ref": "#/$defs/D0"});
    let validator = counted_validator(&schema, 2 * WALK_BUDGET);
    let valid = match mode {
        Mode::IsValid => validator.is_valid(instance),
        Mode::Validate => validator.validate(instance).is_ok(),
        Mode::IterErrors => validator.iter_errors(instance).next().is_none(),
    };
    assert_eq!(valid, expected);
}

// `Node` applies itself to its `child` member and the chain to every instance; each level of the
// chain also applies a negation of a target that rejects every instance here.
#[test_case(Mode::IsValid; "is_valid")]
#[test_case(Mode::Validate; "validate")]
#[test_case(Mode::IterErrors; "iter_errors")]
fn shared_definition_chain_with_negation_under_recursion_stays_linear(mode: Mode) {
    let mut definitions = Map::new();
    for idx in 0..TREE_DEPTH {
        let next = json!({"$ref": format!("#/$defs/D{}", idx + 1)});
        definitions.insert(
            format!("D{idx}"),
            json!({"allOf": [{"counted": true}, next, next], "not": {"$ref": "#/$defs/never"}}),
        );
    }
    definitions.insert(format!("D{TREE_DEPTH}"), json!({"required": ["p"]}));
    definitions.insert(
        "never".to_string(),
        json!({"allOf": [{"$ref": "#/$defs/missing"}, {"$ref": "#/$defs/missing"}]}),
    );
    definitions.insert("missing".to_string(), json!({"required": ["absent"]}));
    definitions.insert(
        "Node".to_string(),
        json!({"properties": {"child": {"$ref": "#/$defs/Node"}}, "allOf": [{"$ref": "#/$defs/D0"}]}),
    );
    let schema = json!({"$defs": definitions, "$ref": "#/$defs/Node"});
    let instance = json!({"p": 1, "child": {"p": 1}});
    let validator = counted_validator(&schema, 4 * WALK_BUDGET);
    let valid = match mode {
        Mode::IsValid => validator.is_valid(&instance),
        Mode::Validate => validator.validate(&instance).is_ok(),
        Mode::IterErrors => validator.iter_errors(&instance).next().is_none(),
    };
    assert!(valid);
}

#[derive(Clone, Copy)]
enum TwoPaths {
    // `$ref` and `$dynamicRef` name the next definition.
    RefAndDynamicRef,
    // `$ref` names the definition's own `allOf` branch, which names the next definition.
    OwnBranch,
}

// Definitions `D0` to `D{TREE_DEPTH - 1}` each count a walk, then reach the next one along two
// paths through one subschema; the last requires `p`.
fn definition_chain_through_one_subschema(paths: TwoPaths) -> Value {
    let mut definitions = Map::new();
    for idx in 0..TREE_DEPTH {
        let next = format!("#/$defs/D{}", idx + 1);
        let definition = match paths {
            TwoPaths::RefAndDynamicRef => {
                json!({"allOf": [{"counted": true}], "$ref": next, "$dynamicRef": next})
            }
            TwoPaths::OwnBranch => json!({
                "$ref": format!("#/$defs/D{idx}/allOf/0"),
                "allOf": [{"$ref": next}, {"counted": true}]
            }),
        };
        definitions.insert(format!("D{idx}"), definition);
    }
    definitions.insert(format!("D{TREE_DEPTH}"), json!({"required": ["p"]}));
    json!({"$defs": definitions, "$ref": "#/$defs/D0"})
}

#[test_case(TwoPaths::RefAndDynamicRef; "$ref and $dynamicRef")]
#[test_case(TwoPaths::OwnBranch; "own allOf branch")]
fn definition_reached_through_one_subschema_twice_stays_linear(paths: TwoPaths) {
    let validator = counted_validator(&definition_chain_through_one_subschema(paths), WALK_BUDGET);
    assert!(validator.is_valid(&json!({"p": 1})));
}

/// Definitions in a chain deep enough that later rounds compile its `$ref` targets.
const DEFERRED_DEPTH: usize = 16;

// Definitions `B0` to `B{DEFERRED_DEPTH - 1}` each count a walk and apply the next one's `allOf`
// branch twice. The last applies `Tail` to its `next` member, and `Tail` applies every definition,
// so later rounds compile those branches again at their own locations.
fn chain_compiled_again_at_its_locations() -> Value {
    let mut definitions = Map::new();
    for idx in 0..DEFERRED_DEPTH {
        let next = json!({"$ref": format!("#/$defs/B{}/allOf/0", idx + 1)});
        definitions.insert(
            format!("B{idx}"),
            json!({"allOf": [{"allOf": [next, next], "counted": true}]}),
        );
    }
    definitions.insert(
        format!("B{DEFERRED_DEPTH}"),
        json!({"allOf": [{"properties": {"next": {"$ref": "#/$defs/Tail"}}}]}),
    );
    let every: Vec<Value> = (0..=DEFERRED_DEPTH)
        .map(|idx| json!({"$ref": format!("#/$defs/B{idx}")}))
        .collect();
    definitions.insert("Tail".to_string(), json!({"allOf": every}));
    json!({"$defs": definitions, "$ref": "#/$defs/B0/allOf/0"})
}

// On `next`, `Tail` walks each definition's chain again through the copies compiled later, so the
// walks grow with the square of the depth, not exponentially.
#[test]
fn chain_compiled_again_at_its_locations_stays_polynomial() {
    let validator = counted_validator(
        &chain_compiled_again_at_its_locations(),
        2 * DEFERRED_DEPTH * DEFERRED_DEPTH,
    );
    assert!(validator.is_valid(&json!({"next": {}})));
}

// `A` reaches the chain and fails to compile; the root keeps every node it validates through.
#[test]
fn chain_compiled_again_beside_an_unresolvable_map_entry_stays_polynomial() {
    let mut schema = chain_compiled_again_at_its_locations();
    schema["$defs"]["A"] =
        json!({"allOf": [{"$ref": "#/$defs/Tail"}, {"$ref": "#/$defs/Nothing"}]});
    let map = counted_options(2 * DEFERRED_DEPTH * DEFERRED_DEPTH)
        .build_map(&schema)
        .expect("the other entries compile");
    assert!(!map.contains_key("#/$defs/A"));
    let entry = map.get("#").expect("the root is an entry");
    assert!(entry.is_valid(&json!({"next": {}})));
}

// Both documents of each level refer to both of the next one, so a path to a document can go through
// either of every level above it. The last level reads the anchors that `document` declares.
fn documents_used_twice(document: &Value, innermost: &Value) -> Value {
    let uri = |side: &str, level: usize| format!("https://example.com/{side}{level}");
    let mut documents = Map::new();
    for level in 0..TREE_DEPTH {
        for side in ["left", "right"] {
            let mut schema = document.clone();
            schema["$id"] = json!(uri(side, level));
            schema["counted"] = json!(true);
            schema["allOf"] = if level + 1 == TREE_DEPTH {
                json!([{"properties": {"child": innermost}}])
            } else {
                json!([{"$ref": uri("left", level + 1)}, {"$ref": uri("right", level + 1)}])
            };
            documents.insert(format!("{side}{level}"), schema);
        }
    }
    json!({"$defs": documents, "$ref": uri("left", 0)})
}

#[test_case(&json!({"type": "object"}), &json!({"type": "object"}); "no anchors")]
#[test_case(
    &json!({"type": "object", "$dynamicAnchor": "node"}),
    &json!({"type": "object"});
    "dynamic anchor that no reference reads"
)]
#[test_case(
    &json!({"type": "object", "$dynamicAnchor": "node"}),
    &json!({"$dynamicRef": "#node"});
    "dynamic reference"
)]
#[test_case(
    &json!({
        "$schema": "https://json-schema.org/draft/2019-09/schema",
        "type": "object",
        "$recursiveAnchor": true
    }),
    &json!({"$recursiveRef": "#"});
    "recursive reference"
)]
fn documents_used_twice_compile_once(document: &Value, innermost: &Value) {
    let compiled = Arc::new(AtomicUsize::new(0));
    let validator = jsonschema::options()
        .with_keyword("counted", move |_, _, _| {
            let count = compiled.fetch_add(1, Ordering::Relaxed) + 1;
            assert!(
                count <= 2 * TREE_DEPTH,
                "more documents compiled than there are"
            );
            Ok(Box::new(CountedWalks {
                walks: Arc::default(),
                budget: WALK_BUDGET,
            }))
        })
        .build(&documents_used_twice(document, innermost))
        .expect("the documents compile");
    assert!(validator.is_valid(&json!({"child": {}})));
    assert!(!validator.is_valid(&json!({"child": 1})));
}

// Definitions `D0` to `D{TREE_DEPTH - 1}` each count a walk, then apply the next one to the `child`
// member from each of three `keyword` branches told apart by `kind`; the last accepts objects with
// `p`. `child` comes before `kind`, so a branch walks it before `kind` rejects the object.
fn discriminated_definition_chain(keyword: &str) -> Value {
    let mut definitions = Map::new();
    for idx in 0..TREE_DEPTH {
        let next = json!({"$ref": format!("#/$defs/D{}", idx + 1)});
        let branch = |kind: &str| {
            json!({
                "properties": {"child": next, "kind": {"const": kind}},
                "required": ["kind"]
            })
        };
        definitions.insert(
            format!("D{idx}"),
            json!({"allOf": [{"counted": true}, {keyword: [branch("a"), branch("b"), branch("c")]}]}),
        );
    }
    definitions.insert(
        format!("D{TREE_DEPTH}"),
        json!({"type": "object", "required": ["p"]}),
    );
    json!({"$defs": definitions, "$ref": "#/$defs/D0"})
}

// Objects of one `kind`, each holding the next one as `child`; the innermost has `p`.
fn kinds(kind: &Value) -> Value {
    let mut instance = json!({"kind": kind, "p": 1});
    for _ in 0..TREE_DEPTH {
        instance = json!({"child": instance, "kind": kind});
    }
    instance
}

#[test_case("oneOf", &json!("a"), true; "oneOf listed kind")]
#[test_case("anyOf", &json!("a"), true; "anyOf listed kind")]
#[test_case("oneOf", &json!(1.5), false; "oneOf unlisted number")]
#[test_case("anyOf", &json!(1.5), false; "anyOf unlisted number")]
fn discriminated_definition_chain_is_valid_stays_linear(
    keyword: &str,
    kind: &Value,
    expected: bool,
) {
    let validator = counted_validator(&discriminated_definition_chain(keyword), WALK_BUDGET);
    assert_eq!(validator.is_valid(&kinds(kind)), expected);
}

// `unevaluatedProperties` checks every branch, not only those the discriminator picks.
#[test_case("oneOf"; "oneOf")]
#[test_case("anyOf"; "anyOf")]
fn discriminated_definition_chain_under_unevaluated_properties_stays_linear(keyword: &str) {
    let mut schema = discriminated_definition_chain(keyword);
    for idx in 0..TREE_DEPTH {
        schema["$defs"][format!("D{idx}")]["unevaluatedProperties"] = json!(false);
    }
    let validator = counted_validator(&schema, WALK_BUDGET);
    assert!(validator.is_valid(&kinds(&json!("a"))));
}

// `evaluate` checks a branch with `is_valid` before evaluating it, so each level walks the levels
// below it again: the walks grow with the square of the depth, not exponentially.
#[test_case("oneOf"; "oneOf")]
#[test_case("anyOf"; "anyOf")]
fn discriminated_definition_chain_evaluate_stays_polynomial(keyword: &str) {
    let validator = counted_validator(
        &discriminated_definition_chain(keyword),
        TREE_DEPTH * TREE_DEPTH,
    );
    assert!(validator.evaluate(&kinds(&json!("a"))).flag().valid);
}

// Invalid only at `/cx/cy/cz`, which only `patternProperties` reaches; every `c` member is a valid
// subtree deep enough to be walked again.
fn mixed_tree() -> Value {
    json!({
        "c": nested(8, json!({})),
        "cx": {"c": nested(8, json!({})), "cy": {"c": nested(8, json!({})), "cz": 1}}
    })
}

// `T` is first walked under `X`, where the cycle guard answers for `X`, so that walk says nothing
// about `T` entered without `X`, where `X` reports its error once more.
#[test]
fn ref_cycle_walked_under_another_target_keeps_every_error() {
    let validator = jsonschema::validator_for(&json!({
        "$defs": {
            "chain": {"properties": {"c": {"$ref": "#/$defs/chain"}}},
            "X": {"required": ["missing"], "allOf": [{"$ref": "#/$defs/T"}]},
            "T": {
                "allOf": [
                    {"$ref": "#/$defs/X"},
                    {"$ref": "#/$defs/T"},
                    {"properties": {"deep": {"$ref": "#/$defs/chain"}}}
                ]
            }
        },
        "$ref": "#/$defs/X"
    }))
    .expect("the cycle compiles");
    let instance = json!({"deep": nested(TREE_DEPTH, json!({}))});
    let expected: Vec<String> = [
        "/$ref/required",
        "/$ref/allOf/0/$ref/allOf/0/$ref/required",
        "/$ref/allOf/0/$ref/allOf/1/$ref/allOf/0/$ref/required",
    ]
    .iter()
    .map(|path| format!("\"missing\" is a required property at  (/$defs/X/required | {path} | -)"))
    .collect();
    let errors: Vec<String> = validator
        .iter_errors(&instance)
        .map(|error| describe_with_locations(&error))
        .collect();
    assert_eq!(errors, expected);
}

fn locate(error: &ValidationError<'_>) -> String {
    format!(
        "{} ({} | {})",
        error.instance_path().as_str(),
        error.schema_path().as_str(),
        error.evaluation_path().as_str()
    )
}

// The schema `R`, referring to itself by `target`.
fn walking_k_twice(target: &str) -> Value {
    let deep = json!({"properties": {"deep": {"$ref": "#/$defs/chain"}}});
    json!({
        "allOf": [
            {
                "if": {"required": ["never"]},
                "then": deep,
                "else": {"if": {"$ref": "#/$defs/Y"}, "then": deep, "else": false}
            },
            {"properties": {"k": {"$ref": target}}},
            {"properties": {"k": {"properties": {"p": {"$ref": "#/$defs/Y"}}}}},
            {"properties": {"k": {"$ref": target}}},
            {"not": {"not": {"$ref": target}}}
        ],
        "properties": {"p": {"not": {"$ref": target}}}
    })
}

// `R` rejects `/k/k/p`, but accepts it where `Y` is being validated there, since coming back to `Y`
// counts as accepting. Only the walks of `/k/k/p` through `Y` may use the second result, so no walk
// reports `/properties/p/not`.
#[test_case(
    &json!({"never": 1, "k": {"never": 1, "k": {"never": 1, "p": {"deep": nested(20, json!({}))}, "deep": nested(20, json!({}))}}}),
    &[
        "/k/k/p (/$defs/Y/required | /allOf/1/properties/k/$ref/allOf/2/properties/k/properties/p/$ref/required)",
        "/k (/$defs/R/allOf/4/not | /allOf/1/properties/k/$ref/allOf/4/not)",
        "/k/k/p (/$defs/Y/required | /allOf/3/properties/k/$ref/allOf/2/properties/k/properties/p/$ref/required)",
        "/k (/$defs/R/allOf/4/not | /allOf/3/properties/k/$ref/allOf/4/not)",
        " (/allOf/4/not | /allOf/4/not)",
    ];
    "is_valid result kept under another target"
)]
fn ref_cycle_walked_under_another_target_keeps_its_own_results(
    instance: &Value,
    expected: &[&str],
) {
    let mut schema = walking_k_twice("#/$defs/R");
    schema["$defs"] = json!({
        "chain": {"properties": {"c": {"$ref": "#/$defs/chain"}}},
        "Y": {"required": ["y"], "allOf": [{"$ref": "#/$defs/R"}]},
        "R": walking_k_twice("#/$defs/R")
    });
    let validator = jsonschema::validator_for(&schema).expect("the cycle compiles");
    let errors: Vec<String> = validator
        .iter_errors(instance)
        .map(|error| locate(&error))
        .collect();
    assert_eq!(errors, expected);
}

// The walk of the instance comes back to targets it is still in, so what one of them reports depends
// on where it was entered from.
#[test_case(
    &json!({
        "$defs": {
            "A": {"dependentSchemas": {"b": {"$ref": "#/$defs/B"}}},
            "B": {"allOf": [
                {"anyOf": [{"$ref": "#"}], "not": {}, "unevaluatedProperties": {}},
                {"allOf": [{"$ref": "#/$defs/C"}]}
            ]},
            "C": {"$ref": "#/$defs/A"}
        },
        "$ref": "#/$defs/A"
    }),
    &json!({"b": {}}),
    &[
        " (/$defs/B/allOf/0/anyOf | /$ref/dependentSchemas/b/$ref/allOf/0/anyOf)",
        " (/$defs/B/allOf/0/not | /$ref/dependentSchemas/b/$ref/allOf/0/not)",
        " (/$defs/B/allOf/0/anyOf | /$ref/dependentSchemas/b/$ref/allOf/1/allOf/0/$ref/$ref/dependentSchemas/b/$ref/allOf/0/anyOf)",
        " (/$defs/B/allOf/0/not | /$ref/dependentSchemas/b/$ref/allOf/1/allOf/0/$ref/$ref/dependentSchemas/b/$ref/allOf/0/not)",
    ];
    "reached again in the errors of anyOf"
)]
#[test_case(
    &json!({
        "$defs": {
            "A": {
                "dependentSchemas": {
                    "b": {
                        "dependentSchemas": {"a": {"$ref": "#/$defs/A"}},
                        "oneOf": [{"$ref": "#/$defs/B"}]
                    }
                },
                "properties": {"b": {"$ref": "#"}},
                "unevaluatedProperties": false
            },
            "B": {
                "allOf": [
                    {"$ref": "#/$defs/A", "unevaluatedProperties": false},
                    {"$ref": "#/$defs/B"}
                ],
                "not": {},
                "properties": {"a": {}}
            }
        },
        "$ref": "#/$defs/B"
    }),
    &json!({"a": {}, "b": {}}),
    &[
        " (/$defs/B/allOf/0/unevaluatedProperties | /$ref/allOf/0/unevaluatedProperties)",
        "/b (/$defs/B/not | /$ref/allOf/0/$ref/properties/b/$ref/$ref/allOf/1/$ref/not)",
        "/b (/$defs/B/not | /$ref/allOf/0/$ref/properties/b/$ref/$ref/not)",
        "/b (/$defs/B/not | /$ref/allOf/0/$ref/dependentSchemas/b/dependentSchemas/a/$ref/properties/b/$ref/$ref/allOf/1/$ref/not)",
        "/b (/$defs/B/not | /$ref/allOf/0/$ref/dependentSchemas/b/dependentSchemas/a/$ref/properties/b/$ref/$ref/not)",
        " (/$defs/A/dependentSchemas/b/oneOf | /$ref/allOf/0/$ref/dependentSchemas/b/dependentSchemas/a/$ref/dependentSchemas/b/oneOf)",
        " (/$defs/A/unevaluatedProperties | /$ref/allOf/0/$ref/dependentSchemas/b/dependentSchemas/a/$ref/unevaluatedProperties)",
        " (/$defs/A/dependentSchemas/b/oneOf | /$ref/allOf/0/$ref/dependentSchemas/b/oneOf)",
        " (/$defs/A/unevaluatedProperties | /$ref/allOf/0/$ref/unevaluatedProperties)",
        " (/$defs/B/allOf/0/unevaluatedProperties | /$ref/allOf/1/$ref/allOf/0/unevaluatedProperties)",
        "/b (/$defs/B/not | /$ref/allOf/1/$ref/allOf/0/$ref/properties/b/$ref/$ref/allOf/1/$ref/not)",
        "/b (/$defs/B/not | /$ref/allOf/1/$ref/allOf/0/$ref/properties/b/$ref/$ref/not)",
        "/b (/$defs/B/not | /$ref/allOf/1/$ref/allOf/0/$ref/dependentSchemas/b/dependentSchemas/a/$ref/properties/b/$ref/$ref/allOf/1/$ref/not)",
        "/b (/$defs/B/not | /$ref/allOf/1/$ref/allOf/0/$ref/dependentSchemas/b/dependentSchemas/a/$ref/properties/b/$ref/$ref/not)",
        " (/$defs/B/not | /$ref/allOf/1/$ref/not)",
        " (/$defs/B/not | /$ref/not)",
    ];
    "reached again while its evaluated members are collected"
)]
fn ref_cycle_on_one_instance_keeps_every_error(
    schema: &Value,
    instance: &Value,
    expected: &[&str],
) {
    let validator = jsonschema::validator_for(schema).expect("the cycle compiles");
    let errors: Vec<String> = validator
        .iter_errors(instance)
        .map(|error| locate(&error))
        .collect();
    assert_eq!(errors, expected);
}

// Coming back to a target it is still in counts as accepting, so what a target gives depends on where
// the walk entered it from.
#[test_case(
    &json!({
        "$defs": {
            "A": {"if": {"$ref": "#/$defs/A"}, "then": {"$ref": "#/$defs/C"}, "else": {"$ref": "#/$defs/A"}},
            "B": {"if": {}, "then": {"$ref": "#/$defs/B"}, "oneOf": [{}, {"$ref": "#"}]},
            "C": {
                "if": {"$ref": "#/$defs/B"},
                "then": {"$ref": "#/$defs/C"},
                "else": {"not": {}},
                "not": {"$ref": "#/$defs/A"}
            }
        },
        "$ref": "#/$defs/C"
    }),
    &json!(null),
    false;
    "a target that rejects is accepted where it is being validated"
)]
#[test_case(
    &json!({
        "$defs": {
            "A": {
                "oneOf": [
                    {"if": {"$ref": "#"}, "then": {}, "unevaluatedProperties": false},
                    {"$ref": "#/$defs/A"}
                ],
                "unevaluatedProperties": {"$ref": "#/$defs/C"}
            },
            "B": {"oneOf": [{"$ref": "#/$defs/C"}, {}]},
            "C": {"if": {"$ref": "#/$defs/A"}, "then": {"$ref": "#"}, "else": {"$ref": "#/$defs/B"}}
        },
        "$ref": "#/$defs/B"
    }),
    &json!({"a": {"a": {}}}),
    true;
    "evaluated members are collected again after they were"
)]
fn ref_cycle_on_one_instance_keeps_its_verdict(schema: &Value, instance: &Value, expected: bool) {
    let validator = jsonschema::validator_for(schema).expect("the cycle compiles");
    assert_eq!(validator.is_valid(instance), expected);
    assert_eq!(validator.validate(instance).is_ok(), expected);
}
