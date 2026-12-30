//! Regex matches the engine could not finish, such as on reaching the backtrack limit.
//!
//! The real outcome of such a match is either `true` or `false`, so validation runs again under
//! each combination of outcomes, and only what every combination agrees on is reported.
use std::{borrow::Cow, cmp::Reverse, mem};

use crate::hash::{AHashMap, AHashSet};
use serde_json::Value;

use crate::{
    compiler::DeferredAbsoluteLocation,
    paths::{LazyLocation, Location, RefTracker},
    regex::RegexError,
    LazyInstance, ValidationError,
};

/// Runs past which the outcome of unfinished regex matches is reported as unknown.
const MAX_ASSUMED_RUNS: usize = 64;

/// Places past which an unfinished match is not kept as one the error may name.
const MAX_SITES: usize = 64;

#[derive(Clone, PartialEq, Eq)]
struct UnfinishedMatch {
    /// The compiled pattern, so every keyword sharing it assumes the same outcome.
    pattern: Box<str>,
    subject: Box<str>,
}

#[derive(Clone)]
struct AssumedMatch {
    unfinished: UnfinishedMatch,
    matches: bool,
}

/// Where a regex match happens, for reporting it when the engine cannot finish it.
#[derive(Default)]
pub(crate) enum MatchSite {
    /// Validation does not track the instance location, as in `is_valid`.
    #[default]
    Unlocated,
    /// The keyword and the instance it applies to, as an error with a placeholder for both kind
    /// and instance.
    Located(ValidationError<'static>),
}

impl MatchSite {
    /// The keyword at `schema_path`, in the resource at `base`.
    pub(crate) fn located(
        schema_path: &Location,
        base: Option<&DeferredAbsoluteLocation>,
        tracker: Option<&RefTracker>,
        instance_path: &LazyLocation,
    ) -> Self {
        MatchSite::Located(
            placeholder(schema_path, tracker, instance_path)
                .with_absolute_keyword_location(base.map(|base| base.resolve(schema_path))),
        )
    }

    /// A site in generated code, which locates it and moves its evaluation path for every `$ref` as
    /// it does for errors.
    #[cfg(feature = "macros")]
    pub(crate) fn generated(schema_path: &str, instance_path: Option<&LazyLocation>) -> Self {
        instance_path.map_or(MatchSite::Unlocated, |instance_path| {
            let schema_path = Location::from_generated(schema_path);
            MatchSite::Located(placeholder(&schema_path, None, instance_path))
        })
    }
}

fn placeholder(
    schema_path: &Location,
    tracker: Option<&RefTracker>,
    instance_path: &LazyLocation,
) -> ValidationError<'static> {
    ValidationError::false_schema(
        schema_path.clone(),
        crate::paths::capture_evaluation_path(tracker, schema_path),
        instance_path.into(),
        LazyInstance::Ready(Cow::Owned(Value::Null)),
    )
}

/// Outcomes one run assumes for unfinished matches, and the first one it reached without one.
#[derive(Default)]
pub(crate) struct MatchAssumptions {
    assumed: Vec<AssumedMatch>,
    unassumed: Option<Unassumed>,
    /// Where runs with assumptions reached unfinished matches, each place once.
    sites: Vec<ValidationError<'static>>,
    /// The `if` whose subschema runs, for a match reached without the instance location.
    condition: MatchSite,
    /// The number of `sites` as each error-reporting function that still runs started.
    #[cfg(feature = "macros")]
    starts: Vec<usize>,
    /// Patterns the engine could not finish, by subject, kept so later runs do not run the engine
    /// on them again.
    known_unfinished: AHashMap<Box<str>, Vec<Box<str>>>,
}

struct Unassumed {
    unfinished: UnfinishedMatch,
    /// `None` when reached without the engine, in a later run whose failure goes unreported.
    error: Option<fancy_regex::Error>,
}

