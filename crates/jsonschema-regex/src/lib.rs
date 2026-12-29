mod hash;
mod lengths;
mod repetition;
mod sequence;
mod string_search;
mod surrogates;
mod syntax;

use std::{borrow::Cow, fmt::Write, ops::Range};

use regex_syntax::{
    ast::{
        self, parse::Parser, AssertionKind, Ast, ClassPerl, ClassPerlKind, ClassSetItem, ErrorKind,
        GroupKind, Literal, LiteralKind, Repetition, RepetitionKind, RepetitionRange, Span,
        SpecialLiteralKind, Visitor,
    },
    hir::{Class, Hir, HirKind},
};

pub use lengths::{matches_every_string, SearchLengths};
pub use repetition::{search_form, RepeatedClass, Search};
pub use sequence::Sequence;
pub use string_search::{matches_no_string, string_matching, StringSearch};
pub use syntax::is_valid_ecma_regex;
use syntax::{Construct, ConstructKind};

/// Convert ECMA Script 262 regex to Rust regex on the best effort basis.
/// For the `regex` crate, use [`to_standard_regex`].
///
/// Lookarounds and backreferences are written for `fancy-regex`: a backreference to a group that
/// has not matched matches the empty string, as in ECMA 262.
///
/// # Errors
///
/// Errors are returned on unsupported or invalid regular expressions.
#[allow(clippy::result_unit_err)]
pub fn to_rust_regex(pattern: &str) -> Result<Cow<'_, str>, ()> {
    translate(pattern, false)
}

/// Convert ECMA Script 262 regex to the syntax of the `regex` crate on the best effort basis.
///
/// `\b` and `\B` count only ASCII letters, digits and `_` as word characters. Under `i`, ECMA 262
/// adds U+017F and U+212A, which the `regex` crate cannot express.
///
/// # Errors
///
/// Errors are returned on unsupported or invalid regular expressions.
#[allow(clippy::result_unit_err)]
pub fn to_standard_regex(pattern: &str) -> Result<Cow<'_, str>, ()> {
    translate(pattern, true)
}

fn translate(pattern: &str, ascii_word_boundaries: bool) -> Result<Cow<'_, str>, ()> {
    let mut pattern = match surrogates::rewrite_surrogate_escapes(pattern) {
        Cow::Borrowed(pattern) => escape_class_set_syntax(pattern),
        Cow::Owned(written) => Cow::Owned(escape_class_set_syntax(&written).into_owned()),
    };
    let mut backtracking: Option<Backtracking> = None;
    let ast = loop {
        let source = backtracking
            .as_ref()
            .map_or(pattern.as_ref(), |backtracking| {
                backtracking.masked.as_str()
            });
        let error = match Parser::new().parse(source) {
            Ok(ast) => break ast,
            Err(error) => error,
        };
        if let Some((span, character)) = character_escape(&error) {
            match pattern {
                Cow::Borrowed(source) => {
                    let prefix = &source[..span.start];
                    let suffix = &source[span.end..];
                    pattern = Cow::Owned(format!("{prefix}{character}{suffix}"));
                }
                Cow::Owned(ref mut buffer) => {
                    let mut char_buffer = [0; 4];
                    buffer.replace_range(span, character.encode_utf8(&mut char_buffer));
                }
            }
            backtracking = None;
            continue;
        }
        if backtracking.is_none() {
            backtracking = Backtracking::new(&pattern);
            if backtracking.is_some() {
                continue;
            }
        }
        if matches!(
            error.kind(),
            ErrorKind::UnsupportedLookAround | ErrorKind::UnsupportedBackreference
        ) {
            // Not ECMA 262, so left as written for the engine to read.
            return Ok(pattern);
        }
        return Err(());
    };
    let (edits, lookarounds) = backtracking.map_or_else(Default::default, |backtracking| {
        (backtracking.edits, backtracking.lookarounds)
    });
    ast::visit(
        &ast,
        Ecma262Translator::new(pattern, edits, lookarounds, ascii_word_boundaries),
    )
    .map_err(|_| ())
}

/// The bytes of an ECMA 262 character escape the parser rejects, and the character it stands for.
fn character_escape(error: &ast::Error) -> Option<(Range<usize>, char)> {
    let Span { start, end } = error.span();
    let source = error.pattern();
    match (error.kind(), &source[start.offset..end.offset]) {
        (ErrorKind::EscapeUnrecognized, r"\c") => {
            let letter = source[end.offset..]
                .chars()
                .next()
                .filter(char::is_ascii_alphabetic)?;
            Some((start.offset..end.offset + 1, ((letter as u8) % 32) as char))
        }
        // `\0` followed by a digit is not ECMA 262, so the engine is left to reject it.
        (ErrorKind::UnsupportedBackreference, r"\0")
            if !source[end.offset..].starts_with(|c: char| c.is_ascii_digit()) =>
        {
            Some((start.offset..end.offset, '\0'))
        }
        (ErrorKind::ClassEscapeInvalid | ErrorKind::ClassRangeLiteral, r"\b") => {
            Some((start.offset..end.offset, '\x08'))
        }
        _ => None,
    }
}

/// A pattern holding lookarounds, named groups or backreferences, which the regex parser rejects
/// or which `fancy-regex` reads differently.
struct Backtracking {
    /// The pattern with each such construct replaced by text of the same length that the parser
    /// accepts, so the spans of everything else are spans in the pattern.
    masked: String,
    /// What each construct is written as for `fancy-regex`.
    edits: Vec<Edit>,
    /// Where each lookaround starts.
    lookarounds: Vec<usize>,
}

impl Backtracking {
    /// `None` when `pattern` is not valid ECMA 262.
    fn new(pattern: &str) -> Option<Self> {
        let constructs = syntax::constructs(pattern)?;
        let mut masked = pattern.to_owned();
        let mut edits = Vec::new();
        let mut lookarounds = Vec::new();
        for Construct { span, kind } in &constructs {
            if matches!(kind, ConstructKind::Lookahead | ConstructKind::Lookbehind) {
                lookarounds.push(span.start);
            }
            let (mask, edit) = match kind {
                ConstructKind::Lookahead => ("(?:", None),
                ConstructKind::Lookbehind => ("(?:_", None),
                // Names play no part in matching, and `fancy-regex` reads fewer of them.
                ConstructKind::NamedGroup { .. } => ("(", Some(Cow::Borrowed("("))),
                ConstructKind::Backreference(number) => {
                    ("", Some(Cow::Owned(backreference(&[*number]))))
                }
                // A name used by groups in different alternatives refers to the one that matched.
                ConstructKind::NamedBackreference(name) => {
                    let numbers: Vec<u64> = constructs
                        .iter()
                        .filter_map(|construct| construct.group_named(name))
                        .collect();
                    ("", Some(Cow::Owned(backreference(&numbers))))
                }
            };
            let filler = "_".repeat(span.len() - mask.len());
            masked.replace_range(span.clone(), &format!("{mask}{filler}"));
            if let Some(edit) = edit {
                edits.push((span.clone(), edit));
            }
        }
        Some(Self {
            masked,
            edits,
            lookarounds,
        })
    }
}

