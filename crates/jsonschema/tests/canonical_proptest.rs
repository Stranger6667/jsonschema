#![cfg(not(target_arch = "wasm32"))]
use hegel::{extras::serde_json as json_gs, generators as gs, generators::Generator, TestCase};
use jsonschema::{
    canonical::{CanonicalSchema, CanonicalView, Containment, Satisfiability},
    Draft, JsonType, Registry,
};
use serde_json::{json, Map, Value};

#[path = "generation/mod.rs"]
mod generation;
use generation::*;

fn draw_draft(tc: &TestCase) -> Draft {
    tc.draw(
        gs::sampled_from(vec![
            Draft::Draft4,
            Draft::Draft6,
            Draft::Draft7,
            Draft::Draft201909,
            Draft::Draft202012,
        ])
        .print_as_debug(),
    )
}

fn draw_type(tc: &TestCase) -> &'static str {
    tc.draw(gs::sampled_from(vec![
        "null", "boolean", "integer", "number", "string", "array", "object",
    ]))
}

fn small_length(tc: &TestCase) -> u8 {
    tc.draw(gs::integers::<u8>().min_value(0).max_value(4))
}

/// A count keyword's value: small enough to reason about, or a machine-integer limit no test builds
/// an instance that long for.
fn drawn_length(tc: &TestCase) -> u64 {
    if tc.draw(gs::integers::<u8>().min_value(0).max_value(15)) == 0 {
        return tc.draw(gs::sampled_from(vec![
            u64::from(u32::MAX),
            u64::MAX - 1,
            u64::MAX,
            1_000_000_000_000,
        ]));
    }
    u64::from(small_length(tc))
}

// Divisors spanning each arithmetic `multipleOf` compiles to: exact modulo, rational division, and
// the forms on either side of the precision where they part ways.
const DIVISORS: &[&str] = &[
    "1",
    "2",
    "3",
    "0.5",
    "0.75",
    "1.5",
    "0.25",
    "0.1",
    "0.123456789",
    // fractional divisors whose common multiple with a whole one is itself whole
    "2.5",
    "1.25",
    "7.5",
    "0.2",
    "4503599627370496",
    "9007199254740992",
    "9007199254740993",
    "3002399751580331",
];

fn divisor(tc: &TestCase) -> Value {
    let text = tc.draw(gs::sampled_from(DIVISORS.to_vec()));
    serde_json::from_str(text).expect("valid number literal")
}

fn ordered<T: Ord>(a: T, b: T) -> (T, T) {
    if a <= b {
        (a, b)
    } else {
        (b, a)
    }
}

// `^$` matches only the empty string, the one value `maxLength: 0` leaves. Some patterns match
// every string another one matches, with anchors inside alternatives too.
fn draw_pattern(tc: &TestCase) -> &'static str {
    tc.draw(gs::sampled_from(vec![
        "^a", "b$", "[0-9]+", "x", "^$", "^ab", "^[ab]+$", "a|b", "a$|^b",
    ]))
}

fn draw_format(tc: &TestCase) -> &'static str {
    tc.draw(gs::sampled_from(vec![
        "email",
        "date",
        "uuid",
        "unknown-fmt",
    ]))
}

// Key patterns that overlap each other and the drawn key pool, so `additionalProperties` and
// `propertyNames` can each accept what the other rejects.
fn draw_key_pattern(tc: &TestCase) -> &'static str {
    tc.draw(gs::sampled_from(vec!["^a", "b$", "^x", "^[ab]$", "^a.*"]))
}

// A modeled leaf: value sets, type sets, string keywords, integer interval bounds, container sizes.
fn draw_leaf(tc: &TestCase) -> Value {
    match tc.draw(gs::integers::<u8>().min_value(0).max_value(108)) {
        0 => json!({}),
        1 => json!(true),
        2 => json!(false),
        3 => json!({ "type": draw_type(tc) }),
        4 => json!({ "const": tc.draw(arbitrary_scalar()) }),
        5 => {
            let count = tc.draw(gs::integers::<usize>().min_value(1).max_value(3));
            let values: Vec<Value> = (0..count).map(|_| tc.draw(arbitrary_scalar())).collect();
            json!({ "enum": values })
        }
        6 => json!({ "type": "string", "minLength": drawn_length(tc) }),
        7 => json!({ "type": "string", "maxLength": drawn_length(tc) }),
        8 => {
            let (min, max) = ordered(small_length(tc), small_length(tc));
            json!({ "type": "string", "minLength": min, "maxLength": max })
        }
        9 => json!({ "type": "string", "pattern": draw_pattern(tc) }),
        10 => json!({ "type": "string", "minLength": drawn_length(tc), "pattern": "^a" }),
        11 => json!({ "type": "integer", "minimum": small_int(tc) }),
        12 => json!({ "type": "integer", "maximum": small_int(tc) }),
        13 => {
            let (min, max) = ordered(small_int(tc), small_int(tc));
            json!({ "type": "integer", "minimum": min, "maximum": max })
        }
        // Draft 6+ writes exclusivity as a number; Draft 4 as a boolean modifier. Each is meta-invalid
        // under the other dialect, where the drawn document is rejected before modeling.
        14 => json!({ "type": "integer", "exclusiveMinimum": small_int(tc) }),
        15 => json!({ "type": "integer", "exclusiveMaximum": small_int(tc) }),
        16 => {
            json!({ "type": "integer", "minimum": small_int(tc), "exclusiveMinimum": tc.draw(gs::booleans()) })
        }
        17 => {
            json!({ "type": "integer", "maximum": small_int(tc), "exclusiveMaximum": tc.draw(gs::booleans()) })
        }
        18 => json!({ "type": "object", "minProperties": small_length(tc) }),
        19 => json!({ "type": "object", "maxProperties": small_length(tc) }),
        20 => {
            let (min, max) = ordered(small_length(tc), small_length(tc));
            json!({ "type": "object", "minProperties": min, "maxProperties": max })
        }
        21 => json!({ "type": "array", "minItems": drawn_length(tc) }),
        22 => json!({ "type": "array", "maxItems": small_length(tc) }),
        23 => {
            let (min, max) = ordered(small_length(tc), small_length(tc));
            json!({ "type": "array", "minItems": min, "maxItems": max })
        }
        24 => json!({ "type": "object", "required": draw_keys(tc) }),
        25 => {
            json!({ "type": "object", "required": draw_keys(tc), "maxProperties": small_length(tc) })
        }
        26 => json!({ "type": "array", "uniqueItems": tc.draw(gs::booleans()) }),
        27 => {
            json!({ "type": "array", "uniqueItems": true, "maxItems": small_length(tc) })
        }
        28 => json!({ "type": "number", "multipleOf": divisor(tc) }),
        29 => json!({ "multipleOf": divisor(tc) }),
        30 => json!({ "type": "integer", "multipleOf": divisor(tc) }),
        31 => {
            let (min, max) = ordered(small_int(tc), small_int(tc));
            json!({ "type": "number", "minimum": min, "maximum": max, "multipleOf": divisor(tc) })
        }
        32 => json!({ "type": "object", "propertyNames": { "maxLength": small_length(tc) } }),
        33 => {
            let keys = draw_keys(tc);
            json!({ "type": "object", "propertyNames": { "enum": keys } })
        }
        34 => json!({ "type": "object", "properties": { "a": { "type": draw_type(tc) } } }),
        35 => {
            json!({ "type": "object", "properties": { "a": true, "b": { "type": "integer" } } })
        }
        36 => json!({ "type": "object", "properties": { "a": false } }),
        37 => {
            json!({ "type": "object", "properties": { "a": { "type": "string", "format": "email" } } })
        }
        38 => {
            json!({ "type": "object", "properties": { "a": { "type": "string", "format": "unknown-fmt" } } })
        }
        // Object-valued members collide with the property leaves above, where Draft 4
        // `type: integer` rejects a nested `1.0` that `enum` equates with `1`.
        39 => json!({ "enum": [{ "a": small_int(tc) }] }),
        40 => json!({ "const": { "a": tc.draw(arbitrary_scalar()) } }),
        41 => json!({ "type": "array", "items": { "type": draw_type(tc) } }),
        42 => json!({ "type": "array", "items": false }),
        43 => {
            json!({ "type": "array", "items": { "type": "string", "format": "unknown-fmt" } })
        }
        // Array-valued members collide with the item leaves above.
        44 => json!({ "enum": [[tc.draw(arbitrary_scalar())]] }),
        45 => json!({ "type": "object", "patternProperties": { "^a": { "type": draw_type(tc) } } }),
        // The pattern reaches a named key, so the two schemas merge on it.
        46 => json!({
            "type": "object",
            "properties": { "ab": { "type": "string" } },
            "patternProperties": { "^a": { "type": "string", "minLength": small_length(tc) } }
        }),
        47 => json!({ "type": "object", "patternProperties": { "^a": false } }),
        // A finite key set leaves no key outside it, so the patterns move onto the keys they match.
        48 => {
            let keys = draw_keys(tc);
            json!({
                "type": "object",
                "propertyNames": { "enum": keys },
                "patternProperties": { "^a": { "type": "integer" } }
            })
        }
        49 => json!({
            "type": "object",
            "patternProperties": { "^a": { "type": "string", "format": "unknown-fmt" } }
        }),
        // An `integer` draw declines the negation, so both negate outcomes stay exercised.
        50 => json!({ "not": { "type": draw_type(tc) } }),
        51 => json!({ "not": { "enum": [false, true] } }),
        52 => json!({ "type": "array", "contains": { "type": draw_type(tc) } }),
        // Drafts before 2019-09 ignore `minContains` and `maxContains` as unknown.
        53 => {
            let (min, max) = ordered(small_length(tc), small_length(tc));
            json!({ "contains": { "type": draw_type(tc) }, "minContains": min, "maxContains": max })
        }
        54 => json!({ "type": "number", "minimum": small_int(tc) }),
        55 => json!({ "type": "number", "maximum": small_int(tc) }),
        56 => {
            let (min, max) = ordered(small_int(tc), small_int(tc));
            json!({ "type": "number", "minimum": min, "maximum": max })
        }
        // Meta-invalid under Draft 4, where the drawn document is rejected before modeling.
        57 => json!({ "type": "number", "exclusiveMinimum": small_int(tc) }),
        // Overlapping branches exercise the exactly-one encoding; disjoint draws its fast path.
        58 => json!({ "oneOf": [{ "type": "string" }, { "minLength": 1 }] }),
        59 => json!({ "oneOf": [
            { "const": small_int(tc) },
            { "enum": [small_int(tc), small_int(tc)] }
        ] }),
        // `then` alone needs the condition's negation; `else` alone needs none of it.
        60 => json!({ "if": { "type": draw_type(tc) }, "then": { "type": draw_type(tc) } }),
        61 => json!({ "if": { "type": draw_type(tc) }, "else": { "type": draw_type(tc) } }),
        62 => json!({
            "if": { "type": draw_type(tc) },
            "then": { "type": draw_type(tc) },
            "else": { "type": draw_type(tc) }
        }),
        // Trigger keys drawn from the shared pool collide with the object leaves above.
        64 => {
            json!({ "dependencies": { tc.draw(gs::sampled_from(vec!["a", "b"])): draw_keys(tc) } })
        }
        65 => json!({ "dependencies": { "a": { "required": draw_keys(tc) } } }),
        66 => {
            json!({ "dependentRequired": { tc.draw(gs::sampled_from(vec!["a", "c"])): draw_keys(tc) } })
        }
        67 => {
            json!({ "dependentSchemas": { "a": { "properties": { "b": { "type": draw_type(tc) } } } } })
        }
        // Closed maps: the keys collide with the object leaves above; an unconstrained entry
        // exercises the entry the map normalization drops.
        68 => json!({
            "type": "object",
            "properties": { "a": {}, "b": { "type": draw_type(tc) } },
            "additionalProperties": false
        }),
        69 => json!({
            "type": "object",
            "properties": { "a": { "type": draw_type(tc) } },
            "required": ["a"],
            "additionalProperties": false
        }),
        // `additionalProperties`: unnamed keys must match the schema, so these collide with every
        // object leaf above; the named entry exercises the crossing in intersect.
        70 => json!({ "type": "object", "additionalProperties": { "type": draw_type(tc) } }),
        71 => json!({
            "type": "object",
            "properties": { "a": { "type": draw_type(tc) } },
            "additionalProperties": { "type": draw_type(tc) }
        }),
        72 => json!({ "type": "string", "contentMediaType": "application/json" }),
        73 => json!({ "type": "string", "contentEncoding": "base64" }),
        // In one object the media type is that of the decoded string.
        74 => json!({
            "type": "string",
            "contentMediaType": "application/json",
            "contentEncoding": "base64"
        }),
        // `unevaluated*` with no in-place applicator beside it degrades to its `additional*` twin.
        75 => {
            json!({ "type": "object", "properties": { "a": true }, "unevaluatedProperties": false })
        }
        76 => {
            json!({ "type": "array", "prefixItems": [{ "type": "integer" }], "unevaluatedItems": false })
        }
        77 => json!({ "type": "object", "unevaluatedProperties": { "type": draw_type(tc) } }),
        // A pattern matching finitely many keys names them, so it merges into `properties` beside
        // `additionalProperties`.
        78 => {
            json!({ "type": "object", "patternProperties": { "^a$": { "type": draw_type(tc) } }, "additionalProperties": { "type": draw_type(tc) } })
        }
        79 => {
            json!({ "type": "object", "patternProperties": { "^(a|b)$": { "type": draw_type(tc) } }, "properties": { "a": { "type": draw_type(tc) } } })
        }
        80 => {
            json!({ "type": "object", "patternProperties": { "^a$": { "type": draw_type(tc) } }, "additionalProperties": false })
        }
        // An `unevaluatedProperties` beside `allOf` degrades over the branches' hoisted names.
        81 => {
            json!({ "type": "object", "allOf": [{ "properties": { "a": { "type": draw_type(tc) } } }], "unevaluatedProperties": false })
        }
        82 => {
            json!({ "type": "object", "allOf": [{ "properties": { "a": true } }, { "properties": { "b": true } }], "unevaluatedProperties": { "type": draw_type(tc) } })
        }
        83 => {
            json!({ "type": "object", "allOf": [{ "patternProperties": { "^a": true } }], "properties": { "b": true }, "unevaluatedProperties": false })
        }
        // An `unevaluatedItems` beside `allOf` degrades over the branches' longest tuple.
        84 => {
            json!({ "type": "array", "allOf": [{ "prefixItems": [{ "type": draw_type(tc) }] }], "unevaluatedItems": false })
        }
        85 => {
            json!({ "type": "array", "prefixItems": [{ "type": draw_type(tc) }], "allOf": [{ "prefixItems": [true, { "type": draw_type(tc) }] }], "unevaluatedItems": false })
        }
        86 => {
            json!({ "type": "array", "allOf": [{ "items": [{ "type": draw_type(tc) }] }], "unevaluatedItems": { "type": draw_type(tc) } })
        }
        // Positional elements: 2020-12 names the tuple `prefixItems` and the drafts before it
        // name it as an array-form `items`, each meta-invalid where the other one is the keyword.
        87 => json!({ "type": "array", "prefixItems": [{ "type": draw_type(tc) }] }),
        88 => {
            json!({ "type": "array", "items": [{ "type": draw_type(tc) }, { "type": draw_type(tc) }] })
        }
        89 => {
            json!({ "type": "array", "items": [{ "type": draw_type(tc) }], "additionalItems": false })
        }
        // A tail past a tuple, which the negation has no branch for.
        90 => {
            json!({ "type": "array", "prefixItems": [{ "type": draw_type(tc) }], "items": { "type": draw_type(tc) } })
        }
        91 => {
            json!({ "type": "array", "items": [{ "type": draw_type(tc) }], "additionalItems": { "type": draw_type(tc) } })
        }
        63 => {
            let (first, second) = (draw_type(tc), draw_type(tc));
            let types = if first == second {
                vec![first]
            } else {
                vec![first, second]
            };
            json!({ "type": types })
        }
        // An array that must repeat an item: `not` over `uniqueItems` is the only way to write it.
        92 => json!({ "not": { "type": "array", "uniqueItems": true } }),
        93 => {
            json!({ "type": "array", "allOf": [{ "not": { "type": "array", "uniqueItems": true } }] })
        }
        // A no-op unevaluated*: rejects nothing regardless of what else is on the object.
        94 => json!({ "type": "object", "unevaluatedProperties": true }),
        95 => json!({ "type": "array", "unevaluatedItems": true }),
        96 => json!({
            "type": "object",
            "patternProperties": { draw_key_pattern(tc): { "type": draw_type(tc) } },
            "additionalProperties": false
        }),
        97 => json!({ "type": "object", "propertyNames": { "pattern": draw_key_pattern(tc) } }),
        98 => json!({
            "not": {
                "type": "object",
                "propertyNames": { "pattern": draw_key_pattern(tc) },
                "required": draw_keys(tc)
            }
        }),
        99 => json!({
            "type": "object",
            "additionalProperties": false,
            "maxProperties": small_length(tc),
            "patternProperties": {
                draw_key_pattern(tc): { "propertyNames": { "pattern": draw_key_pattern(tc) } }
            },
            "properties": { "a": { "maxProperties": small_length(tc) } }
        }),
        // A length limit beside a keyword no length can satisfy: `maxLength: 0` leaves the empty
        // string alone, which the `pattern` or `format` beside it either accepts or rejects.
        100 => json!({
            "type": "string",
            "maxLength": small_length(tc),
            "pattern": draw_pattern(tc)
        }),
        101 => {
            json!({ "type": "string", "maxLength": small_length(tc), "format": draw_format(tc) })
        }
        102 => {
            let (min, max) = ordered(small_length(tc), small_length(tc));
            json!({ "type": "string", "minLength": min, "maxLength": max, "pattern": draw_pattern(tc) })
        }
        103 => json!({
            "type": "string",
            "maxLength": small_length(tc),
            "contentEncoding": "base64"
        }),
        // An element schema written as a negation: under Draft 4 its negation takes a whole number
        // that its own `type: integer` reading of the same value refuses.
        104 => json!({ "type": "array", "items": { "not": { "type": draw_type(tc) } } }),
        // A one-element array member beside a requirement on that element, which negating the
        // element schema is the only way to write before Draft 6. Draft 4 reads `1` and `1.0` as
        // one member and `type: integer` takes only the first, so the requirement splits the
        // member.
        105 => json!({ "allOf": [
            { "enum": [[small_int(tc)]] },
            { "not": { "items": { "not": { "type": "integer" } } } }
        ] }),
        // Only Draft 7 asserts the keyword, so the drafts around it write a resource of that draft.
        // Below the root: there the draft a test sets wins over `$schema`.
        106 => json!({ "allOf": [{
            "$schema": "http://json-schema.org/draft-07/schema#",
            "$id": "https://example.com/encoded",
            "type": "string",
            "contentEncoding": "base64"
        }] }),
        // Encoded content beside the keywords it is easy to confuse with.
        107 => json!({ "type": "string", "allOf": [
            { "contentEncoding": "base64", "contentMediaType": "application/json" },
            { tc.draw(gs::sampled_from(vec!["contentEncoding", "contentMediaType"])).to_owned():
                tc.draw(gs::sampled_from(vec!["base64", "application/json"])) }
        ] }),
        108 => {
            json!({ "type": "string", "pattern": draw_pattern(tc), "not": { "pattern": draw_pattern(tc) } })
        }
        _ => json!({ "type": ["string", "integer"] }),
    }
}