impl MatchAssumptions {
    /// Whether the run reached an unfinished match it assumed no outcome for.
    #[cfg(feature = "macros")]
    pub(crate) fn reached_unassumed(&self) -> bool {
        self.unassumed.is_some()
    }

    /// Whether a run could not finish matching `pattern` against `subject`.
    pub(crate) fn is_unfinished(&self, pattern: &str, subject: &str) -> bool {
        self.known_unfinished
            .get(subject)
            .is_some_and(|patterns| patterns.iter().any(|known| &**known == pattern))
    }

    /// The outcome this run assumes for a match the engine could not finish, or `false` while
    /// recording it for the next run to assume.
    #[cold]
    pub(crate) fn resolve(
        &mut self,
        subject: &str,
        error: impl RegexError,
        site: impl FnOnce() -> MatchSite,
    ) -> bool {
        let pattern: Box<str> = error.pattern().into();
        if !self.is_unfinished(&pattern, subject) {
            self.known_unfinished
                .entry(subject.into())
                .or_default()
                .push(pattern.clone());
        }
        self.outcome(&pattern, subject, Some(error.into_engine_error()), site)
    }

    /// [`Self::resolve`] for a match an earlier run could not finish, without the engine.
    #[cold]
    pub(crate) fn resolve_unfinished(
        &mut self,
        pattern: &str,
        subject: &str,
        site: impl FnOnce() -> MatchSite,
    ) -> bool {
        self.outcome(pattern, subject, None, site)
    }

    fn outcome(
        &mut self,
        pattern: &str,
        subject: &str,
        error: Option<fancy_regex::Error>,
        site: impl FnOnce() -> MatchSite,
    ) -> bool {
        // Only runs with assumptions report every error.
        if !self.assumed.is_empty() && self.sites.len() < MAX_SITES {
            self.keep_site(site());
        }
        if let Some(assumed) = self.assumed.iter().find(|assumed| {
            &*assumed.unfinished.pattern == pattern && &*assumed.unfinished.subject == subject
        }) {
            return assumed.matches;
        }
        if self.unassumed.is_none() {
            self.unassumed = Some(Unassumed {
                unfinished: UnfinishedMatch {
                    pattern: pattern.into(),
                    subject: subject.into(),
                },
                error,
            });
        }
        false
    }

    fn keep_site(&mut self, site: MatchSite) {
        let site = match site {
            MatchSite::Unlocated => mem::take(&mut self.condition),
            located @ MatchSite::Located(_) => located,
        };
        let MatchSite::Located(site) = site else {
            return;
        };
        if !self.sites.iter().any(|known| {
            known.schema_path() == site.schema_path()
                && known.instance_path() == site.instance_path()
        }) {
            self.sites.push(site);
        }
    }

    /// Reports matches reached without the instance location at `condition`, until
    /// [`Self::leave_condition`].
    #[cold]
    pub(crate) fn enter_condition(&mut self, condition: MatchSite) {
        self.condition = condition;
    }

    #[cold]
    pub(crate) fn leave_condition(&mut self) {
        self.condition = MatchSite::Unlocated;
    }

    /// Starts an error-reporting function of generated code.
    #[cfg(feature = "macros")]
    #[cold]
    pub(crate) fn mark_sites(&mut self) {
        self.starts.push(self.sites.len());
    }