/// A backreference to the first of the groups `numbers` that has matched, or the empty string.
fn backreference(numbers: &[u64]) -> String {
    let mut text = String::new();
    for (index, number) in numbers.iter().enumerate() {
        if index > 0 {
            text.push('|');
        }
        // Writing to a `String` cannot fail.
        let _ = write!(text, r"(?({number})\{number}");
    }
    text.extend(std::iter::repeat_n(')', numbers.len()));
    text
}

#[derive(Clone, Copy, PartialEq)]
enum ClassState {
    AtItemStart,
    AfterRangeStart,
    ExpectRangeEnd,
}

impl ClassState {
    fn consume_atom(&mut self) {
        *self = match self {
            Self::ExpectRangeEnd => Self::AtItemStart,
            Self::AtItemStart | Self::AfterRangeStart => Self::AfterRangeStart,
        };
    }
}

/// `pattern` with each class written for the Rust parser: the characters it reads as class set
/// operators escaped, and an empty class, which it rejects, written as one it reads alike.
fn escape_class_set_syntax(pattern: &str) -> Cow<'_, str> {
    // Each insertion (an empty range) or replacement, in pattern order.
    let mut edits: Vec<(Range<usize>, &str)> = Vec::new();
    let escape = |offset: usize| (offset..offset, r"\");
    let mut in_class = false;
    // Where the class being read starts, whether it is negated, and whether it holds no atom yet.
    let (mut class_start, mut class_negated, mut class_empty) = (0, false, true);
    let mut escaped = false;
    let mut class_state = ClassState::AtItemStart;
    let mut previous_atom_is_class_escape = false;
    let mut class_initial = false;
    let mut chars = pattern.char_indices().peekable();
    while let Some((offset, c)) = chars.next() {
        if escaped {
            escaped = false;
            if in_class {
                class_empty = false;
                class_state.consume_atom();
                previous_atom_is_class_escape = matches!(c, 'd' | 'D' | 's' | 'S' | 'w' | 'W');
                class_initial = false;
                // An escape such as `\u{7A}` is one class atom, not one per character.
                if matches!(c, 'u' | 'x' | 'c' | 'p' | 'P') {
                    if let Some(end) = syntax::class_atom_end(pattern, offset - 1) {
                        while chars.next_if(|&(next, _)| next < end).is_some() {}
                    }
                }
            }
            continue;
        }
        if c == '\\' {
            escaped = true;
            continue;
        }
        if c == '[' {
            if in_class {
                edits.push(escape(offset));
                class_empty = false;
                class_state.consume_atom();
                previous_atom_is_class_escape = false;
                class_initial = false;
            } else {
                in_class = true;
                (class_start, class_negated, class_empty) = (offset, false, true);
                class_state = ClassState::AtItemStart;
                previous_atom_is_class_escape = false;
                class_initial = true;
            }
            continue;
        }
        if c == ']' && in_class {
            if class_empty {
                // ECMA 262 reads `[]` as matching no character and `[^]` as matching any.
                let empty = if class_negated {
                    r"[\u{0}-\u{10FFFF}]"
                } else {
                    r"[^\u{0}-\u{10FFFF}]"
                };
                edits.push((class_start..offset + 1, empty));
            }
            in_class = false;
            class_state = ClassState::AtItemStart;
            previous_atom_is_class_escape = false;
            continue;
        }
        if !in_class {
            continue;
        }
        if c == '^' && class_initial {
            class_initial = false;
            class_negated = true;
            continue;
        }
        if c == '-'
            && previous_atom_is_class_escape
            && chars.peek().is_some_and(|(_, next)| *next == '-')
        {
            // Without the Unicode flag, a class escape cannot participate in a range. Annex B
            // treats both hyphens in forms such as `[\w--z]` as literals.
            edits.push(escape(offset));
            let (next_offset, _) = chars.next().expect("the next character was peeked");
            edits.push(escape(next_offset));
            class_state.consume_atom();
            previous_atom_is_class_escape = false;
            class_initial = false;
            continue;
        }
        if c == '-'
            && class_state == ClassState::AfterRangeStart
            && chars.peek().is_some_and(|(_, next)| *next != ']')
        {
            // This hyphen is an ECMAScript range delimiter. Keep it unescaped so ranges such as
            // the `--b` part of `[a-z--b]` preserve their meaning.
            class_state = ClassState::ExpectRangeEnd;
            previous_atom_is_class_escape = false;
            continue;
        }
        if matches!(c, '&' | '~') && chars.peek().is_some_and(|(_, next)| *next == c) {
            edits.push(escape(offset));
            let (next_offset, _) = chars.next().expect("the next character was peeked");
            edits.push(escape(next_offset));
            class_state.consume_atom();
        } else if c == '-'
            && (pattern.as_bytes().get(offset.wrapping_sub(1)) == Some(&b'-')
                || chars.peek().is_some_and(|(_, next)| *next == '-'))
        {
            // Only escape literal hyphens. At least one hyphen in every valid adjacent pair is a
            // class atom, and escaping that atom is sufficient to avoid Rust's `--` operator.
            edits.push(escape(offset));
        }
        class_state.consume_atom();
        previous_atom_is_class_escape = false;
        class_initial = false;
        class_empty = false;
    }
    if edits.is_empty() {
        return Cow::Borrowed(pattern);
    }
    let mut translated = String::with_capacity(pattern.len() + edits.len() * 4);
    let mut copied = 0;
    for (range, text) in edits {
        translated.push_str(&pattern[copied..range.start]);
        translated.push_str(text);
        copied = range.end;
    }
    translated.push_str(&pattern[copied..]);
    Cow::Owned(translated)
}

/// A byte range of the pattern and the text replacing it.
type Edit = (Range<usize>, Cow<'static, str>);

struct Ecma262Translator<'a> {
    pattern: Cow<'a, str>,
    /// Applied together once the whole pattern is visited.
    edits: Vec<Edit>,
    /// Where each lookaround starts.
    lookarounds: Vec<usize>,
    /// Whether `\b` and `\B` are written with the inline flag only the `regex` crate reads.
    ascii_word_boundaries: bool,
}

impl<'a> Ecma262Translator<'a> {
    fn new(
        pattern: Cow<'a, str>,
        edits: Vec<Edit>,
        lookarounds: Vec<usize>,
        ascii_word_boundaries: bool,
    ) -> Self {
        Self {
            pattern,
            edits,
            lookarounds,
            ascii_word_boundaries,
        }
    }

    /// What `fancy-regex` reads `ast` as when it is an empty group or a lookaround, which it
    /// refuses to repeat. It drops empty pieces from a sequence and reads a sequence of one piece
    /// as that piece.
    fn zero_width(&self, ast: &Ast) -> Option<ZeroWidth> {
        match ast {
            Ast::Empty(_) => Some(ZeroWidth::Empty),
            Ast::Group(group) if self.lookarounds.contains(&group.span.start.offset) => {
                Some(ZeroWidth::Lookaround)
            }
            Ast::Group(group) if matches!(group.kind, GroupKind::NonCapturing(_)) => {
                self.zero_width(&group.ast)
            }
            // Written as its group alone, see `repeat_zero_width`.
            Ast::Repetition(repetition) if minimum(repetition) > 0 => {
                self.zero_width(&repetition.ast)
            }
            Ast::Concat(concat) => {
                let mut pieces = concat
                    .asts
                    .iter()
                    .filter(|piece| self.zero_width(piece) != Some(ZeroWidth::Empty));
                match (pieces.next(), pieces.next()) {
                    (None, _) => Some(ZeroWidth::Empty),
                    (Some(piece), None) => self.zero_width(piece),
                    (Some(_), Some(_)) => None,
                }
            }
            _ => None,
        }
    }

