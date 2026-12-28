// Where `evaluate` reports every keyword a draft defines, alone and beside other keywords.

use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::Path,
};

use jsonschema::{Draft, Validator};
use serde_json::{json, Map, Value};
use testsuite::BASE_URI;

const DRAFT_4: &[Draft] = &[Draft::Draft4];
const DRAFT_7: &[Draft] = &[Draft::Draft7];
const DRAFT_202012: &[Draft] = &[Draft::Draft202012];
const SINCE_201909: &[Draft] = &[Draft::Draft201909, Draft::Draft202012];
const ALL_DRAFTS: &[Draft] = &[
    Draft::Draft4,
    Draft::Draft6,
    Draft::Draft7,
    Draft::Draft201909,
    Draft::Draft202012,
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Reported {
    Nowhere,
    /// Among the annotations of the schema that has the keyword.
    OnSchema,
    Unit,
    /// In a unit that has the value of the keyword as its annotation.
    AnnotatedUnit,
    /// In a unit with an annotation, though the keyword does not apply to the instance.
    WronglyAnnotatedUnit,
}

/// A schema applied to an instance.
struct Case<'a> {
    schema: &'a Map<String, Value>,
    instance: &'a Value,
    validates_formats: bool,
    is_root: bool,
}

impl Case<'_> {
    fn has(&self, keyword: &str, value: &Value) -> bool {
        self.schema.get(keyword) == Some(value)
    }

    /// Whether a reference leads to the schema that has it.
    fn applies_itself(&self) -> bool {
        self.is_root
            && ["$ref", "$recursiveRef", "$dynamicRef"]
                .iter()
                .any(|keyword| self.has(keyword, &json!("#")))
    }

    /// Whether `if` accepts the instance. `None` without `if`.
    fn condition(&self) -> Option<bool> {
        let condition = self.schema.get("if")?;
        Some(jsonschema::draft7::is_valid(condition, self.instance))
    }

    fn is_undecodable(&self) -> bool {
        let encoding = json!({"contentEncoding": "base64"});
        !jsonschema::draft7::is_valid(&encoding, self.instance)
    }
}

/// Keywords that `evaluate` reports elsewhere than in a unit of their own.
struct Exception {
    drafts: &'static [Draft],
    keywords: &'static [&'static str],
    applies: fn(&Case, &Value) -> bool,
    reported: Reported,
}

/// What the specification asks for or leaves open.
const BY_DESIGN: &[Exception] = &[
    // Names and definitions
    Exception {
        drafts: ALL_DRAFTS,
        keywords: &[
            "$schema",
            "$id",
            "id",
            "$anchor",
            "$dynamicAnchor",
            "$recursiveAnchor",
            "$defs",
            "definitions",
        ],
        applies: |_, _| true,
        reported: Reported::Nowhere,
    },
    // The specification forbids evaluating the branch that `if` does not choose
    Exception {
        drafts: &[Draft::Draft7, Draft::Draft201909, Draft::Draft202012],
        keywords: &["then"],
        applies: |case, _| case.condition() != Some(true),
        reported: Reported::Nowhere,
    },
    Exception {
        drafts: &[Draft::Draft7, Draft::Draft201909, Draft::Draft202012],
        keywords: &["else"],
        applies: |case, _| case.condition() != Some(false),
        reported: Reported::Nowhere,
    },
    // Ignored without the array form of `items`
    Exception {
        drafts: &[
            Draft::Draft4,
            Draft::Draft6,
            Draft::Draft7,
            Draft::Draft201909,
        ],
        keywords: &["additionalItems"],
        applies: |case, _| !case.schema.get("items").is_some_and(Value::is_array),
        reported: Reported::Nowhere,
    },
    // Ignored without `contentMediaType`
    Exception {
        drafts: SINCE_201909,
        keywords: &["contentSchema"],
        applies: |case, _| !case.schema.contains_key("contentMediaType"),
        reported: Reported::Nowhere,
    },
    // Reported in the unit of `contains`, and ignored without it
    Exception {
        drafts: SINCE_201909,
        keywords: &["minContains", "maxContains"],
        applies: |_, _| true,
        reported: Reported::Nowhere,
    },
    // A limit and its flag are one check, reported at a `true` flag and at the limit otherwise
    Exception {
        drafts: DRAFT_4,
        keywords: &["minimum"],
        applies: |case, _| case.has("exclusiveMinimum", &json!(true)),
        reported: Reported::Nowhere,
    },
    Exception {
        drafts: DRAFT_4,
        keywords: &["maximum"],
        applies: |case, _| case.has("exclusiveMaximum", &json!(true)),
        reported: Reported::Nowhere,
    },
    Exception {
        drafts: DRAFT_4,
        keywords: &["exclusiveMinimum", "exclusiveMaximum"],
        applies: |_, value| value == &json!(false),
        reported: Reported::Nowhere,
    },
    // Without decoded content there is nothing to check
    Exception {
        drafts: DRAFT_7,
        keywords: &["contentMediaType"],
        applies: |case, value| {
            value == "application/json"
                && case.has("contentEncoding", &json!("base64"))
                && case.is_undecodable()
        },
        reported: Reported::Nowhere,
    },
    // Applying the schema that has the reference to the same instance again would never end
    Exception {
        drafts: ALL_DRAFTS,
        keywords: &["$ref"],
        applies: |case, value| case.is_root && value == "#",
        reported: Reported::Nowhere,
    },
    Exception {
        drafts: SINCE_201909,
        keywords: &["$recursiveRef", "$dynamicRef"],
        applies: |case, value| case.is_root && value == "#",
        reported: Reported::Nowhere,
    },
];

