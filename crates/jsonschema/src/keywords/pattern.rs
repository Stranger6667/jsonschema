use crate::LazyInstance;
use std::{borrow::Cow, sync::Arc};

use crate::{
    compiler::{self, DeferredAbsoluteLocation},
    error::ValidationError,
    keywords::{BuiltinKeyword, CompilationResult},
    options::PatternEngineOptions,
    paths::{KeywordLocation, LazyEvaluationPath, LazyLocation, Location, RefTracker},
    regex::{
        contains_ecma_whitespace, AllMatch, Part, PatternOptimization, RegexEngine, SequenceMatcher,
    },
    types::JsonType,
    unfinished_matches::MatchSite,
    validator::{Validate, ValidationContext},
    Json, Node,
};
use serde_json::{Map, Value};

/// Validator for patterns that are simple prefixes (optimized path).
pub(crate) struct PrefixPatternValidator {
    prefix: String,
    pattern: String,
    location: KeywordLocation,
}

impl<F: Json> Validate<F> for PrefixPatternValidator {
    fn is_valid(&self, instance: &F::Node<'_>, _ctx: &mut ValidationContext) -> bool {
        if let Some(item) = instance.as_string() {
            item.starts_with(&self.prefix)
        } else {
            true
        }
    }

    fn validate<'i>(
        &self,
        instance: &F::Node<'i>,
        location: &LazyLocation,
        tracker: Option<&RefTracker>,
        _ctx: &mut ValidationContext,
    ) -> Result<(), ValidationError<'i>> {
        if let Some(item) = instance.as_string() {
            if !item.starts_with(&self.prefix) {
                return Err(ValidationError::pattern(
                    self.location.clone(),
                    crate::paths::capture_evaluation_path(tracker, &self.location),
                    location.into(),
                    instance.lazy_value(),
                    self.pattern.clone(),
                ));
            }
        }
        Ok(())
    }
}

/// Validator for patterns that are exact-match anchored patterns.
pub(crate) struct ExactPatternValidator {
    exact: String,
    pattern: String,
    location: KeywordLocation,
}

impl<F: Json> Validate<F> for ExactPatternValidator {
    fn is_valid(&self, instance: &F::Node<'_>, _ctx: &mut ValidationContext) -> bool {
        if let Some(item) = instance.as_string() {
            item.as_ref() == self.exact
        } else {
            true
        }
    }

    fn validate<'i>(
        &self,
        instance: &F::Node<'i>,
        location: &LazyLocation,
        tracker: Option<&RefTracker>,
        _ctx: &mut ValidationContext,
    ) -> Result<(), ValidationError<'i>> {
        if let Some(item) = instance.as_string() {
            if item.as_ref() != self.exact {
                return Err(ValidationError::pattern(
                    self.location.clone(),
                    crate::paths::capture_evaluation_path(tracker, &self.location),
                    location.into(),
                    instance.lazy_value(),
                    self.pattern.clone(),
                ));
            }
        }
        Ok(())
    }
}

/// Validator for `^(a|b|c)$` alternation patterns (linear scan).
pub(crate) struct AlternationPatternValidator {
    alternatives: Vec<String>,
    pattern: String,
    location: KeywordLocation,
}

impl<F: Json> Validate<F> for AlternationPatternValidator {
    fn is_valid(&self, instance: &F::Node<'_>, _ctx: &mut ValidationContext) -> bool {
        if let Some(item) = instance.as_string() {
            self.alternatives
                .iter()
                .any(|a| a.as_str() == item.as_ref())
        } else {
            true
        }
    }

    fn validate<'i>(
        &self,
        instance: &F::Node<'i>,
        location: &LazyLocation,
        tracker: Option<&RefTracker>,
        _ctx: &mut ValidationContext,
    ) -> Result<(), ValidationError<'i>> {
        if let Some(item) = instance.as_string() {
            if !self
                .alternatives
                .iter()
                .any(|a| a.as_str() == item.as_ref())
            {
                return Err(ValidationError::pattern(
                    self.location.clone(),
                    crate::paths::capture_evaluation_path(tracker, &self.location),
                    location.into(),
                    instance.lazy_value(),
                    self.pattern.clone(),
                ));
            }
        }
        Ok(())
    }
}

