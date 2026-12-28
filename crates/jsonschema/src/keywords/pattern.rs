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
    #[test_case(r"^a\b.$", "ab", false; "no word boundary between ASCII letters")]
    #[test_case(r"^a\B.$", "aβ", false; "negated word boundary before a non-ASCII letter")]
    #[test_case(r"^a\B.$", "ab", true; "negated word boundary between ASCII letters")]
    #[test_case(r"^\bK\b$", "K", true; "word boundary at both ends")]
    #[test_case(r"^\B\W\B$", "é", true; "negated word boundary at both ends")]
    #[test_case(r"^\B$", "", true; "negated word boundary on empty input")]
    #[test_case(r"^\B\W+\B$", "ßéİſ\u{212a}", true; "no folding without ignore case")]
    #[test_case(r"^\\b\\B$", r"\b\B", true; "escaped backslashes before b and B")]
    #[test_case(r"^(?i:(?-i:\b)\w)$", "ſ", false; "word boundary inside a disabled modifier")]
    #[test_case(r"^(?i:\w)\b$", "\u{212a}", false; "word boundary after a modifier group")]
    #[test_case(r"^a\b(?i:β\b)$", "aβ", false; "ignore case on the last boundary")]
    #[test_case(r"^(?i:a\B)β\B$", "aβ", false; "ignore case on the first negated boundary")]
    #[test_case(r"(?i)\bfoo\b", "Fooβ", true; "ignore case before a non-ASCII letter")]
    #[test_case(r"(?i)^a\B.$", "Aβ", false; "ignore case with a negated word boundary")]
    #[test_case(r"^a\b(?i:.\b)", "aβa", true; "word boundaries inside and outside a modifier group")]
    #[test_case(r"^((?i)a)\b.$", "aβ", true; "standalone flag ends with its group")]
    #[test_case(r"(?i)^a(?-i)\b.$", "aβ", true; "standalone flag disabled")]
    #[test_case(r"\B", "aβa", false; "no empty match inside a UTF-8 character")]
    #[test_case(r"^[\b]\ba$", "\x08a", true; "backspace before a word boundary")]
    fn regex_word_boundary(pattern: &str, text: &str, expected: bool) {
        let validator = crate::options()
            .with_pattern_options(PatternOptions::regex())
            .build(&json!({"pattern": pattern}))
            .unwrap();
        assert_eq!(validator.is_valid(&json!(text)), expected);
    }

    #[test]
    fn custom_patterns_are_local_to_one_build() {
        use std::sync::{
            atomic::{AtomicUsize, Ordering},
            Arc,
        };

        let schema = json!({
            "patternProperties": {"^x$": {"pattern": "^x$"}},
            "unevaluatedProperties": false
        });
        let cache = crate::PatternCache::new();
        let options = crate::options().with_pattern_cache(cache);
        let calls = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&calls);
        let custom = options.clone().with_pattern_compiler(move |pattern| {
            counter.fetch_add(1, Ordering::Relaxed);
            (pattern == "^x$").then_some(|text: &str| text == "y")
        });
        let validator = custom.build(&schema).unwrap();
        assert!(validator.is_valid(&json!({"y": "y"})));
        assert!(!validator.is_valid(&json!({"y": "x"})));
        assert_eq!(calls.load(Ordering::Relaxed), 1);
        assert!(!options.build(&schema).unwrap().is_valid(&json!({"y": "y"})));
        assert!(custom.build(&json!({"pattern": "other"})).is_err());
    }

    #[test]
    fn engine_syntax_retains_unicode_word_boundary() {
        let validator = crate::options()
            .with_pattern_options(PatternOptions::regex().syntax(PatternSyntax::Engine))
            .build(&json!({"pattern": r"^a\b."}))
            .unwrap();
        assert!(!validator.is_valid(&json!("aβ")));
        assert!(validator.is_valid(&json!("a!")));
    }

    #[test]
    fn word_boundary_in_property_names() {
        let schema = json!({"patternProperties": {r"^a\b": false}});
        let validator = crate::options()
            .with_pattern_options(PatternOptions::regex())
            .build(&schema)
            .unwrap();
        assert!(!validator.is_valid(&json!({"aβ": 1})));
        assert!(validator.is_valid(&json!({"ab": 1})));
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

    #[test]
    fn word_boundary_keeps_the_size_limit() {
        let schema = json!({"pattern": r"^\b[a-z]{256}$"});
        crate::options()
            .with_pattern_options(PatternOptions::regex().size_limit(100_000))
            .build(&schema)
            .unwrap();
        assert!(crate::options()
            .with_pattern_options(PatternOptions::regex().size_limit(100))
            .build(&schema)
            .is_err());
    }

    // Leading lookaheads must all hold at the start, then the rest must match from there.
    #[test_case(r"^(?=[^!*,;{}[\]~\n]+$)(?=(.*\w)).+$", "word", true; "class and word")]
    #[test_case(r"^(?=[^!*,;{}[\]~\n]+$)(?=(.*\w)).+$", "a,b", false; "excluded character")]
    #[test_case(r"^(?=[^!*,;{}[\]~\n]+$)(?=(.*\w)).+$", "--", false; "no word character")]
    #[test_case(r"^(?=[^!*,;{}[\]~\n]+$)(?=(.*\w)).+$", "a\nb", false; "newline")]
    #[test_case(r"^(?=[^!*,;{}[\]~\n]+$)(?=(.*\w)).+$", "", false; "empty")]
    #[test_case(r"^(?=[^!*,;{}[\]~\n]+$)(?=(.*\w)).+$", "é-1", true; "non-ascii before a digit")]
    #[test_case(r"^(?=!+[^!*,;{}[\]~\n]+$)(?=(.*\w)).+$", "!!word", true; "negated glob")]
    #[test_case(r"^(?=!+[^!*,;{}[\]~\n]+$)(?=(.*\w)).+$", "word", false; "negated glob without bang")]
    #[test_case(r"^(?=!+[^!*,;{}[\]~\n]+$)(?=(.*\w)).+$", "!!", false; "only bangs")]
    #[test_case(r"^(?=a|b)c", "c", false; "lookahead alternation fails")]
    #[test_case(r"^(?=a|c)c", "cd", true; "lookahead alternation holds")]
    #[test_case(r"^(?=.*\d)(?=.*[a-z])\w{4,}$", "ab12", true; "password style")]
    #[test_case(r"^(?=.*\d)(?=.*[a-z])\w{4,}$", "abcd", false; "password style missing digit")]
    #[test_case(r"^(?=(a))\1b", "aab", false; "backreference to a lookahead group")]
    #[test_case(r"^(?=(a))\1b", "ab", true; "backreference to a lookahead group holds")]
    #[test_case(r"^(?=.{1,262144}$)[a-z]", "ab", true; "huge count in a lookahead")]
    #[test_case(r"^(?=.{1,262144}$)[a-z]", "a\nb", false; "huge count in a lookahead on a line feed")]
    #[test_case(r"^(?=.*[A-Z])(?=.*\d)[\s\S]{8,204800}$", "Abcdefg1", true; "huge count after lookaheads")]
    #[test_case(r"^(?=.*[A-Z])(?=.*\d)[\s\S]{8,204800}$", "Abcdef1", false; "huge count after lookaheads under min")]
    fn leading_lookaheads_match(pattern: &str, text: &str, is_matching: bool) {
        let schema = json!({"pattern": pattern});
        let validator = crate::validator_for(&schema).unwrap();
        assert_eq!(validator.is_valid(&json!(text)), is_matching);
        assert_eq!(validator.validate(&json!(text)).is_ok(), is_matching);
    }

    #[test_case(r"^[^]$", "x", true; "negated empty class matches a character")]
    #[test_case(r"^[^]$", "\n", true; "negated empty class matches a line feed")]
    #[test_case(r"^a[^]*$", "a\nb", true; "repeated negated empty class")]
    #[test_case(r"[]", "a", false; "empty class matches nothing")]
    #[test_case(r"^a[]?$", "a", true; "optional empty class")]
    #[test_case(r"^(?=[^])a", "a", true; "negated empty class in a lookahead")]
    #[test_case(r"\uD800", "a", false; "lone surrogate escape matches nothing")]
    #[test_case(r"^[^\uD800]$", "a", true; "negated class of a lone surrogate")]
    #[test_case(r"^[A-\uDFFF]$", "\u{D7FF}", true; "range ending in a surrogate")]
    #[test_case(r"^\ud83d\ude00$", "\u{1F600}", true; "lowercase surrogate pair")]
    #[test_case(r"^\uD83D\uDE00$", "\u{1F600}", true; "uppercase surrogate pair")]
    #[test_case(r"^[\uD800^]$", "a", false; "caret after a removed surrogate is a literal")]
    #[test_case(r"^[\uD800^a]$", "a", true; "caret after a removed surrogate does not negate")]
    #[test_case(r"^[a\uD800-\uD800-z]$", "b", false; "hyphen after a removed range is a literal")]
    #[test_case(r"^[a\uD800-\uD800-z]$", "-", true; "hyphen after a removed range matches itself")]
    #[test_case(r"^[a\uD800-\uDFFF--b]$", "0", true; "range after a removed range")]
    #[test_case(r"^[a\uD800-\uD800--]$", "-", true; "doubled hyphen after a removed range")]
    fn ecma_262_patterns_rust_strings_read(pattern: &str, text: &str, is_matching: bool) {
        let schema = json!({"pattern": pattern});
        let validator = crate::validator_for(&schema).unwrap();
        assert_eq!(validator.is_valid(&json!(text)), is_matching);
    }

    #[test_case(r"(?:)?b", "ab", true; "optional empty group")]
    #[test_case(r"^a(?:)*$", "a", true; "repeated empty group")]
    #[test_case(r"^(?:(?:)+?)?a$", "a", true; "optional repeated empty group")]
    #[test_case(r"^(?:(?:)(?:(?=(a))))?\1a$", "a", true; "optional sequence of an empty group and a lookahead")]
    #[test_case(r"^(?:(?:(?=b))+)?a$", "a", true; "optional repeated lookahead is never tried")]
    #[test_case(r"^(?i:)+a$", "a", true; "empty group with modifiers")]
    #[test_case(r"^(?:(?=b))?a$", "a", true; "optional lookahead is never tried")]
    #[test_case(r"^(?:(?<=b))*a$", "a", true; "repeated lookbehind is never tried")]
    #[test_case(r"^(?:(?=b)){1,2}", "a", false; "required lookahead is tried")]
    #[test_case(r"^(?:(?=a))+a$", "a", true; "required lookahead holds")]
    #[test_case(r"^(?:(?=(a)))?\1a$", "a", true; "group in an optional lookahead stays unset")]
    #[test_case(r"^(?:(?=(a))){2}\1$", "a", true; "group in a required lookahead is set")]
    fn quantified_groups_matching_only_the_empty_string(
        pattern: &str,
        text: &str,
        is_matching: bool,
    ) {
        let validator = crate::validator_for(&json!({"pattern": pattern})).unwrap();
        assert_eq!(validator.is_valid(&json!(text)), is_matching);
    }

    #[test_case("^(?!eo:)", "eo:bands", false)]
    #[test_case("^(?!eo:)", "proj:epsg", true)]
    fn negative_lookbehind_match(pattern: &str, text: &str, is_matching: bool) {
        let text = json!(text);
        let schema = json!({"pattern": pattern});
        let validator = crate::validator_for(&schema).unwrap();
        assert_eq!(validator.is_valid(&text), is_matching);
    }

    #[test_case(r"^[a-z&&^b]+$", "d"; "class intersection syntax is literal")]
    #[test_case(r"^[a-z--b]$", "0"; "adjacent ranges with doubled hyphen")]
    #[test_case(r"^[\w--z]$", "-"; "word class escape before doubled hyphen")]
    #[test_case(r"^[\d--z]$", "-"; "digit class escape before doubled hyphen")]
    #[test_case(r"^[a~~b]$", "~"; "class symmetric difference syntax is literal")]
    #[test_case(r"^[[a]]$", "a]"; "nested class opener is literal")]
    fn class_set_syntax(pattern: &str, text: &str) {
        let validator = crate::validator_for(&json!({"pattern": pattern})).unwrap();
        assert!(validator.is_valid(&json!(text)));
    }

    #[test]
    fn location() {
        tests_util::assert_schema_location(&json!({"pattern": "^f"}), &json!("b"), "/pattern");
    }

    #[test_case("^/", "/api/users", true)]
    #[test_case("^/", "api/users", false)]
    #[test_case("^x-", "x-custom-header", true)]
    #[test_case("^x-", "custom-header", false)]
    #[test_case("^foo", "foobar", true)]
    #[test_case("^foo", "barfoo", false)]
    #[test_case("^\\/", "/api/users", true; "escaped slash match")]
    #[test_case("^\\/", "api/users", false; "escaped slash no match")]
    fn prefix_pattern_optimization(pattern: &str, text: &str, is_matching: bool) {
        let text = json!(text);
        let schema = json!({"pattern": pattern});
        let validator = crate::validator_for(&schema).unwrap();
        assert_eq!(validator.is_valid(&text), is_matching);
    }

    #[test_case("^\\$ref$", "$ref", true; "dollar ref exact match")]
    #[test_case("^\\$ref$", "$refs", false; "dollar ref suffix no match")]
    #[test_case("^\\$ref$", "ref", false; "dollar ref no dollar no match")]
    #[test_case("^\\$ref$", "$ref_", false; "dollar ref trailing no match")]
    fn exact_pattern_optimization(pattern: &str, text: &str, is_matching: bool) {
        let text = json!(text);
        let schema = json!({"pattern": pattern});
        let validator = crate::validator_for(&schema).unwrap();
        assert_eq!(validator.is_valid(&text), is_matching);
        assert_eq!(validator.validate(&text).is_ok(), is_matching);
    }

    #[test_case(r"^(get|put|post)$", "get", true ; "alternation match get")]
    #[test_case(r"^(get|put|post)$", "put", true ; "alternation match put")]
    #[test_case(r"^(get|put|post)$", "post", true ; "alternation match post")]
    #[test_case(r"^(get|put|post)$", "patch", false ; "alternation no match")]
    #[test_case(r"^(get|put|post)$", "GET", false ; "alternation case sensitive")]
    fn alternation_pattern_optimization(pattern: &str, text: &str, is_matching: bool) {
        let text = json!(text);
        let schema = json!({"pattern": pattern});
        let validator = crate::validator_for(&schema).unwrap();
        assert_eq!(validator.is_valid(&text), is_matching);
        assert_eq!(validator.validate(&text).is_ok(), is_matching);
    }

    #[test_case(r"^\S*$", "hello", true ; "no whitespace match")]
    #[test_case(r"^\S*$", "hello world", false ; "no whitespace space fail")]
    #[test_case(r"^\S*$", "hello\tworld", false ; "no whitespace tab fail")]
    #[test_case(r"^\S*$", "", true ; "no whitespace empty string")]
    fn no_whitespace_pattern_optimization(pattern: &str, text: &str, is_matching: bool) {
        let text = json!(text);
        let schema = json!({"pattern": pattern});
        let validator = crate::validator_for(&schema).unwrap();
        assert_eq!(validator.is_valid(&text), is_matching);
        assert_eq!(validator.validate(&text).is_ok(), is_matching);
    }

    #[test_case(r"^\s$", "\u{3000}", true; "space ideographic")]
    #[test_case(r"^\s$", "\u{2028}", true; "space line separator")]
    #[test_case(r"^\s$", "\u{2000}", true; "space en quad")]
    #[test_case(r"^\s$", "\u{1680}", true; "space ogham")]
    #[test_case(r"^\s$", "\u{202f}", true; "space narrow no-break")]
    #[test_case(r"^\s$", "\u{205f}", true; "space medium mathematical")]
    #[test_case(r"^\s$", "\u{0085}", false; "space next line rejected")]
    #[test_case(r"^\S$", "\u{3000}", false; "non-space ideographic")]
    #[test_case(r"^\S$", "\u{2028}", false; "non-space line separator")]
    #[test_case(r"^\S$", "\u{0085}", true; "non-space next line")]
    #[test_case(r"^[\s]$", "\u{3000}", true; "set space ideographic")]
    #[test_case(r"^[^\s]$", "\u{3000}", false; "negated set space ideographic")]
    #[test_case(r"^[^\s]$", "\u{0085}", true; "negated set next line")]
    #[test_case(r"^[a\s]$", "\u{2028}", true; "mixed set line separator")]
    #[test_case(r"^.$", "\r", false; "dot carriage return")]
    #[test_case(r"^.$", "\u{2028}", false; "dot line separator")]
    #[test_case(r"^.$", "\u{2029}", false; "dot paragraph separator")]
    #[test_case(r"^a.b$", "a\u{85}b", true; "dot next line")]
    #[test_case(r"^[.]$", "\r", false; "dot in set is literal")]
    #[test_case(r"^\0$", "\0", true; "nul escape")]
    #[test_case(r"^\0$", "0", false; "nul escape is not a digit")]
    #[test_case(r"^[\0-\x1f]+$", "\0\x1f", true; "nul escape in a class range")]
    #[test_case(r"^[\b]$", "\x08", true; "backspace escape in a class")]
    #[test_case(r"^[\b]$", "b", false; "backspace escape in a class is not a letter")]
    #[test_case(r"^[\0-\b]+$", "\0\x08", true; "backspace escape as a range end")]
    #[test_case(r"^[a-\u{7A}--a]$", "5", true; "range from a hyphen after an escape ending a range")]
    #[test_case(r"^[a-\u{7A}--a]$", "{", false; "escape ending a range keeps its end")]
    #[test_case(r"^[a-\x7A--a]$", "A", true; "hex escape ending a range before a range from a hyphen")]
    #[test_case(r"^[\cA-\cZ--a]$", "5", true; "control escape ending a range before a range from a hyphen")]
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
    #[test_case(r"^.{0,262144}$", "a\nb", false; "line feed under dot")]
    #[test_case(r"^.{0,262144}$", "a\u{85}b", true; "next line under dot")]
    #[test_case(r"^[\s\S]{1,204800}$", "a\nb", true; "every character")]
    #[test_case(r"^[\s\S]{1,204800}$", "", false; "every character under min")]
    #[test_case(r"^[\S\s]{0,2147483647}$", "x", true; "largest count")]
    #[test_case(r"^[\x09\x0a\x0d -ÿ]{1,2097152}$", "ÿ\t", true; "range class at its last character")]
    #[test_case(r"^[\x09\x0a\x0d -ÿ]{1,2097152}$", "Ā", false; "range class past its last character")]
    #[test_case(r"[^\p{C}]{1,2048}", "\u{1}a", true; "unanchored count collapses")]
    #[test_case(r"[^\p{C}]{1,2048}", "\u{1}\n", false; "unanchored count rejects controls")]
    #[test_case(r"^.{1,2097152}", "", false; "anchored start on empty")]
    #[test_case(r"^.{1,2097152}", "\na", false; "anchored start on a line feed")]
    #[test_case(r"^.{1,2097152}", "a", true; "anchored start on a letter")]
    #[test_case(r"^(.){0,262144}$", "ab", true; "capture group around the class")]
    #[test_case(r"^(.{0,262144})$", "a\nb", false; "capture group around the count")]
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

    // A zero minimum drops its atom from the search, but the engine still rejects the atom.
    #[test_case(r"^[\p{Lettr}]{0,64}"; "unknown property in a class")]
    #[test_case(r"x\p{Bogus}{0,3}"; "unknown property")]
    fn unknown_property_under_a_zero_minimum(pattern: &str) {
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

    #[test_case(r"^\01$"; "outside a class")]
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

    #[test]
    fn huge_count_error_shows_the_pattern() {
        let validator = crate::validator_for(&json!({"pattern": r"^.{0,262144}$"})).unwrap();
        let instance = json!("a\n");
        let error = validator.validate(&instance).expect_err("line feed");
        assert_eq!(error.to_string(), r#""a\n" does not match "^.{0,262144}$""#);
        assert_eq!(error.schema_path().as_str(), "/pattern");
    }

    // Patterns answered without the regex engine: a character count, an ECMA whitespace scan and
    // a list of alternatives. `evaluate` reaches the keyword whatever the instance, so all three
    // entry points must agree on every instance type.
    #[test_case(r"^.{0,262144}$", &json!(42), true; "repeated class accepts numbers")]
    #[test_case(r"^.{0,262144}$", &json!("ab"), true; "repeated class accepts a string in the class")]
    #[test_case(r"^.{0,262144}$", &json!("a\n"), false; "repeated class rejects a line feed")]
    #[test_case(r"^\S*$", &json!(null), true; "no whitespace accepts null")]
    #[test_case(r"^\S*$", &json!("ab"), true; "no whitespace accepts a string without spaces")]
    #[test_case(r"^\S*$", &json!("a\u{a0}b"), false; "no whitespace rejects a no-break space")]
    #[test_case(r"^(ab|cd)$", &json!(["ab"]), true; "alternation accepts arrays")]
    #[test_case(r"^(ab|cd)$", &json!("cd"), true; "alternation accepts a listed string")]
    #[test_case(r"^(ab|cd)$", &json!("abcd"), false; "alternation rejects an unlisted string")]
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

    // Error messages must show the original schema pattern, not the ECMA->Rust translated form
    // (e.g. `\S` expanded into a verbose Unicode class).
    fn assert_original_pattern_in_error(validator: &crate::Validator) {
        let instance = json!("");
        let error = validator
            .validate(&instance)
            .expect_err("expected a validation error");
        assert_eq!(error.to_string(), r#""" does not match "^[\S]+$""#);
    }

    #[test]
    fn original_pattern_in_error() {
        let schema = json!({"pattern": r"^[\S]+$"});
        assert_original_pattern_in_error(
            &crate::options()
                .with_pattern_options(PatternOptions::fancy_regex())
                .build(&schema)
                .expect("Schema should be valid"),
        );
        assert_original_pattern_in_error(
            &crate::options()
                .with_pattern_options(PatternOptions::regex())
                .build(&schema)
                .expect("Schema should be valid"),
        );
    }

    #[test]
    fn test_regex_engine_validation() {
        let schema = json!({"pattern": "^[a-z]+$"});
        let validator = crate::options()
            .with_pattern_options(PatternOptions::regex())
            .build(&schema)
            .expect("Schema should be valid");

        let valid = json!("hello");
        assert!(validator.is_valid(&valid));
        let invalid = json!("Hello123");
        assert!(!validator.is_valid(&invalid));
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

    #[test]
    fn unsupported_by_regex_engine() {
        tests_util::assert_compile_error_with(
            &crate::options().with_pattern_options(PatternOptions::regex()),
            &json!({"pattern": "(?<=a)b"}),
            "\"(?<=a)b\" is not a \"regex\"",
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
    fn shared_pattern_cache_compiles_each_pattern_once() {
        let cache = crate::PatternCache::new();
        let pattern = "[a-c]+x$";
        let compiled = build_three_ways(&cache, pattern, || {
            cache
                .fancy(crate::options::PatternEngineOptions::default(), pattern)
                .expect("cached")
                .expect("compiled")
        });
        assert!(compiled
            .windows(2)
            .all(|pair| std::sync::Arc::ptr_eq(&pair[0], &pair[1])));
        assert_eq!(cache.len(), 1);
        // Later builds skip the sequence attempt too.
        assert!(cache.sequence(pattern).expect("attempted").is_err());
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

    #[test]
    fn shared_pattern_cache_is_keyed_by_engine_options() {
        let cache = crate::PatternCache::new();
        let schema = json!({"pattern": "^[a-c]{1,1000}x$"});
        assert!(!build_with_cache(
            &cache,
            PatternOptions::fancy_regex().size_limit(10),
            &schema
        ));
        assert!(build_with_cache(
            &cache,
            PatternOptions::fancy_regex(),
            &schema
        ));
        let validator = crate::options()
            .with_pattern_options(PatternOptions::regex())
            .with_pattern_cache(cache.clone())
            .build(&schema)
            .expect("valid schema");
        assert!(validator.is_valid(&json!("abx")));
        assert!(!validator.is_valid(&json!("x")));
        assert_eq!(cache.len(), 3);
    }

    #[test_case(&json!({"pattern": r"^\d+$"}), &json!("٣"), true; "digit class")]
    #[test_case(&json!({"pattern": r"^\w+$"}), &json!("é"), true; "word class")]
    #[test_case(&json!({"pattern": r"^\S*$"}), &json!("\u{feff}"), true; "non-whitespace class")]
    #[test_case(&json!({"pattern": r"^\s$"}), &json!("\u{85}"), true; "whitespace class")]
    #[test_case(&json!({"pattern": r"^.$"}), &json!("\r"), true; "dot")]
    #[test_case(&json!({"pattern": r"^[a-c&&[^b]]$"}), &json!("a"), true; "class intersection")]
    #[test_case(&json!({"pattern": r"^\d{1,3}$"}), &json!("٣٣"), true; "counted digit class")]
    #[test_case(&json!({"pattern": r"^\d+-\d+$"}), &json!("٣-٣"), true; "digit sequence")]
    #[test_case(&json!({"patternProperties": {r"^\d+$": false}}), &json!({"٣": 1}), false; "patternProperties")]
    #[test_case(&json!({"patternProperties": {r"^\S*$": false}}), &json!({"\u{feff}": 1}), false; "patternProperties non-whitespace class")]
    #[test_case(&json!({"patternProperties": {r"^\d+$": {}}, "additionalProperties": false}), &json!({"٣": 1}), true; "additionalProperties")]
    #[test_case(&json!({"patternProperties": {r"^\d+$": {}}, "unevaluatedProperties": false}), &json!({"٣": 1}), true; "unevaluatedProperties")]
    #[test_case(&json!({"properties": {"a": {}}, "patternProperties": {r"^\d+$": {}}, "additionalProperties": false}), &json!({"٣": 1}), true; "additionalProperties with properties")]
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
    #[test_case(PatternOptions::regex(), r"(?<=a)b", true; "ecma lookbehind")]
    #[test_case(PatternOptions::regex(), r"(?P<name>a)", false; "ecma named group")]
    #[test_case(PatternOptions::regex().syntax(PatternSyntax::Engine), r"(?<=a)b", false; "regex lookbehind")]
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

    // A backreference to a group that has not matched matches the empty string, and the class
    // escapes and `.` keep their ECMA 262 meaning beside a backreference or a lookbehind.
    #[test_case(r"^(?<n>x)\k<n>$", "xx", true; "named backreference")]
    #[test_case(r"^(?<n>x)\k<n>$", "x", false; "named backreference without a repeat")]
    #[test_case(r"^(?<n>x)\k<n>$", "xy", false; "named backreference to other text")]
    #[test_case(r"^(?:(?<n>a)|(?<n>b))\k<n>$", "bb", true; "duplicate name in the second branch")]
    #[test_case(r"^(?:(?<n>a)|(?<n>b))\k<n>$", "aa", true; "duplicate name in the first branch")]
    #[test_case(r"^(?:(?<n>a)|(?<n>b))\k<n>$", "ab", false; "duplicate name with other text")]
    #[test_case(r"^(?<$>.)\k<$>$", "aa", true; "dollar group name")]
    #[test_case(r"^(?<a>.)\k<a>$", "zz", true; "escaped group name")]
    #[test_case(r"^(?<n>\d)\k<n>$", "33", true; "digit class beside a named backreference")]
    #[test_case(r"^(?<n>\d)\k<n>$", "٣٣", false; "non-ascii digit beside a named backreference")]
    #[test_case(r"^(\w)\1$", "éé", false; "non-ascii letter beside a backreference")]
    #[test_case(r"^(?<n>.)\k<n>$", "\r\r", false; "dot beside a named backreference")]
    #[test_case(r"^(a)?\1b$", "b", true; "backreference to a group that did not match")]
    #[test_case(r"^(a)?\1b$", "aab", true; "backreference to a group that matched")]
    #[test_case(r"^(a)?\1b$", "ab", false; "backreference to a group that matched without a repeat")]
    #[test_case(r"^\1(a)$", "a", true; "forward backreference")]
    #[test_case(r"(?<=\d)x", "3x", true; "digit class in a lookbehind")]
    #[test_case(r"(?<=\d)x", "٣x", false; "non-ascii digit in a lookbehind")]
    fn ecma_backreferences(pattern: &str, text: &str, is_matching: bool) {
        let schema = json!({"pattern": pattern});
        let text = json!(text);
        for draft in [Draft::Draft7, Draft::Draft202012] {
            for options in [
                crate::options().with_draft(draft),
                crate::options()
                    .with_draft(draft)
                    .with_pattern_options(PatternOptions::fancy_regex()),
            ] {
                let validator = options.build(&schema).expect("a valid pattern");
                assert_eq!(
                    (
                        validator.is_valid(&text),
                        validator.validate(&text).is_ok(),
                        validator.evaluate(&text).flag().valid,
                    ),
                    (is_matching, is_matching, is_matching)
                );
            }
        }
    }

    // Names play no part in matching, so a named group needs no backtracking engine.
    #[test_case(r"^(?<$>x)$", "x", true; "dollar group name")]
    #[test_case(r"^(?<$>x)$", "y", false; "dollar group name on other text")]
    #[test_case(r"^(?:(?<n>a)|(?<n>b))$", "b", true; "duplicate group name")]
    fn named_groups(pattern: &str, text: &str, is_matching: bool) {
        let schema = json!({"pattern": pattern});
        let text = json!(text);
        let fancy = crate::options()
            .with_pattern_options(PatternOptions::fancy_regex())
            .build(&schema)
            .expect("a valid pattern");
        let regex = crate::options()
            .with_pattern_options(PatternOptions::regex())
            .build(&schema)
            .expect("a valid pattern");
        assert_eq!(
            (fancy.is_valid(&text), regex.is_valid(&text)),
            (is_matching, is_matching)
        );
    }

    #[test_case(r"(?<n>x)\k<n>"; "named backreference")]
    #[test_case(r"(a)\1"; "numbered backreference")]
    fn backreference_unsupported_by_regex_engine(pattern: &str) {
        tests_util::assert_compile_error_with(
            &crate::options().with_pattern_options(PatternOptions::regex()),
            &json!({"pattern": pattern}),
            &format!("{} is not a \"regex\"", json!(pattern)),
            "/pattern",
        );
    }

    // `pattern` builds exactly the regular expressions `format: "regex"` accepts.
    #[test_case(r"(?<n>x)\k<n>", true; "named backreference")]
    #[test_case(r"(?<$_>x)\k<$_>", true; "named backreference with a dollar name")]
    #[test_case(r"(?<a>x)\k<a>", true; "named backreference with an escaped name")]
    #[test_case(r"(?<π>x)\k<π>", true; "named backreference with a non-ascii name")]
    #[test_case(r"(?<n>a)|(?<n>b)", true; "duplicate name in different alternatives")]
    #[test_case(r"(a)\1", true; "backreference")]
    #[test_case(r"\1(a)", true; "forward backreference")]
    #[test_case(r"\k", false; "bare k escape")]
    #[test_case(r"\k<n>", false; "backreference to a missing name")]
    #[test_case(r"(?<n>a)\k<m>", false; "backreference to another name")]
    #[test_case(r"(?<n>a)\k", false; "bare k escape beside a named group")]
    #[test_case(r"(?<n>a)\k<n", false; "unclosed name reference")]
    #[test_case(r"(?<n>a)[\k<n>]", false; "named backreference in a class")]
    #[test_case(r"(?<a>x)(?<a>y)", false; "duplicate name in one alternative")]
    #[test_case(r"(?<a-b>x)", false; "dash in group name")]
    #[test_case(r"(a)\2", false; "backreference beyond the group count")]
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

    #[test_case(&json!({"patternProperties": {r"^(?<n>.)\k<n>$": false}}), &json!({"aa": 1}), false; "patternProperties")]
    #[test_case(&json!({"patternProperties": {r"^(?<n>.)\k<n>$": false}}), &json!({"ab": 1}), true; "patternProperties on another key")]
    #[test_case(&json!({"patternProperties": {r"^(?<n>.)\k<n>$": {}}, "additionalProperties": false}), &json!({"aa": 1}), true; "additionalProperties")]
    #[test_case(&json!({"patternProperties": {r"^(?<n>.)\k<n>$": {}}, "additionalProperties": false}), &json!({"ab": 1}), false; "additionalProperties on another key")]
    #[test_case(&json!({"propertyNames": {"pattern": r"^(?<n>.)\k<n>$"}}), &json!({"aa": 1}), true; "propertyNames")]
    #[test_case(&json!({"propertyNames": {"pattern": r"^(?<n>.)\k<n>$"}}), &json!({"ab": 1}), false; "propertyNames on another key")]
    fn named_backreference_in_keys(schema: &Value, instance: &Value, expected: bool) {
        for draft in [Draft::Draft7, Draft::Draft202012] {
            let validator = crate::options()
                .with_draft(draft)
                .build(schema)
                .expect("a valid schema");
            assert_eq!(
                (
                    validator.is_valid(instance),
                    validator.validate(instance).is_ok(),
                    validator.evaluate(instance).flag().valid,
                ),
                (expected, expected, expected)
            );
        }
    }

    #[test]
    fn engine_syntax_rejects_ecma_only_pattern() {
        assert!(crate::options()
            .with_pattern_options(PatternOptions::regex().syntax(PatternSyntax::Engine))
            .build(&json!({"pattern": r"^(?=a)a$"}))
            .is_err());
    }
}