/// What `evaluate` leaves out or adds by mistake. A fix removes its entry.
const GAPS: &[Exception] = &[
    Exception {
        drafts: ALL_DRAFTS,
        keywords: &["uniqueItems"],
        applies: |_, value| value == &json!(false),
        reported: Reported::Nowhere,
    },
    Exception {
        drafts: ALL_DRAFTS,
        keywords: &["format"],
        applies: |case, value| case.validates_formats && value == "unknown",
        reported: Reported::Nowhere,
    },
    Exception {
        drafts: DRAFT_7,
        keywords: &["contentEncoding", "contentMediaType"],
        applies: |_, value| value == "unknown",
        reported: Reported::Nowhere,
    },
    Exception {
        drafts: DRAFT_7,
        keywords: &["contentMediaType"],
        applies: |case, _| case.has("contentEncoding", &json!("unknown")),
        reported: Reported::Nowhere,
    },
    Exception {
        drafts: DRAFT_7,
        keywords: &["contentEncoding"],
        applies: |case, _| {
            case.has("contentMediaType", &json!("application/json")) && !case.is_undecodable()
        },
        reported: Reported::Nowhere,
    },
    // The unit has no annotation
    Exception {
        drafts: DRAFT_7,
        keywords: &["contentEncoding", "contentMediaType"],
        applies: |case, _| case.instance.is_string(),
        reported: Reported::Unit,
    },
    // The draft does not define them, so they are annotations as any unknown keyword
    Exception {
        drafts: DRAFT_202012,
        keywords: &["additionalItems", "$recursiveRef"],
        applies: |_, _| true,
        reported: Reported::Nowhere,
    },
    // The specification forbids annotations of comments, and ignores vocabularies outside meta-schemas
    Exception {
        drafts: SINCE_201909,
        keywords: &["$comment", "$vocabulary"],
        applies: |_, _| true,
        reported: Reported::OnSchema,
    },
];

/// Siblings that change what a keyword does.
fn siblings_read_by(draft: Draft, keyword: &str) -> &'static [&'static str] {
    match keyword {
        "additionalProperties" => &["properties", "patternProperties"],
        "items" => &["prefixItems"],
        "additionalItems" => &["items"],
        "contains" => &["minContains", "maxContains"],
        "then" | "else" => &["if"],
        "contentMediaType" => &["contentEncoding"],
        "contentSchema" => &["contentMediaType"],
        "minimum" if draft == Draft::Draft4 => &["exclusiveMinimum"],
        "maximum" if draft == Draft::Draft4 => &["exclusiveMaximum"],
        "exclusiveMinimum" if draft == Draft::Draft4 => &["minimum"],
        "exclusiveMaximum" if draft == Draft::Draft4 => &["maximum"],
        _ => &[],
    }
}