/// Validator for `^\S*$` — rejects any string containing ECMA-262 whitespace.
pub(crate) struct NoWhitespacePatternValidator {
    pattern: String,
    location: KeywordLocation,
}

impl<F: Json> Validate<F> for NoWhitespacePatternValidator {
    fn is_valid(&self, instance: &F::Node<'_>, _ctx: &mut ValidationContext) -> bool {
        if let Some(item) = instance.as_string() {
            !contains_ecma_whitespace(&item)
        } else {
            true
        }
    }

    fn validate<'i>(
        &self,
        instance: &F::Node<'i>,
        location: &LazyLocation,
        tracker: Option<&RefTracker>,
        _ctx: &mut ValidationContext,
    ) -> Result<(), ValidationError<'i>> {
        if let Some(item) = instance.as_string() {
            if contains_ecma_whitespace(&item) {
                return Err(ValidationError::pattern(
                    self.location.clone(),
                    crate::paths::capture_evaluation_path(tracker, &self.location),
                    location.into(),
                    instance.lazy_value(),
                    self.pattern.clone(),
                ));
            }
        }
        Ok(())
    }
}

pub(crate) struct PatternValidator<R> {
    regex: Arc<R>,
    /// Original schema pattern, kept for error messages. The compiled `regex` stores the
    /// ECMA->Rust translated form (e.g. `\S` expanded into a verbose class), which is unreadable.
    pattern: String,
    location: KeywordLocation,
    /// The resource `pattern` is in.
    base: Option<DeferredAbsoluteLocation>,
}

impl<R: RegexEngine, F: Json> Validate<F> for PatternValidator<R> {
    fn validate<'i>(
        &self,
        instance: &F::Node<'i>,
        location: &LazyLocation,
        tracker: Option<&RefTracker>,
        ctx: &mut ValidationContext,
    ) -> Result<(), ValidationError<'i>> {
        if let Some(item) = instance.as_string() {
            if !self.is_match(&item, ctx, || {
                MatchSite::located(&self.location, self.base.as_ref(), tracker, location)
            }) {
                return Err(ValidationError::pattern(
                    self.location.clone(),
                    crate::paths::capture_evaluation_path(tracker, &self.location),
                    location.into(),
                    instance.lazy_value(),
                    self.pattern.clone(),
                ));
            }
        }
        Ok(())
    }

    fn is_valid(&self, instance: &F::Node<'_>, ctx: &mut ValidationContext) -> bool {
        if let Some(item) = instance.as_string() {
            if R::MATCH_OUT_OF_LINE {
                return self.is_match_out_of_line(&item, ctx);
            }
            return self.is_match(&item, ctx, || MatchSite::Unlocated);
        }
        true
    }
}

impl<R: RegexEngine + 'static> PatternValidator<R> {
    fn boxed<F: Json>(
        ctx: &compiler::Context<F>,
        pattern: &str,
        regex: Arc<R>,
    ) -> Box<dyn Validate<F>> {
        Box::new(PatternValidator {
            regex,
            pattern: pattern.to_owned(),
            location: ctx.keyword_location(BuiltinKeyword::Pattern),
            base: ctx.deferred_absolute_location(),
        })
    }
}

impl<R: RegexEngine> PatternValidator<R> {
    #[inline(never)]
    fn is_match_out_of_line(&self, item: &str, ctx: &mut ValidationContext) -> bool {
        self.is_match(item, ctx, || MatchSite::Unlocated)
    }

    #[inline]
    fn is_match(
        &self,
        item: &str,
        ctx: &mut ValidationContext,
        site: impl FnOnce() -> MatchSite,
    ) -> bool {
        ctx.is_match(&*self.regex, item, site)
    }
}