    /// Writes `repetition` of a group that matches only the empty string as ECMA 262 reads it: a
    /// further iteration matching the empty string fails, so the group runs only when the
    /// repetition requires it, and then once.
    fn repeat_zero_width(&mut self, repetition: &Repetition) {
        if self.zero_width(&repetition.ast).is_none() {
            return;
        }
        let target = repetition.ast.span();
        if minimum(repetition) == 0 {
            // A group behind a class matching no character never runs, and its groups keep their
            // numbers.
            let start = target.start.offset;
            let end = target.end.offset;
            self.edits.push((
                start..start,
                Cow::Owned(format!("(?:{}", surrogates::NOTHING)),
            ));
            self.edits.push((end..end, Cow::Borrowed(")")));
        } else {
            self.edits.push((
                target.end.offset..repetition.span.end.offset,
                Cow::Borrowed(""),
            ));
        }
    }

    fn replace_impl(&mut self, span: &Span, replacement: impl Into<Cow<'static, str>>) {
        self.edits
            .push((span.start.offset..span.end.offset, replacement.into()));
    }

    fn replace(&mut self, cls: &ClassPerl) {
        match cls.kind {
            ClassPerlKind::Digit => {
                let replacement = if cls.negated { "[^0-9]" } else { "[0-9]" };
                self.replace_impl(&cls.span, replacement);
            }
            ClassPerlKind::Word => {
                let replacement = if cls.negated {
                    "[^A-Za-z0-9_]"
                } else {
                    "[A-Za-z0-9_]"
                };
                self.replace_impl(&cls.span, replacement);
            }
            ClassPerlKind::Space => {
                let mut replacement = String::from(if cls.negated { "[^" } else { "[" });
                for (start, end) in ECMA_WHITESPACE_RANGES {
                    // Writing to a `String` cannot fail.
                    let _ = write!(
                        replacement,
                        "\\x{{{:x}}}-\\x{{{:x}}}",
                        start as u32, end as u32
                    );
                }
                replacement.push(']');
                self.replace_impl(&cls.span, replacement);
            }
        }
    }
}

#[derive(Clone, Copy, PartialEq)]
enum ZeroWidth {
    Empty,
    Lookaround,
}

fn minimum(repetition: &Repetition) -> u32 {
    match &repetition.op.kind {
        RepetitionKind::ZeroOrOne | RepetitionKind::ZeroOrMore => 0,
        RepetitionKind::OneOrMore => 1,
        RepetitionKind::Range(
            RepetitionRange::Exactly(minimum)
            | RepetitionRange::AtLeast(minimum)
            | RepetitionRange::Bounded(minimum, _),
        ) => *minimum,
    }
}

impl<'a> Visitor for Ecma262Translator<'a> {
    type Output = Cow<'a, str>;
    type Err = ast::Error;

    fn finish(mut self) -> Result<Self::Output, Self::Err> {
        if self.edits.is_empty() {
            return Ok(self.pattern);
        }
        self.edits.sort_unstable_by_key(|(span, _)| span.start);
        let mut translated = String::with_capacity(self.pattern.len());
        let mut position = 0;
        for (span, replacement) in &self.edits {
            translated.push_str(&self.pattern[position..span.start]);
            translated.push_str(replacement);
            position = span.end;
        }
        translated.push_str(&self.pattern[position..]);
        Ok(Cow::Owned(translated))
    }

    fn visit_class_set_item_pre(&mut self, item: &ast::ClassSetItem) -> Result<(), Self::Err> {
        if let ClassSetItem::Perl(cls) = item {
            self.replace(cls);
        }
        Ok(())
    }
    fn visit_post(&mut self, ast: &Ast) -> Result<(), Self::Err> {
        match ast {
            Ast::Assertion(assertion) if self.ascii_word_boundaries => match assertion.kind {
                AssertionKind::WordBoundary => self.replace_impl(&assertion.span, r"(?-u:\b)"),
                AssertionKind::NotWordBoundary => self.replace_impl(&assertion.span, r"(?-u:\B)"),
                _ => {}
            },
            Ast::ClassPerl(perl) => {
                self.replace(perl);
            }
            Ast::Repetition(repetition) => self.repeat_zero_width(repetition),
            // ECMA-262 `.` rejects every line terminator, Rust's only `\n`.
            Ast::Dot(span) => {
                self.replace_impl(span, r"[^\n\r\x{2028}\x{2029}]");
            }
            Ast::Literal(literal) => {
                if let Literal {
                    kind: LiteralKind::Special(SpecialLiteralKind::Bell),
                    ..
                } = literal.as_ref()
                {
                    // Not possible to create a custom error, hence throw an arbitrary one from a
                    // known invalid pattern.
                    return Parser::new().parse("[").map(|_| ());
                }
            }
            _ => (),
        }
        Ok(())
    }
}

/// The result of analyzing a regex pattern for literal-match optimizations.
#[derive(Debug, PartialEq)]
pub enum PatternAnalysis<'a> {
    /// `^prefix` -> use `starts_with(prefix)`.
    Prefix(Cow<'a, str>),
    /// `^exact$` -> use `== exact`.
    Exact(Cow<'a, str>),
    /// `^(a|b|c)$` -> linear scan over a small sorted set of literals.
    Alternation(Vec<String>),
    /// `^\S*$` -> no ECMA-262 whitespace character (see [`is_ecma_whitespace`]).
    NoWhitespace,
}

/// Inclusive ranges of ECMA-262 `\s`: `WhiteSpace` (TAB, VT, FF, every `Zs`, BOM) and `LineTerminator`.
const ECMA_WHITESPACE_RANGES: [(char, char); 10] = [
    ('\t', '\r'),
    (' ', ' '),
    ('\u{00a0}', '\u{00a0}'),
    ('\u{1680}', '\u{1680}'),
    ('\u{2000}', '\u{200a}'),
    ('\u{2028}', '\u{2029}'),
    ('\u{202f}', '\u{202f}'),
    ('\u{205f}', '\u{205f}'),
    ('\u{3000}', '\u{3000}'),
    ('\u{feff}', '\u{feff}'),
];

/// Returns `true` for ECMA-262 whitespace characters (`\s` in ECMA regex): the union of ASCII
/// whitespace, `\u{00a0}`, and the Unicode space-separator category recognized by the spec.
#[inline]
#[must_use]
pub fn is_ecma_whitespace(c: char) -> bool {
    ECMA_WHITESPACE_RANGES
        .iter()
        .any(|&(start, end)| start <= c && c <= end)
}

/// Whether `input` holds any character `\s` matches.
///
/// All-ASCII input is scanned as bytes, which vectorizes; anything else is decoded, as before.
/// `is_ascii` stops at the first non-ASCII byte, so input taking the decode path pays little for
/// the check.
#[must_use]
#[inline]
pub fn contains_ecma_whitespace(input: &str) -> bool {
    if input.is_ascii() {
        input
            .as_bytes()
            .iter()
            .any(|byte| matches!(byte, b'\t' | b'\n' | 0x0b | 0x0c | b'\r' | b' '))
    } else {
        input.chars().any(is_ecma_whitespace)
    }
}

/// Maps a backslash escape to its literal character, or `None` if the escape requires a regex engine.
fn safe_escape(escaped: char) -> Option<char> {
    matches!(escaped, '/' | '-' | '_' | '$' | '.').then_some(escaped)
}

/// Parse a single literal alternative for use inside `^(a|b|c)$`.
/// Accepts alphanumeric chars, `-`, `_`, `/` and the safe escapes handled by [`safe_escape`].
fn parse_literal_alternative(s: &str) -> Option<String> {
    let mut result = String::new();
    let mut chars = s.chars();
    while let Some(c) = chars.next() {
        match c {
            '\\' => result.push(safe_escape(chars.next()?)?),
            c if c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '/') => result.push(c),
            _ => return None,
        }
    }
    Some(result)
}