fn draw_reference_uri(tc: &TestCase) -> &'static str {
    tc.draw(gs::sampled_from(vec![
        // The document root binds to the document a node was read against rather than to a key of
        // the map, so it is the one name two operands cannot merge by renaming. Without it here no
        // generated schema reads `#` while also holding `$defs`.
        "#",
        "#/$defs/null_target",
        "#/$defs/integer_target",
        "#/$defs/string_target",
        "#/$defs/raw_target",
        "#/$defs/alias_target",
        "#/$defs/recursive_target",
        "#/$defs/object_target",
        "#/$defs/array_target",
        "#/$defs/conditional_target",
        "#/$defs/scoped_target",
    ]))
}

fn draw_reference_leaf(tc: &TestCase) -> Value {
    match tc.draw(gs::integers::<u8>().min_value(0).max_value(16)) {
        0 => json!({ "$ref": draw_reference_uri(tc) }),
        1 => json!({ "not": { "$ref": draw_reference_uri(tc) } }),
        2 => json!({
            "allOf": [
                { "$ref": "#/$defs/integer_target" },
                { "$ref": "#/$defs/string_target" }
            ]
        }),
        3 => json!({
            "oneOf": [
                { "$ref": "#/$defs/integer_target" },
                { "$ref": "#/$defs/string_target" }
            ]
        }),
        4 => json!({
            "if": { "$ref": "#/$defs/integer_target" },
            "then": { "$ref": "#/$defs/string_target" }
        }),
        5 => json!({ "type": "array", "items": { "$ref": draw_reference_uri(tc) } }),
        6 => json!({ "type": "array", "contains": { "$ref": draw_reference_uri(tc) } }),
        7 => json!({ "type": "object", "properties": { "a": { "$ref": draw_reference_uri(tc) } } }),
        8 => {
            json!({ "type": "object", "additionalProperties": { "$ref": draw_reference_uri(tc) } })
        }
        9 => {
            json!({ "type": "object", "patternProperties": { "^a": { "$ref": draw_reference_uri(tc) } } })
        }
        10 => json!({ "type": "object", "propertyNames": { "$ref": "#/$defs/string_target" } }),
        11 => json!({ "dependentSchemas": { "a": { "$ref": draw_reference_uri(tc) } } }),
        12 => json!({ "not": { "$ref": "#/$defs/recursive_target" } }),
        // A $ref sibling, and $ref inside allOf/oneOf, beside unevaluatedProperties.
        13 => json!({ "$ref": "#/$defs/object_target", "unevaluatedProperties": false }),
        14 => json!({
            "allOf": [{ "$ref": "#/$defs/object_target" }],
            "unevaluatedProperties": false
        }),
        15 => json!({
            "oneOf": [{ "$ref": "#/$defs/object_target" }],
            "unevaluatedProperties": false
        }),
        16 => json!({ "$ref": "#/$defs/array_target", "unevaluatedItems": false }),
        _ => json!({ "$ref": draw_reference_uri(tc), "type": draw_type(tc) }),
    }
}

// An acyclic `$ref` beside `unevaluated*`.
fn draw_ref_unevaluated_leaf(tc: &TestCase) -> Value {
    let target = tc.draw(gs::sampled_from(vec![
        "#/$defs/object_target",
        "#/$defs/array_target",
    ]));
    match tc.draw(gs::integers::<u8>().min_value(0).max_value(5)) {
        0 => json!({ "unevaluatedProperties": true, "$ref": target }),
        1 => json!({ "unevaluatedItems": true, "$ref": target }),
        2 => json!({ "$ref": target, "unevaluatedProperties": false }),
        3 => json!({ "allOf": [{ "$ref": target }], "unevaluatedProperties": false }),
        4 => json!({ "oneOf": [{ "$ref": target }], "unevaluatedProperties": false }),
        _ => json!({
            "oneOf": [{ "$ref": target }, { "$ref": target }],
            "unevaluatedProperties": false
        }),
    }
}

fn draw_schema_node(tc: &TestCase, depth: u32) -> Value {
    if depth == 0 || tc.draw(gs::booleans()) {
        return match tc.draw(gs::integers::<u8>().min_value(0).max_value(7)) {
            0 => draw_reference_leaf(tc),
            1 => draw_conditional_leaf(tc),
            _ => draw_leaf(tc),
        };
    }
    let count = tc.draw(gs::integers::<usize>().min_value(1).max_value(2));
    let branches: Vec<Value> = (0..count)
        .map(|_| draw_schema_node(tc, depth - 1))
        .collect();
    if tc.draw(gs::booleans()) {
        json!({ "allOf": branches })
    } else {
        json!({ "anyOf": branches })
    }
}

/// The `$defs` pool every generated schema in this module can reference.
fn shared_defs() -> Value {
    json!({
        "null_target": { "type": "null" },
        "integer_target": { "type": "integer", "minimum": -2 },
        "string_target": { "type": "string", "minLength": 1 },
        "raw_target": { "anyOf": [{}], "unevaluatedProperties": false },
        "alias_target": { "$ref": "#/$defs/integer_target" },
        "recursive_target": {
            "type": "object",
            "properties": { "a": { "$ref": "#/$defs/recursive_target" } }
        },
        "object_target": { "type": "object", "properties": { "z": { "type": "integer" } } },
        "array_target": { "type": "array", "prefixItems": [{ "type": "integer" }] },
        "conditional_target": {
            "if": { "properties": { "k": { "const": "a" } }, "required": ["k"] },
            "then": { "properties": { "p": {} } },
            "else": { "maxLength": 1 }
        },
        // Its own base: a copied `then` would resolve `#/$defs/inner` against the root.
        "scoped_target": {
            "$id": "https://example.com/scoped",
            "$defs": { "inner": { "properties": { "p": { "type": "integer" } } } },
            "if": { "required": ["k"] },
            "then": { "$ref": "#/$defs/inner" }
        }
    })
}

fn draw_schema(tc: &TestCase, depth: u32) -> Value {
    let mut schema = draw_schema_node(tc, depth);
    if let Value::Object(object) = &mut schema {
        object.insert("$defs".into(), shared_defs());
    }
    schema
}

/// Whether `schema` names the document root anywhere inside it.
///
/// A body that reads `#` cannot be moved out of the root position: wrapped in anything, `#` names
/// the wrapper rather than the body, so the rewrite no longer accepts the values it started with.
fn names_document_root(schema: &Value) -> bool {
    match schema {
        Value::Object(map) => {
            map.get("$ref").and_then(Value::as_str) == Some("#")
                || map.values().any(names_document_root)
        }
        Value::Array(items) => items.iter().any(names_document_root),
        Value::Null | Value::Bool(_) | Value::Number(_) | Value::String(_) => false,
    }
}

fn split_root_definitions(schema: &Value) -> (Value, Option<Value>) {
    let mut schema = schema.clone();
    let definitions = schema
        .as_object_mut()
        .and_then(|object| object.remove("$defs"));
    (schema, definitions)
}

fn attach_root_definitions(mut schema: Value, definitions: Option<Value>) -> Value {
    if let Some(definitions) = definitions {
        schema
            .as_object_mut()
            .expect("a transformed schema with root definitions is an object")
            .insert("$defs".into(), definitions);
    }
    schema
}

// Meta-valid leaves beyond `draw_leaf`, some of which keep the document `Raw`.
fn draw_unsupported_leaf(tc: &TestCase) -> Value {
    match tc.draw(gs::integers::<u8>().min_value(0).max_value(4)) {
        0 => json!({ "anyOf": [{}], "unevaluatedProperties": { "type": "integer" } }),
        1 => json!({ "not": { "pattern": "^a" } }),
        2 => json!({ "contains": {}, "unevaluatedItems": { "type": "null" } }),
        3 => json!({ "format": "email" }),
        _ => json!({ "oneOf": [{ "type": "string" }, { "minLength": 1 }] }),
    }
}

fn draw_broad_schema(tc: &TestCase, depth: u32) -> Value {
    if depth == 0 || tc.draw(gs::booleans()) {
        return if tc.draw(gs::booleans()) {
            draw_leaf(tc)
        } else {
            draw_unsupported_leaf(tc)
        };
    }
    let count = tc.draw(gs::integers::<usize>().min_value(1).max_value(2));
    let branches: Vec<Value> = (0..count)
        .map(|_| draw_broad_schema(tc, depth - 1))
        .collect();
    if tc.draw(gs::booleans()) {
        json!({ "allOf": branches })
    } else {
        json!({ "anyOf": branches })
    }
}

fn canonicalize_with_formats(
    schema: &Value,
    draft: Draft,
    validate_formats: bool,
) -> Option<Value> {
    jsonschema::canonical::options()
        .with_draft(draft)
        .should_validate_formats(validate_formats)
        .canonicalize(schema)
        .ok()
        .map(|canonical| canonical.to_json_schema())
}

fn canonicalize(schema: &Value, draft: Draft) -> Option<Value> {
    canonicalize_with_formats(schema, draft, false)
}

// An acyclic $ref beside unevaluatedProperties/unevaluatedItems must canonicalize to a modeled form.
#[hegel::test(test_cases = 5_000)]
fn ref_unevaluated_never_stays_raw(tc: TestCase) {
    let draft = draw_draft(&tc);
    let schema = attach_root_definitions(draw_ref_unevaluated_leaf(&tc), Some(shared_defs()));
    let Ok(canonical) = jsonschema::canonical::options()
        .with_draft(draft)
        .canonicalize(&schema)
    else {
        tc.reject();
    };
    assert_ne!(
        canonical.kind(),
        jsonschema::canonical::CanonicalKind::Raw,
        "schema = {schema}"
    );
    let build = |value: &Value| jsonschema::options().with_draft(draft).build(value);
    let emitted = canonical.to_json_schema();
    let raw = build(&schema).expect("the schema compiles");
    let modeled = build(&emitted).expect("the canonical form compiles");
    let instance = tc.draw(arbitrary_instance());
    assert_eq!(
        raw.is_valid(&instance),
        modeled.is_valid(&instance),
        "{schema} vs {emitted} on {instance}"
    );
}

// A cyclic $ref beside unevaluatedProperties must still bail to Raw. Cycle runs through allOf/$ref,
// the only things property_cover recurses into. Draft fixed at 2020-12: earlier drafts don't know
// `unevaluatedProperties`, so this would reduce to a bare reference ring that canonicalizes to `True`.
#[hegel::test(test_cases = 2_000)]
fn cyclic_ref_unevaluated_stays_raw(_tc: TestCase) {
    let draft = Draft::Draft202012;
    let schema = json!({
        "$defs": { "loop": { "allOf": [{ "$ref": "#/$defs/loop" }] } },
        "$ref": "#/$defs/loop",
        "unevaluatedProperties": false
    });
    let canonical = jsonschema::canonical::options()
        .with_draft(draft)
        .canonicalize(&schema)
        .expect("the schema canonicalizes");
    assert_eq!(
        canonical.kind(),
        jsonschema::canonical::CanonicalKind::Raw,
        "schema = {schema}"
    );
}

// Canonicalizing an already-canonical form yields the same form.
#[hegel::test(test_cases = 5_000)]
fn canonicalize_is_idempotent(tc: TestCase) {
    let draft = draw_draft(&tc);
    let validate_formats = tc.draw(gs::booleans());
    let schema = draw_schema(&tc, 3);
    if let Some(once) = canonicalize_with_formats(&schema, draft, validate_formats) {
        let twice = canonicalize_with_formats(&once, draft, validate_formats)
            .expect("a canonical form re-canonicalizes");
        assert_eq!(once, twice, "schema = {schema}");
    }
}