/// Keywords combined with every value of each other. One validator may check several of them.
const FAMILIES: &[&[&str]] = &[
    &[
        "properties",
        "patternProperties",
        "additionalProperties",
        "required",
    ],
    &["type", "items", "minItems", "maxItems"],
    &["contains", "minContains", "maxContains"],
    &["if", "then", "else"],
    &["contentEncoding", "contentMediaType", "contentSchema"],
    &["minimum", "exclusiveMinimum"],
    &["maximum", "exclusiveMaximum"],
];

const RANDOM_SETS: usize = 500;

/// Whether the keyword describes the instance without a check, so the schema reports it.
fn is_metadata(keyword: &str) -> bool {
    matches!(
        keyword,
        "title"
            | "description"
            | "default"
            | "examples"
            | "deprecated"
            | "readOnly"
            | "writeOnly"
            | "$comment"
            | "$vocabulary"
    )
}

/// Whether the specification forbids reporting the value.
fn is_never_annotation(draft: Draft, keyword: &str) -> bool {
    SINCE_201909.contains(&draft) && matches!(keyword, "$comment" | "$vocabulary")
}

/// Whether the annotation of the keyword is its own value.
fn annotates_with_value(keyword: &str) -> bool {
    matches!(
        keyword,
        "format" | "contentEncoding" | "contentMediaType" | "contentSchema"
    )
}

/// Whether the keyword has an annotation for instances of this type.
fn annotates(keyword: &str, instance: &Value) -> bool {
    match keyword {
        "items" | "prefixItems" | "additionalItems" | "contains" | "unevaluatedItems" => {
            instance.is_array()
        }
        "properties" | "patternProperties" | "additionalProperties" | "unevaluatedProperties" => {
            instance.is_object()
        }
        _ => true,
    }
}

/// The keywords in the meta-schema of `draft`.
fn defined_keywords(draft: Draft) -> BTreeSet<String> {
    let directory =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../jsonschema-referencing/metaschemas");
    let mut files = match draft {
        Draft::Draft4 => vec![directory.join("draft4.json")],
        Draft::Draft6 => vec![directory.join("draft6.json")],
        Draft::Draft7 => vec![directory.join("draft7.json")],
        Draft::Draft201909 => vec![directory.join("draft2019-09/schema.json")],
        _ => vec![directory.join("draft2020-12/schema.json")],
    };
    let vocabularies = files[0].with_file_name("meta");
    if SINCE_201909.contains(&draft) {
        for entry in fs::read_dir(vocabularies).expect("vocabularies") {
            files.push(entry.expect("vocabulary").path());
        }
    }
    let mut keywords = BTreeSet::new();
    for file in files {
        let content = fs::read_to_string(file).expect("meta-schema");
        let schema: Value = serde_json::from_str(&content).expect("valid JSON");
        let properties = schema["properties"].as_object().expect("keywords");
        keywords.extend(properties.keys().cloned());
    }
    // Draft 4 takes it from JSON Reference
    keywords.insert("$ref".to_owned());
    if draft == Draft::Draft202012 {
        // Kept in the meta-schema for schemas of earlier drafts
        keywords.remove("$recursiveRef");
    }
    keywords
}