    /// Ends the last error-reporting function, which moves its sites as it does its errors.
    #[cfg(feature = "macros")]
    #[cold]
    pub(crate) fn edit_marked_sites(&mut self, edit: &mut impl FnMut(&mut ValidationError<'_>)) {
        let start = self.starts.pop().unwrap_or_default();
        for site in self.sites.iter_mut().skip(start) {
            site.edit_all(edit);
        }
    }
}

pub(crate) struct Outcomes<T> {
    /// One result per combination of outcomes for the unfinished matches.
    results: Vec<T>,
    /// Whether every combination has its result.
    is_complete: bool,
    /// Why the engine did not finish the first match.
    error: fancy_regex::Error,
    sites: Vec<ValidationError<'static>>,
}

/// Runs `run` under each combination of outcomes for the regex matches the engine could not
/// finish, starting from the first one a run reached. The real outcome is one of the combinations,
/// so results shared by all are exact.
///
/// `run` receives the outcomes to assume and leaves the ones it reached.
#[cold]
pub(crate) fn assume_each_outcome<T>(
    mut run: impl FnMut(&mut Option<Box<MatchAssumptions>>) -> T,
    first: MatchAssumptions,
) -> Outcomes<T> {
    let MatchAssumptions {
        unassumed,
        mut known_unfinished,
        ..
    } = first;
    let Unassumed { unfinished, error } =
        unassumed.expect("assumptions exist once a run meets an unfinished match");
    let error = error.expect("the first run meets its first unfinished match in the engine");
    let mut pending = Vec::new();
    push_both_outcomes(&mut pending, &[], &unfinished);
    let mut results = Vec::new();
    let mut sites = Vec::new();
    let mut runs = 1;
    while let Some(assumed) = pending.pop() {
        if runs == MAX_ASSUMED_RUNS {
            return Outcomes {
                results,
                is_complete: false,
                error,
                sites,
            };
        }
        runs += 1;
        let mut slot = Some(Box::new(MatchAssumptions {
            assumed,
            sites: mem::take(&mut sites),
            known_unfinished: mem::take(&mut known_unfinished),
            ..MatchAssumptions::default()
        }));
        let result = run(&mut slot);
        let matches = slot.expect("a run keeps its assumptions");
        known_unfinished = matches.known_unfinished;
        sites = matches.sites;
        match matches.unassumed {
            None => results.push(result),
            Some(next) => push_both_outcomes(&mut pending, &matches.assumed, &next.unfinished),
        }
    }
    Outcomes {
        results,
        is_complete: true,
        error,
        sites,
    }
}

fn push_both_outcomes(
    pending: &mut Vec<Vec<AssumedMatch>>,
    assumed: &[AssumedMatch],
    unfinished: &UnfinishedMatch,
) {
    for matches in [true, false] {
        let mut next = assumed.to_vec();
        next.push(AssumedMatch {
            unfinished: unfinished.clone(),
            matches,
        });
        pending.push(next);
    }
}

/// Valid only when every outcome is valid.
pub(crate) fn validity(outcomes: Outcomes<bool>) -> bool {
    outcomes.is_complete && outcomes.results.into_iter().all(|valid| valid)
}

/// Errors present under every outcome, or the engine failure when the outcomes disagree on
/// validity or share no error. `root` gives an error of the whole schema for the whole instance.
pub(crate) fn errors<'i>(
    outcomes: Outcomes<Vec<ValidationError<'i>>>,
    root: impl FnOnce() -> ValidationError<'i>,
) -> Vec<ValidationError<'i>> {
    let Outcomes {
        results,
        is_complete,
        error,
        sites,
    } = outcomes;
    let (shared, others) = split_shared(results);
    if is_complete && (others.is_empty() || !shared.is_empty()) {
        return shared;
    }
    vec![undecided(others, sites, root()).into_unfinished_match(error)]
}

/// The keyword whose outcome is unknown: the one that reached a match with its instance location,
/// if an error that only some results have depends on it, else the first keyword with such an error.
fn undecided<'i>(
    others: Vec<ValidationError<'i>>,
    mut sites: Vec<ValidationError<'static>>,
    root: ValidationError<'i>,
) -> ValidationError<'i> {
    let innermost = (0..sites.len())
        .filter(|&index| {
            others.is_empty() || others.iter().any(|error| decides(&sites[index], error))
        })
        .min_by_key(|&index| Reverse(sites[index].instance_path().as_str().len()));
    match innermost {
        Some(index) => root.moved_to(sites.swap_remove(index)),
        None => others.into_iter().next().unwrap_or(root),
    }
}