/// Analyze a regex pattern and return a [`PatternAnalysis`] if a literal optimization applies.
///
/// Handles:
/// - `^prefix` -> [`PatternAnalysis::Prefix`] (use `starts_with`)
/// - `^exact$` -> [`PatternAnalysis::Exact`] (use `==`)
/// - `^(a|b|c)$` -> [`PatternAnalysis::Alternation`] (linear scan, sorted)
/// - `^\S*$` -> [`PatternAnalysis::NoWhitespace`] (scan for [`is_ecma_whitespace`])
///
/// Accepts unescaped alphanumeric chars, `-`, `_`, `/` and the safe escapes `\/`, `\-`, `\_`, `\$`, `\.`.
/// Returns `None` if a full regex engine is required.
#[must_use]
pub fn analyze_pattern(pattern: &str) -> Option<PatternAnalysis<'_>> {
    if pattern == r"^\S*$" {
        return Some(PatternAnalysis::NoWhitespace);
    }

    // Fast path: `^(a|b|c)$` alternation.
    if let Some(inner) = pattern
        .strip_prefix("^(")
        .and_then(|s| s.strip_suffix(")$"))
    {
        let mut alternatives: Vec<String> = inner
            .split('|')
            .map(parse_literal_alternative)
            .collect::<Option<_>>()?;
        alternatives.sort_unstable();
        return Some(PatternAnalysis::Alternation(alternatives));
    }

    let suffix = pattern.strip_prefix('^')?;

    // Fast path: no backslashes, borrow directly from the input.
    if !suffix.contains('\\') {
        // Trailing `$` is the end-of-string anchor -> Exact match.
        if let Some(body) = suffix.strip_suffix('$') {
            return if body
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '/'))
            {
                Some(PatternAnalysis::Exact(Cow::Borrowed(body)))
            } else {
                None
            };
        }
        return if suffix
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '/'))
        {
            Some(PatternAnalysis::Prefix(Cow::Borrowed(suffix)))
        } else {
            None
        };
    }

    // Slow path: unescape via `safe_escape`; a bare `$` at end means Exact.
    let mut result = String::with_capacity(suffix.len());
    let mut chars = suffix.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\\' => result.push(safe_escape(chars.next()?)?),
            '$' => {
                // End-of-string anchor: valid only as the last character.
                if chars.peek().is_none() {
                    return Some(PatternAnalysis::Exact(Cow::Owned(result)));
                }
                return None;
            }
            c if c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '/') => result.push(c),
            _ => return None,
        }
    }
    Some(PatternAnalysis::Prefix(Cow::Owned(result)))
}

/// A string `pattern` matches, or `None` where the syntax alone is not enough to build one.
///
/// A `pattern` is an unanchored search, so a look-around contributes nothing to the string built
/// here, and the caller checks the result against the pattern anyway.
#[must_use]
pub fn pattern_example(pattern: &str) -> Option<String> {
    example_of(pattern, ExampleShape::SHORTEST)
}

/// A string `pattern` matches that goes through its optional parts once and holds a space wherever
/// a class allows one: a string that a pattern rejecting whitespace, or one without those parts,
/// tends to reject. `None` as for [`pattern_example`].
#[must_use]
pub fn pattern_example_through_optional_parts(pattern: &str) -> Option<String> {
    example_of(pattern, ExampleShape::THROUGH_OPTIONAL_PARTS)
}

fn example_of(pattern: &str, shape: ExampleShape) -> Option<String> {
    let hir = regex_syntax::parse(&to_rust_regex(pattern).ok()?).ok()?;
    let mut example = String::new();
    write_example(&hir, shape, &mut example).then_some(example)
}

/// Which matching string to build as the example.
#[derive(Clone, Copy)]
struct ExampleShape {
    /// The character taken from every class that holds it.
    preferred: char,
    /// Whether a part that may be left out is written once.
    optional_parts: bool,
}

impl ExampleShape {
    const SHORTEST: Self = Self {
        preferred: 'a',
        optional_parts: false,
    };
    const THROUGH_OPTIONAL_PARTS: Self = Self {
        preferred: ' ',
        optional_parts: true,
    };
}

/// The most repetitions of one sub-expression written out.
const EXAMPLE_REPETITIONS: u32 = 64;

/// The longest example built. Without a cap, nested repetitions multiply the length.
const EXAMPLE_MAX_LENGTH: usize = 256;

/// Appends a string matching `hir`, reporting whether one was found. On failure `example` keeps a
/// partial string, so a caller trying another branch truncates back to its own length first.
fn write_example(hir: &Hir, shape: ExampleShape, example: &mut String) -> bool {
    if example.len() > EXAMPLE_MAX_LENGTH {
        return false;
    }
    match hir.kind() {
        HirKind::Empty | HirKind::Look(_) => true,
        HirKind::Literal(literal) => match std::str::from_utf8(&literal.0) {
            Ok(text) => {
                example.push_str(text);
                true
            }
            Err(_) => false,
        },
        HirKind::Class(class) => {
            let character = match class {
                Class::Unicode(class) => pick(
                    class.ranges().iter().map(|r| (r.start(), r.end())),
                    shape.preferred,
                ),
                Class::Bytes(class) => pick(
                    class
                        .ranges()
                        .iter()
                        .map(|r| (char::from(r.start()), char::from(r.end()))),
                    shape.preferred,
                ),
            };
            character.is_some_and(|character| {
                example.push(character);
                true
            })
        }
        HirKind::Repetition(repetition) => {
            if repetition.min > EXAMPLE_REPETITIONS {
                return false;
            }
            let optional = repetition.min == 0 && repetition.max != Some(0);
            let count = if shape.optional_parts && optional {
                1
            } else {
                repetition.min
            };
            (0..count).all(|_| write_example(&repetition.sub, shape, example))
        }
        HirKind::Capture(capture) => write_example(&capture.sub, shape, example),
        HirKind::Concat(parts) => parts.iter().all(|part| write_example(part, shape, example)),
        HirKind::Alternation(branches) => {
            let start = example.len();
            branches.iter().any(|branch| {
                example.truncate(start);
                write_example(branch, shape, example)
            })
        }
    }
}