#[inline]
pub(crate) fn compile<'a, F: Json>(
    ctx: &compiler::Context<F>,
    _: &'a Map<String, Value>,
    schema: &'a Value,
) -> Option<CompilationResult<'a, F>> {
    if let Value::String(item) = schema {
        // Try literal optimizations before compiling a full regex.
        match ctx.analyze_pattern(item) {
            Some(PatternOptimization::Exact(exact)) => {
                return Some(Ok(Box::new(ExactPatternValidator {
                    exact,
                    pattern: item.clone(),
                    location: ctx.keyword_location(BuiltinKeyword::Pattern),
                })));
            }
            Some(PatternOptimization::Prefix(prefix)) => {
                return Some(Ok(Box::new(PrefixPatternValidator {
                    prefix,
                    pattern: item.clone(),
                    location: ctx.keyword_location(BuiltinKeyword::Pattern),
                })));
            }
            Some(PatternOptimization::Alternation(alternatives)) => {
                return Some(Ok(Box::new(AlternationPatternValidator {
                    alternatives,
                    pattern: item.clone(),
                    location: ctx.keyword_location(BuiltinKeyword::Pattern),
                })));
            }
            Some(PatternOptimization::NoWhitespace) => {
                return Some(Ok(Box::new(NoWhitespacePatternValidator {
                    pattern: item.clone(),
                    location: ctx.keyword_location(BuiltinKeyword::Pattern),
                })));
            }
            None => {}
        }
        if let Some(sequence) = ctx.get_or_compile_sequence(item) {
            let options = ctx.config().pattern_options();
            if !options.has_limits() {
                return Some(Ok(PatternValidator::boxed(ctx, item, sequence)));
            }
            let sequence = Arc::clone(&sequence.sequence);
            return Some(match options {
                PatternEngineOptions::FancyRegex { .. } => match ctx.get_or_compile_regex(item) {
                    Ok(fallback) => Ok(PatternValidator::boxed(
                        ctx,
                        item,
                        Arc::new(SequenceMatcher { sequence, fallback }),
                    )),
                    Err(()) => Err(invalid_regex(ctx, schema)),
                },
                PatternEngineOptions::Regex { .. } => {
                    match ctx.get_or_compile_standard_regex(item) {
                        Ok(fallback) => Ok(PatternValidator::boxed(
                            ctx,
                            item,
                            Arc::new(SequenceMatcher { sequence, fallback }),
                        )),
                        Err(()) => Err(invalid_regex(ctx, schema)),
                    }
                }
            });
        }
        // Fall back to regex compilation
        match ctx.config().pattern_options() {
            PatternEngineOptions::FancyRegex { .. } => {
                if let Some(regex) = all_match(ctx, item) {
                    return Some(Ok(PatternValidator::boxed(ctx, item, Arc::new(regex))));
                }
                let Ok(regex) = ctx.get_or_compile_regex(item) else {
                    return Some(Err(invalid_regex(ctx, schema)));
                };
                Some(Ok(PatternValidator::boxed(ctx, item, regex)))
            }
            PatternEngineOptions::Regex { .. } => {
                let Ok(regex) = ctx.get_or_compile_standard_regex(item) else {
                    return Some(Err(invalid_regex(ctx, schema)));
                };
                Some(Ok(PatternValidator::boxed(ctx, item, regex)))
            }
        }
    } else {
        let location = ctx.location().join("pattern");
        Some(Err(ValidationError::single_type_error(
            location.clone(),
            location,
            Location::new(),
            LazyInstance::Ready(Cow::Borrowed(schema)),
            JsonType::String,
        )))
    }
}

/// Leading lookaheads as separate lookaround-free regexes, when every part compiles as one.
fn all_match<F: Json>(ctx: &compiler::Context<F>, pattern: &str) -> Option<AllMatch> {
    ctx.ecma_262()?;
    jsonschema_regex::split_leading_lookaheads(pattern)?
        .iter()
        .map(|part| match ctx.get_or_compile_sequence(part) {
            Some(sequence) => Some(Part::Sequence(sequence)),
            None => ctx
                .get_or_compile_standard_regex(part)
                .ok()
                .map(Part::Regex),
        })
        .collect::<Option<Box<[_]>>>()
        .map(AllMatch)
}