/// Values of a keyword that `draft` accepts.
fn samples(draft: Draft, keyword: &str) -> Vec<Value> {
    let is_draft_4 = draft == Draft::Draft4;
    let (all, none) = if is_draft_4 {
        (json!({}), json!({"not": {}}))
    } else {
        (json!(true), json!(false))
    };
    let titled = json!({"title": "T"});
    let text = json!({"type": "string"});
    let subschemas = || vec![all.clone(), none.clone(), titled.clone(), text.clone()];
    let list = |values: Value| match values {
        Value::Array(values) => values,
        value => vec![value],
    };
    match keyword {
        "$schema" => list(json!(match draft {
            Draft::Draft4 => "http://json-schema.org/draft-04/schema#",
            Draft::Draft6 => "http://json-schema.org/draft-06/schema#",
            Draft::Draft7 => "http://json-schema.org/draft-07/schema#",
            Draft::Draft201909 => "https://json-schema.org/draft/2019-09/schema",
            _ => "https://json-schema.org/draft/2020-12/schema",
        })),
        "$id" | "id" => list(json!("http://example.com/schema")),
        "$anchor" | "$dynamicAnchor" => list(json!("anchor")),
        "$recursiveAnchor" if draft == Draft::Draft202012 => list(json!("anchor")),
        "$ref" | "$dynamicRef" => list(json!(["#/definitions/text", "#/definitions/titled", "#"])),
        "$recursiveRef" => list(json!("#")),
        "$defs" | "definitions" => list(json!({"text": text})),
        "$vocabulary" => list(json!({"http://example.com/vocabulary": false})),
        "$comment" | "title" | "description" => list(json!("T")),
        "default" => list(json!(1)),
        "examples" => vec![json!([1])],
        "$recursiveAnchor" | "deprecated" | "readOnly" | "writeOnly" => list(json!(true)),
        "properties" => {
            let many: Map<_, _> = ('a'..='z')
                .map(|name| (name.to_string(), titled.clone()))
                .collect();
            list(json!([
                {},
                {"a": all},
                {"a": none},
                {"a": titled, "b": text},
                {"a": titled, "b": text, "c": all},
                many,
            ]))
        }
        "patternProperties" => list(json!([
            {},
            {"^a": all},
            {"^a": titled, "a$": all},
            {"^b": text},
        ])),
        "additionalProperties" | "additionalItems" => {
            vec![json!(true), json!(false), titled, text]
        }
        "items" if draft < Draft::Draft202012 => {
            let mut values = subschemas();
            values.extend([json!([all]), json!([text, none]), json!([titled, all])]);
            values
        }
        "propertyNames" => {
            let mut values = subschemas();
            values.push(json!({"maxLength": 1}));
            values
        }
        "items"
        | "contains"
        | "not"
        | "if"
        | "then"
        | "else"
        | "unevaluatedProperties"
        | "unevaluatedItems" => subschemas(),
        "contentSchema" => vec![all, titled],
        "prefixItems" => vec![json!([all]), json!([text, all]), json!([none])],
        "allOf" | "anyOf" | "oneOf" => vec![
            json!([all]),
            json!([titled, text]),
            json!([none, {"properties": {"a": titled}}]),
        ],
        "required" => {
            let mut values = vec![json!(["a"]), json!(["a", "b"]), json!(["z"])];
            if !is_draft_4 {
                values.push(json!([]));
            }
            values
        }
        "dependentRequired" => list(json!([{}, {"a": ["b"]}, {"a": ["z"]}])),
        "dependentSchemas" => list(json!([{}, {"a": all}, {"a": titled}, {"a": none}])),
        "dependencies" => list(json!([{}, {"a": ["b"]}, {"a": ["z"]}, {"a": titled}])),
        "minProperties" | "minItems" | "minLength" => list(json!([0, 2])),
        "maxProperties" | "maxItems" | "maxLength" | "maxContains" => list(json!([1, 9])),
        "minContains" => list(json!([0, 1, 2])),
        "exclusiveMinimum" | "exclusiveMaximum" if is_draft_4 => list(json!([true, false])),
        "minimum" | "exclusiveMinimum" => list(json!([1, 3])),
        "maximum" | "exclusiveMaximum" => list(json!([3, 9])),
        "multipleOf" => list(json!([1, 2])),
        "uniqueItems" => list(json!([true, false])),
        "pattern" => list(json!(["", "^a"])),
        "format" => list(json!(["ipv4", "unknown"])),
        "contentEncoding" => list(json!(["base64", "unknown"])),
        "contentMediaType" => list(json!(["application/json", "unknown"])),
        "type" => list(json!(["array", "object", "string", ["array", "object"]])),
        "enum" => vec![json!([1, "ab"]), json!([{"a": 1}])],
        "const" => list(json!([1, "ab"])),
        _ => panic!("No values for `{keyword}`"),
    }
}

fn instances() -> Vec<Value> {
    vec![
        json!({}),
        json!({"a": 1}),
        json!({"a": "x", "b": 1}),
        json!({"a": 1, "b": "y", "c": 2}),
        json!([]),
        json!(["x"]),
        json!([1, "x", 1]),
        json!(""),
        json!("ab"),
        // "1" in base64
        json!("MQ=="),
        json!("127.0.0.1"),
        json!(3),
        json!(null),
    ]
}

/// Subschemas that the values of `$ref` and `$dynamicRef` name.
fn definitions() -> Value {
    json!({"text": {"type": "string"}, "titled": {"title": "T"}})
}