/// A character from a class, preferring `preferred` over whatever the class starts with.
fn pick(ranges: impl Iterator<Item = (char, char)>, preferred: char) -> Option<char> {
    let mut first = None;
    for (start, end) in ranges {
        if (start..=end).contains(&preferred) {
            return Some(preferred);
        }
        first.get_or_insert(start);
    }
    first
}

/// Try to extract a simple prefix from a pattern like `^prefix`.
/// Only matches patterns with alphanumeric characters, hyphens, underscores, and forward slashes.
/// The escaped form `\/` is also accepted and normalised to `/`.
#[must_use]
pub fn pattern_as_prefix(pattern: &str) -> Option<Cow<'_, str>> {
    match analyze_pattern(pattern) {
        Some(PatternAnalysis::Prefix(p)) => Some(p),
        _ => None,
    }
}

/// Splits `^(?=X1)...(?=Xn)Z` into `^(?:X1)`, ..., `^(?:Xn)`, `^(?:Z)`: lookaheads at the start all
/// hold there and consume nothing, so the pattern matches exactly when every part does.
///
/// `None` when the pattern is not of that shape, including a top-level `|` (it would split the
/// anchor from the rest) or a quantifier on a lookahead. Parts may still contain constructs a
/// lookaround-free engine rejects, such as a backreference into a lookahead group.
#[must_use]
pub fn split_leading_lookaheads(pattern: &str) -> Option<Vec<String>> {
    let mut rest = pattern.strip_prefix('^')?;
    let mut parts = Vec::new();
    while let Some(after) = rest.strip_prefix("(?=") {
        let end = group_end(after)?;
        parts.push(format!("^(?:{})", &after[..end]));
        rest = &after[end + 1..];
    }
    if parts.is_empty() || rest.starts_with(['*', '+', '?', '{']) || has_top_level_alternation(rest)
    {
        return None;
    }
    parts.push(format!("^(?:{rest})"));
    Some(parts)
}

/// Index of the first character outside escapes and character classes for which `stop` holds,
/// given the group depth before it; `None` when none does or a `)` has no `(`.
fn scan_top_level(pattern: &str, mut stop: impl FnMut(char, usize) -> bool) -> Option<usize> {
    let mut depth = 0_usize;
    let mut in_class = false;
    let mut chars = pattern.char_indices();
    while let Some((idx, ch)) = chars.next() {
        match ch {
            '\\' => {
                chars.next();
            }
            '[' if !in_class => in_class = true,
            ']' if in_class => in_class = false,
            _ if in_class => {}
            _ if stop(ch, depth) => return Some(idx),
            '(' => depth += 1,
            ')' => depth = depth.checked_sub(1)?,
            _ => {}
        }
    }
    None
}

/// Index of the `)` closing a group whose body starts at the beginning of `body`.
fn group_end(body: &str) -> Option<usize> {
    scan_top_level(body, |ch, depth| ch == ')' && depth == 0)
}

fn has_top_level_alternation(pattern: &str) -> bool {
    scan_top_level(pattern, |ch, depth| ch == '|' && depth == 0).is_some()
}

#[cfg(test)]
mod tests {
    use super::*;
    use test_case::test_case;

    #[test_case(r"^(?=[^!*,;{}[\]~\n]+$)(?=(.*\w)).+$", Some(vec![r"^(?:[^!*,;{}[\]~\n]+$)", r"^(?:(.*\w))", r"^(?:.+$)"]); "two lookaheads")]
    #[test_case(r"^(?=a|b)c", Some(vec![r"^(?:a|b)", r"^(?:c)"]); "alternation inside a lookahead")]
    #[test_case(r"^(?=[)])x", Some(vec![r"^(?:[)])", r"^(?:x)"]); "parenthesis in a class")]
    #[test_case(r"^(?=\))x", Some(vec![r"^(?:\))", r"^(?:x)"]); "escaped parenthesis")]
    #[test_case(r"^(?=a)", Some(vec![r"^(?:a)", r"^(?:)"]); "nothing after the lookaheads")]
    #[test_case(r"^(?=a)b|c", None; "top-level alternation")]
    #[test_case(r"^(?=a)*b", None; "quantified lookahead")]
    #[test_case(r"(?=a)b", None; "not anchored")]
    #[test_case(r"^(?!a)b", None; "negative lookahead")]
    #[test_case(r"^ab", None; "no lookahead")]
    #[test_case(r"^(?=a", None; "unbalanced")]
    fn leading_lookaheads(pattern: &str, expected: Option<Vec<&str>>) {
        assert_eq!(
            split_leading_lookaheads(pattern),
            expected.map(|parts| parts.into_iter().map(String::from).collect::<Vec<_>>())
        );
    }