/// Whether the match at `site` decides if `error` is reported: its keyword reports the error, or a
/// keyword beside it that applies depending on it.
fn decides(site: &ValidationError<'_>, error: &ValidationError<'_>) -> bool {
    let site_path = site.evaluation_path().as_str();
    let (parent, dependents): (&str, &[&str]) = if let Some(parent) = site_path.strip_suffix("/if")
    {
        (parent, &["then", "else"])
    } else if let Some((parent, _)) = site_path.rsplit_once("/patternProperties/") {
        (parent, &["additionalProperties"])
    } else {
        (site_path, &[])
    };
    error.instance_path().is_within(site.instance_path())
        && (error.evaluation_path().is_within(site.evaluation_path())
            || error
                .evaluation_path()
                .as_str()
                .strip_prefix(parent)
                .and_then(|below| below.strip_prefix('/')?.split('/').next())
                .is_some_and(|keyword| dependents.contains(&keyword)))
}

/// The errors every result has, and the ones only some have.
fn split_shared(
    results: Vec<Vec<ValidationError<'_>>>,
) -> (Vec<ValidationError<'_>>, Vec<ValidationError<'_>>) {
    let keys: Vec<AHashSet<ErrorKey>> = results
        .iter()
        .map(|errors| errors.iter().map(error_key).collect())
        .collect();
    let mut shared = Vec::new();
    let mut others = Vec::new();
    for (index, errors) in results.into_iter().enumerate() {
        for error in errors {
            let key = error_key(&error);
            if !keys.iter().all(|keys| keys.contains(&key)) {
                others.push(error);
            } else if index == 0 {
                shared.push(error);
            }
        }
    }
    (shared, others)
}

/// What makes two runs' errors the same error.
type ErrorKey = (Location, Location, Location, String);

fn error_key(error: &ValidationError<'_>) -> ErrorKey {
    (
        error.instance_path().clone(),
        error.schema_path().clone(),
        error.evaluation_path().clone(),
        error.to_string(),
    )
}

#[cfg(test)]
mod tests {
    use crate::PatternOptions;
    use serde_json::{json, Value};
    use test_case::test_case;

    // With `backtrack_limit(1)` the engine cannot finish matching these against "abc":
    // `(?<=ab)c` would match it and `(?<=x)c` would not.
    const MATCHES: &str = "(?<=ab)c";
    const MISSES: &str = "(?<=x)c";
    const UNDECIDED: &str = "Error executing regex: Max limit for backtracking count exceeded";

    type Outcomes = (bool, Result<(), String>, Vec<String>, (bool, Vec<String>));

    fn validator(schema: &Value) -> crate::Validator {
        crate::options()
            .with_pattern_options(PatternOptions::fancy_regex().backtrack_limit(1))
            .build(schema)
            .expect("schema compiles")
    }

    fn outcomes(schema: &Value, instance: &Value) -> Outcomes {
        let validator = validator(schema);
        let evaluation = validator.evaluate(instance);
        (
            validator.is_valid(instance),
            validator
                .validate(instance)
                .map_err(|error| error.to_string()),
            validator
                .iter_errors(instance)
                .map(|error| error.to_string())
                .collect(),
            (
                evaluation.is_valid(),
                evaluation
                    .iter_errors()
                    .map(|entry| entry.error.to_string())
                    .collect(),
            ),
        )
    }

    fn undecided() -> Outcomes {
        (
            false,
            Err(UNDECIDED.to_owned()),
            vec![UNDECIDED.to_owned()],
            (false, vec![UNDECIDED.to_owned()]),
        )
    }

    fn valid() -> Outcomes {
        (true, Ok(()), Vec::new(), (true, Vec::new()))
    }