// The canonical form accepts exactly the values the original does, across drafts.
#[hegel::test(test_cases = 5_000)]
fn canonical_form_preserves_validation(tc: TestCase) {
    let draft = draw_draft(&tc);
    let validate_formats = tc.draw(gs::booleans());
    let schema = draw_schema(&tc, 3);
    let instance = tc.draw(arbitrary_instance());
    let Some(emitted) = canonicalize_with_formats(&schema, draft, validate_formats) else {
        tc.reject();
    };
    let build = |value: &Value| {
        jsonschema::options()
            .with_draft(draft)
            .should_validate_formats(validate_formats)
            .build(value)
    };
    let raw = build(&schema).expect("the schema compiles");
    let canonical = build(&emitted).expect("the canonical form compiles");
    // A drawn instance almost never lands on a value the schema names, and those are where a value
    // set that lost or gained a member shows.
    let mut named = Vec::new();
    named_values(&schema, &mut named);
    named.push(draw_conditional_instance(&tc));
    named.push(draw_conditional_instance(&tc));
    for instance in named.iter().chain(std::iter::once(&instance)) {
        assert_eq!(
            raw.is_valid(instance),
            canonical.is_valid(instance),
            "{schema} vs {emitted} on {instance}"
        );
    }
}

// A schema most of whose keywords accept every value, or nearly so.
fn draw_loose_schema(tc: &TestCase, depth: u32) -> Value {
    if depth == 0 {
        return tc.draw(gs::sampled_from(vec![
            json!(true),
            json!(false),
            json!({}),
            json!({"type": "string"}),
            json!({"type": ["null", "boolean", "integer"]}),
            json!({"type": ["number", "string", "array", "object"]}),
            json!({"enum": [null, true, false]}),
            json!({"minimum": 1}),
            json!({"maximum": 1}),
            json!({"minLength": 1}),
            json!({"maxLength": 1}),
            json!({"pattern": "^[\\s\\S]*$"}),
            json!({"pattern": "^.*$"}),
            json!({"type": "object", "required": ["a"]}),
            json!({"$ref": "#/$defs/recursive_target"}),
            json!({"$ref": "#/$defs/integer_target"}),
            json!({"$ref": "#"}),
        ]));
    }
    let schema = || draw_loose_schema(tc, depth - 1);
    let count = || tc.draw(gs::integers::<u8>().min_value(0).max_value(1));
    let mut object = Map::new();
    for _ in 0..tc.draw(gs::integers::<u8>().min_value(1).max_value(3)) {
        let (keyword, value) = match tc.draw(gs::integers::<u8>().min_value(0).max_value(28)) {
            0 => ("anyOf", json!([schema(), schema()])),
            1 => ("oneOf", json!([schema(), schema()])),
            2 => {
                let schema = schema();
                ("anyOf", json!([schema, {"not": schema}]))
            }
            3 => {
                let schema = schema();
                ("oneOf", json!([schema, {"not": schema}]))
            }
            4 => ("allOf", json!([schema(), schema()])),
            5 => ("not", schema()),
            6 => ("not", json!({"not": schema()})),
            7 => ("if", schema()),
            8 => ("then", schema()),
            9 => ("else", schema()),
            10 => ("properties", json!({"a": schema(), "b": schema()})),
            11 => ("patternProperties", json!({"": schema()})),
            12 => ("patternProperties", json!({"^a": schema()})),
            13 => ("additionalProperties", schema()),
            14 => ("propertyNames", schema()),
            15 => ("dependentSchemas", json!({"a": schema()})),
            16 => ("dependencies", json!({"a": schema(), "b": ["b"]})),
            17 => ("items", schema()),
            18 => ("additionalItems", schema()),
            19 => ("prefixItems", json!([schema(), schema()])),
            20 => ("contains", schema()),
            21 => ("minContains", json!(count())),
            22 => ("maxContains", json!(count())),
            23 => ("unevaluatedItems", schema()),
            24 => ("unevaluatedProperties", schema()),
            25 => ("minLength", json!(count())),
            26 => ("minItems", json!(count())),
            27 => ("minProperties", json!(count())),
            _ => ("uniqueItems", json!(tc.draw(gs::booleans()))),
        };
        object.insert(keyword.into(), value);
    }
    Value::Object(object)
}

/// `document` with a schema holding `keyword` alone, and what the keyword depends on, added under
/// the schema at `parent`, beside the pointer of the added schema.
fn isolate_keyword(document: &Value, parent: &str, keyword: &str) -> (Value, String) {
    let mut document = document.clone();
    let schema = document
        .pointer_mut(parent)
        .and_then(Value::as_object_mut)
        .expect("a keyword is listed under its schema object");
    let mut isolated = Map::new();
    let depends_on: &[&str] = match keyword {
        "additionalProperties" => &["properties", "patternProperties"],
        "additionalItems" => &["items"],
        "items" => &["prefixItems"],
        "contains" => &["minContains"],
        "minContains" | "maxContains" => &["contains"],
        "then" | "else" => &["if"],
        "unevaluatedItems" | "unevaluatedProperties" => &[
            "$ref",
            "$dynamicRef",
            "$recursiveRef",
            "additionalItems",
            "additionalProperties",
            "allOf",
            "anyOf",
            "contains",
            "dependentSchemas",
            "else",
            "if",
            "items",
            "oneOf",
            "patternProperties",
            "prefixItems",
            "properties",
            "then",
        ],
        _ => &[],
    };
    for key in depends_on.iter().chain([&keyword]) {
        if let Some(value) = schema.get(*key) {
            isolated.insert((*key).to_string(), value.clone());
        }
    }
    // Neither is about the keyword: what these reject is on the ones it depends on.
    match keyword {
        "maxContains" => {
            isolated.insert("minContains".into(), json!(0));
        }
        // Draft 4 has it as a flag beside the bound.
        "exclusiveMinimum" => {
            isolated.insert("minimum".into(), json!(f64::MIN));
        }
        "exclusiveMaximum" => {
            isolated.insert("maximum".into(), json!(f64::MAX));
        }
        "additionalProperties" => {
            for key in ["properties", "patternProperties"] {
                if let Some(Value::Object(entries)) = isolated.get_mut(key) {
                    entries.values_mut().for_each(|entry| *entry = json!({}));
                }
            }
        }
        "items" => isolated
            .get_mut("prefixItems")
            .and_then(Value::as_array_mut)
            .into_iter()
            .flatten()
            .for_each(|entry| *entry = json!({})),
        "additionalItems" => isolated
            .get_mut("items")
            .and_then(Value::as_array_mut)
            .into_iter()
            .flatten()
            .for_each(|entry| *entry = json!({})),
        // It has to accept what they accept.
        "unevaluatedItems" | "unevaluatedProperties" => {
            let mut others = isolated.clone();
            others.remove(keyword);
            isolated = Map::from_iter([
                ("if".into(), Value::Object(others)),
                ("then".into(), Value::Object(isolated)),
            ]);
        }
        _ => {}
    }
    if keyword == "additionalItems" && isolated.get("items").is_some_and(|items| !items.is_array())
    {
        isolated.remove("items");
    }
    schema.insert(
        "definitions".into(),
        json!({"isolated": Value::Object(isolated)}),
    );
    (document, format!("{parent}/definitions/isolated"))
}

// A schema that may evaluate the items and properties of the value it applies to.
fn draw_evaluating(tc: &TestCase, depth: u32) -> Value {
    let keywords = if depth == 0 { 10 } else { 15 };
    let count = tc.draw(gs::integers::<usize>().min_value(1).max_value(3));
    let mut schema = Map::new();
    for _ in 0..count {
        let any = tc.draw(gs::booleans());
        let part = || {
            if any {
                json!({})
            } else {
                json!({ "type": draw_type(tc) })
            }
        };
        let inner = || draw_evaluating(tc, depth - 1);
        let drawn = match tc.draw(gs::integers::<u8>().min_value(0).max_value(keywords)) {
            0 => json!({ "additionalProperties": part() }),
            1 => json!({ "items": part() }),
            2 => json!({ "unevaluatedProperties": part() }),
            3 => json!({ "unevaluatedItems": part() }),
            4 => json!({ "contains": part() }),
            5 => json!({ "patternProperties": { draw_key_pattern(tc): part() } }),
            6 => json!({ "properties": { "a": part() } }),
            7 => json!({ "minItems": 1, "minProperties": 1 }),
            8 => json!({ "maxItems": 0, "maxProperties": 0 }),
            9 => json!({ "required": ["a"] }),
            10 => json!({ "type": draw_type(tc) }),
            11 => json!({ "allOf": [inner(), inner()] }),
            12 => json!({ "anyOf": [inner(), inner()] }),
            13 => json!({ "oneOf": [inner(), any] }),
            14 => json!({ "if": inner(), "then": inner(), "else": inner() }),
            _ => json!({ "dependentSchemas": { "a": inner() } }),
        };
        let Value::Object(drawn) = drawn else {
            unreachable!("every keyword is drawn in an object")
        };
        schema.extend(drawn);
    }
    Value::Object(schema)
}

// What is listed as accepting every value rejects none, each keyword checked by itself.
#[hegel::test(test_cases = 5_000)]
fn always_valid_lists_nothing_that_rejects_a_value(tc: TestCase) {
    const URI: &str = "https://example.com/document";
    let (draft, schema) = match tc.draw(gs::integers::<u8>().min_value(0).max_value(4)) {
        0 => (draw_draft(&tc), draw_schema(&tc, 3)),
        1 => (
            Draft::Draft202012,
            tc.draw(definition_graph(WELL_FOUNDED_LINKS)),
        ),
        2 => {
            let mut schema = draw_evaluating(&tc, 2);
            schema["unevaluatedItems"] = json!(false);
            schema["unevaluatedProperties"] = json!(false);
            let draft = tc.draw(gs::sampled_from(vec![
                Draft::Draft201909,
                Draft::Draft202012,
            ]));
            (draft, schema)
        }
        _ => {
            let depth = tc.draw(gs::integers::<u32>().min_value(1).max_value(3));
            let schema = draw_loose_schema(&tc, depth);
            (
                draw_draft(&tc),
                attach_root_definitions(schema, Some(shared_defs())),
            )
        }
    };
    let validate_formats = tc.draw(gs::booleans());
    let Ok(prepared) = jsonschema::canonical::options()
        .with_draft(draft)
        .should_validate_formats(validate_formats)
        .prepare(&schema)
    else {
        tc.reject();
    };
    let found = prepared.always_valid();
    let mut instances = instance_pool();
    named_values(&schema, &mut instances);
    instances.push(json!("a\nb"));
    instances.push(tc.draw(arbitrary_instance()));
    let check = |document: &Value, pointer: &str, listed: &str| {
        let registry = Registry::new()
            .add(URI, draft.create_resource_ref(document))
            .expect("the document URI is valid")
            .prepare()
            .expect("the registry prepares");
        // Before 2019-09 `$defs` holds no resources, so a reference inside `scoped_target` leads
        // nowhere.
        let Ok(validator) = jsonschema::options()
            .with_draft(draft)
            .with_registry(&registry)
            .should_validate_formats(validate_formats)
            .build_at(URI, pointer)
        else {
            assert!(
                draft < Draft::Draft201909,
                "`{listed}` does not build\n  schema = {schema}"
            );
            return;
        };
        for instance in &instances {
            assert!(
                validator.is_valid(instance),
                "`{listed}` is listed but rejects {instance}\n  schema = {schema}"
            );
        }
    };
    for pointer in &found.subschemas {
        check(&schema, pointer, pointer);
    }
    for pointer in &found.keywords {
        let (parent, keyword) = pointer.rsplit_once('/').expect("a keyword has a parent");
        let (document, isolated) = isolate_keyword(&schema, parent, keyword);
        check(&document, &isolated, pointer);
    }
}

// Every value the schema names through `const` or `enum`.
fn named_values(schema: &Value, into: &mut Vec<Value>) {
    match schema {
        Value::Object(map) => {
            if let Some(value) = map.get("const") {
                into.push(value.clone());
            }
            if let Some(Value::Array(values)) = map.get("enum") {
                into.extend(values.iter().cloned());
            }
            for value in map.values() {
                named_values(value, into);
            }
        }
        Value::Array(items) => {
            for item in items {
                named_values(item, into);
            }
        }
        _ => {}
    }
}

// The negation of a negation accepts what the schema accepts. Taking it through the algebra
// runs both steps: writing the pair as nested `not` keywords cancels them before either one runs,
// leaving nothing to check.
#[hegel::test(test_cases = 5_000)]
fn negating_a_negation_restores_the_accepted_values(tc: TestCase) {
    let draft = draw_draft(&tc);
    let validate_formats = tc.draw(gs::booleans());
    let schema = draw_schema(&tc, 2);
    let instance = tc.draw(arbitrary_instance());
    let Ok(canonical) = jsonschema::canonical::options()
        .with_draft(draft)
        .should_validate_formats(validate_formats)
        .canonicalize(&schema)
    else {
        tc.reject();
    };
    let Ok(negation) = canonical.negate() else {
        tc.reject();
    };
    let Ok(restored) = negation.negate() else {
        tc.reject();
    };
    let build = |value: &Value| {
        jsonschema::options()
            .with_draft(draft)
            .should_validate_formats(validate_formats)
            .build(value)
    };
    let emitted = restored.to_json_schema();
    let raw = build(&schema).expect("the schema compiles");
    let twice = build(&emitted).expect("the canonical form compiles");
    assert_eq!(
        raw.is_valid(&instance),
        twice.is_valid(&instance),
        "schema = {schema}\n  restored = {emitted}\n  instance = {instance}"
    );
}

// Every set operation acts on the values its operands accept, so a validator built from the
// result agrees with the two it was combined from: on the union, the intersection, the difference,
// and every coverage the engine decides.
#[hegel::test(test_cases = 5_000)]
fn set_operations_agree_with_the_values_their_operands_accept(tc: TestCase) {
    let draft = draw_draft(&tc);
    let validate_formats = tc.draw(gs::booleans());
    let left_source = draw_schema(&tc, 2);
    let right_source = draw_schema(&tc, 2);
    let instance = tc.draw(arbitrary_instance());
    let canonicalize = |value: &Value| {
        jsonschema::canonical::options()
            .with_draft(draft)
            .should_validate_formats(validate_formats)
            .canonicalize(value)
    };
    let build = |value: &Value| {
        jsonschema::options()
            .with_draft(draft)
            .should_validate_formats(validate_formats)
            .build(value)
    };
    let (Ok(left), Ok(right)) = (canonicalize(&left_source), canonicalize(&right_source)) else {
        tc.reject();
    };
    let left_validator = build(&left_source).expect("the schema compiles");
    let right_validator = build(&right_source).expect("the schema compiles");
    let in_left = left_validator.is_valid(&instance);
    let in_right = right_validator.is_valid(&instance);
    for (name, result, expected) in [
        ("union", left.union(&right), in_left || in_right),
        ("intersection", left.intersect(&right), in_left && in_right),
        ("difference", left.subtract(&right), in_left && !in_right),
    ] {
        let Ok(result) = result else {
            continue;
        };
        let emitted = result.to_json_schema();
        let context =
            || format!("\n  left = {left_source}\n  right = {right_source}\n  {name} = {emitted}");
        // Reading a result back must stop changing: set operations resolve references where parsing
        // keeps them symbolic, so one more round can simplify further, but no round after that may.
        if let Ok(once) = canonicalize(&emitted) {
            let once = once.to_json_schema();
            if let Ok(twice) = canonicalize(&once) {
                assert_eq!(
                    twice.to_json_schema(),
                    once,
                    "reading the {name} back does not stop changing{}",
                    context()
                );
            }
            if let Ok(validator) = build(&once) {
                assert_eq!(
                    expected,
                    validator.is_valid(&instance),
                    "the {name} read back disagrees{}\n  read back = {once}\n  instance = {instance}",
                    context()
                );
            }
        }
        // The engine may decline to decide, but never returns a wrong result.
        if result.satisfiability() == Satisfiability::No {
            assert!(
                !expected,
                "the {name} became empty over an instance it accepts{}\n  instance = {instance}",
                context()
            );
        }
        if let Ok(validator) = build(&emitted) {
            assert_eq!(
                expected,
                validator.is_valid(&instance),
                "the {name} disagrees{}\n  instance = {instance}",
                context()
            );
        }
    }
    // Schemas accepting the same values have one form, whichever way round `union` and `intersect`
    // are asked.
    for (name, forward, backward) in [
        ("union", left.union(&right), right.union(&left)),
        (
            "intersection",
            left.intersect(&right),
            right.intersect(&left),
        ),
    ] {
        if let (Ok(forward), Ok(backward)) = (forward, backward) {
            assert_eq!(
                forward.to_json_schema(),
                backward.to_json_schema(),
                "{name} is not commutative\n  left = {left_source}\n  right = {right_source}"
            );
        }
    }
    assert_set_algebra_laws(&[(&left, &left_source), (&right, &right_source)], draft);
    // A coverage the engine decides must hold on every instance: `Yes` leaves no value of the
    // argument outside the receiver, `No` leaves at least one - which the difference exhibits.
    match left.covers(&right) {
        Ok(Containment::Yes) => assert!(
            !in_right || in_left,
            "covers said yes\n  left = {left_source}\n  right = {right_source}\n  instance = {instance}"
        ),
        Ok(Containment::No) => {
            let Ok(difference) = right.subtract(&left) else {
                return;
            };
            assert_ne!(
                difference.satisfiability(),
                Satisfiability::No,
                "covers said no over an empty difference\n  left = {left_source}\n  right = {right_source}"
            );
        }
        Ok(Containment::Unknown(_)) | Err(_) => {}
    }
}