fn invalid_regex<'a, F: Json>(
    ctx: &compiler::Context<F>,
    schema: &'a Value,
) -> ValidationError<'a> {
    ValidationError::format(
        ctx.location().join("pattern"),
        LazyEvaluationPath::SameAsSchemaPath,
        Location::new(),
        LazyInstance::Ready(Cow::Borrowed(schema)),
        "regex",
    )
}

#[cfg(test)]
mod tests {
    use crate::{tests_util, Draft, PatternOptions, PatternSyntax, Validator};
    use serde_json::{json, Value};
    use std::sync::LazyLock;
    use test_case::test_case;

    #[test_case(r"^(\w)\b\W$", "aβ", true; "word boundary before a non-ASCII letter")]
    #[test_case(r"^\bK\b$", "K", true; "word boundary at both ends")]
    #[test_case(r"^\B\W+\B$", "ßéİſ\u{212a}", true; "no folding without ignore case")]
    #[test_case(r"\B", "aβa", false; "no empty match inside a UTF-8 character")]
    fn regex_word_boundary(pattern: &str, text: &str, expected: bool) {
        let validator = crate::options()
            .with_pattern_options(PatternOptions::regex())
            .build(&json!({"pattern": pattern}))
            .unwrap();
        assert_eq!(validator.is_valid(&json!(text)), expected);
    }

    #[test]
    fn fancy_word_boundary_matches_with_backtrack_limit_one() {
        let schema = json!({"pattern": r"\bfoo\b"});
        let validator = crate::options()
            .with_pattern_options(PatternOptions::fancy_regex().backtrack_limit(1))
            .build(&schema)
            .unwrap();
        assert!(validator.is_valid(&json!("a foo")));
    }

    // Leading lookaheads must all hold at the start, then the rest must match from there.
    #[test_case(r"^(?=!+[^!*,;{}[\]~\n]+$)(?=(.*\w)).+$", "word", false; "negated glob without bang")]
    #[test_case(r"^(?=a|c)c", "cd", true; "lookahead alternation holds")]
    fn leading_lookaheads_match(pattern: &str, text: &str, is_matching: bool) {
        let schema = json!({"pattern": pattern});
        let validator = crate::validator_for(&schema).unwrap();
        assert_eq!(validator.is_valid(&json!(text)), is_matching);
        assert_eq!(validator.validate(&json!(text)).is_ok(), is_matching);
    }

    #[test_case(r"[]", "a", false; "empty class matches nothing")]
    #[test_case(r"^[A-\uDFFF]$", "\u{D7FF}", true; "range ending in a surrogate")]
    #[test_case(r"^[a\uD800-\uDFFF--b]$", "0", true; "range after a removed range")]
    #[test_case(r"^[a\uD800-\uD800--]$", "-", true; "doubled hyphen after a removed range")]
    fn ecma_262_patterns_rust_strings_read(pattern: &str, text: &str, is_matching: bool) {
        let schema = json!({"pattern": pattern});
        let validator = crate::validator_for(&schema).unwrap();
        assert_eq!(validator.is_valid(&json!(text)), is_matching);
    }

    #[test_case(r"^(?:(?:)(?:(?=(a))))?\1a$", "a", true; "optional sequence of an empty group and a lookahead")]
    #[test_case(r"^(?:(?:(?=b))+)?a$", "a", true; "optional repeated lookahead is never tried")]
    #[test_case(r"^(?:(?=b)){1,2}", "a", false; "required lookahead is tried")]
    fn quantified_groups_matching_only_the_empty_string(
        pattern: &str,
        text: &str,
        is_matching: bool,
    ) {
        let validator = crate::validator_for(&json!({"pattern": pattern})).unwrap();
        assert_eq!(validator.is_valid(&json!(text)), is_matching);
    }

    #[test_case(r"^(get|put|post)$", "get", true ; "alternation match get")]
    #[test_case(r"^(get|put|post)$", "GET", false ; "alternation case sensitive")]
    fn alternation_pattern_optimization(pattern: &str, text: &str, is_matching: bool) {
        let text = json!(text);
        let schema = json!({"pattern": pattern});
        let validator = crate::validator_for(&schema).unwrap();
        assert_eq!(validator.is_valid(&text), is_matching);
        assert_eq!(validator.validate(&text).is_ok(), is_matching);
    }