    #[test_case(
        &json!({"not": {"pattern": MATCHES}}),
        &json!({"valid": false, "details": [
            {"valid": false, "evaluationPath": "", "schemaLocation": "", "instanceLocation": ""},
            {
                "valid": false,
                "evaluationPath": "/not",
                "schemaLocation": "/not",
                "instanceLocation": "",
                "errors": {"pattern": UNDECIDED}
            }
        ]}) ;
        "undecided"
    )]
    #[test_case(
        &json!({"pattern": MATCHES, "maxLength": 1}),
        &json!({"valid": false, "details": [
            {"valid": false, "evaluationPath": "", "schemaLocation": "", "instanceLocation": ""},
            {
                "valid": false,
                "evaluationPath": "/maxLength",
                "schemaLocation": "/maxLength",
                "instanceLocation": "",
                "errors": {"maxLength": "\"abc\" is longer than 1 character"}
            }
        ]}) ;
        "shared error"
    )]
    #[test_case(
        &json!({"anyOf": [{"pattern": MATCHES}, {"type": "string"}]}),
        &json!({"valid": true, "details": [
            {"valid": true, "evaluationPath": "", "schemaLocation": "", "instanceLocation": ""}
        ]}) ;
        "valid under every outcome"
    )]
    fn unfinished_match_evaluation_keeps_only_what_every_outcome_shares(
        schema: &Value,
        expected: &Value,
    ) {
        let evaluation = validator(schema).evaluate(&json!("abc"));
        assert_eq!(
            &serde_json::to_value(evaluation.list()).expect("serializes"),
            expected
        );
    }

    #[test_case(&json!({"not": {"pattern": MATCHES}}), &json!("abc") ; "not over a match")]
    #[test_case(&json!({"not": {"pattern": MISSES}}), &json!("abc") ; "not over a miss")]
    #[test_case(&json!({"if": {"pattern": MATCHES}, "then": {"maxLength": 1}}), &json!("abc") ; "if picks the branch")]
    #[test_case(&json!({"oneOf": [{"pattern": MATCHES}, {"type": "string"}]}), &json!("abc") ; "oneOf counts the branch")]
    #[test_case(&json!({"patternProperties": {MATCHES: {"type": "integer"}}}), &json!({"abc": "x"}) ; "patternProperties applies the subschema")]
    #[test_case(
        &json!({"patternProperties": {MATCHES: {"type": "integer"}, "^z": true}}),
        &json!({"abc": "x"}) ;
        "patternProperties with several patterns"
    )]
    #[test_case(
        &json!({"patternProperties": {MATCHES: true}, "additionalProperties": false}),
        &json!({"abc": 1}) ;
        "additionalProperties excludes the key"
    )]
    #[test_case(
        &json!({"patternProperties": {MATCHES: {"type": "integer"}}, "additionalProperties": {"type": "string"}}),
        &json!({"abc": 1}) ;
        "additionalProperties schema"
    )]
    #[test_case(
        &json!({"properties": {"abc": true}, "patternProperties": {MATCHES: {"type": "integer"}}, "additionalProperties": false}),
        &json!({"abc": "x"}) ;
        "patternProperties over a declared property with additionalProperties false"
    )]
    #[test_case(
        &json!({"properties": {"abc": true}, "patternProperties": {MATCHES: {"type": "integer"}}, "additionalProperties": {}}),
        &json!({"abc": "x"}) ;
        "patternProperties over a declared property with additionalProperties schema"
    )]
    #[test_case(
        &json!({"properties": {"q": true}, "patternProperties": {MATCHES: true}, "additionalProperties": false}),
        &json!({"abc": 1}) ;
        "undeclared property with additionalProperties false"
    )]
    #[test_case(
        &json!({
            "properties": {"q": true},
            "patternProperties": {MATCHES: {"type": "integer"}},
            "additionalProperties": {"type": "string"}
        }),
        &json!({"abc": 1}) ;
        "undeclared property with additionalProperties schema"
    )]
    #[test_case(
        &json!({"patternProperties": {MATCHES: true}, "unevaluatedProperties": false}),
        &json!({"abc": 1}) ;
        "unevaluatedProperties excludes the key"
    )]
    fn unfinished_match_that_decides_the_outcome_is_an_error(schema: &Value, instance: &Value) {
        assert_eq!(outcomes(schema, instance), undecided());
    }

    #[test_case(&json!({"anyOf": [{"pattern": MATCHES}, {"type": "string"}]}) ; "anyOf with an accepting branch")]
    #[test_case(&json!({"anyOf": [{"pattern": MATCHES}, {"not": {"pattern": MATCHES}}]}) ; "anyOf over a match and its negation")]
    #[test_case(
        &json!({"if": {"pattern": MATCHES}, "then": {"minLength": 1}, "else": {"minLength": 1}}) ;
        "if with equal branches"
    )]
    fn unfinished_match_that_does_not_decide_the_outcome_is_ignored(schema: &Value) {
        assert_eq!(outcomes(schema, &json!("abc")), valid());
    }

    #[test]
    fn unfinished_match_keeps_the_errors_every_outcome_shares() {
        let schema = json!({"pattern": MATCHES, "maxLength": 1});
        let error = r#""abc" is longer than 1 character"#.to_owned();
        assert_eq!(
            outcomes(&schema, &json!("abc")),
            (
                false,
                Err(error.clone()),
                vec![error.clone()],
                (false, vec![error])
            )
        );
    }

    #[test]
    fn too_many_unfinished_matches_is_an_error() {
        let branches: Vec<Value> = "defghijk"
            .chars()
            .map(|letter| json!({"anyOf": [{"pattern": format!("(?<={letter})c")}, {"type": "string"}]}))
            .collect();
        assert_eq!(
            outcomes(&json!({"allOf": branches}), &json!("abc")),
            undecided()
        );
    }

    #[test_case(
        &json!({"properties": {"x": {"pattern": MATCHES}}}),
        &json!({"x": "abc"}),
        ("/properties/x/pattern", "/properties/x/pattern", "/x", json!("abc")) ;
        "pattern"
    )]
    #[test_case(
        &json!({"$defs": {"s": {"pattern": MATCHES}}, "properties": {"x": {"$ref": "#/$defs/s"}}}),
        &json!({"x": "abc"}),
        ("/$defs/s/pattern", "/properties/x/$ref/pattern", "/x", json!("abc")) ;
        "pattern behind a reference"
    )]
    #[test_case(
        &json!({"properties": {"o": {"patternProperties": {MATCHES: {"type": "integer"}}}}}),
        &json!({"o": {"abc": "x"}}),
        (
            "/properties/o/patternProperties/(?<=ab)c",
            "/properties/o/patternProperties/(?<=ab)c",
            "/o",
            json!({"abc": "x"}),
        ) ;
        "patternProperties"
    )]
    #[test_case(
        &json!({"properties": {"o": {"patternProperties": {MATCHES: true}, "additionalProperties": false}}}),
        &json!({"o": {"abc": 1}}),
        (
            "/properties/o/patternProperties/(?<=ab)c",
            "/properties/o/patternProperties/(?<=ab)c",
            "/o",
            json!({"abc": 1}),
        ) ;
        "additionalProperties"
    )]
    #[test_case(
        &json!({"properties": {"o": {"patternProperties": {MATCHES: true}, "unevaluatedProperties": false}}}),
        &json!({"o": {"abc": 1}}),
        (
            "/properties/o/unevaluatedProperties",
            "/properties/o/unevaluatedProperties",
            "/o",
            json!({"abc": 1}),
        ) ;
        "unevaluatedProperties"
    )]
    #[test_case(
        &json!({"properties": {"a": {"not": {"not": {"pattern": MATCHES}}}, "b": {"pattern": MATCHES}}}),
        &json!({"a": "abc", "b": "abc"}),
        (
            "/properties/b/pattern",
            "/properties/b/pattern",
            "/b",
            json!("abc"),
        ) ;
        "pattern met with its instance only under an assumed outcome"
    )]
    #[test_case(
        &json!({
            "$defs": {"t": {"patternProperties": {MATCHES: true}}},
            "properties": {
                "o": {"$ref": "#/$defs/t", "unevaluatedProperties": false},
                "q": {"$ref": "#/$defs/t", "unevaluatedProperties": false}
            }
        }),
        &json!({"q": {"abc": 1}}),
        (
            "/properties/q/unevaluatedProperties",
            "/properties/q/unevaluatedProperties",
            "/q",
            json!({"abc": 1}),
        ) ;
        "unevaluatedProperties through a reference other ones share"
    )]
    #[test_case(
        &json!({"$defs": {"s": {"not": {"pattern": MATCHES}}}, "properties": {"x": {"$ref": "#/$defs/s"}}}),
        &json!({"x": "abc"}),
        ("/$defs/s/not", "/properties/x/$ref/not", "/x", json!("abc")) ;
        "not behind a reference"
    )]
    #[test_case(
        &json!({"items": {"contains": {"pattern": MATCHES}}}),
        &json!([["abc"]]),
        ("/items/contains", "/items/contains", "/0", json!(["abc"])) ;
        "contains"
    )]
    #[test_case(
        &json!({"properties": {"x": {"if": {"not": {"pattern": MATCHES}}, "else": {"maxLength": 1}}}}),
        &json!({"x": "abc"}),
        ("/properties/x/if", "/properties/x/if", "/x", json!("abc")) ;
        "if"
    )]
    #[test_case(
        &json!({"items": {"propertyNames": {"pattern": MATCHES}}}),
        &json!([{"abc": 1}]),
        ("/items/propertyNames/pattern", "/items/propertyNames/pattern", "/0", json!({"abc": 1})) ;
        "propertyNames"
    )]
    #[test_case(
        &json!({
            "patternProperties": {MATCHES: {"minLength": 1}},
            "properties": {"o": {"properties": {"x": {"not": {"pattern": MATCHES}}}}}
        }),
        &json!({"abc": "z", "o": {"x": "abc"}}),
        ("/properties/o/properties/x/not", "/properties/o/properties/x/not", "/o/x", json!("abc")) ;
        "not beside a match that decides nothing"
    )]
    fn unfinished_match_error_names_the_innermost_located_keyword(
        schema: &Value,
        instance: &Value,
        expected: (&str, &str, &str, Value),
    ) {
        let error = validator(schema).validate(instance).expect_err("undecided");
        assert_eq!(
            (
                error.schema_path().to_string(),
                error.evaluation_path().to_string(),
                error.instance_path().to_string(),
                error.instance().clone().into_owned(),
                error.to_string(),
            ),
            (
                expected.0.to_owned(),
                expected.1.to_owned(),
                expected.2.to_owned(),
                expected.3,
                UNDECIDED.to_owned(),
            )
        );
    }

    // 30 `a`s and a `!` need more than 5,000 backtracking steps for `^(a|a)*\1b`.
    fn costly(index: usize) -> Value {
        Value::String(format!("{}!", "a".repeat(30 + index)))
    }

    fn costly_items_validator() -> crate::Validator {
        crate::options()
            .with_pattern_options(PatternOptions::fancy_regex().backtrack_limit(5_000))
            .build(&json!({"items": {"pattern": "^(a|a)*\\1b"}}))
            .expect("schema compiles")
    }

    // Comparing every error of one run with every error of another is quadratic in the error count.
    #[test]
    fn errors_beside_an_unfinished_match_are_matched_across_runs_in_linear_time() {
        const FAILING: usize = 100_000;
        let instance: Value = std::iter::once(costly(0))
            .chain((0..FAILING).map(|index| json!(format!("x{index}"))))
            .collect();
        assert_eq!(
            costly_items_validator().iter_errors(&instance).count(),
            FAILING
        );
    }

    // Matching each costly string again in every run hits the backtrack limit once per run.
    #[test]
    fn unfinished_matches_are_not_matched_again_in_later_runs() {
        let instance: Value = (0..300).map(costly).collect();
        let errors: Vec<String> = costly_items_validator()
            .iter_errors(&instance)
            .map(|error| error.to_string())
            .collect();
        assert_eq!(errors, vec![UNDECIDED.to_owned()]);
    }
}