/// The laws every operand obeys with itself and with the two constants, checked on the form each
/// operation hands back: these are exact however the operands are written, so a form the
/// engine reads through must not change the result.
fn assert_set_algebra_laws(operands: &[(&CanonicalSchema, &Value)], draft: Draft) {
    let constant = |value: Value| {
        jsonschema::canonical::options()
            .with_draft(draft)
            .canonicalize(&value)
            .expect("a boolean schema canonicalizes")
    };
    let nothing = constant(json!(false));
    let everything = constant(json!(true));
    for (side, source) in operands {
        for (law, result, expected) in [
            ("a | a", side.union(side), *side),
            ("a & a", side.intersect(side), *side),
            ("a | nothing", side.union(&nothing), *side),
            ("a & everything", side.intersect(&everything), *side),
            ("a | everything", side.union(&everything), &everything),
            ("a & nothing", side.intersect(&nothing), &nothing),
            ("a \\ a", side.subtract(side), &nothing),
            ("a \\ nothing", side.subtract(&nothing), *side),
            ("nothing \\ a", nothing.subtract(side), &nothing),
        ] {
            let Ok(result) = result else {
                continue;
            };
            assert_eq!(
                result.to_json_schema(),
                expected.to_json_schema(),
                "`{law}` does not hold\n  a = {source}"
            );
        }
        // A schema covers itself, whatever it is written like. A `Raw` operand is refused before
        // any of that, which says nothing about coverage.
        if let Ok(containment) = side.covers(side) {
            assert_eq!(
                containment,
                Containment::Yes,
                "a schema does not cover itself\n  a = {source}"
            );
        }
        // The same laws against the operand written as a pointer: asked against the operand
        // itself, the `a op a` shortcuts return before the algebra runs. The twin comes from what
        // the operand emits, which can be a handle on one target of the document `source` names.
        let Some(twin) = pointer_twin(&side.to_json_schema()) else {
            continue;
        };
        let Ok(twin) = jsonschema::canonical::options()
            .with_draft(draft)
            .canonicalize(&twin)
        else {
            continue;
        };
        // The difference need not simplify to `false` - proving an `allOf` empty is more than the
        // form promises - but it must accept nothing.
        for (law, difference) in [
            ("a \\ &a", side.subtract(&twin)),
            ("&a \\ a", twin.subtract(side)),
        ] {
            let Ok(difference) = difference else {
                continue;
            };
            assert_ne!(
                difference.satisfiability(),
                Satisfiability::Yes,
                "`{law}` reports a value\n  a = {source}\n  difference = {}",
                difference.to_json_schema()
            );
            let Ok(validator) = jsonschema::options()
                .with_draft(draft)
                .build(&difference.to_json_schema())
            else {
                continue;
            };
            for instance in instance_pool() {
                assert!(
                    !validator.is_valid(&instance),
                    "`{law}` accepts {instance}\n  a = {source}\n  difference = {}",
                    difference.to_json_schema()
                );
            }
        }
        // Coverage may go undecided through a pointer, but never the wrong way round.
        for (law, containment) in [
            ("a covers &a", side.covers(&twin)),
            ("&a covers a", twin.covers(side)),
        ] {
            if let Ok(containment) = containment {
                assert_ne!(
                    containment,
                    Containment::No,
                    "`{law}` was refused\n  a = {source}"
                );
            }
        }
    }
}

/// The same document reached through a pointer: the same values under a form the algebra must read
/// through rather than recognise. `None` where the body names the root, which the wrapper rebinds.
fn pointer_twin(source: &Value) -> Option<Value> {
    const TWIN: &str = "canonical_twin";
    let object = source.as_object()?;
    if names_document_root(source) {
        return None;
    }
    let mut definitions = object
        .get("$defs")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    let mut body = object.clone();
    body.remove("$defs");
    definitions.insert(TWIN.to_string(), Value::Object(body));
    Some(json!({"$defs": definitions, "$ref": format!("#/$defs/{TWIN}")}))
}

/// The shared pool with one entry replaced, which is what editing a schema looks like.
fn edited_defs(tc: &TestCase, replacement: Value) -> Value {
    let key = tc.draw(gs::sampled_from(vec![
        "null_target",
        "integer_target",
        "string_target",
        "object_target",
        "array_target",
    ]));
    let mut defs = shared_defs();
    defs.as_object_mut()
        .expect("the pool is an object")
        .insert(key.to_string(), replacement);
    defs
}

/// A handle on the document, or on one of the targets it holds: an operand reached through
/// `definition` holds a pointer of its own and reads the rest of its document through it, which is
/// what makes two versions of one document tell each other apart.
fn draw_operand(
    tc: &TestCase,
    schema: &jsonschema::canonical::CanonicalSchema,
) -> jsonschema::canonical::CanonicalSchema {
    let targets: Vec<String> = schema.definitions().map(|(uri, _)| uri).collect();
    if targets.is_empty() || tc.draw(gs::booleans()) {
        return schema.clone();
    }
    let uri = tc.draw(gs::sampled_from(targets));
    schema.definition(&uri).expect("a listed target resolves")
}

// Two versions of one document resolve their pointers through one map, so an entry they disagree on
// leaves them incomparable - and every operation must say so rather than decide based on whichever
// body it happened to keep. Whatever an operation does decide holds on every instance.
#[hegel::test(test_cases = 5_000)]
fn set_operations_over_two_versions_of_one_document_decide_or_decline(tc: TestCase) {
    let draft = draw_draft(&tc);
    // A boolean schema has no `$defs`, so the body is wrapped where it is not an object.
    let body = match draw_schema_node(&tc, 2) {
        object @ Value::Object(_) => object,
        other => json!({ "allOf": [other] }),
    };
    // Half the documents read `#` as well, so the pair exercises the one name a merge cannot rename
    // apart: two versions binding the root to different bodies must decline rather than decide
    // based on whichever root the operation happened to keep.
    let body = if tc.draw(gs::booleans()) {
        json!({"type": "object", "allOf": [body], "properties": {"self": {"$ref": "#"}}})
    } else {
        body
    };
    let document = |defs: Value| {
        let mut schema = body.clone();
        schema
            .as_object_mut()
            .expect("the body was wrapped into an object")
            .insert("$defs".into(), defs);
        schema
    };
    let old_source = document(shared_defs());
    let new_source = document(edited_defs(&tc, draw_leaf(&tc)));
    let canonicalize = |value: &Value| {
        jsonschema::canonical::options()
            .with_draft(draft)
            .canonicalize(value)
    };
    let build = |value: &Value| jsonschema::options().with_draft(draft).build(value);
    let (Ok(old), Ok(new)) = (canonicalize(&old_source), canonicalize(&new_source)) else {
        tc.reject();
    };
    // The metaschemas before 2019-09 do not look inside `$defs`, so a definition invalid for the draft
    // shows only when the document compiles.
    tc.assume(build(&new_source).is_ok());
    let (left, right) = (draw_operand(&tc, &old), draw_operand(&tc, &new));
    // A handle on a target describes that target, so the validators are built from what it
    // emits rather than from the document it came out of.
    let left_validator = build(&left.to_json_schema()).expect("the canonical form compiles");
    let right_validator = build(&right.to_json_schema()).expect("the canonical form compiles");
    let instance = tc.draw(arbitrary_instance());
    let in_left = left_validator.is_valid(&instance);
    let in_right = right_validator.is_valid(&instance);

    for (name, result, expected) in [
        ("union", left.union(&right), in_left || in_right),
        ("intersection", left.intersect(&right), in_left && in_right),
        ("difference", left.subtract(&right), in_left && !in_right),
    ] {
        let Ok(result) = result else {
            continue;
        };
        let emitted = result.to_json_schema();
        let Ok(validator) = build(&emitted) else {
            continue;
        };
        assert_eq!(
            expected,
            validator.is_valid(&instance),
            "{name} disagrees\n  old = {old_source}\n  new = {new_source}\n  left = {}\n  right = {}\n  result = {emitted}\n  instance = {instance}",
            left.to_json_schema(),
            right.to_json_schema()
        );
    }
    // Schemas accepting the same values give one result, whichever way round `union` and
    // `intersect` are asked.
    for (name, forward, backward) in [
        ("union", left.union(&right), right.union(&left)),
        (
            "intersection",
            left.intersect(&right),
            right.intersect(&left),
        ),
    ] {
        if let (Ok(forward), Ok(backward)) = (forward, backward) {
            assert_eq!(
                forward.to_json_schema(),
                backward.to_json_schema(),
                "{name} is not commutative\n  old = {old_source}\n  new = {new_source}\n  left = {}\n  right = {}",
                left.to_json_schema(),
                right.to_json_schema()
            );
        }
    }
    assert_set_algebra_laws(&[(&left, &old_source), (&right, &new_source)], draft);
    if let Ok(Containment::Yes) = left.covers(&right) {
        assert!(
            !in_right || in_left,
            "covers said yes\n  old = {old_source}\n  new = {new_source}\n  instance = {instance}"
        );
    }
}

// A group in normal form keeps no leaf a sibling of its own kind already holds: an intersection that
// leaves the leaf untouched proves the sibling accepts every value the leaf does, so the merge that
// drops it was left undone. Leaves of different kinds sit in different groups, which the union
// assembles side by side without weighing one against the other.
#[hegel::test(test_cases = 5_000)]
fn a_union_keeps_no_leaf_a_sibling_of_its_kind_already_holds(tc: TestCase) {
    let draft = draw_draft(&tc);
    let validate_formats = tc.draw(gs::booleans());
    let seed = draw_schema(&tc, 2);
    tc.assume(!names_document_root(&seed));
    let (body, definitions) = split_root_definitions(&seed);
    // A branch beside a narrowing of itself: the narrowing adds nothing, so the union must shed it.
    let mut branches = vec![body.clone(), json!({ "allOf": [body, draw_leaf(&tc)] })];
    let count = tc.draw(gs::integers::<usize>().min_value(0).max_value(2));
    for _ in 0..count {
        branches.push(draw_schema_node(&tc, 2));
    }
    let schema = attach_root_definitions(json!({ "anyOf": branches }), definitions);
    let Ok(canonical) = jsonschema::canonical::options()
        .with_draft(draft)
        .should_validate_formats(validate_formats)
        .canonicalize(&schema)
    else {
        tc.reject();
    };
    let mut nodes = Vec::new();
    collect_nodes(&canonical, &mut nodes);
    for node in &nodes {
        let CanonicalView::AnyOf(branches) = node.view() else {
            continue;
        };
        for branch in &branches {
            let Some(pool) = leaf_group(branch) else {
                continue;
            };
            for sibling in &branches {
                if leaf_group(sibling) != Some(pool) || sibling == branch {
                    continue;
                }
                // One divisor standing for another is decided by the arithmetic their texts
                // share, which is a wider question than the keywords a group compares.
                if divisors(branch) != divisors(sibling) {
                    continue;
                }
                // Minimization drops what a sibling covers, which is what intersecting the two back
                // into the branch says. Coverage the difference decides - the empty string failing
                // a media type, say - is a wider question than the keywords a group compares.
                assert!(
                    !matches!(sibling.intersect(branch), Ok(shared) if &shared == branch),
                    "schema = {schema}\n  branch = {}\n  sibling = {}",
                    branch.to_json_schema(),
                    sibling.to_json_schema()
                );
            }
        }
    }
}

/// The divisors a numeric leaf has, required and excluded.
fn divisors(schema: &CanonicalSchema) -> (Vec<serde_json::Number>, Vec<serde_json::Number>) {
    match schema.view() {
        CanonicalView::Integer(leaf) => (leaf.multiple_of, leaf.not_multiple_of),
        CanonicalView::Number(leaf) => (leaf.multiple_of, leaf.not_multiple_of),
        _ => (Vec::new(), Vec::new()),
    }
}

/// The group a union collects this branch into, or `None` for a leaf whose group weighs nested
/// schemas rather than keywords alone - the algebra compares a nested schema only against itself.
fn leaf_group(schema: &CanonicalSchema) -> Option<JsonType> {
    match schema.view() {
        CanonicalView::String(_) => Some(JsonType::String),
        CanonicalView::Integer(_) => Some(JsonType::Integer),
        CanonicalView::Number(_) => Some(JsonType::Number),
        _ => None,
    }
}

// Every node of a canonical form, the root included.
fn collect_nodes(schema: &CanonicalSchema, into: &mut Vec<CanonicalSchema>) {
    into.push(schema.clone());
    match schema.view() {
        CanonicalView::TypedGroup(group) => collect_nodes(&group.body, into),
        CanonicalView::Not(operand) => collect_nodes(&operand, into),
        CanonicalView::AllOf(branches)
        | CanonicalView::AnyOf(branches)
        | CanonicalView::OneOf(branches) => {
            for branch in &branches {
                collect_nodes(branch, into);
            }
        }
        CanonicalView::Array(array) => {
            for item in &array.prefix_items {
                collect_nodes(item, into);
            }
            if let Some(items) = &array.items {
                collect_nodes(items, into);
            }
            for entry in &array.contains {
                collect_nodes(&entry.schema, into);
            }
        }
        CanonicalView::Object(object) => {
            if let Some(names) = &object.property_names {
                collect_nodes(names, into);
            }
            for entry in object.properties.values() {
                collect_nodes(entry, into);
            }
            for entry in object.pattern_properties.values() {
                collect_nodes(entry, into);
            }
            if let Some(additional) = &object.additional_properties {
                collect_nodes(additional, into);
            }
        }
        CanonicalView::MultiType(_)
        | CanonicalView::String(_)
        | CanonicalView::Integer(_)
        | CanonicalView::Number(_)
        | CanonicalView::Const(_)
        | CanonicalView::Enum(_)
        | CanonicalView::Reference(_)
        | CanonicalView::True
        | CanonicalView::False
        | CanonicalView::Raw(_) => {}
    }
}

// An `enum` intersected with an integer bound preserves validation on its own members and their
// float forms, which the Draft 4 integer guard keeps sound.
#[hegel::test(test_cases = 5_000)]
fn integer_value_set_intersection_preserves_validation(tc: TestCase) {
    let draft = draw_draft(&tc);
    let count = tc.draw(gs::integers::<usize>().min_value(1).max_value(3));
    let members: Vec<i32> = (0..count).map(|_| small_int(&tc)).collect();
    let (min, max) = ordered(small_int(&tc), small_int(&tc));
    let schema = json!({
        "allOf": [
            { "enum": members },
            { "type": "integer", "minimum": min, "maximum": max },
        ]
    });
    // An instance drawn from the members, written as an integer or as an integer-valued float.
    let chosen = members[tc.draw(gs::integers::<usize>().min_value(0).max_value(count - 1))];
    let instance = if tc.draw(gs::booleans()) {
        json!(chosen)
    } else {
        json!(f64::from(chosen))
    };
    let Some(emitted) = canonicalize(&schema, draft) else {
        tc.reject();
    };
    let build = |value: &Value| jsonschema::options().with_draft(draft).build(value);
    let raw = build(&schema).expect("the schema compiles");
    let canonical = build(&emitted).expect("the canonical form compiles");
    assert_eq!(raw.is_valid(&instance), canonical.is_valid(&instance));
}

