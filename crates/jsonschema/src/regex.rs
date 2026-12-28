use std::{
    convert::Infallible,
    sync::{Arc, OnceLock},
};

use crate::options::{PatternEngineOptions, PatternSyntax};

pub(crate) trait RegexEngine: Sized + Send + Sync {
    type Error: RegexError;
    /// Whether callers call the match out of line: inlined, a sequence match makes callers set up
    /// a stack frame even when they return early on a non-string.
    const MATCH_OUT_OF_LINE: bool = false;
    fn is_match(&self, text: &str) -> Result<bool, Self::Error>;
    /// The compiled pattern its errors name, for engines that can fail.
    fn pattern(&self) -> Option<&str> {
        None
    }
}

pub(crate) trait RegexError {
    /// The compiled pattern that failed.
    fn pattern(&self) -> &str;
    fn into_engine_error(self) -> fancy_regex::Error;
}

/// A `fancy-regex` runtime error, such as the configured backtrack limit being hit.
#[derive(Debug)]
pub(crate) struct FancyRegexError {
    pub(crate) error: fancy_regex::Error,
    pub(crate) pattern: Box<str>,
}

impl RegexError for FancyRegexError {
    fn pattern(&self) -> &str {
        &self.pattern
    }

    fn into_engine_error(self) -> fancy_regex::Error {
        self.error
    }
}

impl RegexError for Infallible {
    fn pattern(&self) -> &str {
        match *self {}
    }

    fn into_engine_error(self) -> fancy_regex::Error {
        match self {}
    }
}

impl RegexEngine for fancy_regex::Regex {
    type Error = FancyRegexError;

    fn pattern(&self) -> Option<&str> {
        Some(self.as_str())
    }

    fn is_match(&self, text: &str) -> Result<bool, Self::Error> {
        fancy_regex::Regex::is_match(self, text).map_err(|error| FancyRegexError {
            error,
            pattern: self.as_str().into(),
        })
    }
}

impl RegexEngine for regex::Regex {
    type Error = Infallible;

    fn pattern(&self) -> Option<&str> {
        Some(self.as_str())
    }

    fn is_match(&self, text: &str) -> Result<bool, Self::Error> {
        Ok(regex::Regex::is_match(self, text))
    }
}

pub(crate) type PatternCompiler = dyn Fn(&str) -> Option<CustomMatcher> + Send + Sync;

#[derive(Clone)]
pub(crate) struct CustomMatcher(pub(crate) Arc<dyn Fn(&str) -> bool + Send + Sync>);

impl std::fmt::Debug for CustomMatcher {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("CustomMatcher")
    }
}

/// A compiled `pattern`: characters counted for `^X{m,n}$` over one class, the engine otherwise.
#[derive(Debug, Clone)]
pub(crate) enum Compiled<R> {
    RepeatedClass(RepeatedClass),
    Engine(R),
    Custom(CustomMatcher),
}

impl<R: RegexEngine> RegexEngine for Compiled<R> {
    type Error = R::Error;

    #[inline]
    fn is_match(&self, text: &str) -> Result<bool, Self::Error> {
        match self {
            Self::RepeatedClass(class) => Ok(class.is_match(text)),
            Self::Engine(regex) => regex.is_match(text),
            Self::Custom(matcher) => Ok((matcher.0)(text)),
        }
    }

    fn pattern(&self) -> Option<&str> {
        match self {
            Self::RepeatedClass(_) | Self::Custom(_) => None,
            Self::Engine(regex) => regex.pattern(),
        }
    }
}

impl<R: RegexEngine> RegexEngine for Arc<R> {
    type Error = R::Error;

    fn pattern(&self) -> Option<&str> {
        (**self).pattern()
    }

    #[inline]
    fn is_match(&self, text: &str) -> Result<bool, Self::Error> {
        (**self).is_match(text)
    }
}

/// A [`jsonschema_regex::Sequence`], with `fallback` deciding the subjects it cannot.
#[derive(Debug)]
pub(crate) struct SequenceMatcher<R> {
    pub(crate) sequence: Arc<jsonschema_regex::Sequence>,
    pub(crate) fallback: R,
}

impl<R: RegexEngine> RegexEngine for SequenceMatcher<R> {
    type Error = R::Error;
    const MATCH_OUT_OF_LINE: bool = true;

    fn pattern(&self) -> Option<&str> {
        self.fallback.pattern()
    }

    #[inline]
    fn is_match(&self, text: &str) -> Result<bool, Self::Error> {
        match self.sequence.is_match(text.as_bytes()) {
            Some(matched) => Ok(matched),
            None => self.fallback.is_match(text),
        }
    }
}

/// A `regex::Regex` built on its first match. Only for patterns `Sequence::compile` accepts, whose
/// size budget keeps them far below the engine's default size limit.
#[derive(Debug)]
pub(crate) struct LazyRegex {
    translated: Arc<str>,
    regex: OnceLock<regex::Regex>,
}

impl LazyRegex {
    pub(crate) fn new(translated: Arc<str>) -> Self {
        Self {
            translated,
            regex: OnceLock::new(),
        }
    }
}