/// The schema with what its keywords need beside them to build.
fn completed(draft: Draft, mut schema: Map<String, Value>) -> Map<String, Value> {
    if schema.contains_key("$ref") || schema.contains_key("$dynamicRef") {
        schema.insert("definitions".to_owned(), definitions());
    }
    if draft == Draft::Draft4 {
        for (flag, limit) in [
            ("exclusiveMinimum", "minimum"),
            ("exclusiveMaximum", "maximum"),
        ] {
            if schema.contains_key(flag) && !schema.contains_key(limit) {
                schema.insert(limit.to_owned(), json!(3));
            }
        }
    }
    schema
}

fn build(draft: Draft, validates_formats: bool, schema: &Value) -> Validator {
    jsonschema::options()
        .with_draft(draft)
        .with_base_uri(BASE_URI)
        .should_validate_formats(validates_formats)
        .build(schema)
        .unwrap_or_else(|error| panic!("{draft:?} rejects {schema}: {error}"))
}

/// The units of the `list` output.
fn evaluate(validator: &Validator, instance: &Value) -> Vec<Value> {
    let mut output = serde_json::to_value(validator.evaluate(instance).list()).expect("output");
    match output["details"].take() {
        Value::Array(units) => units,
        _ => panic!("No units"),
    }
}

/// Of a valid schema or of a failing one.
fn annotations(unit: &Value) -> Option<&Value> {
    unit.get("annotations")
        .or_else(|| unit.get("droppedAnnotations"))
}

fn find_unit<'u>(units: &'u [Value], path: &str, instance_path: &str) -> Option<&'u Value> {
    units
        .iter()
        .find(|unit| unit["evaluationPath"] == path && unit["instanceLocation"] == instance_path)
}

/// Where the keyword of the schema at `path` is reported.
fn reported(
    units: &[Value],
    (path, instance_path): (&str, &str),
    keyword: &str,
    case: &Case,
) -> Reported {
    let value = &case.schema[keyword];
    if let Some(unit) = find_unit(units, &format!("{path}/{keyword}"), instance_path) {
        return match annotations(unit) {
            Some(_) if !annotates(keyword, case.instance) => Reported::WronglyAnnotatedUnit,
            Some(annotation) if annotates_with_value(keyword) && annotation == value => {
                Reported::AnnotatedUnit
            }
            _ => Reported::Unit,
        };
    }
    let on_schema = find_unit(units, path, instance_path)
        .and_then(annotations)
        .and_then(|annotations| annotations.get(keyword));
    if on_schema == Some(value) {
        Reported::OnSchema
    } else {
        Reported::Nowhere
    }
}

/// The units of the keyword and those below it, in any order.
fn units_of(units: &[Value], keyword: &str) -> BTreeSet<String> {
    let path = format!("/{keyword}");
    units
        .iter()
        .filter(|unit| {
            unit["evaluationPath"]
                .as_str()
                .and_then(|location| location.strip_prefix(&path))
                .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
        })
        .map(|unit| {
            format!(
                "{} {} {} {:?} {:?}",
                unit["evaluationPath"],
                unit["instanceLocation"],
                unit["valid"],
                annotations(unit),
                unit.get("errors")
            )
        })
        .collect()
}

/// A repeatable sequence of numbers.
struct Numbers(u64);

impl Numbers {
    fn below(&mut self, limit: usize) -> usize {
        self.0 = self
            .0
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        usize::try_from(self.0 >> 33).expect("31 bits") % limit
    }
}

/// How often something is wrong, with the smallest schema that shows it.
struct Problem {
    count: usize,
    size: usize,
    example: String,
}

/// Keywords with anything else wrong in the output for an instance, and what it is.
type CheckOutput = dyn Fn(&Value, &Value, &Validator) -> Vec<(String, String)>;

struct Checker<'c> {
    draft: Draft,
    defined: BTreeSet<String>,
    instances: Vec<Value>,
    /// The units of a schema for each instance.
    alone: BTreeMap<(String, bool), Vec<Vec<Value>>>,
    problems: BTreeMap<(String, String), Problem>,
    /// Exceptions that applied, by their list and place in it.
    applied: BTreeSet<(&'static str, usize)>,
    check_output: &'c CheckOutput,
}