    #[test_case(r"^\S*$", "hello", true ; "no whitespace match")]
    #[test_case(r"^\S*$", "hello\tworld", false ; "no whitespace tab fail")]
    fn no_whitespace_pattern_optimization(pattern: &str, text: &str, is_matching: bool) {
        let text = json!(text);
        let schema = json!({"pattern": pattern});
        let validator = crate::validator_for(&schema).unwrap();
        assert_eq!(validator.is_valid(&text), is_matching);
        assert_eq!(validator.validate(&text).is_ok(), is_matching);
    }

    #[test_case(r"^.$", "\r", false; "dot carriage return")]
    #[test_case(r"^[a-\u{7A}--a--]$", "-", true; "escape ending a range before two doubled hyphens")]
    fn unicode_classes(pattern: &str, text: &str, is_matching: bool) {
        let schema = json!({"pattern": pattern});
        let text = json!(text);
        let fancy = crate::options()
            .with_pattern_options(PatternOptions::fancy_regex())
            .build(&schema)
            .unwrap();
        let regex = crate::options()
            .with_pattern_options(PatternOptions::regex())
            .build(&schema)
            .unwrap();
        for validator in [&fancy, &regex] {
            assert_eq!(validator.is_valid(&text), is_matching);
            assert_eq!(validator.validate(&text).is_ok(), is_matching);
        }
    }

    // The engine unrolls a bounded count into as many copies of the class, past the default size
    // limit; anchored at both ends the count is checked by counting characters, and at one edge
    // it collapses to its minimum, which matches the same strings.
    #[test_case(r"^.{0,262144}$", "", true; "zero minimum on empty")]
    #[test_case(r"^.{1,2097152}", "\na", false; "anchored start on a line feed")]
    fn huge_counts_at_default_limits(pattern: &str, text: &str, is_matching: bool) {
        let schema = json!({"pattern": pattern});
        let text = json!(text);
        let fancy = crate::options()
            .with_pattern_options(PatternOptions::fancy_regex())
            .build(&schema)
            .expect("builds within the default size limit");
        let regex = crate::options()
            .with_pattern_options(PatternOptions::regex())
            .build(&schema)
            .expect("builds within the default size limit");
        for validator in [&fancy, &regex] {
            assert_eq!(validator.is_valid(&text), is_matching);
            assert_eq!(validator.validate(&text).is_ok(), is_matching);
        }
    }

    #[test_case(r"^[\08]$"; "in a class")]
    fn nul_escape_followed_by_a_digit(pattern: &str) {
        let schema = json!({"pattern": pattern});
        assert!(crate::options()
            .with_pattern_options(PatternOptions::fancy_regex())
            .build(&schema)
            .is_err());
        assert!(crate::options()
            .with_pattern_options(PatternOptions::regex())
            .build(&schema)
            .is_err());
    }

    // Patterns answered without the regex engine: a character count, an ECMA whitespace scan and
    // a list of alternatives. `evaluate` reaches the keyword whatever the instance, so all three
    // entry points must agree on every instance type.
    #[test_case(r"^.{0,262144}$", &json!(42), true; "repeated class accepts numbers")]
    #[test_case(r"^.{0,262144}$", &json!("a\n"), false; "repeated class rejects a line feed")]
    #[test_case(r"^\S*$", &json!(null), true; "no whitespace accepts null")]
    #[test_case(r"^\S*$", &json!("ab"), true; "no whitespace accepts a string without spaces")]
    #[test_case(r"^(ab|cd)$", &json!(["ab"]), true; "alternation accepts arrays")]
    #[test_case(r"^(ab|cd)$", &json!("cd"), true; "alternation accepts a listed string")]
    fn patterns_without_the_engine_agree_across_entry_points(
        pattern: &str,
        instance: &Value,
        expected: bool,
    ) {
        let validator = crate::validator_for(&json!({"pattern": pattern})).unwrap();
        assert_eq!(
            (
                validator.is_valid(instance),
                validator.validate(instance).is_ok(),
                validator.evaluate(instance).flag().valid,
            ),
            (expected, expected, expected)
        );
    }