    #[test_case(r"\d", "[0-9]"; "digit class")]
    #[test_case(r"\D", "[^0-9]"; "non-digit class")]
    #[test_case(r"\w", "[A-Za-z0-9_]"; "word class")]
    #[test_case(r"\W", "[^A-Za-z0-9_]"; "non-word class")]
    #[test_case(r"[\d]", "[[0-9]]"; "digit class in character set")]
    #[test_case(r"[\D]", "[[^0-9]]"; "non-digit class in character set")]
    #[test_case(r"[\w]", "[[A-Za-z0-9_]]"; "word class in character set")]
    #[test_case(r"[\W]", "[[^A-Za-z0-9_]]"; "non-word class in character set")]
    #[test_case(r"\d+\w*", "[0-9]+[A-Za-z0-9_]*"; "combination of digit and word classes")]
    #[test_case(r"\D*\W+", "[^0-9]*[^A-Za-z0-9_]+"; "combination of non-digit and non-word classes")]
    #[test_case(r"[\d\w]", "[[0-9][A-Za-z0-9_]]"; "digit and word classes in character set")]
    #[test_case(r"[^\d\w]", "[^[0-9][A-Za-z0-9_]]"; "negated digit and word classes in character set")]
    #[test_case(r"[\d\w\d\w]", "[[0-9][A-Za-z0-9_][0-9][A-Za-z0-9_]]"; "multiple replacements")]
    #[test_case(r"\cA\cB\cC", "\x01\x02\x03"; "multiple control characters")]
    #[test_case(r"foo\cIbar\cXbaz", "foo\x09bar\x18baz"; "control characters mixed with text")]
    #[test_case(r"\ca\cb\cc", "\x01\x02\x03"; "lowercase control characters")]
    #[test_case(r"^\0$", "^\0$"; "nul escape")]
    #[test_case(r"[\0-\x1f]", "[\0-\\x1f]"; "nul escape in a class range")]
    #[test_case(r"^[\b]$", "^[\x08]$"; "backspace escape in a class")]
    #[test_case(r"\b[\b]\b", "\\b[\x08]\\b"; "backspace in a class between word boundaries")]
    #[test_case(r"[\b-\x1f]", "[\x08-\\x1f]"; "backspace escape as a range start")]
    #[test_case(r"[\0-\b]", "[\0-\x08]"; "backspace escape as a range end")]
    #[test_case(r"^[a-z&&^b]+$", r"^[a-z\&\&^b]+$"; "class intersection syntax is literal")]
    #[test_case(r"^[a-z--b]$", r"^[a-z\--b]$"; "class difference syntax preserves ranges")]
    #[test_case(r"^[\w--z]$", r"^[[A-Za-z0-9_]\-\-z]$"; "word class escape before doubled hyphen")]
    #[test_case(r"^[\d--z]$", r"^[[0-9]\-\-z]$"; "digit class escape before doubled hyphen")]
    #[test_case(r"^[a~~b]$", r"^[a\~\~b]$"; "class symmetric difference syntax is literal")]
    #[test_case(r"^[a-\u{7A}--a]$", r"^[a-\u{7A}\--a]$"; "braced code point escape as a range end before doubled hyphen")]
    #[test_case(r"^[a-\u007A--a]$", r"^[a-\u007A\--a]$"; "code point escape as a range end before doubled hyphen")]
    #[test_case(r"^[a-\x7A--a]$", r"^[a-\x7A\--a]$"; "hex escape as a range end before doubled hyphen")]
    #[test_case(r"^[\cA-\cZ--a]$", "^[\x01-\x1a\\--a]$"; "control escape as a range end before doubled hyphen")]
    #[test_case(r"^[a-\u{7A}--a--]$", r"^[a-\u{7A}\--a\-\-]$"; "escape as a range end before two doubled hyphens")]
    #[test_case(r"^[[a]]$", r"^[\[a]]$"; "nested class opener is literal")]
    #[test_case(r"[]", r"[^\u{0}-\u{10FFFF}]"; "empty class")]
    #[test_case(r"[^]", r"[\u{0}-\u{10FFFF}]"; "negated empty class")]
    #[test_case(r"^a[]|[^]*$", r"^a[^\u{0}-\u{10FFFF}]|[\u{0}-\u{10FFFF}]*$"; "empty classes among other atoms")]
    #[test_case(r"[a-z]", r"[a-z]"; "ordinary class is unchanged")]
    #[test_case(r"[\[\]]", r"[\[\]]"; "escaped brackets are unchanged")]
    #[test_case(r"[^&]", r"[^&]"; "single ampersand is unchanged")]
    #[test_case(r"a&&b", r"a&&b"; "operator syntax outside a class is unchanged")]
    #[test_case(r"\d.[\w.]\D.", r"[0-9][^\n\r\x{2028}\x{2029}][[A-Za-z0-9_].][^0-9][^\n\r\x{2028}\x{2029}]"; "dots mixed with class escapes")]
    #[test_case(r"(?<n>\d)\k<n>", r"([0-9])(?(1)\1)"; "named backreference")]
    #[test_case(r"(a)\1+", r"(a)(?(1)\1)+"; "quantified backreference")]
    #[test_case(r"(?<n>a)|(?<n>b)\k<n>", r"(a)|(b)(?(1)\1|(?(2)\2))"; "backreference to a duplicate name")]
    #[test_case(r"(?<!\d)\w(?=\s)", r"(?<![0-9])[A-Za-z0-9_](?=[\x{9}-\x{d}\x{20}-\x{20}\x{a0}-\x{a0}\x{1680}-\x{1680}\x{2000}-\x{200a}\x{2028}-\x{2029}\x{202f}-\x{202f}\x{205f}-\x{205f}\x{3000}-\x{3000}\x{feff}-\x{feff}])"; "class escapes in lookarounds")]
    #[test_case(r"\cA(?=\w)", "\u{1}(?=[A-Za-z0-9_])"; "control escape before a lookahead")]
    #[test_case(r"(?=\w)\cA", "(?=[A-Za-z0-9_])\u{1}"; "control escape after a lookahead")]
    #[test_case(r"(?i)(?=a)\d", r"(?i)(?=a)\d"; "lookahead outside ecma 262 is left as written")]
    #[test_case(r"(?:(?:)(?:))+a", r"(?:(?:)(?:))a"; "repeated sequence of empty groups")]
    fn test_ecma262_to_rust_regex(input: &str, expected: &str) {
        let result = to_rust_regex(input).unwrap();
        assert_eq!(result, expected);
    }

    #[test_case(r"^[a-z]+$"; "nothing to translate")]
    #[test_case(r"(?=a)b"; "lookahead with nothing to translate")]
    fn untranslated_pattern_is_borrowed(input: &str) {
        assert!(matches!(to_rust_regex(input), Ok(Cow::Borrowed(text)) if text == input));
    }

    const ECMA_WHITESPACE: [char; 25] = [
        '\t', '\n', '\u{b}', '\u{c}', '\r', ' ', '\u{a0}', '\u{1680}', '\u{2000}', '\u{2003}',
        '\u{200a}', '\u{2028}', '\u{2029}', '\u{202f}', '\u{205f}', '\u{3000}', '\u{feff}',
        '\u{2001}', '\u{2002}', '\u{2004}', '\u{2005}', '\u{2006}', '\u{2007}', '\u{2008}',
        '\u{2009}',
    ];
    const NOT_ECMA_WHITESPACE: [char; 7] = [
        '\u{85}', '\u{1c}', '\u{200b}', '\u{180e}', 'a', '0', '\u{2010}',
    ];

    #[test_case(r"\s", true; "space class")]
    #[test_case(r"\S", false; "non-space class")]
    #[test_case(r"[\s]", true; "space class in set")]
    #[test_case(r"[^\s]", false; "negated set of space class")]
    #[test_case(r"[a\s]", true; "space class with literal in set")]
    #[test_case(r"[\S]", false; "non-space class in set")]
    fn space_class_matches_ecma_whitespace(pattern: &str, matches_whitespace: bool) {
        let regex =
            regex::Regex::new(&format!("^(?:{})$", to_rust_regex(pattern).unwrap())).unwrap();
        for c in ECMA_WHITESPACE {
            assert_eq!(
                regex.is_match(&c.to_string()),
                matches_whitespace,
                "{pattern} on U+{:04X}",
                c as u32
            );
        }
        for c in NOT_ECMA_WHITESPACE {
            let expected = if matches_whitespace {
                c == 'a' && pattern.starts_with("[a")
            } else {
                true
            };
            assert_eq!(
                regex.is_match(&c.to_string()),
                expected,
                "{pattern} on U+{:04X}",
                c as u32
            );
        }
    }

    #[test_case("\n", false; "line feed")]
    #[test_case("\r", false; "carriage return")]
    #[test_case("\u{2028}", false; "line separator")]
    #[test_case("\u{2029}", false; "paragraph separator")]
    #[test_case("a", true; "letter")]
    #[test_case("\t", true; "tab")]
    #[test_case("\u{85}", true; "next line")]
    #[test_case("\u{1f600}", true; "astral character")]
    fn dot_rejects_line_terminators(input: &str, expected: bool) {
        let regex = regex::Regex::new(&to_rust_regex("^.$").unwrap()).unwrap();
        assert_eq!(regex.is_match(input), expected);
    }