// An object `enum` beside per-property schemas preserves validation on its members and the
// float forms of their numbers, which the Draft 4 guard keeps sound.
#[hegel::test(test_cases = 5_000)]
fn object_member_intersection_preserves_validation(tc: TestCase) {
    let draft = draw_draft(&tc);
    let chosen = small_int(&tc);
    let child = tc.draw(gs::sampled_from(vec!["integer", "number", "string"]));
    let branches = vec![
        json!({ "enum": [{ "a": chosen }] }),
        json!({ "type": "object", "properties": { "a": { "type": child } } }),
    ];
    let schema = if tc.draw(gs::booleans()) {
        json!({ "allOf": branches })
    } else {
        json!({ "anyOf": branches })
    };
    // The member itself, written with the integer or its float alias.
    let instance = if tc.draw(gs::booleans()) {
        json!({ "a": chosen })
    } else {
        json!({ "a": f64::from(chosen) })
    };
    let Some(emitted) = canonicalize(&schema, draft) else {
        tc.reject();
    };
    let build = |value: &Value| jsonschema::options().with_draft(draft).build(value);
    let raw = build(&schema).expect("the schema compiles");
    let canonical = build(&emitted).expect("the canonical form compiles");
    assert_eq!(
        raw.is_valid(&instance),
        canonical.is_valid(&instance),
        "{schema} vs {emitted} on {instance}"
    );
}

// Any input reduces to `Ok(modeled)`, `Ok(Raw)`, or an error - never a panic.
#[hegel::test(test_cases = 5_000)]
fn canonicalize_never_panics(tc: TestCase) {
    let draft = draw_draft(&tc);
    let schema = if tc.draw(gs::booleans()) {
        tc.draw(json_gs::values())
    } else {
        draw_broad_schema(&tc, 3)
    };
    let _ = jsonschema::canonical::options()
        .with_draft(draft)
        .canonicalize(&schema);
}

// Divisors combined under `allOf`/`anyOf` keep validation, including on the integers where the
// arithmetic the validator picks per written form starts to disagree with exact rationals.
#[hegel::test(test_cases = 5_000)]
fn divisor_algebra_preserves_validation(tc: TestCase) {
    let draft = draw_draft(&tc);
    let count = tc.draw(gs::integers::<usize>().min_value(1).max_value(3));
    let branches: Vec<Value> = (0..count)
        .map(|_| {
            match tc.draw(gs::integers::<u8>().min_value(0).max_value(4)) {
                0 => json!({ "type": "number", "multipleOf": divisor(&tc) }),
                1 => json!({ "type": "integer", "multipleOf": divisor(&tc) }),
                2 => json!({ "multipleOf": divisor(&tc) }),
                // `const` or `enum` beside a divisor: the same arithmetic decides membership.
                3 => json!({ "const": wide_number(&tc) }),
                _ => json!({ "enum": [wide_number(&tc), tc.draw(arbitrary_scalar())] }),
            }
        })
        .collect();
    let schema = if tc.draw(gs::booleans()) {
        json!({ "allOf": branches })
    } else {
        json!({ "anyOf": branches })
    };
    let instance = if tc.draw(gs::booleans()) {
        wide_number(&tc)
    } else {
        tc.draw(arbitrary_instance())
    };
    let Some(emitted) = canonicalize(&schema, draft) else {
        tc.reject();
    };
    let build = |value: &Value| jsonschema::options().with_draft(draft).build(value);
    let raw = build(&schema).expect("the schema compiles");
    let canonical = build(&emitted).expect("the canonical form compiles");
    assert_eq!(
        raw.is_valid(&instance),
        canonical.is_valid(&instance),
        "{schema} vs {emitted} on {instance}"
    );
}

// The order divisors arrive in is not part of the schema's meaning, so it cannot change the form.
// An unsupported document is kept as written, so only modeled ones are checked.
#[hegel::test(test_cases = 5_000)]
fn divisor_order_does_not_change_the_form(tc: TestCase) {
    let draft = draw_draft(&tc);
    let count = tc.draw(gs::integers::<usize>().min_value(2).max_value(4));
    let branches: Vec<Value> = (0..count)
        .map(|_| json!({ "type": "number", "multipleOf": divisor(&tc) }))
        .collect();
    let reversed: Vec<Value> = branches.iter().rev().cloned().collect();
    let schema = json!({ "allOf": branches });
    let Ok(canonical) = jsonschema::canonical::options()
        .with_draft(draft)
        .canonicalize(&schema)
    else {
        tc.reject();
    };
    tc.assume(canonical.kind() != jsonschema::canonical::CanonicalKind::Raw);
    assert_eq!(
        Some(canonical.to_json_schema()),
        canonicalize(&json!({ "allOf": reversed }), draft),
        "{schema}"
    );
}

// A divisor every other one already covers adds nothing, so the form cannot notice it.
#[hegel::test(test_cases = 5_000)]
fn a_redundant_divisor_does_not_change_the_form(tc: TestCase) {
    let draft = draw_draft(&tc);
    let left = tc.draw(gs::integers::<u32>().min_value(1).max_value(64));
    let right = tc.draw(gs::integers::<u32>().min_value(1).max_value(64));
    let mut common = (left, right);
    while common.1 != 0 {
        common = (common.1, common.0 % common.1);
    }
    let pair = json!([
        { "type": "number", "multipleOf": left },
        { "type": "number", "multipleOf": right }
    ]);
    let with_common = json!([
        { "type": "number", "multipleOf": left },
        { "type": "number", "multipleOf": right },
        { "type": "number", "multipleOf": common.0 }
    ]);
    assert_eq!(
        canonicalize(&json!({ "allOf": pair }), draft),
        canonicalize(&json!({ "allOf": with_common }), draft),
        "gcd({left}, {right}) = {}",
        common.0
    );
}

// Syntactic rewrites that accept the same values, so the canonical forms must be IR-equal.
fn rewrite_schema(tc: &TestCase, schema: &Value) -> Value {
    let (schema, definitions) = split_root_definitions(schema);
    let rewritten = match tc.draw(gs::integers::<u8>().min_value(0).max_value(5)) {
        0 => json!({ "allOf": [schema] }),
        // The empty `allOf` branch says nothing; unlike `true` it is meta-valid in every draft.
        1 => json!({ "allOf": [schema, {}] }),
        // A union does not change when one branch appears twice.
        2 => match schema.get("anyOf").and_then(Value::as_array) {
            Some(branches) if !branches.is_empty() => {
                let mut extended = branches.clone();
                extended.push(branches[0].clone());
                let mut rewritten = schema
                    .as_object()
                    .expect("`anyOf` sits in an object")
                    .clone();
                rewritten.insert("anyOf".to_string(), Value::Array(extended));
                Value::Object(rewritten)
            }
            _ => json!({ "anyOf": [schema] }),
        },
        // A union does not change when its branches are reordered.
        3 => match schema.get("anyOf").and_then(Value::as_array) {
            Some(branches) if branches.len() >= 2 => {
                let mut rotated = branches.clone();
                rotated.rotate_left(1);
                let mut rewritten = schema
                    .as_object()
                    .expect("`anyOf` sits in an object")
                    .clone();
                rewritten.insert("anyOf".to_string(), Value::Array(rotated));
                Value::Object(rewritten)
            }
            _ => json!({ "anyOf": [schema] }),
        },
        5 => split_keywords(&schema).unwrap_or_else(|| json!({ "allOf": [schema] })),
        // A lone `type: [a, b]` accepts the same values as the union of its single-type forms.
        _ => match (
            schema.as_object(),
            schema.get("type").and_then(Value::as_array),
        ) {
            (Some(object), Some(names)) if object.len() == 1 && names.len() >= 2 => json!({
                "anyOf": names
                    .iter()
                    .map(|name| json!({ "type": name }))
                    .collect::<Vec<_>>()
            }),
            _ => split_keywords(&schema).unwrap_or_else(|| json!({ "allOf": [schema] })),
        },
    };
    attach_root_definitions(rewritten, definitions)
}

// Keywords that constrain on their own, so moving one into its own `allOf` branch accepts the same
// values. A pair that works together - `contentEncoding` with `contentMediaType`, `properties` with
// `additionalProperties` - does not belong here.
const SEPARABLE_KEYWORDS: [&str; 5] = ["type", "minLength", "maxLength", "pattern", "format"];

/// The same keywords, one per `allOf` branch, or `None` where the object holds one that reads its
/// neighbours.
fn split_keywords(schema: &Value) -> Option<Value> {
    let object = schema.as_object()?;
    if object.len() < 2
        || !object
            .keys()
            .all(|key| SEPARABLE_KEYWORDS.contains(&key.as_str()))
    {
        return None;
    }
    Some(json!({
        "allOf": object
            .iter()
            .map(|(key, value)| json!({ key.clone(): value }))
            .collect::<Vec<_>>()
    }))
}

#[hegel::test(test_cases = 5_000)]
fn equality_preserving_rewrites_converge(tc: TestCase) {
    let draft = draw_draft(&tc);
    let schema = draw_schema(&tc, 2);
    // Draft 4's metaschema rejects boolean subschemas, so a wrap of a boolean root is not a
    // meta-valid document there.
    tc.assume(schema.is_object() && !names_document_root(&schema));
    let rewritten = rewrite_schema(&tc, &schema);
    let Ok(original) = jsonschema::canonical::options()
        .with_draft(draft)
        .canonicalize(&schema)
    else {
        tc.reject();
    };
    // A raw document round-trips verbatim, so a wrapper changes it by construction.
    tc.assume(!matches!(original.view(), CanonicalView::Raw(_)));
    let converged = jsonschema::canonical::options()
        .with_draft(draft)
        .canonicalize(&rewritten)
        .expect("a rewrite of a canonicalizable schema canonicalizes");
    assert_eq!(
        original, converged,
        "schema = {schema}\n  rewritten = {rewritten}"
    );
}

// The canonical negation rejects exactly what the runtime validator accepts. A raw result
// round-trips the document verbatim and is not checked.
#[hegel::test(test_cases = 5_000)]
fn negation_negations_the_validator_verdict(tc: TestCase) {
    let draft = draw_draft(&tc);
    let validate_formats = tc.draw(gs::booleans());
    let schema = draw_schema(&tc, 2);
    tc.assume(!names_document_root(&schema));
    let (schema_body, definitions) = split_root_definitions(&schema);
    let negated = attach_root_definitions(json!({ "not": schema_body }), definitions);
    let Some(emitted) = canonicalize_with_formats(&negated, draft, validate_formats) else {
        tc.reject();
    };
    tc.assume(emitted != negated);
    // Random instances almost never land on a window's limit, so half the draws reuse a numeric
    // literal from the schema itself - the boundary is where a flipped inclusivity hides.
    let literals = numeric_literals(&schema);
    let instance = if !literals.is_empty() && tc.draw(gs::booleans()) {
        tc.draw(gs::sampled_from(literals))
    } else {
        tc.draw(arbitrary_instance())
    };
    let build = |value: &Value| {
        jsonschema::options()
            .with_draft(draft)
            .should_validate_formats(validate_formats)
            .build(value)
    };
    let raw = build(&schema).expect("the schema compiles");
    let canonical = build(&emitted).expect("the canonical form compiles");
    assert_eq!(
        raw.is_valid(&instance),
        !canonical.is_valid(&instance),
        "schema = {schema}\n  negation = {emitted}\n  instance = {instance}"
    );
}

fn numeric_literals(schema: &Value) -> Vec<Value> {
    match schema {
        Value::Number(_) => vec![schema.clone()],
        Value::Array(items) => items.iter().flat_map(numeric_literals).collect(),
        Value::Object(map) => map.values().flat_map(numeric_literals).collect(),
        Value::Null | Value::Bool(_) | Value::String(_) => Vec::new(),
    }
}

#[derive(Clone, Copy, Debug)]
enum Link {
    /// Consumes structure: the reference sits under a required property.
    RequiredProperty,
    /// Consumes structure: the reference sits under `items` beside a non-zero `minItems`.
    Item,
    /// Consumes structure: the reference sits under an optional property.
    OptionalProperty,
    /// Consumes structure: the reference sits under `contains`.
    Contains,
    /// Consumes structure: the reference sits under `propertyNames` beside `minProperties`.
    PropertyName,
    /// Consumes nothing: the reference sits beside a type constraint in an `allOf`.
    InPlace,
    /// Consumes nothing, and one branch terminates: an `anyOf` needs both branches to fail.
    InPlaceBranch,
    /// Two consuming edges from one body.
    TwoRequired,
    /// Two consuming edges, both required by `minItems`.
    PrefixPair,
    /// One in-place edge and one consuming edge from the same body.
    MixedPosition,
    /// Two in-place edges under `oneOf`.
    OneOfPair,
    /// An in-place branch beside a consuming one, under `anyOf`.
    AnyOfMixed,
    /// A consuming edge beside an in-place one, under `allOf`.
    ContainsMixed,
    /// Terminates the ring.
    Base,
    /// A bare reference, with no assertion at all.
    Bare,
    /// Two bare references under `allOf`, with no assertion at all.
    BareAllOf,
    /// Two bare references under `anyOf`, with no assertion at all.
    BareAnyOf,
}

/// Links that always consume structure, so every cycle they build is well founded.
const WELL_FOUNDED_LINKS: &[Link] = &[
    Link::RequiredProperty,
    Link::Item,
    Link::OptionalProperty,
    Link::Contains,
    Link::PropertyName,
    Link::TwoRequired,
    Link::PrefixPair,
    Link::Base,
];

/// Links that consume a *required* piece of the instance: satisfying one needs a strictly smaller
/// value satisfying its target. A ring built from these alone descends forever.
const MANDATORY_LINKS: &[Link] = &[
    Link::RequiredProperty,
    Link::Item,
    Link::Contains,
    Link::PropertyName,
    Link::TwoRequired,
    Link::PrefixPair,
];

/// Links with no assertion, so a ring built from these alone constrains nothing.
const BARE_LINKS: &[Link] = &[Link::Bare, Link::BareAllOf, Link::BareAnyOf];

const ALL_LINKS: &[Link] = &[
    Link::RequiredProperty,
    Link::Item,
    Link::OptionalProperty,
    Link::Contains,
    Link::PropertyName,
    Link::InPlace,
    Link::InPlaceBranch,
    Link::TwoRequired,
    Link::PrefixPair,
    Link::MixedPosition,
    Link::OneOfPair,
    Link::AnyOfMixed,
    Link::ContainsMixed,
    Link::Base,
    Link::Bare,
    Link::BareAllOf,
    Link::BareAnyOf,
];