impl RegexEngine for LazyRegex {
    type Error = Infallible;

    fn pattern(&self) -> Option<&str> {
        Some(&self.translated)
    }

    fn is_match(&self, text: &str) -> Result<bool, Self::Error> {
        let regex = self.regex.get_or_init(|| {
            regex::Regex::new(&self.translated).expect("sequence patterns build without limits")
        });
        RegexEngine::is_match(regex, text)
    }
}

pub(crate) enum Part {
    Sequence(Arc<SequenceMatcher<LazyRegex>>),
    Regex(Arc<Compiled<regex::Regex>>),
}

/// Matches when every part does: the parts [`jsonschema_regex::split_leading_lookaheads`] makes
/// of a pattern, each compiled without lookaround support.
pub(crate) struct AllMatch(pub(crate) Box<[Part]>);

impl RegexEngine for AllMatch {
    type Error = Infallible;

    #[inline]
    fn is_match(&self, text: &str) -> Result<bool, Self::Error> {
        for part in &self.0 {
            let matched = match part {
                Part::Sequence(sequence) => sequence.is_match(text)?,
                Part::Regex(regex) => RegexEngine::is_match(&**regex, text)?,
            };
            if !matched {
                return Ok(false);
            }
        }
        Ok(true)
    }
}

/// [`RegexEngine`] for the patterns [`PatternOptimization`] covers.
#[derive(Clone)]
pub(crate) enum LiteralMatcher {
    Prefix {
        literal: String,
    },
    Exact {
        exact: String,
    },
    /// `^(a|b|c)$` — linear scan over a small sorted array.
    Alternation {
        alternatives: Vec<String>,
    },
    /// `^\S*$` — no ECMA-262 whitespace characters.
    NoWhitespace,
}

impl RegexEngine for LiteralMatcher {
    type Error = Infallible;

    #[allow(clippy::inline_always)]
    #[inline(always)]
    fn is_match(&self, text: &str) -> Result<bool, Self::Error> {
        match self {
            // Most keys differ in the first byte, which spares the comparison call.
            Self::Prefix { literal } => Ok(literal
                .as_bytes()
                .first()
                .is_none_or(|first| text.as_bytes().first() == Some(first))
                && text.starts_with(literal.as_str())),
            Self::Exact { exact } => Ok(text == exact.as_str()),
            Self::Alternation { alternatives } => {
                Ok(alternatives.iter().any(|a| a.as_str() == text))
            }
            Self::NoWhitespace => Ok(!contains_ecma_whitespace(text)),
        }
    }
}

/// Result of analyzing a regex pattern for literal-match optimizations.
#[derive(Debug, PartialEq)]
pub(crate) enum PatternOptimization {
    /// `^prefix` — use `starts_with(prefix)`.
    Prefix(String),
    /// `^exact$` — use `== exact`.
    Exact(String),
    /// `^(a|b|c)$` — linear scan over a small sorted array.
    Alternation(Vec<String>),
    /// `^\S*$` — no ECMA-262 whitespace characters.
    NoWhitespace,
}

impl From<PatternOptimization> for LiteralMatcher {
    fn from(optimization: PatternOptimization) -> Self {
        match optimization {
            PatternOptimization::Prefix(literal) => LiteralMatcher::Prefix { literal },
            PatternOptimization::Exact(exact) => LiteralMatcher::Exact { exact },
            PatternOptimization::Alternation(alternatives) => {
                LiteralMatcher::Alternation { alternatives }
            }
            PatternOptimization::NoWhitespace => LiteralMatcher::NoWhitespace,
        }
    }
}

pub(crate) use jsonschema_regex::contains_ecma_whitespace;
use jsonschema_regex::{RepeatedClass, Search};

/// `pattern`, translated as `translated`, as a character count or compiled by `build`.
fn compile<R>(
    pattern: &str,
    translated: &str,
    syntax: PatternSyntax,
    build: impl FnOnce(&str) -> Result<R, ()>,
) -> Result<Compiled<R>, ()> {
    if syntax == PatternSyntax::Engine {
        return build(translated).map(Compiled::Engine);
    }
    match jsonschema_regex::search_form(pattern, translated) {
        Some(Search::RepeatedClass(class)) => Ok(Compiled::RepeatedClass(class)),
        Some(Search::Collapsed(collapsed)) => build(&collapsed).map(Compiled::Engine),
        None => build(translated).map(Compiled::Engine),
    }
}

/// Build a fancy-regex matcher for `pattern`, translated as `translated`, applying engine limits;
/// `Err(())` on a rejected pattern.
pub(crate) fn build_fancy_regex(
    pattern: &str,
    translated: &str,
    backtrack_limit: Option<usize>,
    size_limit: Option<usize>,
    dfa_size_limit: Option<usize>,
    syntax: PatternSyntax,
) -> Result<Compiled<fancy_regex::Regex>, ()> {
    compile(pattern, translated, syntax, |translated| {
        let mut builder = fancy_regex::RegexBuilder::new(translated);
        if let Some(limit) = backtrack_limit {
            builder.backtrack_limit(limit);
        }
        if let Some(limit) = size_limit {
            builder.delegate_size_limit(limit);
        }
        if let Some(limit) = dfa_size_limit {
            builder.delegate_dfa_size_limit(limit);
        }
        builder.build().map_err(|_| ())
    })
}