    #[test]
    fn whitespace_test_set_agrees_with_predicate() {
        assert!(ECMA_WHITESPACE.into_iter().all(is_ecma_whitespace));
        assert!(!NOT_ECMA_WHITESPACE.into_iter().any(is_ecma_whitespace));
    }

    #[test_case(r"\c"; "incomplete control character")]
    #[test_case(r"\c?"; "invalid control character")]
    #[test_case(r"\mA"; "another invalid control character")]
    #[test_case(r"\a"; "bell escape")]
    #[test_case(r"[a-z"; "unclosed character class")]
    #[test_case(r"(abc"; "unclosed parenthesis")]
    #[test_case(r"abc)"; "unmatched closing parenthesis")]
    #[test_case(r"a{3,2}"; "invalid quantifier range")]
    #[test_case(r"\"; "trailing backslash")]
    #[test_case(r"[a-\w]"; "invalid character range")]
    #[test_case(r"[z--]"; "invalid range ending in a hyphen")]
    #[test_case(r"(?<n>a)\u{110000}"; "code point past Unicode beside a named group")]
    fn test_invalid_regex(input: &str) {
        let result = to_rust_regex(input);
        assert!(result.is_err(), "Expected error for input: {input}");
    }

    #[test_case(r"^[^]$", &["a", "\n", "\u{10FFFF}"], &["", "ab"]; "negated empty class matches any character")]
    #[test_case(r"[]", &[], &["", "a", "\n"]; "empty class matches nothing")]
    #[test_case(r"^(?:a|\uD800)$", &["a"], &["", "b"]; "lone surrogate escape matches nothing")]
    #[test_case(r"^[^\uD800-\uDFFF]$", &["a", "\u{E000}"], &[""]; "negated class of surrogates matches any character")]
    #[test_case(r"^a[]?b$", &["ab"], &["a b"]; "optional empty class")]
    fn empty_classes_match_as_in_ecmascript(pattern: &str, matching: &[&str], other: &[&str]) {
        let translated = to_rust_regex(pattern).expect("valid ECMAScript regex");
        let regex = regex::Regex::new(&translated).expect("translation compiles");
        for text in matching {
            assert!(regex.is_match(text), "{pattern} should match {text:?}");
        }
        for text in other {
            assert!(!regex.is_match(text), "{pattern} should not match {text:?}");
        }
    }

    #[test_case(r"^[a-z--b]$", &["0", "A", "z"], &["{"]; "ranges around a doubled hyphen")]
    #[test_case(r"^[a-\u{7A}--a]$", &["5", "A", "z", "-", "."], &["{", ","]; "braced code point escape as a range end")]
    #[test_case(r"^[a-\x7A--a]$", &["5", "A", "z", "-"], &["{", ","]; "hex escape as a range end")]
    #[test_case(r"^[\cA-\cZ--a]$", &["\x01", "\x1a", "5"], &["\x1b", ","]; "control escape as a range end")]
    fn doubled_hyphen_preserves_ecmascript_range_semantics(
        pattern: &str,
        matching: &[&str],
        other: &[&str],
    ) {
        let translated = to_rust_regex(pattern).expect("valid ECMAScript regex");
        let regex = regex::Regex::new(&translated).expect("translation compiles");
        for text in matching {
            assert!(regex.is_match(text), "{pattern} should match {text:?}");
        }
        for text in other {
            assert!(!regex.is_match(text), "{pattern} should not match {text:?}");
        }
    }

    #[test_case("^foo", Some("foo"))]
    #[test_case("^x-", Some("x-"))]
    #[test_case("^eo_band", Some("eo_band"))]
    #[test_case("^path/to", Some("path/to"))]
    #[test_case("^ABC123", Some("ABC123"))]
    #[test_case("^\\/", Some("/"); "escaped slash prefix")]
    #[test_case("^\\/path", Some("/path"); "escaped slash with suffix")]
    #[test_case("^\\$ref", Some("$ref"); "escaped dollar ref")]
    #[test_case("^\\$defs", Some("$defs"); "escaped dollar defs")]
    #[test_case("foo", None; "no anchor")]
    #[test_case("^foo$", None; "end anchor")]
    #[test_case("^\\$ref$", None; "exact match dollar ref is not a prefix")]
    #[test_case("^foo.*", None; "contains dot")]
    #[test_case("^foo+", None; "contains plus")]
    #[test_case("^foo?", None; "contains question")]
    #[test_case("^[a-z]", None; "contains bracket")]
    #[test_case("^foo|bar", None; "contains pipe")]
    #[test_case("^foo(bar)", None; "contains parens")]
    #[test_case("^foo\\d", None; "contains backslash-d")]
    fn test_pattern_as_prefix(pattern: &str, expected: Option<&str>) {
        assert_eq!(pattern_as_prefix(pattern).as_deref(), expected);
    }