    // `x?` keeps the count in the engine instead of the character counter. Each `[ -~]` takes two
    // engine states, and the count puts the total just past 2^21, the most the backtracker can track.
    #[test_case("", true; "empty")]
    #[test_case("x", true; "optional prefix")]
    #[test_case("xab", true; "prefix and count")]
    #[test_case("a\nb", false; "line feed")]
    fn large_bounded_count_in_the_engine(text: &str, is_matching: bool) {
        // Shared between the cases: compiling this pattern takes nearly all of the test's time.
        static VALIDATORS: LazyLock<[Validator; 2]> = LazyLock::new(|| {
            let schema = json!({"type": "string", "pattern": r"^x?[ -~]{0,1049000}$"});
            let fancy = crate::options()
                .with_pattern_options(PatternOptions::fancy_regex().size_limit(1_000_000_000))
                .build(&schema)
                .expect("Schema should be valid");
            let regex = crate::options()
                .with_pattern_options(PatternOptions::regex().size_limit(1_000_000_000))
                .build(&schema)
                .expect("Schema should be valid");
            [fancy, regex]
        });
        let text = json!(text);
        for validator in VALIDATORS.iter() {
            assert_eq!(validator.is_valid(&text), is_matching);
            assert_eq!(validator.validate(&text).is_ok(), is_matching);
        }
    }

    #[test]
    fn fancy_regex_backtrack_limit_exceeded() {
        let schema = json!({"type": "string", "pattern": r"(?<=ab)c"});
        let validator = crate::options()
            .with_pattern_options(PatternOptions::fancy_regex().backtrack_limit(1))
            .build(&schema)
            .expect("Schema should be valid");

        let instance = json!("abc");
        let error = validator
            .validate(&instance)
            .expect_err("expected a validation error");
        assert!(
            matches!(
                error.kind(),
                crate::error::ValidationErrorKind::BacktrackLimitExceeded { .. }
            ),
            "expected BacktrackLimitExceeded, got {:?}",
            error.kind()
        );
        assert_eq!(
            error.to_string(),
            "Error executing regex: Max limit for backtracking count exceeded"
        );
    }

    #[test]
    fn malformed() {
        tests_util::assert_compile_error(
            &json!({"pattern": 5}),
            "5 is not of type \"string\"",
            "/pattern",
        );
    }

    fn build_with_cache(
        cache: &crate::PatternCache,
        options: PatternOptions<crate::FancyRegex>,
        schema: &Value,
    ) -> bool {
        crate::options()
            .with_pattern_options(options)
            .with_pattern_cache(cache.clone())
            .build(schema)
            .is_ok()
    }

    // One pattern under `pattern`, a `properties` subschema and `patternProperties`, each built
    // with `cache` and given an instance it accepts; `cached` reads what the build left in `cache`.
    fn build_three_ways<T>(
        cache: &crate::PatternCache,
        pattern: &str,
        cached: impl Fn() -> std::sync::Arc<T>,
    ) -> Vec<std::sync::Arc<T>> {
        let mut compiled = Vec::new();
        for schema in [
            json!({"pattern": pattern}),
            json!({"properties": {"name": {"pattern": pattern}}}),
            json!({"patternProperties": {(pattern): {"type": "string"}}}),
        ] {
            let validator = crate::options()
                .with_pattern_cache(cache.clone())
                .build(&schema)
                .expect("valid schema");
            let instance = if schema.get("pattern").is_some() {
                json!("abx")
            } else {
                json!({"name": "abx", "abx": "s"})
            };
            assert!(validator.is_valid(&instance));
            compiled.push(cached());
        }
        compiled
    }

    #[test]
    fn shared_pattern_cache_compiles_each_sequence_once() {
        let cache = crate::PatternCache::new();
        let pattern = "^[a-c]+x$";
        let compiled = build_three_ways(&cache, pattern, || {
            cache
                .sequence(pattern)
                .expect("cached")
                .expect("a sequence")
        });
        assert!(compiled
            .windows(2)
            .all(|pair| std::sync::Arc::ptr_eq(&pair[0], &pair[1])));
        // The engine is built only for a subject the sequence cannot decide.
        assert_eq!(cache.len(), 0);
    }