/// A definition body reaching `next`, or `second` too when the arm takes two targets.
fn definition_body(link: Link, next: &str, second: &str) -> Value {
    match link {
        Link::RequiredProperty => {
            json!({"type": "object", "required": ["x"], "properties": {"x": {"$ref": next}}})
        }
        Link::Item => json!({"type": "array", "minItems": 1, "items": {"$ref": next}}),
        Link::OptionalProperty => json!({"type": "object", "properties": {"x": {"$ref": next}}}),
        Link::Contains => json!({"type": "array", "contains": {"$ref": next}}),
        Link::PropertyName => {
            json!({"type": "object", "minProperties": 1, "propertyNames": {"$ref": next}})
        }
        Link::Bare => json!({"$ref": next}),
        Link::BareAllOf => json!({"allOf": [{"$ref": next}, {"$ref": second}]}),
        Link::BareAnyOf => json!({"anyOf": [{"$ref": next}, {"$ref": second}]}),
        Link::InPlace => json!({"allOf": [{"$ref": next}, {"type": "integer"}]}),
        Link::InPlaceBranch => json!({"anyOf": [{"$ref": next}, {"type": "integer"}]}),
        // Two outgoing references, which one target per body cannot produce. The check that a
        // cycle consumes structure needs them for two shapes: a member on both an in-place and a
        // consuming edge, and a cycle that only closes through a definition outside it.
        Link::TwoRequired => json!({"type": "object", "required": ["x", "y"], "properties": {
            "x": {"$ref": next}, "y": {"$ref": second}
        }}),
        Link::PrefixPair => json!({"type": "array", "minItems": 2, "prefixItems": [
            {"$ref": next}, {"$ref": second}
        ]}),
        Link::MixedPosition => json!({"allOf": [
            {"$ref": next},
            {"type": "object", "required": ["x"], "properties": {"x": {"$ref": second}}}
        ]}),
        Link::AnyOfMixed => json!({"anyOf": [
            {"$ref": next},
            {"type": "object", "required": ["x"], "properties": {"x": {"$ref": second}}}
        ]}),
        Link::ContainsMixed => json!({"allOf": [
            {"type": "array", "contains": {"$ref": next}},
            {"$ref": second}
        ]}),
        Link::OneOfPair => json!({"oneOf": [{"$ref": next}, {"$ref": second}]}),
        Link::Base => json!({"type": "integer"}),
    }
}

/// A graph of definitions, each reaching one or two others by index.
///
/// Every target lands on the root or a definition, so the whole document is closed under the
/// reference edges and `links` alone decides what the ring asserts. [`WELL_FOUNDED_LINKS`] is the
/// set the validator can serve as a reference for: on an ill-founded cycle its own recursion guard
/// depends on how the schema is written - reordering two `oneOf` branches flips its verdict with no
/// canonicalization involved.
#[hegel::composite]
fn definition_graph(tc: &TestCase, links: &'static [Link]) -> Value {
    let size = tc.draw(gs::integers::<usize>().min_value(1).max_value(5));
    let target = |tc: &TestCase| {
        let index = tc.draw(gs::integers::<usize>().min_value(0).max_value(size));
        if index == size {
            "#".to_string()
        } else {
            format!("#/$defs/d{index}")
        }
    };
    let body = |tc: &TestCase| {
        let link = tc.draw(gs::sampled_from(links.to_vec()).print_as_debug());
        definition_body(link, &target(tc), &target(tc))
    };
    let mut definitions = serde_json::Map::new();
    for index in 0..size {
        definitions.insert(format!("d{index}"), body(tc));
    }
    let mut root = body(tc)
        .as_object()
        .expect("a link body is an object")
        .clone();
    root.insert("$defs".into(), Value::Object(definitions));
    Value::Object(root)
}

fn emptiness_candidates() -> Vec<Value> {
    vec![
        json!(null),
        json!(true),
        json!(1),
        json!("x"),
        json!([]),
        json!([1]),
        json!([[1]]),
        json!([{}]),
        json!({}),
        json!({"x": {}}),
        json!({"x": 1}),
        json!({"x": {"x": 1}}),
        json!({"x": []}),
    ]
}

// Canonicalizing a recursive definition ring keeps what it accepts.
#[hegel::test(test_cases = 5_000)]
fn recursive_reference_form_preserves_validation(tc: TestCase) {
    let schema = tc.draw(definition_graph(WELL_FOUNDED_LINKS));
    let emitted = canonicalize(&schema, Draft::Draft202012)
        .unwrap_or_else(|| panic!("a definition ring canonicalizes: {schema}"));
    let build = |value: &Value| {
        jsonschema::options()
            .with_draft(Draft::Draft202012)
            .build(value)
            .unwrap_or_else(|error| panic!("a definition ring builds: {error}\n  {value}"))
    };
    let (raw, canonical) = (build(&schema), build(&emitted));
    for instance in emptiness_candidates() {
        assert_eq!(
            raw.is_valid(&instance),
            canonical.is_valid(&instance),
            "{schema} vs {emitted} on {instance}"
        );
    }
}

#[hegel::test(test_cases = 5_000)]
fn unsatisfiable_recursive_reference_rejects_every_candidate(tc: TestCase) {
    let schema = tc.draw(definition_graph(WELL_FOUNDED_LINKS));
    let canonical = jsonschema::canonical::options()
        .with_draft(Draft::Draft202012)
        .canonicalize(&schema)
        .unwrap_or_else(|error| panic!("a definition ring canonicalizes: {error}\n  {schema}"));
    tc.assume(canonical.satisfiability() == Satisfiability::No);
    let validator = jsonschema::options()
        .with_draft(Draft::Draft202012)
        .build(&schema)
        .unwrap_or_else(|error| panic!("a definition ring builds: {error}\n  {schema}"));
    for instance in emptiness_candidates() {
        assert!(
            !validator.is_valid(&instance),
            "declared unsatisfiable but the validator accepts {instance}\n  schema = {schema}"
        );
    }
}

// Satisfying a mandatory link needs a strictly smaller value satisfying its target, and every
// target lands back inside the ring, so a value satisfying any member would contain an infinite
// descending chain of sub-values. JSON values are finite, so no member accepts anything - the
// unsatisfiability is a theorem of the construction rather than a verdict to be read off.
#[hegel::test(test_cases = 5_000)]
fn a_mandatory_reference_ring_accepts_nothing(tc: TestCase) {
    let schema = tc.draw(definition_graph(MANDATORY_LINKS));
    let canonical = jsonschema::canonical::options()
        .with_draft(Draft::Draft202012)
        .canonicalize(&schema)
        .unwrap_or_else(|error| panic!("a definition ring canonicalizes: {error}\n  {schema}"));
    assert_eq!(
        canonical.satisfiability(),
        Satisfiability::No,
        "a ring of required sub-values accepts nothing, but the canonical form is {}\n  schema = {schema}",
        canonical.to_json_schema()
    );
}

// A ring of bare references asserts nothing anywhere, so every value walks it forever without ever
// hitting a constraint that could reject it. Its canonical form is `true`.
#[hegel::test(test_cases = 5_000)]
fn a_bare_reference_ring_accepts_everything(tc: TestCase) {
    let schema = tc.draw(definition_graph(BARE_LINKS));
    let canonical = jsonschema::canonical::options()
        .with_draft(Draft::Draft202012)
        .canonicalize(&schema)
        .unwrap_or_else(|error| panic!("a definition ring canonicalizes: {error}\n  {schema}"));
    assert_eq!(
        canonical.view(),
        CanonicalView::True,
        "a ring with no assertion accepts every value\n  schema = {schema}"
    );
}

#[hegel::test(test_cases = 30_000)]
fn recursive_reference_form_is_idempotent(tc: TestCase) {
    let schema = tc.draw(definition_graph(ALL_LINKS));
    let once = canonicalize(&schema, Draft::Draft202012)
        .unwrap_or_else(|| panic!("a definition ring canonicalizes: {schema}"));
    let twice = canonicalize(&once, Draft::Draft202012)
        .unwrap_or_else(|| panic!("a canonical form re-canonicalizes: {once}"));
    assert_eq!(once, twice, "schema = {schema}");
}

// Composed expressions act on the values their operands accept, whatever the grouping: an
// intermediate result re-enters the algebra as an operand, where a dispatch written per ordered
// pair must not let the association or the written form decide the result.
#[hegel::test(test_cases = 5_000)]
fn composed_set_operations_agree_with_the_values_their_operands_accept(tc: TestCase) {
    let draft = draw_draft(&tc);
    let sources = [
        draw_schema(&tc, 2),
        draw_schema(&tc, 2),
        draw_schema(&tc, 2),
    ];
    let instance = tc.draw(arbitrary_instance());
    let canonicalize = |value: &Value| {
        jsonschema::canonical::options()
            .with_draft(draft)
            .canonicalize(value)
    };
    let build = |value: &Value| jsonschema::options().with_draft(draft).build(value);
    let mut operands = Vec::new();
    let mut accepted = Vec::new();
    for source in &sources {
        let Ok(operand) = canonicalize(source) else {
            tc.reject();
        };
        let validator = build(source).expect("the schema compiles");
        accepted.push(validator.is_valid(&instance));
        operands.push(operand);
    }
    let (a, b, c) = (&operands[0], &operands[1], &operands[2]);
    let (in_a, in_b, in_c) = (accepted[0], accepted[1], accepted[2]);
    let pair = |left: Result<CanonicalSchema, _>,
                op: fn(
        &CanonicalSchema,
        &CanonicalSchema,
    )
        -> Result<CanonicalSchema, jsonschema::canonical::CanonicalizationError>,
                right: &CanonicalSchema| { left.and_then(|left| op(&left, right)) };
    let expressions = [
        (
            "(a & b) & c",
            pair(a.intersect(b), CanonicalSchema::intersect, c),
            in_a && in_b && in_c,
        ),
        (
            "a & (b & c)",
            pair(b.intersect(c), CanonicalSchema::intersect, a),
            in_a && in_b && in_c,
        ),
        (
            "(a | b) | c",
            pair(a.union(b), CanonicalSchema::union, c),
            in_a || in_b || in_c,
        ),
        (
            "a | (b | c)",
            pair(b.union(c), CanonicalSchema::union, a),
            in_a || in_b || in_c,
        ),
        (
            "a & (b | c)",
            pair(b.union(c), CanonicalSchema::intersect, a),
            in_a && (in_b || in_c),
        ),
        (
            "(a | b) \\ c",
            pair(a.union(b), CanonicalSchema::subtract, c),
            (in_a || in_b) && !in_c,
        ),
        (
            "(a \\ b) \\ c",
            pair(a.subtract(b), CanonicalSchema::subtract, c),
            in_a && !in_b && !in_c,
        ),
        (
            "a & !b",
            pair(b.negate(), CanonicalSchema::intersect, a),
            in_a && !in_b,
        ),
        (
            "a | (a & b)",
            pair(a.intersect(b), CanonicalSchema::union, a),
            in_a,
        ),
    ];
    for (law, result, expected) in expressions {
        let Ok(result) = result else {
            continue;
        };
        let emitted = result.to_json_schema();
        let context = || {
            format!(
                "\n  a = {}\n  b = {}\n  c = {}\n  {law} = {emitted}\n  instance = {instance}",
                sources[0], sources[1], sources[2]
            )
        };
        if result.satisfiability() == Satisfiability::No {
            assert!(
                !expected,
                "`{law}` became empty over an instance it accepts{}",
                context()
            );
        }
        let Ok(validator) = build(&emitted) else {
            continue;
        };
        assert_eq!(
            expected,
            validator.is_valid(&instance),
            "`{law}` disagrees{}",
            context()
        );
    }
}

fn instance_pool() -> Vec<Value> {
    vec![
        json!(null),
        json!(true),
        json!(false),
        json!(0),
        json!(1),
        json!(-2),
        json!(1.5),
        json!(2.0),
        json!(""),
        json!("a"),
        json!("ab"),
        json!("b"),
        json!("xb"),
        json!("aab"),
        json!([]),
        json!([1]),
        json!([1, 1]),
        json!([1, "a"]),
        json!([[1]]),
        json!({}),
        json!({"a": 1}),
        json!({"ab": 1}),
        json!({"b": 1}),
        json!({"x": 1}),
        json!({"xb": 1}),
        json!({"a": "a"}),
        json!({"a": {}}),
        json!({"a": {"b": 1}}),
        json!({"a": 1, "b": 1}),
        json!({"a": 1, "ab": 1, "b": 1, "x": 1}),
        json!({"xb": {"a": 1}}),
        json!({"x": {"ab": 1}}),
    ]
}

// The same laws as the drawn-instance property, but read over a fixed pool: one drawn instance
// separates two forms only where it happens to fall between them.
#[hegel::test(test_cases = 5_000)]
fn set_operations_agree_with_their_operands_over_a_pool(tc: TestCase) {
    let draft = draw_draft(&tc);
    let left_source = draw_schema(&tc, 2);
    let right_source = draw_schema(&tc, 2);
    let canonicalize = |value: &Value| {
        jsonschema::canonical::options()
            .with_draft(draft)
            .canonicalize(value)
    };
    let build = |value: &Value| jsonschema::options().with_draft(draft).build(value);
    let (Ok(left), Ok(right)) = (canonicalize(&left_source), canonicalize(&right_source)) else {
        tc.reject();
    };
    let left_validator = build(&left_source).expect("the schema compiles");
    let right_validator = build(&right_source).expect("the schema compiles");
    let pool = instance_pool();
    let verdicts: Vec<(bool, bool)> = pool
        .iter()
        .map(|instance| {
            (
                left_validator.is_valid(instance),
                right_validator.is_valid(instance),
            )
        })
        .collect();
    for (name, result, expected) in [
        (
            "union",
            left.union(&right),
            (|a: bool, b: bool| a || b) as fn(bool, bool) -> bool,
        ),
        ("intersection", left.intersect(&right), |a, b| a && b),
        ("difference", left.subtract(&right), |a, b| a && !b),
    ] {
        let Ok(result) = result else {
            continue;
        };
        let emitted = result.to_json_schema();
        let empty = result.satisfiability() == Satisfiability::No;
        let Ok(validator) = build(&emitted) else {
            continue;
        };
        for (instance, (in_left, in_right)) in pool.iter().zip(&verdicts) {
            let want = expected(*in_left, *in_right);
            assert_eq!(
                want,
                validator.is_valid(instance),
                "the {name} disagrees\n  left = {left_source}\n  right = {right_source}\n  {name} = {emitted}\n  instance = {instance}"
            );
            assert!(
                !(empty && want),
                "the {name} became empty over an instance it accepts\n  left = {left_source}\n  right = {right_source}\n  instance = {instance}"
            );
        }
    }
    if let Ok(negated) = left.negate() {
        let emitted = negated.to_json_schema();
        if let Ok(validator) = build(&emitted) {
            for (instance, (in_left, _)) in pool.iter().zip(&verdicts) {
                assert_eq!(
                    !*in_left,
                    validator.is_valid(instance),
                    "the negation disagrees\n  left = {left_source}\n  negation = {emitted}\n  instance = {instance}"
                );
            }
        }
    }
    if let Ok(Containment::Yes) = left.covers(&right) {
        for (instance, (in_left, in_right)) in pool.iter().zip(&verdicts) {
            assert!(
                !in_right || *in_left,
                "covers said yes\n  left = {left_source}\n  right = {right_source}\n  instance = {instance}"
            );
        }
    }
}

/// One chained expression: how it is written, what the algebra returned, and the values it takes.
type Chain = (
    &'static str,
    Result<CanonicalSchema, jsonschema::canonical::CanonicalizationError>,
    fn(bool, bool, bool) -> bool,
);