    #[test_case("^foo", PatternAnalysis::Prefix("foo".into()) ; "prefix")]
    #[test_case("^x-", PatternAnalysis::Prefix("x-".into()) ; "x_prefix")]
    #[test_case("^\\$ref", PatternAnalysis::Prefix("$ref".into()) ; "escaped dollar ref prefix")]
    #[test_case("^foo$", PatternAnalysis::Exact("foo".into()) ; "exact fast path")]
    #[test_case("^\\$ref$", PatternAnalysis::Exact("$ref".into()) ; "exact escaped dollar ref")]
    #[test_case(
        "^(get|put|post|delete|options|head|patch|trace)$",
        PatternAnalysis::Alternation(vec![
            "delete".into(), "get".into(), "head".into(), "options".into(),
            "patch".into(), "post".into(), "put".into(), "trace".into(),
        ]) ; "http methods alternation"
    )]
    #[test_case(
        "^(a|b|c)$",
        PatternAnalysis::Alternation(vec!["a".into(), "b".into(), "c".into()]) ; "simple alternation sorted"
    )]
    #[test_case(
        "^(a\\/b|c)$",
        PatternAnalysis::Alternation(vec!["a/b".into(), "c".into()]) ; "alternation with escaped slash"
    )]
    #[test_case(
        "^(x\\$y|z)$",
        PatternAnalysis::Alternation(vec!["x$y".into(), "z".into()]) ; "alternation with escaped dollar"
    )]
    #[test_case("^a\\.b", PatternAnalysis::Prefix("a.b".into()) ; "escaped dot prefix")]
    #[test_case("^a\\.b$", PatternAnalysis::Exact("a.b".into()) ; "escaped dot exact")]
    #[test_case("^a\\-b\\_c", PatternAnalysis::Prefix("a-b_c".into()) ; "escaped dash underscore prefix")]
    #[test_case(
        "^(a\\.b|c\\-d)$",
        PatternAnalysis::Alternation(vec!["a.b".into(), "c-d".into()]) ; "alternation with escaped dot and dash"
    )]
    #[test_case(r"^\S*$", PatternAnalysis::NoWhitespace ; "no whitespace")]
    fn test_analyze_pattern(pattern: &str, expected: PatternAnalysis<'_>) {
        assert_eq!(analyze_pattern(pattern), Some(expected));
    }

    #[test_case(' ' ; "space")]
    #[test_case('\t' ; "tab")]
    #[test_case('\u{00a0}' ; "nbsp")]
    #[test_case('\u{2003}' ; "em space")]
    #[test_case('\u{3000}' ; "ideographic space")]
    #[test_case('\u{feff}' ; "bom")]
    fn test_is_ecma_whitespace(c: char) {
        assert!(is_ecma_whitespace(c));
    }

    #[test_case('a' ; "letter")]
    #[test_case('0' ; "digit")]
    #[test_case('\u{200b}' ; "zero width space")]
    fn test_not_ecma_whitespace(c: char) {
        assert!(!is_ecma_whitespace(c));
    }

    #[test_case("foo" ; "no anchor")]
    #[test_case("^foo.*" ; "contains dot")]
    #[test_case("^foo+" ; "contains plus")]
    #[test_case("^[a-z]" ; "contains bracket")]
    #[test_case("^(a|b^)$" ; "invalid char in alternation")]
    #[test_case("^(a\\db)$" ; "invalid escape in alternation")]
    #[test_case("^a\\-$b" ; "escaped then dollar not at end")]
    fn test_analyze_pattern_none(pattern: &str) {
        assert_eq!(analyze_pattern(pattern), None);
    }

    #[test_case(pattern_example, "=", "="; "bare literal")]
    #[test_case(pattern_example, "b$", "b"; "tail anchored literal")]
    #[test_case(pattern_example, "^abc", "abc"; "prefix")]
    #[test_case(pattern_example, "^abc$", "abc"; "exact")]
    #[test_case(pattern_example, "^(red|green)$", "red"; "alternation")]
    #[test_case(pattern_example, r"^\S*$", ""; "star repetition")]
    #[test_case(pattern_example, "", ""; "empty pattern")]
    #[test_case(pattern_example, "a.b", "aab"; "wildcard")]
    #[test_case(pattern_example, "a+", "a"; "plus repetition")]
    #[test_case(pattern_example, r"\d{3}", "000"; "counted character class")]
    #[test_case(pattern_example, "^[a-z]+-[0-9]+$", "a-0"; "classes around a literal")]
    #[test_case(pattern_example, "(?-u:[a-z])x", "ax"; "class of bytes")]
    #[test_case(pattern_example_through_optional_parts, "^a?b$", "ab"; "optional literal")]
    #[test_case(pattern_example_through_optional_parts, "^(-[0-9]+)*$", "-0"; "optional group")]
    #[test_case(pattern_example_through_optional_parts, "^[a-z ]+$", " "; "class with a space")]
    #[test_case(pattern_example_through_optional_parts, "^[a-z]+$", "a"; "class without a space")]
    #[test_case(pattern_example_through_optional_parts, "^a{0}b$", "b"; "part repeated zero times")]
    #[test_case(pattern_example_through_optional_parts, "^a{2,}$", "aa"; "required repetitions")]
    fn test_pattern_example(example: fn(&str) -> Option<String>, pattern: &str, expected: &str) {
        let example = example(pattern).expect("has an example");
        assert_eq!(example, expected);
        let regex = regex::Regex::new(&to_rust_regex(pattern).expect("translates")).expect("valid");
        assert!(
            regex.is_match(&example),
            "`{example}` does not match `{pattern}`"
        );
    }

    #[test_case(r"(?=a)b"; "look ahead the translation rejects")]
    #[test_case("a{100}"; "more repetitions than are written out")]
    #[test_case("((a{64}){64}){64}"; "nested repetitions multiplying past the length cap")]
    fn test_pattern_without_an_example(pattern: &str) {
        assert_eq!(pattern_example(pattern), None);
    }
    #[test_case("" ; "empty")]
    #[test_case("plain" ; "ascii without whitespace")]
    #[test_case("\u{00e9}t\u{00e9}" ; "non-ascii without whitespace")]
    #[test_case("\u{4e2d}\u{6587}" ; "multi byte without whitespace")]
    fn no_whitespace(input: &str) {
        assert!(!contains_ecma_whitespace(input));
    }

    #[test_case(" " ; "space")]
    #[test_case("a\tb" ; "tab")]
    #[test_case("a\nb" ; "newline")]
    #[test_case("a\u{000b}b" ; "vertical tab")]
    #[test_case("a\u{000c}b" ; "form feed")]
    #[test_case("a\rb" ; "carriage return")]
    #[test_case("a\u{00a0}b" ; "no break space")]
    #[test_case("a\u{1680}b" ; "ogham space mark")]
    #[test_case("a\u{2000}b" ; "en quad")]
    #[test_case("a\u{200a}b" ; "hair space")]
    #[test_case("a\u{2028}b" ; "line separator")]
    #[test_case("a\u{2029}b" ; "paragraph separator")]
    #[test_case("a\u{202f}b" ; "narrow no break space")]
    #[test_case("a\u{205f}b" ; "medium mathematical space")]
    #[test_case("a\u{3000}b" ; "ideographic space")]
    #[test_case("a\u{feff}b" ; "zero width no break space")]
    fn has_whitespace(input: &str) {
        assert!(contains_ecma_whitespace(input));
    }

    // A byte scan must not mistake a continuation byte for whitespace.
    #[test_case("\u{0a20}" ; "leading byte matches newline value")]
    #[test_case("\u{2820}" ; "continuation byte matches space value")]
    fn multi_byte_is_not_whitespace(input: &str) {
        assert!(!contains_ecma_whitespace(input));
        assert_eq!(
            contains_ecma_whitespace(input),
            input.chars().any(is_ecma_whitespace)
        );
    }
    // The byte scan must agree with a decode for every character there is.
    #[test]
    fn agrees_with_decoding_on_every_scalar_value() {
        let mut buffer = [0_u8; 4];
        for value in 0..=0x0010_FFFF_u32 {
            let Some(c) = char::from_u32(value) else {
                continue;
            };
            let text = c.encode_utf8(&mut buffer);
            assert_eq!(
                contains_ecma_whitespace(text),
                text.chars().any(is_ecma_whitespace),
                "{c:?} (U+{value:04X})"
            );
        }
    }

    // Bytes of a multi-byte encoding are all >= 0x80, so no combination can form an ASCII
    // whitespace byte; these sequences check that directly.
    #[test]
    fn agrees_with_decoding_on_mixed_sequences() {
        let alphabet = [
            'a',
            ' ',
            '\t',
            '\n',
            '\r',
            '\u{000b}',
            '\u{000c}',
            '\u{00a0}',
            '\u{0a20}',
            '\u{2820}',
            '\u{2000}',
            '\u{200a}',
            '\u{2028}',
            '\u{3000}',
            '\u{feff}',
            '\u{4e2d}',
            '\u{10348}',
        ];
        let mut text = String::new();
        for first in alphabet {
            for second in alphabet {
                for third in alphabet {
                    text.clear();
                    text.push(first);
                    text.push(second);
                    text.push(third);
                    assert_eq!(
                        contains_ecma_whitespace(&text),
                        text.chars().any(is_ecma_whitespace),
                        "{text:?}"
                    );
                }
            }
        }
    }
}