    #[test_case(crate::options().with_pattern_options(PatternOptions::fancy_regex().size_limit(10)); "fancy_regex")]
    #[test_case(crate::options().with_pattern_options(PatternOptions::regex().size_limit(10)); "regex")]
    fn shared_pattern_cache_keeps_failed_compiles(options: crate::ValidationOptions) {
        let cache = crate::PatternCache::new();
        let options = options.with_pattern_cache(cache.clone());
        let schema = json!({"pattern": "^[a-c]{1,1000}x$"});
        for _ in 0..2 {
            tests_util::assert_compile_error_with(
                &options,
                &schema,
                "\"^[a-c]{1,1000}x$\" is not a \"regex\"",
                "/pattern",
            );
        }
        assert_eq!(cache.len(), 1);
    }

    #[test]
    fn shared_pattern_cache_reports_cached_failure_without_compiling() {
        let cache = crate::PatternCache::new();
        cache.insert_fancy(
            crate::options::PatternEngineOptions::default(),
            "[a-c]+x$",
            Err(()),
        );
        assert!(!build_with_cache(
            &cache,
            PatternOptions::fancy_regex(),
            &json!({"pattern": "[a-c]+x$"})
        ));
    }

    #[test_case(&json!({"pattern": r"^.$"}), &json!("\r"), true; "dot")]
    #[test_case(&json!({"patternProperties": {r"^\S*$": false}}), &json!({"\u{feff}": 1}), false; "patternProperties non-whitespace class")]
    fn engine_syntax(schema: &Value, instance: &Value, expected: bool) {
        let fancy = crate::options()
            .with_pattern_options(PatternOptions::fancy_regex().syntax(PatternSyntax::Engine))
            .build(schema)
            .unwrap();
        let regex = crate::options()
            .with_pattern_options(PatternOptions::regex().syntax(PatternSyntax::Engine))
            .build(schema)
            .unwrap();
        for validator in [&fancy, &regex] {
            assert_eq!(validator.is_valid(instance), expected);
            assert_eq!(validator.validate(instance).is_ok(), expected);
        }
        let ecma = crate::options()
            .with_pattern_options(PatternOptions::regex().syntax(PatternSyntax::Ecma262))
            .build(schema)
            .unwrap();
        assert_eq!(ecma.is_valid(instance), !expected);
    }

    // Lookbehind is ECMA 262 and `fancy-regex` syntax; a `(?P<name>...)` group is neither ECMA 262 nor rejected by an engine.
    #[test_case(PatternOptions::regex(), r"(?P<name>a)", false; "ecma named group")]
    #[test_case(PatternOptions::regex().syntax(PatternSyntax::Engine), r"(?P<name>a)", true; "regex named group")]
    fn regex_format_follows_syntax<E>(options: PatternOptions<E>, instance: &str, expected: bool) {
        let validator = crate::options()
            .should_validate_formats(true)
            .with_pattern_options(options)
            .build(&json!({"format": "regex"}))
            .unwrap();
        let instance = json!(instance);
        assert_eq!(validator.is_valid(&instance), expected);
        assert_eq!(validator.validate(&instance).is_ok(), expected);
    }

    // `pattern` builds exactly the regular expressions `format: "regex"` accepts.
    #[test_case(r"(a)\1", true; "backreference")]
    #[test_case(r"(?<n>a)\k<m>", false; "backreference to another name")]
    fn regex_format_agrees_with_pattern(pattern: &str, is_valid: bool) {
        for draft in [Draft::Draft7, Draft::Draft202012] {
            let format = crate::options()
                .with_draft(draft)
                .should_validate_formats(true)
                .build(&json!({"format": "regex"}))
                .expect("a valid schema");
            assert_eq!(
                (
                    format.is_valid(&json!(pattern)),
                    crate::options()
                        .with_draft(draft)
                        .build(&json!({"pattern": pattern}))
                        .is_ok(),
                ),
                (is_valid, is_valid)
            );
        }
    }
}