// Chaining across three versions of one document renames a second time, over keys an earlier round
// already renamed and roots an earlier round already redirected. Whatever a chain decides holds on
// every value.
#[hegel::test(test_cases = 5_000)]
fn chained_set_operations_over_disagreeing_documents_decide_or_decline(tc: TestCase) {
    let draft = draw_draft(&tc);
    let body = match draw_schema_node(&tc, 2) {
        object @ Value::Object(_) => object,
        other => json!({ "allOf": [other] }),
    };
    let body = if tc.draw(gs::booleans()) {
        json!({"type": "object", "allOf": [body], "properties": {"self": {"$ref": "#"}}})
    } else {
        body
    };
    let document = |defs: Value| {
        let mut schema = body.clone();
        schema
            .as_object_mut()
            .expect("the body was wrapped into an object")
            .insert("$defs".into(), defs);
        schema
    };
    let sources = [
        document(shared_defs()),
        document(edited_defs(&tc, draw_leaf(&tc))),
        document(edited_defs(&tc, draw_leaf(&tc))),
    ];
    let canonicalize = |value: &Value| {
        jsonschema::canonical::options()
            .with_draft(draft)
            .canonicalize(value)
    };
    let build = |value: &Value| jsonschema::options().with_draft(draft).build(value);
    let mut operands = Vec::new();
    for source in &sources {
        let Ok(document) = canonicalize(source) else {
            tc.reject();
        };
        // The metaschemas before 2019-09 do not look inside `$defs`, so a definition invalid for the draft
        // shows only when the document compiles.
        tc.assume(build(source).is_ok());
        operands.push(draw_operand(&tc, &document));
    }
    let pool = instance_pool();
    let mut verdicts = Vec::new();
    for operand in &operands {
        // A handle on a target describes that target, so the validator is built from what it
        // emits rather than from the document it came out of.
        let validator = build(&operand.to_json_schema()).expect("the canonical form compiles");
        verdicts.push(
            pool.iter()
                .map(|instance| validator.is_valid(instance))
                .collect::<Vec<bool>>(),
        );
    }
    let (a, b, c) = (&operands[0], &operands[1], &operands[2]);
    let chains: [Chain; 5] = [
        (
            "(a | b) & c",
            a.union(b).and_then(|left| left.intersect(c)),
            |a, b, c| (a || b) && c,
        ),
        (
            "(a & b) | c",
            a.intersect(b).and_then(|left| left.union(c)),
            |a, b, c| (a && b) || c,
        ),
        (
            "(a \\ b) \\ c",
            a.subtract(b).and_then(|left| left.subtract(c)),
            |a, b, c| a && !b && !c,
        ),
        (
            "a & (b | c)",
            b.union(c).and_then(|left| left.intersect(a)),
            |a, b, c| a && (b || c),
        ),
        (
            "(a | b) \\ c",
            a.union(b).and_then(|left| left.subtract(c)),
            |a, b, c| (a || b) && !c,
        ),
    ];
    for (chain, result, expected) in chains {
        let Ok(result) = result else {
            continue;
        };
        let emitted = result.to_json_schema();
        let empty = result.satisfiability() == Satisfiability::No;
        let Ok(validator) = build(&emitted) else {
            continue;
        };
        for (index, instance) in pool.iter().enumerate() {
            let want = expected(verdicts[0][index], verdicts[1][index], verdicts[2][index]);
            assert_eq!(
                want,
                validator.is_valid(instance),
                "`{chain}` disagrees\n  a = {}\n  b = {}\n  c = {}\n  {chain} = {emitted}\n  instance = {instance}",
                a.to_json_schema(),
                b.to_json_schema(),
                c.to_json_schema()
            );
            assert!(
                !(empty && want),
                "`{chain}` became empty over an instance it accepts\n  a = {}\n  b = {}\n  c = {}\n  instance = {instance}",
                a.to_json_schema(),
                b.to_json_schema(),
                c.to_json_schema()
            );
        }
    }
}

// A value drawn from the canonical form is accepted by the original schema: anything else is a
// widened keyword.
#[hegel::test(test_cases = 5_000)]
fn drawn_instances_are_accepted_by_the_original(tc: TestCase) {
    let draft = draw_draft(&tc);
    let validate_formats = tc.draw(gs::booleans());
    let schema = draw_schema(&tc, 3);
    let Ok(canonical) = jsonschema::canonical::options()
        .with_draft(draft)
        .should_validate_formats(validate_formats)
        .canonicalize(&schema)
    else {
        tc.reject();
    };
    let emitted = canonical.to_json_schema();
    let build = |value: &Value| {
        jsonschema::options()
            .with_draft(draft)
            .should_validate_formats(validate_formats)
            .build(value)
    };
    let raw = build(&schema).expect("the schema compiles");
    let modeled = build(&emitted).expect("the canonical form compiles");
    let Some(instance) = draw_valid_instance(&tc, &canonical, &modeled) else {
        tc.reject();
    };
    assert!(
        raw.is_valid(&instance),
        "{schema} vs {emitted} on {instance}"
    );
}

struct MetaHarness {
    draft: Draft,
    dialect: &'static str,
    canonical: CanonicalSchema,
    validator: jsonschema::Validator,
}

// The drafts whose metaschema the canonicalizer models as a single self-contained document.
fn metaschema_harnesses() -> &'static [MetaHarness] {
    static HARNESSES: std::sync::OnceLock<Vec<MetaHarness>> = std::sync::OnceLock::new();
    HARNESSES.get_or_init(|| {
        [
            (
                Draft::Draft4,
                "http://json-schema.org/draft-04/schema#",
                include_str!("../metaschemas/draft4.json"),
            ),
            (
                Draft::Draft6,
                "http://json-schema.org/draft-06/schema#",
                include_str!("../metaschemas/draft6.json"),
            ),
            (
                Draft::Draft7,
                "http://json-schema.org/draft-07/schema#",
                include_str!("../metaschemas/draft7.json"),
            ),
            (
                Draft::Draft201909,
                "https://json-schema.org/draft/2019-09/schema",
                include_str!("../../jsonschema-referencing/metaschemas/draft2019-09/schema.json"),
            ),
            (
                Draft::Draft202012,
                "https://json-schema.org/draft/2020-12/schema",
                include_str!("../../jsonschema-referencing/metaschemas/draft2020-12/schema.json"),
            ),
        ]
        .into_iter()
        .map(|(draft, dialect, source)| {
            let meta: Value = serde_json::from_str(source).expect("valid metaschema JSON");
            let canonical = jsonschema::canonical::options()
                .with_draft(draft)
                .canonicalize(&meta)
                .expect("the metaschema canonicalizes");
            let validator = jsonschema::options()
                .with_draft(draft)
                .build(&canonical.to_json_schema())
                .expect("the canonical metaschema compiles");
            MetaHarness {
                draft,
                dialect,
                canonical,
                validator,
            }
        })
        .collect()
    })
}

// A schema drawn from the metaschema is meta-valid by construction: the real metaschema must
// agree, compiling must not panic, and where it compiles and canonicalizes, the canonical form
// must compile under its own dialect stamp, re-canonicalize to itself, cover itself under the
// algebra, and agree with the original.
#[hegel::test(test_cases = 2_000)]
fn metaschema_drawn_schemas_compile(tc: TestCase) {
    let index = tc.draw(
        gs::integers::<usize>()
            .min_value(0)
            .max_value(metaschema_harnesses().len() - 1),
    );
    let harness = &metaschema_harnesses()[index];
    let Some(mut schema) = draw_valid_instance(&tc, &harness.canonical, &harness.validator) else {
        tc.reject();
    };
    if let Some(map) = schema.as_object_mut() {
        // A drawn dialect or base-URI declaration moves compilation away from the drawn draft.
        map.remove("$schema");
        map.remove("id");
        map.remove("$id");
        // Stamped with the draft it was drawn under, the schema is checked against the real
        // metaschema.
        let mut stamped = map.clone();
        stamped.insert("$schema".into(), json!(harness.dialect));
        let stamped = Value::Object(stamped);
        assert!(
            jsonschema::meta::options().is_valid(&stamped),
            "drawn schema is not meta-valid: {stamped}"
        );
    }
    let build = |value: &Value| jsonschema::options().with_draft(harness.draft).build(value);
    // The metaschema does not rule out an unresolvable `$ref` or an invalid `pattern`, so
    // refusing to compile is allowed; panicking is not.
    let Ok(raw) = build(&schema) else {
        return;
    };
    let Ok(canonical) = jsonschema::canonical::options()
        .with_draft(harness.draft)
        .canonicalize(&schema)
    else {
        return;
    };
    let emitted = canonical.to_json_schema();
    let modeled = build(&emitted).unwrap_or_else(|error| {
        panic!("canonical form does not compile: {error}\n{schema} vs {emitted}")
    });
    // The emitted `$schema` stamp alone must lead detection to the same dialect. A `Raw`
    // document round-trips verbatim without one, and a boolean form cannot hold one.
    let restamped = if emitted.get("$schema").is_some() {
        Some(jsonschema::validator_for(&emitted).unwrap_or_else(|error| {
            panic!(
                "canonical form does not compile under its own stamp: {error}\n{schema} vs {emitted}"
            )
        }))
    } else {
        None
    };
    let twice = jsonschema::canonical::options()
        .with_draft(harness.draft)
        .canonicalize(&emitted)
        .unwrap_or_else(|error| {
            panic!("canonical form does not re-canonicalize: {error}\n{schema} vs {emitted}")
        });
    assert_eq!(
        twice.to_json_schema(),
        emitted,
        "not idempotent for {schema}"
    );
    if let Ok(intersection) = canonical.intersect(&canonical) {
        assert_eq!(
            intersection.to_json_schema(),
            emitted,
            "self-intersection changed the form of {schema}"
        );
    }
    if let Ok(union) = canonical.union(&canonical) {
        assert_eq!(
            union.to_json_schema(),
            emitted,
            "self-union changed the form of {schema}"
        );
    }
    let mut values = vec![tc.draw(arbitrary_instance())];
    if let Some(directed) = draw_valid_instance(&tc, &canonical, &modeled) {
        assert!(
            raw.is_valid(&directed),
            "{schema} vs {emitted} on {directed}"
        );
        values.push(directed);
    }
    for value in &values {
        let verdict = raw.is_valid(value);
        assert_eq!(
            verdict,
            modeled.is_valid(value),
            "{schema} vs {emitted} on {value}"
        );
        if let Some(restamped) = &restamped {
            assert_eq!(
                verdict,
                restamped.is_valid(value),
                "dialect stamp disagrees: {schema} vs {emitted} on {value}"
            );
        }
    }
}

// Rows the generator must deliver a value for. A row with `reaches` must also land a value the
// predicate accepts within the attempt budget.
struct ReachCase {
    source: &'static str,
    reaches: Option<fn(&Value) -> bool>,
}

const REACH_CASES: &[ReachCase] = &[
    ReachCase {
        source: r#"{"type":"integer","multipleOf":1.5,"minimum":1,"maximum":5}"#,
        reaches: None,
    },
    ReachCase {
        source: r#"{"allOf":[{"type":"number","multipleOf":2},{"multipleOf":3}],"minimum":1,"maximum":20}"#,
        reaches: None,
    },
    ReachCase {
        source: r#"{"type":"string","contentEncoding":"base64","minLength":8}"#,
        reaches: None,
    },
    ReachCase {
        source: r#"{"type":"string","contentMediaType":"application/json","minLength":6}"#,
        reaches: None,
    },
    ReachCase {
        source: r#"{"type":"string","contentEncoding":"base64","contentMediaType":"application/json","minLength":8}"#,
        reaches: None,
    },
    ReachCase {
        source: r#"{"type":"object","not":{"propertyNames":{"pattern":"^a"}}}"#,
        reaches: None,
    },
    ReachCase {
        source: r#"{"type":"object","not":{"additionalProperties":{"type":"integer"}}}"#,
        reaches: None,
    },
    ReachCase {
        source: r#"{"type":"integer","maximum":-100}"#,
        reaches: None,
    },
    ReachCase {
        source: r#"{"type":"integer","minimum":1,"multipleOf":10.5}"#,
        reaches: None,
    },
    ReachCase {
        source: r#"{"type":"number","maximum":-100.5}"#,
        reaches: None,
    },
    ReachCase {
        source: r#"{"type":"array","maxItems":2,"not":{"uniqueItems":true}}"#,
        reaches: None,
    },
    ReachCase {
        source: r#"{"type":"array","prefixItems":[{"type":"integer"},{"type":"string","minLength":99999}]}"#,
        reaches: None,
    },
    ReachCase {
        source: r#"{"type":"array","prefixItems":[{"type":"integer"}],"maxItems":1,"contains":{"const":5}}"#,
        reaches: None,
    },
    ReachCase {
        source: r#"{"type":"object","propertyNames":{"enum":["ab","cd"]}}"#,
        reaches: Some(|value| value.as_object().is_some_and(|object| !object.is_empty())),
    },
];

#[hegel::test(test_cases = 600)]
fn drawn_instances_reach_modeled_leaves(tc: TestCase) {
    let index = tc.draw(
        gs::integers::<usize>()
            .min_value(0)
            .max_value(REACH_CASES.len() - 1),
    );
    let case = &REACH_CASES[index];
    let schema: Value = serde_json::from_str(case.source).expect("valid row");
    let canonical = jsonschema::canonical::options()
        .with_draft(Draft::Draft7)
        .canonicalize(&schema)
        .expect("row canonicalizes");
    let modeled = jsonschema::options()
        .with_draft(Draft::Draft7)
        .build(&canonical.to_json_schema())
        .expect("canonical form compiles");
    let raw = jsonschema::options()
        .with_draft(Draft::Draft7)
        .build(&schema)
        .expect("row compiles");
    let Some(instance) = draw_valid_instance(&tc, &canonical, &modeled) else {
        panic!("no value delivered for {}", case.source);
    };
    assert!(
        raw.is_valid(&instance),
        "{} rejected {instance}",
        case.source
    );
    if let Some(reaches) = case.reaches {
        for _ in 0..32 {
            let Some(candidate) = draw_valid_instance(&tc, &canonical, &modeled) else {
                continue;
            };
            assert!(
                raw.is_valid(&candidate),
                "{} rejected {candidate}",
                case.source
            );
            if reaches(&candidate) {
                return;
            }
        }
        panic!(
            "no delivered value reaches the predicate for {}",
            case.source
        );
    }
}

// A window that no float draw can satisfy declines instead of failing the draw engine.
#[hegel::test(test_cases = 50)]
fn drawn_instances_decline_empty_float_windows(tc: TestCase) {
    let schema = json!({"type": "number", "exclusiveMinimum": 0.0, "exclusiveMaximum": 5e-324});
    let canonical = jsonschema::canonical::options()
        .with_draft(Draft::Draft7)
        .canonicalize(&schema)
        .expect("the schema canonicalizes");
    let modeled = jsonschema::options()
        .with_draft(Draft::Draft7)
        .build(&canonical.to_json_schema())
        .expect("the canonical form compiles");
    let _ = draw_valid_instance(&tc, &canonical, &modeled);
}

// The four validation modes agree on every value; a directed draw is a value the schema accepts,
// where a mode that diverges on satisfied structure would otherwise go unprobed.
#[hegel::test(test_cases = 3_000)]
fn validation_modes_agree_on_drawn_instances(tc: TestCase) {
    let draft = draw_draft(&tc);
    let schema = draw_schema(&tc, 3);
    let Ok(canonical) = jsonschema::canonical::options()
        .with_draft(draft)
        .canonicalize(&schema)
    else {
        tc.reject();
    };
    let build = |value: &Value| jsonschema::options().with_draft(draft).build(value);
    let raw = build(&schema).expect("the schema compiles");
    let modeled = build(&canonical.to_json_schema()).expect("the canonical form compiles");
    let mut values = vec![tc.draw(arbitrary_instance())];
    if let Some(directed) = draw_valid_instance(&tc, &canonical, &modeled) {
        values.push(directed);
    }
    for value in &values {
        let valid = raw.is_valid(value);
        assert_eq!(valid, raw.validate(value).is_ok(), "{schema} on {value}");
        assert_eq!(
            valid,
            raw.iter_errors(value).next().is_none(),
            "{schema} on {value}"
        );
        assert_eq!(
            valid,
            raw.evaluate(value).flag().valid,
            "{schema} on {value}"
        );
    }
}