impl Checker<'_> {
    fn problem(&mut self, kind: &str, keyword: &str, case: &Case, message: &str) {
        let schema = Value::Object(case.schema.clone());
        let example = format!("{schema} with {}: {message}", case.instance);
        let problem = self
            .problems
            .entry((kind.to_owned(), keyword.to_owned()))
            .or_insert(Problem {
                count: 0,
                size: usize::MAX,
                example: String::new(),
            });
        problem.count += 1;
        if schema.to_string().len() < problem.size {
            problem.size = schema.to_string().len();
            problem.example = example;
        }
    }

    fn expected(&mut self, case: &Case, keyword: &str, value: &Value) -> Reported {
        // Drafts 4 to 7 ignore everything beside a reference
        if self.draft < Draft::Draft201909 && keyword != "$ref" && case.schema.contains_key("$ref")
        {
            return Reported::Nowhere;
        }
        let is_defined = self.defined.contains(keyword);
        let by_design = if is_defined { BY_DESIGN } else { &[] };
        for (list, exceptions) in [("BY_DESIGN", by_design), ("GAPS", GAPS)] {
            let position = exceptions.iter().position(|exception| {
                exception.drafts.contains(&self.draft)
                    && exception.keywords.contains(&keyword)
                    && (exception.applies)(case, value)
            });
            if let Some(index) = position {
                self.applied.insert((list, index));
                return exceptions[index].reported;
            }
        }
        if is_defined && is_never_annotation(self.draft, keyword) {
            Reported::Nowhere
        } else if !is_defined || is_metadata(keyword) {
            Reported::OnSchema
        } else if annotates_with_value(keyword) && case.instance.is_string() {
            Reported::AnnotatedUnit
        } else {
            Reported::Unit
        }
    }

    /// Every keyword is reported where it should be, at the root and in `properties`.
    fn check_single(&mut self, keyword: &str, value: &Value) {
        let mut schema = Map::new();
        schema.insert(keyword.to_owned(), value.clone());
        self.check_set(schema.clone());
        let nested = json!({
            "properties": {"a": completed(self.draft, schema.clone())},
            "definitions": definitions(),
        });
        let validator = build(self.draft, false, &nested);
        for instance in self.instances.clone() {
            let units = evaluate(&validator, &json!({"a": instance}));
            let case = Case {
                schema: &schema,
                instance: &instance,
                validates_formats: false,
                is_root: false,
            };
            let expected = self.expected(&case, keyword, value);
            let actual = reported(&units, ("/properties/a", "/a"), keyword, &case);
            if actual != expected {
                let message = format!("{actual:?} instead of {expected:?}");
                self.problem("nested", keyword, &case, &message);
            }
        }
    }

    fn check_set(&mut self, schema: Map<String, Value>) {
        let schema = completed(self.draft, schema);
        self.check_schema(&schema, false);
        if schema.contains_key("format") {
            self.check_schema(&schema, true);
        }
    }

    fn check_schema(&mut self, schema: &Map<String, Value>, validates_formats: bool) {
        let document = Value::Object(schema.clone());
        let validator = build(self.draft, validates_formats, &document);
        for index in 0..self.instances.len() {
            let instance = self.instances[index].clone();
            let units = evaluate(&validator, &instance);
            let case = Case {
                schema,
                instance: &instance,
                validates_formats,
                is_root: true,
            };
            let mut is_compared = true;
            for (keyword, value) in schema {
                let expected = self.expected(&case, keyword, value);
                let actual = reported(&units, ("", ""), keyword, &case);
                if actual != expected {
                    let message = format!("{actual:?} instead of {expected:?}");
                    self.problem("place", keyword, &case, &message);
                } else if matches!(actual, Reported::Unit | Reported::AnnotatedUnit) {
                    is_compared &= self.compare_with_alone(&case, index, keyword, &units);
                }
            }
            // What a schema evaluates by applying itself again is undefined
            if !is_compared && !case.applies_itself() {
                for (keyword, message) in (self.check_output)(&document, &instance, &validator) {
                    self.problem("output", &keyword, &case, &message);
                }
            }
        }
    }

    /// The keyword has the same units without the siblings it does not read. `false` if it reads
    /// all of them, so there is nothing to compare with.
    fn compare_with_alone(
        &mut self,
        case: &Case,
        index: usize,
        keyword: &str,
        units: &[Value],
    ) -> bool {
        if matches!(keyword, "unevaluatedProperties" | "unevaluatedItems") {
            return false;
        }
        let read = siblings_read_by(self.draft, keyword);
        let is_kept = |name: &str| name == keyword || name == "definitions" || read.contains(&name);
        if case.schema.keys().all(|name| is_kept(name)) {
            return false;
        }
        let schema: Map<_, _> = case
            .schema
            .iter()
            .filter(|(name, _)| is_kept(name))
            .map(|(name, value)| (name.clone(), value.clone()))
            .collect();
        let schema = Value::Object(schema);
        let (draft, instances) = (self.draft, &self.instances);
        let alone = self
            .alone
            .entry((schema.to_string(), case.validates_formats))
            .or_insert_with(|| {
                let validator = build(draft, case.validates_formats, &schema);
                instances
                    .iter()
                    .map(|instance| evaluate(&validator, instance))
                    .collect()
            });
        let expected = units_of(&alone[index], keyword);
        let actual = units_of(units, keyword);
        if actual != expected {
            let message = format!("{actual:?} instead of {expected:?}");
            self.problem("beside", keyword, case, &message);
        }
        true
    }
}