/// Build a standard-regex matcher for `pattern`, translated as `translated`, applying engine
/// limits; `Err(())` on a rejected pattern.
pub(crate) fn build_standard_regex(
    pattern: &str,
    translated: &str,
    size_limit: Option<usize>,
    dfa_size_limit: Option<usize>,
    syntax: PatternSyntax,
) -> Result<Compiled<regex::Regex>, ()> {
    compile(pattern, translated, syntax, |translated| {
        let mut builder = regex::RegexBuilder::new(translated);
        if let Some(limit) = size_limit {
            builder.size_limit(limit);
        }
        if let Some(limit) = dfa_size_limit {
            builder.dfa_size_limit(limit);
        }
        builder.build().map_err(|_| ())
    })
}

/// Whether the engine builds `pattern` as written.
pub(crate) fn engine_accepts(options: PatternEngineOptions, pattern: &str) -> bool {
    match options {
        PatternEngineOptions::FancyRegex {
            backtrack_limit,
            size_limit,
            dfa_size_limit,
            ..
        } => build_fancy_regex(
            pattern,
            pattern,
            backtrack_limit,
            size_limit,
            dfa_size_limit,
            PatternSyntax::Engine,
        )
        .is_ok(),
        PatternEngineOptions::Regex {
            size_limit,
            dfa_size_limit,
            ..
        } => build_standard_regex(
            pattern,
            pattern,
            size_limit,
            dfa_size_limit,
            PatternSyntax::Engine,
        )
        .is_ok(),
    }
}

/// Analyze a pattern and return a [`PatternOptimization`] if one applies, or `None` if a full
/// regex engine is required. Shares [`jsonschema_regex::analyze_pattern`] with the codegen backend.
pub(crate) fn analyze_pattern(pattern: &str) -> Option<PatternOptimization> {
    Some(match jsonschema_regex::analyze_pattern(pattern)? {
        jsonschema_regex::PatternAnalysis::Prefix(prefix) => {
            PatternOptimization::Prefix(prefix.into_owned())
        }
        jsonschema_regex::PatternAnalysis::Exact(exact) => {
            PatternOptimization::Exact(exact.into_owned())
        }
        jsonschema_regex::PatternAnalysis::Alternation(alternatives) => {
            PatternOptimization::Alternation(alternatives)
        }
        jsonschema_regex::PatternAnalysis::NoWhitespace => PatternOptimization::NoWhitespace,
    })
}

#[cfg(test)]
mod tests {
    use super::{
        analyze_pattern, Compiled, CustomMatcher, LiteralMatcher, PatternOptimization, RegexEngine,
    };
    use test_case::test_case;

    #[test]
    fn custom_matcher_has_no_engine_pattern() {
        let matcher = CustomMatcher(std::sync::Arc::new(str::is_empty));
        assert_eq!(format!("{matcher:?}"), "CustomMatcher");
        assert_eq!(Compiled::<regex::Regex>::Custom(matcher).pattern(), None);
    }

    #[test_case("x-", "x-foo", true; "prefix present")]
    #[test_case("x-", "x-", true; "prefix only")]
    #[test_case("x-", "y-foo", false; "different first byte")]
    #[test_case("x-", "xy", false; "same first byte")]
    #[test_case("x-", "x", false; "shorter than prefix")]
    #[test_case("x-", "", false; "empty key")]
    #[test_case("", "anything", true; "empty prefix")]
    #[test_case("", "", true; "empty prefix and key")]
    fn literal_prefix(literal: &str, text: &str, expected: bool) {
        let matcher = LiteralMatcher::Prefix {
            literal: literal.to_owned(),
        };
        assert_eq!(matcher.is_match(text).unwrap(), expected);
    }

    #[test_case(r"^\S*$", Some(PatternOptimization::NoWhitespace) ; "no whitespace sentinel")]
    #[test_case(
        r"^(get|put|post)$",
        Some(PatternOptimization::Alternation(vec!["get".into(), "post".into(), "put".into()])) ;
        "sorted alternation"
    )]
    #[test_case(r"^(a|b|c^)$", None ; "invalid char in alternative")]
    #[test_case(r"^(x-foo|x-bar)$", Some(PatternOptimization::Alternation(vec!["x-bar".into(), "x-foo".into()])) ; "alternation with dash")]
    #[test_case(r"^(single)$", Some(PatternOptimization::Alternation(vec!["single".into()])) ; "single alternative")]
    #[allow(clippy::needless_pass_by_value)]
    fn test_analyze_pattern_new(pattern: &str, expected: Option<PatternOptimization>) {
        assert_eq!(analyze_pattern(pattern), expected);
    }
}