// Draws from an algebra result land in the operand combination it names, and operand draws land
// in the result exactly when the combination accepts them - both directions over values the fixed
// instance pool never reaches.
#[hegel::test(test_cases = 3_000)]
fn algebra_results_agree_with_drawn_instances(tc: TestCase) {
    let draft = draw_draft(&tc);
    let left_source = draw_schema(&tc, 2);
    let right_source = draw_schema(&tc, 2);
    let canonicalize = |value: &Value| {
        jsonschema::canonical::options()
            .with_draft(draft)
            .canonicalize(value)
    };
    let (Ok(left), Ok(right)) = (canonicalize(&left_source), canonicalize(&right_source)) else {
        tc.reject();
    };
    let build = |value: &Value| jsonschema::options().with_draft(draft).build(value);
    let left_validator = build(&left.to_json_schema()).expect("the canonical form compiles");
    let right_validator = build(&right.to_json_schema()).expect("the canonical form compiles");
    let operation = tc.draw(gs::integers::<u8>().min_value(0).max_value(4));
    let (result, expected): (_, fn(bool, bool) -> bool) = match operation {
        0 => (
            left.intersect(&right),
            (|in_left, in_right| in_left && in_right) as fn(bool, bool) -> bool,
        ),
        1 => (left.union(&right), |in_left, in_right| in_left || in_right),
        2 => (left.subtract(&right), |in_left, in_right| {
            in_left && !in_right
        }),
        3 => (left.negate(), |in_left, _| !in_left),
        _ => {
            // `covers` saying yes promises every value of the right operand to the left one.
            if let Ok(Containment::Yes) = left.covers(&right) {
                if let Some(example) = draw_valid_instance(&tc, &right, &right_validator) {
                    assert!(
                        left_validator.is_valid(&example),
                        "covers said yes\n  left = {left_source}\n  right = {right_source}\n  example = {example}"
                    );
                }
            }
            return;
        }
    };
    let Ok(result) = result else {
        tc.reject();
    };
    let emitted = result.to_json_schema();
    let result_validator = build(&emitted).expect("the canonical form compiles");
    if let Some(inside) = draw_valid_instance(&tc, &result, &result_validator) {
        assert!(
            expected(
                left_validator.is_valid(&inside),
                right_validator.is_valid(&inside)
            ),
            "result accepts a value outside the combination\n  left = {left_source}\n  right = {right_source}\n  result = {emitted}\n  value = {inside}"
        );
    }
    if let Some(from_left) = draw_valid_instance(&tc, &left, &left_validator) {
        assert_eq!(
            expected(true, right_validator.is_valid(&from_left)),
            result_validator.is_valid(&from_left),
            "left operand draw disagrees with the result\n  left = {left_source}\n  right = {right_source}\n  result = {emitted}\n  value = {from_left}"
        );
    }
}

// A pattern the draw engine cannot parse declines instead of failing the whole run.
#[hegel::test(test_cases = 50)]
fn drawn_instances_decline_foreign_patterns(tc: TestCase) {
    let schema = json!({"type": "string", "pattern": "(?=a)x"});
    let canonical = jsonschema::canonical::options()
        .with_draft(Draft::Draft202012)
        .canonicalize(&schema)
        .expect("the schema canonicalizes");
    let modeled = jsonschema::options()
        .with_draft(Draft::Draft202012)
        .build(&canonical.to_json_schema())
        .expect("the canonical form compiles");
    let _ = draw_valid_instance(&tc, &canonical, &modeled);
}

// Instances draw from the keys the conditional schemas name.
const CONDITIONAL_KEYS: [&str; 4] = ["k", "p", "q", "x"];

fn draw_condition_constant(tc: &TestCase) -> Value {
    tc.draw(gs::sampled_from(vec![
        json!("a"),
        json!("b"),
        json!(null),
        json!(true),
        json!(1),
        json!(1.0),
    ]))
}

fn draw_condition(tc: &TestCase, key: &str) -> Value {
    match tc.draw(gs::integers::<u8>().min_value(0).max_value(3)) {
        0 => json!({ "required": [key] }),
        1 => json!({
            "properties": { key: { "const": draw_condition_constant(tc) } },
            "required": [key]
        }),
        2 => json!({
            "type": "object",
            "properties": { key: { "const": draw_condition_constant(tc) } },
            "required": [key]
        }),
        _ => json!({
            "properties": { key: { "const": draw_condition_constant(tc) }, "x": {} },
            "required": [key]
        }),
    }
}

fn draw_conditional_body(tc: &TestCase, depth: u32) -> Value {
    match tc.draw(gs::integers::<u8>().min_value(0).max_value(6)) {
        0 => json!({}),
        1 => json!({ "properties": { "p": {} } }),
        2 => json!({ "properties": { "p": { "type": "integer" } }, "required": ["p"] }),
        3 => json!({ "maxLength": 1 }),
        4 => json!({ "minItems": 1 }),
        5 => json!({ "$ref": "#/$defs/object_target" }),
        _ if depth > 0 => Value::Object(draw_conditional(tc, depth - 1)),
        _ => json!({ "properties": { "q": {} } }),
    }
}

fn draw_conditional(tc: &TestCase, depth: u32) -> Map<String, Value> {
    let key = tc.draw(gs::sampled_from(vec!["k", "x"]));
    let mut node = Map::new();
    if tc.draw(gs::booleans()) {
        node.insert(
            "dependentSchemas".into(),
            json!({ key: draw_conditional_body(tc, depth) }),
        );
        return node;
    }
    node.insert("if".into(), draw_condition(tc, key));
    if tc.draw(gs::booleans()) {
        node.insert("then".into(), draw_conditional_body(tc, depth));
    }
    if tc.draw(gs::booleans()) {
        node.insert("else".into(), draw_conditional_body(tc, depth));
    }
    node
}

/// An `unevaluated*` node with conditionals wherever canonicalization has to look for them.
fn draw_conditional_leaf(tc: &TestCase) -> Value {
    let mut node = Map::new();
    let mut branches = Vec::new();
    let count = tc.draw(gs::integers::<u8>().min_value(1).max_value(3));
    for index in 0..count {
        match tc.draw(gs::integers::<u8>().min_value(0).max_value(5)) {
            0 if !node.contains_key("if") && !node.contains_key("dependentSchemas") => {
                node.extend(draw_conditional(tc, 1));
            }
            0 | 1 => branches.push(Value::Object(draw_conditional(tc, 1))),
            2 => {
                // Self-contained, so its references resolve; the copies could not.
                let mut branch = draw_conditional(tc, 1);
                branch.insert(
                    "$id".into(),
                    json!(format!("https://example.com/branch{index}")),
                );
                branch.insert(
                    "$defs".into(),
                    json!({ "object_target": shared_defs()["object_target"] }),
                );
                branches.push(Value::Object(branch));
            }
            3 => branches.push(json!({ "$ref": "#/$defs/conditional_target" })),
            4 => branches.push(json!({ "$ref": "#/$defs/scoped_target" })),
            _ => branches.push(json!({ "allOf": [Value::Object(draw_conditional(tc, 1))] })),
        }
    }
    if tc.draw(gs::booleans()) {
        branches.push(json!({ "properties": { "q": {} } }));
    }
    if !branches.is_empty() {
        node.insert("allOf".into(), Value::Array(branches));
    }
    if tc.draw(gs::booleans()) {
        node.insert("type".into(), json!("object"));
    }
    let keyword = if tc.draw(gs::integers::<u8>().min_value(0).max_value(4)) == 0 {
        "unevaluatedItems"
    } else {
        "unevaluatedProperties"
    };
    node.insert(keyword.into(), json!(false));
    Value::Object(node)
}

fn draw_conditional_schema(tc: &TestCase) -> Value {
    attach_root_definitions(draw_conditional_leaf(tc), Some(shared_defs()))
}

fn draw_conditional_instance(tc: &TestCase) -> Value {
    match tc.draw(gs::integers::<u8>().min_value(0).max_value(7)) {
        0 => json!(null),
        1 => json!(true),
        2 => json!(1.5),
        3 => tc.draw(gs::sampled_from(vec![json!(""), json!("a"), json!("abc")])),
        4 => tc.draw(gs::sampled_from(vec![json!([]), json!([1]), json!([1, 2])])),
        _ => {
            let mut object = Map::new();
            for key in CONDITIONAL_KEYS {
                if tc.draw(gs::booleans()) {
                    let value = tc.draw(gs::sampled_from(vec![
                        json!("a"),
                        json!("b"),
                        json!("c"),
                        json!(null),
                        json!(true),
                        json!(1),
                        json!(1.0),
                        json!(2),
                    ]));
                    object.insert(key.into(), value);
                }
            }
            if tc.draw(gs::booleans()) {
                object.insert("z".into(), json!(1));
            }
            Value::Object(object)
        }
    }
}

fn draw_unevaluated_draft(tc: &TestCase) -> Draft {
    tc.draw(gs::sampled_from(vec![Draft::Draft201909, Draft::Draft202012]).print_as_debug())
}

fn canonicalize_or_panic(schema: &Value, draft: Draft) -> CanonicalSchema {
    jsonschema::canonical::options()
        .with_draft(draft)
        .canonicalize(schema)
        .unwrap_or_else(|error| panic!("canonicalize failed: {error}\n  schema = {schema}"))
}

// Every generated document is valid, so canonicalization succeeds, agrees with the document on
// the values its cases turn on, and is idempotent.
#[hegel::test(test_cases = 5_000)]
fn conditionals_beside_unevaluated_canonicalize_and_agree(tc: TestCase) {
    let draft = draw_unevaluated_draft(&tc);
    let schema = draw_conditional_schema(&tc);
    let emitted = canonicalize_or_panic(&schema, draft).to_json_schema();
    let again = canonicalize_or_panic(&emitted, draft).to_json_schema();
    assert_eq!(emitted, again, "schema = {schema}");
    let build = |value: &Value| {
        jsonschema::options()
            .with_draft(draft)
            .build(value)
            .unwrap_or_else(|error| panic!("build failed: {error}\n  schema = {value}"))
    };
    let raw = build(&schema);
    let modeled = build(&emitted);
    let mut instances = Vec::new();
    named_values(&schema, &mut instances);
    for _ in 0..8 {
        instances.push(draw_conditional_instance(&tc));
    }
    for instance in &instances {
        assert_eq!(
            raw.is_valid(instance),
            modeled.is_valid(instance),
            "{schema} vs {emitted} on {instance}"
        );
    }
}

/// Every `{"const": c}` as `{"enum": [c]}`: the same values, no condition left pinning a key.
fn const_as_enum(value: &Value) -> Value {
    match value {
        Value::Object(map) => {
            if map.len() == 1 {
                if let Some(constant) = map.get("const") {
                    return json!({ "enum": [constant.clone()] });
                }
            }
            Value::Object(
                map.iter()
                    .map(|(key, entry)| (key.clone(), const_as_enum(entry)))
                    .collect(),
            )
        }
        Value::Array(items) => Value::Array(items.iter().map(const_as_enum).collect()),
        Value::Null | Value::Bool(_) | Value::Number(_) | Value::String(_) => value.clone(),
    }
}

// Writing each `const` as a one-member `enum` takes the plain forks instead of the group cases;
// both are exact, so the forms agree wherever both fit the budget.
#[hegel::test(test_cases = 5_000)]
fn exclusive_groups_converge_with_the_plain_forks(tc: TestCase) {
    let draft = draw_unevaluated_draft(&tc);
    let schema = draw_conditional_schema(&tc);
    let forked = const_as_enum(&schema);
    let grouped = canonicalize_or_panic(&schema, draft);
    let plain = canonicalize_or_panic(&forked, draft);
    let raw = jsonschema::canonical::CanonicalKind::Raw;
    tc.assume(grouped.kind() != raw && plain.kind() != raw);
    assert_eq!(
        grouped.to_json_schema(),
        plain.to_json_schema(),
        "schema = {schema}"
    );
}

/// A body declaring no key and no index, so it reaches nothing a node does not already.
fn draw_neutral_body(tc: &TestCase) -> Value {
    tc.draw(gs::sampled_from(vec![
        json!({}),
        json!({ "maxLength": 1 }),
        json!({ "minItems": 1 }),
        json!({ "maxProperties": 4 }),
        json!({ "required": ["k"] }),
    ]))
}

/// A conditional whose condition and every body reach only keys the node declares.
fn draw_neutral_conditional(tc: &TestCase) -> Value {
    let key = tc.draw(gs::sampled_from(vec!["k", "p", "q"]));
    if tc.draw(gs::booleans()) {
        return json!({ "dependentSchemas": { key: draw_neutral_body(tc) } });
    }
    let condition = if tc.draw(gs::booleans()) {
        json!({ "required": [key] })
    } else {
        json!({ "properties": { key: { "const": "a" } }, "required": [key] })
    };
    json!({ "if": condition, "then": draw_neutral_body(tc), "else": draw_neutral_body(tc) })
}

// A conditional reaching nothing the node does not already evaluate keeps no case, so a document
// built only from those canonicalizes wherever they sit - on the node, in a branch, or behind a
// reference.
#[hegel::test(test_cases = 5_000)]
fn neutral_conditionals_never_keep_the_document_raw(tc: TestCase) {
    let mut node = Map::new();
    node.insert("type".into(), json!("object"));
    node.insert("properties".into(), json!({ "k": {}, "p": {}, "q": {} }));
    let mut branches = Vec::new();
    for _ in 0..tc.draw(gs::integers::<u8>().min_value(1).max_value(3)) {
        match tc.draw(gs::integers::<u8>().min_value(0).max_value(2)) {
            0 if !node.contains_key("if") && !node.contains_key("dependentSchemas") => {
                if let Value::Object(conditional) = draw_neutral_conditional(&tc) {
                    node.extend(conditional);
                }
            }
            1 => branches.push(json!({ "$ref": "#/$defs/neutral" })),
            _ => branches.push(draw_neutral_conditional(&tc)),
        }
    }
    if !branches.is_empty() {
        node.insert("allOf".into(), Value::Array(branches));
    }
    let keyword = if tc.draw(gs::integers::<u8>().min_value(0).max_value(4)) == 0 {
        "unevaluatedItems"
    } else {
        "unevaluatedProperties"
    };
    node.insert(keyword.into(), json!(false));
    node.insert(
        "$defs".into(),
        json!({ "neutral": { "if": { "required": ["k"] }, "then": { "maxProperties": 4 } } }),
    );
    let schema = Value::Object(node);
    let canonical = canonicalize_or_panic(&schema, Draft::Draft202012);
    assert_ne!(
        canonical.kind(),
        jsonschema::canonical::CanonicalKind::Raw,
        "schema = {schema}"
    );
    let build = |value: &Value| {
        jsonschema::options()
            .with_draft(Draft::Draft202012)
            .build(value)
            .unwrap_or_else(|error| panic!("build failed: {error}\n  schema = {value}"))
    };
    let emitted = canonical.to_json_schema();
    let (raw, modeled) = (build(&schema), build(&emitted));
    let mut instances = vec![tc.draw(arbitrary_instance())];
    for _ in 0..6 {
        instances.push(draw_conditional_instance(&tc));
    }
    for instance in &instances {
        assert_eq!(
            raw.is_valid(instance),
            modeled.is_valid(instance),
            "{schema} vs {emitted} on {instance}"
        );
    }
}

// Two-way forks double the cases: eight conditions on distinct keys outgrow the per-node budget.
// Each `then` names a key of its own, so every one of them keeps its case.
#[hegel::test(test_cases = 200)]
fn conditions_past_the_case_budget_stay_raw(tc: TestCase) {
    let count = tc.draw(gs::integers::<u32>().min_value(1).max_value(10));
    let branches: Vec<Value> = (0..count)
        .map(|index| {
            let key = format!("k{index}");
            let property = format!("p{index}");
            json!({ "if": { "required": [key] }, "then": { "properties": { property: {} } } })
        })
        .collect();
    let schema = json!({ "type": "object", "allOf": branches, "unevaluatedProperties": false });
    let canonical = canonicalize_or_panic(&schema, Draft::Draft202012);
    let past_budget = 2u64.pow(count) > 128;
    assert_eq!(
        canonical.kind() == jsonschema::canonical::CanonicalKind::Raw,
        past_budget,
        "count = {count}"
    );
}