/// Every choice of one value or none for each keyword.
fn combinations(draft: Draft, keywords: &[&str]) -> Vec<Map<String, Value>> {
    let mut schemas = vec![Map::new()];
    for keyword in keywords {
        for schema in schemas.clone() {
            for value in samples(draft, keyword) {
                let mut schema = schema.clone();
                schema.insert((*keyword).to_owned(), value);
                schemas.push(schema);
            }
        }
    }
    schemas
}

/// One line for each thing that is wrong.
pub(crate) fn problems(draft: Draft, check_output: &CheckOutput) -> String {
    let mut checker = Checker {
        draft,
        defined: defined_keywords(draft),
        instances: instances(),
        alone: BTreeMap::new(),
        problems: BTreeMap::new(),
        applied: BTreeSet::new(),
        check_output,
    };
    let keywords: BTreeSet<_> = ALL_DRAFTS
        .iter()
        .flat_map(|draft| defined_keywords(*draft))
        .collect();
    for keyword in &keywords {
        for value in samples(draft, keyword) {
            checker.check_single(keyword, &value);
        }
    }
    // Metadata is alike, and names and definitions are never reported: `title` stands for them
    let combined: Vec<_> = checker
        .defined
        .iter()
        .filter(|keyword| {
            *keyword == "title"
                || !is_metadata(keyword) && !BY_DESIGN[0].keywords.contains(&keyword.as_str())
        })
        .cloned()
        .collect();
    for (index, first) in combined.iter().enumerate() {
        for second in &combined[index + 1..] {
            for schema in combinations(draft, &[first, second]) {
                if schema.len() == 2 {
                    checker.check_set(schema);
                }
            }
        }
    }
    for family in FAMILIES {
        let family: Vec<_> = family
            .iter()
            .copied()
            .filter(|keyword| checker.defined.contains(*keyword))
            .collect();
        for schema in combinations(draft, &family) {
            if schema.len() > 2 {
                checker.check_set(schema);
            }
        }
    }
    let mut numbers = Numbers(1);
    for _ in 0..RANDOM_SETS {
        let mut schema = Map::new();
        for _ in 0..3 + numbers.below(4) {
            let keyword = &combined[numbers.below(combined.len())];
            let values = samples(draft, keyword);
            schema.insert(keyword.clone(), values[numbers.below(values.len())].clone());
        }
        checker.check_set(schema);
    }
    let mut lines: Vec<_> = checker
        .problems
        .iter()
        .map(|((kind, keyword), problem)| {
            format!("{kind} `{keyword}` {} {}", problem.count, problem.example)
        })
        .collect();
    for (list, exceptions) in [("BY_DESIGN", BY_DESIGN), ("GAPS", GAPS)] {
        for (index, exception) in exceptions.iter().enumerate() {
            if exception.drafts.contains(&draft) && !checker.applied.contains(&(list, index)) {
                let keywords = exception.keywords;
                lines.push(format!("unused exception for {keywords:?} in {list}"));
            }
        }
    }
    lines.join("\n")
}
